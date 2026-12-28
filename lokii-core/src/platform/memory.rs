// 内存映射、匿名大页工作区与分配器页归还原语（零外部依赖，直接基于系统 `libc`）。

use std::path::Path;
use std::ptr::NonNull;

/// 只读私有文件内存映射（`PROT_READ | MAP_PRIVATE`）。
///
/// 建立映射后立即关闭文件描述符，依靠内核只读页缓存按需换入，不占用匿名脏内存；
/// 当底层文件经临时文件原子 `rename` 替换时，旧 inode 在 `munmap` 前仍由内核保持有效。
#[allow(dead_code)]
pub(crate) struct MmapFile {
    ptr: NonNull<u8>,
    len: usize,
}

unsafe impl Send for MmapFile {}
unsafe impl Sync for MmapFile {}

#[allow(dead_code)]
impl MmapFile {
    /// 打开并只读映射整个文件；若文件为空则直接返回 `Ok(None)` 以规避 `mmap` 零长 `EINVAL`。
    pub fn open_readonly(path: &Path) -> std::io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;

            let file = std::fs::File::open(path)?;
            let meta = file.metadata()?;
            let len_u64 = meta.len();
            if len_u64 == 0 {
                return Ok(None);
            }
            let len = usize::try_from(len_u64).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "mapped file exceeds address space",
                )
            })?;
            let raw = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            };
            drop(file);
            if raw == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            let Some(ptr) = NonNull::new(raw as *mut u8) else {
                unsafe {
                    libc::munmap(raw, len);
                }
                return Err(std::io::Error::other("mmap returned null pointer"));
            };
            Ok(Some(Self { ptr, len }))
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "mmap is only supported on unix platforms",
            ))
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn slice_bytes(&self, off: usize, len: usize) -> Option<&[u8]> {
        let end = off.checked_add(len)?;
        if end > self.len {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().add(off), len) })
    }

    /// 以只读 POD 视图切出 `count` 个 `T`；要求字节边界未越界且起始地址满足 `align_of::<T>()`。
    #[inline]
    pub fn slice_pod<T: Copy>(&self, off: usize, count: usize) -> Option<&[T]> {
        if count == 0 {
            return Some(&[]);
        }
        let byte_len = count.checked_mul(std::mem::size_of::<T>())?;
        let end = off.checked_add(byte_len)?;
        if end > self.len {
            return None;
        }
        let addr = (self.ptr.as_ptr() as usize).checked_add(off)?;
        if !addr.is_multiple_of(std::mem::align_of::<T>()) {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(addr as *const T, count) })
    }

    /// 以只读 POD 视图直接切出已完成边界与对齐校验的 `count` 个 `T`。
    ///
    /// # Safety
    /// 调用方必须确保 `byte_off + count * size_of::<T>() <= self.len` 且起始地址满足 `align_of::<T>()`。
    #[inline(always)]
    pub(crate) unsafe fn slice_pod_unchecked<T: Copy>(&self, byte_off: usize, count: usize) -> &[T] {
        if count == 0 {
            return &[];
        }
        debug_assert!(byte_off
            .checked_add(count * std::mem::size_of::<T>())
            .is_some_and(|end| end <= self.len));
        let addr = (self.ptr.as_ptr() as usize) + byte_off;
        debug_assert!(addr.is_multiple_of(std::mem::align_of::<T>()));
        std::slice::from_raw_parts(addr as *const T, count)
    }

    /// 直接切出已完成边界校验的字节切片。
    ///
    /// # Safety
    /// 调用方必须确保 `byte_off + len <= self.len`。
    #[inline(always)]
    pub(crate) unsafe fn slice_bytes_unchecked(&self, byte_off: usize, len: usize) -> &[u8] {
        if len == 0 {
            return &[];
        }
        debug_assert!(byte_off.checked_add(len).is_some_and(|end| end <= self.len));
        std::slice::from_raw_parts(self.ptr.as_ptr().add(byte_off), len)
    }
}

impl Drop for MmapFile {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            let _ = libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, self.len);
        }
    }
}

/// 匿名读写内存映射缓冲（`MAP_PRIVATE | MAP_ANON`）。
///
/// 用于大索引缓存序列化与大型临时排序缓冲：释放时直接 `munmap` 归还物理页给操作系统，
/// 避免数百 MB 瞬时峰值滞留在 `libmalloc` 堆区中。
#[allow(dead_code)]
pub(crate) struct AnonMmapBuf {
    ptr: NonNull<u8>,
    len: usize,
}

unsafe impl Send for AnonMmapBuf {}
unsafe impl Sync for AnonMmapBuf {}

#[allow(dead_code)]
impl AnonMmapBuf {
    pub fn new(len: usize) -> std::io::Result<Self> {
        if len == 0 {
            return Ok(Self {
                ptr: NonNull::dangling(),
                len: 0,
            });
        }
        #[cfg(unix)]
        {
            let raw = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if raw == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            let Some(ptr) = NonNull::new(raw as *mut u8) else {
                unsafe {
                    libc::munmap(raw, len);
                }
                return Err(std::io::Error::other("anonymous mmap returned null pointer"));
            };
            Ok(Self { ptr, len })
        }
        #[cfg(not(unix))]
        {
            let _ = len;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "anonymous mmap is only supported on unix platforms",
            ))
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.len == 0 {
            &mut []
        } else {
            unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
        }
    }
}

impl Drop for AnonMmapBuf {
    fn drop(&mut self) {
        if self.len > 0 {
            #[cfg(unix)]
            unsafe {
                let _ = libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, self.len);
            }
        }
    }
}

/// 大容量 POD 临时排序缓冲：达阈值时通过匿名 mmap 承载并在 Drop 时立即向 OS 归还物理页。
pub(crate) enum TempPodBuf<T: Copy> {
    Heap(Vec<T>),
    Anon {
        mmap: AnonMmapBuf,
        len: usize,
        cap: usize,
        _marker: std::marker::PhantomData<T>,
    },
}

impl<T: Copy> TempPodBuf<T> {
    pub(crate) fn with_capacity(cap: usize) -> Self {
        const ANON_THRESHOLD: usize = 100_000;
        let elem_size = std::mem::size_of::<T>();
        if cap >= ANON_THRESHOLD && elem_size > 0 && std::mem::align_of::<T>() <= 4096 {
            if let Some(byte_len) = cap.checked_mul(elem_size) {
                if let Ok(mmap) = AnonMmapBuf::new(byte_len) {
                    return Self::Anon {
                        mmap,
                        len: 0,
                        cap,
                        _marker: std::marker::PhantomData,
                    };
                }
            }
        }
        Self::Heap(Vec::with_capacity(cap))
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Heap(v) => v.len(),
            Self::Anon { len, .. } => *len,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, value: T) {
        match self {
            Self::Heap(v) => v.push(value),
            Self::Anon { mmap, len, cap, .. } => {
                if *len >= *cap {
                    let elem_size = std::mem::size_of::<T>();
                    let next_cap = (*cap).saturating_mul(2).max(16);
                    if let Some(next_bytes) = next_cap.checked_mul(elem_size) {
                        if let Ok(mut next_mmap) = AnonMmapBuf::new(next_bytes) {
                            let old_bytes = *len * elem_size;
                            next_mmap.as_mut_slice()[..old_bytes]
                                .copy_from_slice(&mmap.as_slice()[..old_bytes]);
                            *mmap = next_mmap;
                            *cap = next_cap;
                        } else {
                            let mut vec = Vec::with_capacity(next_cap);
                            vec.extend_from_slice(unsafe {
                                std::slice::from_raw_parts(mmap.as_slice().as_ptr() as *const T, *len)
                            });
                            vec.push(value);
                            *self = Self::Heap(vec);
                            return;
                        }
                    } else {
                        let mut vec = Vec::with_capacity(*len + 1);
                        vec.extend_from_slice(unsafe {
                            std::slice::from_raw_parts(mmap.as_slice().as_ptr() as *const T, *len)
                        });
                        vec.push(value);
                        *self = Self::Heap(vec);
                        return;
                    }
                }
                let ptr = mmap.as_mut_slice().as_mut_ptr() as *mut T;
                unsafe {
                    ptr.add(*len).write(value);
                }
                *len += 1;
            }
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        match self {
            Self::Heap(v) => v.as_slice(),
            Self::Anon { mmap, len, .. } => {
                if *len == 0 {
                    &[]
                } else {
                    unsafe { std::slice::from_raw_parts(mmap.as_slice().as_ptr() as *const T, *len) }
                }
            }
        }
    }

    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        match self {
            Self::Heap(v) => v.as_mut_slice(),
            Self::Anon { mmap, len, .. } => {
                if *len == 0 {
                    &mut []
                } else {
                    unsafe {
                        std::slice::from_raw_parts_mut(
                            mmap.as_mut_slice().as_mut_ptr() as *mut T,
                            *len,
                        )
                    }
                }
            }
        }
    }

    #[inline]
    pub(crate) fn sort_unstable(&mut self)
    where
        T: Ord,
    {
        self.as_mut_slice().sort_unstable();
    }

    #[inline]
    pub(crate) fn dedup(&mut self)
    where
        T: PartialEq,
    {
        match self {
            Self::Heap(v) => v.dedup(),
            Self::Anon { mmap, len, .. } => {
                if *len <= 1 {
                    return;
                }
                let slice = unsafe {
                    std::slice::from_raw_parts_mut(mmap.as_mut_slice().as_mut_ptr() as *mut T, *len)
                };
                let mut write = 1usize;
                for read in 1..*len {
                    if slice[read] != slice[write - 1] {
                        slice[write] = slice[read];
                        write += 1;
                    }
                }
                *len = write;
            }
        }
    }
}

/// macOS 进程级大块匿名映射分配器：
/// 将 `>= 1 MiB` 的内存请求直接交由 `mmap`/`munmap` 托管，确保大索引构建、缓存序列化与排序
/// 释放的物理页立即归还内核，避免滞留在系统分配器的脏页缓存中；小块仍透传系统分配器。
#[cfg(target_os = "macos")]
pub struct BigMmapAlloc;

#[cfg(target_os = "macos")]
const BIG_MMAP_THRESHOLD: usize = 1 << 20;
#[cfg(target_os = "macos")]
const BIG_MMAP_MAX_ALIGN: usize = 16 * 1024;

#[cfg(target_os = "macos")]
#[inline]
fn use_big_mmap(layout: std::alloc::Layout) -> bool {
    layout.size() >= BIG_MMAP_THRESHOLD && layout.align() <= BIG_MMAP_MAX_ALIGN
}

#[cfg(target_os = "macos")]
unsafe impl std::alloc::GlobalAlloc for BigMmapAlloc {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if use_big_mmap(layout) {
            let raw = libc::mmap(
                std::ptr::null_mut(),
                layout.size(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            return if raw == libc::MAP_FAILED {
                std::ptr::null_mut()
            } else {
                raw as *mut u8
            };
        }
        std::alloc::System.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        // 新分配的匿名映射页由内核保证初始全零。
        if use_big_mmap(layout) {
            return self.alloc(layout);
        }
        std::alloc::System.alloc_zeroed(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        if use_big_mmap(layout) {
            let _ = libc::munmap(ptr.cast::<libc::c_void>(), layout.size());
            return;
        }
        std::alloc::System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        let Ok(new_layout) = std::alloc::Layout::from_size_align(new_size, layout.align()) else {
            return std::ptr::null_mut();
        };
        if !use_big_mmap(layout) && !use_big_mmap(new_layout) {
            return std::alloc::System.realloc(ptr, layout, new_size);
        }
        let next = self.alloc(new_layout);
        if !next.is_null() {
            std::ptr::copy_nonoverlapping(ptr, next, layout.size().min(new_size));
            self.dealloc(ptr, layout);
        }
        next
    }
}

/// 在大规模索引构建、压缩或解码释放大块临时堆对象后，提示 macOS 分配器向内核归还空闲页。
///
/// 禁止在实时搜索热路径或高频单文件增量快路径调用。
pub(crate) fn release_allocator_memory() {
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn malloc_zone_pressure_relief(
                zone: *mut libc::c_void,
                goal: libc::size_t,
            ) -> libc::size_t;
        }
        let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn mmap_file_handles_empty_alignment_and_posix_atomic_replace() {
        let dir = tempfile::tempdir().unwrap();
        let empty_path = dir.path().join("empty.bin");
        std::fs::write(&empty_path, b"").unwrap();
        assert!(MmapFile::open_readonly(&empty_path).unwrap().is_none());

        let data_path = dir.path().join("data.bin");
        {
            let mut file = std::fs::File::create(&data_path).unwrap();
            let words: [u32; 4] = [0x1122_3344, 0x5566_7788, 0x99AA_BBCC, 0xDDEE_FF00];
            for w in words {
                file.write_all(&w.to_le_bytes()).unwrap();
            }
            file.sync_all().unwrap();
        }

        let mapped = MmapFile::open_readonly(&data_path).unwrap().unwrap();
        assert_eq!(mapped.len(), 16);
        assert_eq!(mapped.slice_bytes(4, 4), Some(&0x5566_7788u32.to_le_bytes()[..]));
        assert_eq!(mapped.slice_bytes(14, 4), None);

        let pod = mapped.slice_pod::<u32>(0, 4).unwrap();
        assert_eq!(pod.len(), 4);
        assert_eq!(u32::from_le(pod[0]), 0x1122_3344);
        // 偏移 +1 字节不满足 u32 对齐，必须安全拒绝
        assert!(mapped.slice_pod::<u32>(1, 2).is_none());
        // 零长度 POD 切片一律安全返回空切片
        assert_eq!(mapped.slice_pod::<u32>(1, 0).map(<[u32]>::len), Some(0));

        // 原子覆盖同名文件后，已持有的只读映射必须继续无损读取旧 inode 数据，绝不触发 SIGBUS
        let tmp_path = dir.path().join("data.bin.tmp");
        std::fs::write(&tmp_path, b"new-payload-different-size").unwrap();
        std::fs::rename(&tmp_path, &data_path).unwrap();
        assert_eq!(
            mapped.slice_bytes(0, 4),
            Some(&0x1122_3344u32.to_le_bytes()[..])
        );
        let mapped_new = MmapFile::open_readonly(&data_path).unwrap().unwrap();
        assert_eq!(mapped_new.as_bytes(), b"new-payload-different-size");
    }

    #[test]
    fn anon_mmap_buf_and_pressure_relief_smoke() {
        let empty = AnonMmapBuf::new(0).unwrap();
        assert_eq!(empty.len(), 0);
        assert!(empty.as_slice().is_empty());

        let mut buf = AnonMmapBuf::new(64 * 1024).unwrap();
        assert_eq!(buf.len(), 64 * 1024);
        buf.as_mut_slice()[0] = 0xAB;
        buf.as_mut_slice()[65_535] = 0xCD;
        assert_eq!(buf.as_slice()[0], 0xAB);
        assert_eq!(buf.as_slice()[65_535], 0xCD);
        drop(buf);

        let mut pod = TempPodBuf::<(u64, u64)>::with_capacity(100_000);
        for i in (0..100_005usize).rev() {
            pod.push(((i / 2) as u64, i as u64));
        }
        assert_eq!(pod.len(), 100_005);
        pod.sort_unstable();
        pod.dedup();
        assert_eq!(pod.len(), 100_005);
        assert_eq!(pod.as_slice()[0], (0, 0));

        release_allocator_memory();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn big_mmap_alloc_handles_small_large_and_cross_threshold_realloc() {
        use std::alloc::{GlobalAlloc, Layout};

        let allocator = BigMmapAlloc;
        unsafe {
            let small_layout = Layout::from_size_align(128, 16).unwrap();
            let small = allocator.alloc(small_layout);
            assert!(!small.is_null());
            std::ptr::write_bytes(small, 0x5A, 128);

            // 小块 -> 大块 (>= 1 MiB)
            let large_size = BIG_MMAP_THRESHOLD + 4096;
            let grown = allocator.realloc(small, small_layout, large_size);
            assert!(!grown.is_null());
            let grown_layout = Layout::from_size_align(large_size, 16).unwrap();
            assert!(std::slice::from_raw_parts(grown, 128)
                .iter()
                .all(|&b| b == 0x5A));

            // 大块 -> 更大
            let larger_size = BIG_MMAP_THRESHOLD * 2;
            let regrown = allocator.realloc(grown, grown_layout, larger_size);
            assert!(!regrown.is_null());
            let regrown_layout = Layout::from_size_align(larger_size, 16).unwrap();
            assert!(std::slice::from_raw_parts(regrown, 128)
                .iter()
                .all(|&b| b == 0x5A));

            // 大块 -> 小块
            let shrunk = allocator.realloc(regrown, regrown_layout, 64);
            assert!(!shrunk.is_null());
            assert!(std::slice::from_raw_parts(shrunk, 64)
                .iter()
                .all(|&b| b == 0x5A));
            allocator.dealloc(shrunk, Layout::from_size_align(64, 16).unwrap());

            // 大块零初始化
            let zeroed = allocator.alloc_zeroed(grown_layout);
            assert!(!zeroed.is_null());
            assert_eq!(std::slice::from_raw_parts(zeroed, 1)[0], 0);
            assert_eq!(std::slice::from_raw_parts(zeroed, large_size)[large_size - 1], 0);
            allocator.dealloc(zeroed, grown_layout);
        }
    }
}
