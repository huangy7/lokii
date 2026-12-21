//! FSEvents 文件级事件流：从检查点事件 ID 起流时先回放历史（启动追赶），
//! 再无缝转入实时监听；事件带 ID 与 inode，供索引服务精确推进检查点、配对目录重命名。

use fsevent_sys as fs;
use fsevent_sys::core_foundation as cf;
use std::ffi::{c_void, CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) const ITEM_CREATED: u32 = fs::kFSEventStreamEventFlagItemCreated;
pub(crate) const ITEM_REMOVED: u32 = fs::kFSEventStreamEventFlagItemRemoved;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ITEM_MODIFIED: u32 = fs::kFSEventStreamEventFlagItemModified;
pub(crate) const ITEM_RENAMED: u32 = fs::kFSEventStreamEventFlagItemRenamed;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ITEM_INODE_META_MOD: u32 = fs::kFSEventStreamEventFlagItemInodeMetaMod;
pub(crate) const ITEM_IS_DIR: u32 = fs::kFSEventStreamEventFlagItemIsDir;
pub(crate) const ROOT_CHANGED: u32 = fs::kFSEventStreamEventFlagRootChanged;
pub(crate) const SINCE_NOW: u64 = fs::kFSEventStreamEventIdSinceNow;

/// 系统当前最新的事件 ID。
pub(crate) fn current_event_id() -> u64 {
    unsafe { fs::FSEventsGetCurrentEventId() }
}

/// 查询路径所在设备的 FSEvents 日志 UUID；设备不支持或路径不可访问时返回 `None`。
pub(crate) fn journal_uuid_for_path(path: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let dev = std::fs::metadata(path).ok()?.dev() as libc::dev_t;
    unsafe {
        let uuid_ref = FSEventsCopyUUIDForDevice(dev);
        if uuid_ref.is_null() {
            return None;
        }
        let str_ref = CFUUIDCreateString(cf::kCFAllocatorDefault, uuid_ref);
        cf::CFRelease(uuid_ref);
        if str_ref.is_null() {
            return None;
        }
        let uuid = cf_string_with_bytes(str_ref, |bytes| {
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        })
        .flatten();
        cf::CFRelease(str_ref);
        uuid
    }
}



pub(crate) const MUST_SCAN_SUBDIRS: u32 = fs::kFSEventStreamEventFlagMustScanSubDirs;
pub(crate) const USER_DROPPED: u32 = fs::kFSEventStreamEventFlagUserDropped;
pub(crate) const KERNEL_DROPPED: u32 = fs::kFSEventStreamEventFlagKernelDropped;
pub(crate) const IDS_WRAPPED: u32 = fs::kFSEventStreamEventFlagEventIdsWrapped;
pub(crate) const HISTORY_DONE: u32 = fs::kFSEventStreamEventFlagHistoryDone;
pub(crate) const MOUNT_CHANGED: u32 =
    fs::kFSEventStreamEventFlagMount | fs::kFSEventStreamEventFlagUnmount;

/// 一条文件级事件；`inode` 来自扩展数据，历史事件里可能缺失。
#[derive(Debug, Clone)]
pub(crate) struct Event {
    pub path: PathBuf,
    pub flags: u32,
    pub id: u64,
    pub inode: Option<u64>,
}

const CREATE_FLAG_USE_EXTENDED_DATA: u32 = 0x40;
const NUMBER_SINT64: isize = 4;
const QOS_CLASS_USER_INITIATED: u32 = 0x19;
// macOS GUI 进程默认 RLIMIT_NOFILE 软上限为 256；WatchRoot 会为每个监听根及其所有祖先目录分量
// 打开 O_EVTONLY 描述符，估算预算留出充足余量以避免触发 EMFILE。
const WATCH_ROOT_ESTIMATED_FD_BUDGET: usize = 64;
// 单个监听根除路径分量本身外，Data 卷 firmlink/底层节点额外占用的描述符余量。
const WATCH_ROOT_PER_PATH_FD_OVERHEAD: usize = 3;

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventStreamSetDispatchQueue(stream: fs::FSEventStreamRef, queue: *mut c_void);
    fn FSEventsCopyUUIDForDevice(dev: libc::dev_t) -> cf::CFRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDictionaryGetValue(dict: cf::CFRef, key: cf::CFRef) -> cf::CFRef;
    fn CFNumberGetValue(number: cf::CFRef, kind: isize, value: *mut c_void) -> u8;
    fn CFStringGetLength(string: cf::CFRef) -> cf::CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: cf::CFIndex, encoding: u32) -> cf::CFIndex;
    fn CFUUIDCreateString(allocator: cf::CFAllocatorRef, uuid: cf::CFRef) -> cf::CFStringRef;
}

extern "C" {
    fn dispatch_queue_create(label: *const std::os::raw::c_char, attr: *const c_void)
        -> *mut c_void;
    fn dispatch_queue_attr_make_with_qos_class(
        attr: *const c_void,
        qos: u32,
        relative_priority: i32,
    ) -> *const c_void;
    fn dispatch_release(object: *mut c_void);
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

extern "C" fn drained(_context: *mut c_void) {}

/// 扩展数据字典的两个键（头文件里是 `CFSTR` 宏，只能自己建）。
fn extended_keys() -> (cf::CFRef, cf::CFRef) {
    static KEYS: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
    let (path, inode) = *KEYS.get_or_init(|| unsafe {
        let make = |key: &CStr| {
            cf::CFStringCreateWithCString(cf::kCFAllocatorDefault, key.as_ptr(), cf::kCFStringEncodingUTF8)
                as usize
        };
        (make(c"path"), make(c"fileID"))
    });
    (path as cf::CFRef, inode as cf::CFRef)
}

/// 从 CoreFoundation `CFStringRef` 直接提取 UTF-8 字节视图并交由回调消费：
/// 常规长度（< 1024 字节）走栈缓冲零堆分配，仅超长字符串回退至单次堆缓冲。
unsafe fn cf_string_with_bytes<R>(
    string: cf::CFRef,
    f: impl FnOnce(&[u8]) -> R,
) -> Option<R> {
    if string.is_null() {
        return None;
    }
    const STACK_CAP: usize = 1024;
    let mut stack_buf = [0u8; STACK_CAP];
    if cf::CFStringGetCString(
        string,
        stack_buf.as_mut_ptr() as *mut std::os::raw::c_char,
        STACK_CAP as cf::CFIndex,
        cf::kCFStringEncodingUTF8,
    ) {
        let bytes = CStr::from_bytes_until_nul(&stack_buf).ok()?.to_bytes();
        return Some(f(bytes));
    }
    let capacity =
        CFStringGetMaximumSizeForEncoding(CFStringGetLength(string), cf::kCFStringEncodingUTF8) + 1;
    if capacity <= 0 {
        return None;
    }
    let mut heap_buf = vec![0u8; capacity as usize];
    if !cf::CFStringGetCString(
        string,
        heap_buf.as_mut_ptr() as *mut std::os::raw::c_char,
        capacity,
        cf::kCFStringEncodingUTF8,
    ) {
        return None;
    }
    let bytes = CStr::from_bytes_until_nul(&heap_buf).ok()?.to_bytes();
    Some(f(bytes))
}

unsafe fn cf_string_path(string: cf::CFRef) -> Option<PathBuf> {
    cf_string_with_bytes(string, |bytes| PathBuf::from(OsStr::from_bytes(bytes)))
}

struct StreamContext {
    tx: std::sync::mpsc::Sender<Vec<Event>>,
    /// 设备级流（`FSEventStreamCreateRelativeToDevice`）对应的卷挂载根；
    /// 非空时，macOS 回调返回的路径均为相对卷根路径，投递前统一与 `mount_root` 拼接。
    mount_root: Option<PathBuf>,
}

fn join_device_relative(mount_root: &Path, raw: PathBuf) -> PathBuf {
    let bytes = raw.as_os_str().as_bytes();
    let mut start = 0;
    while start < bytes.len() && bytes[start] == b'/' {
        start += 1;
    }
    if start == bytes.len() {
        mount_root.to_path_buf()
    } else {
        mount_root.join(OsStr::from_bytes(&bytes[start..]))
    }
}

extern "C" fn on_stream_events(
    _stream: fs::FSEventStreamRef,
    info: *mut c_void,
    count: usize,
    paths: *mut c_void,
    flags: *const u32,
    ids: *const u64,
) {
    let ctx = unsafe { &*(info as *const StreamContext) };
    let (path_key, inode_key) = extended_keys();
    let batch = (0..count)
        .map(|i| unsafe {
            let entry = cf::CFArrayGetValueAtIndex(paths, i as cf::CFIndex);
            let raw_path = cf_string_path(CFDictionaryGetValue(entry, path_key)).unwrap_or_default();
            let path = match ctx.mount_root {
                Some(ref mount_root) => join_device_relative(mount_root, raw_path),
                None => raw_path,
            };
            let number = CFDictionaryGetValue(entry, inode_key);
            let mut inode = 0i64;
            let inode = (!number.is_null()
                && CFNumberGetValue(number, NUMBER_SINT64, &mut inode as *mut i64 as *mut c_void)
                    != 0)
                .then_some(inode as u64);
            Event {
                path,
                flags: *flags.add(i),
                id: *ids.add(i),
                inode,
            }
        })
        .collect();
    // 回调只拷贝后投递：在派发队列上排队太久，fseventsd 会丢事件。
    let _ = ctx.tx.send(batch);
}

extern "C" fn retain_context(info: *const c_void) -> *const c_void {
    if !info.is_null() {
        unsafe { Arc::increment_strong_count(info as *const StreamContext) };
    }
    info
}

extern "C" fn release_context(info: *const c_void) {
    if !info.is_null() {
        unsafe { Arc::decrement_strong_count(info as *const StreamContext) };
    }
}

/// 根据监听根数量及路径深度估算 `WatchRoot` 描述符开销，超出预算时关闭该标志，
/// 避免无完全磁盘访问权限时展开后的安全路径集合耗尽默认 256 个文件描述符上限。
fn should_enable_watch_root(roots: &[PathBuf]) -> bool {
    if roots.is_empty() {
        return false;
    }
    let mut estimated_fds: usize = 0;
    for root in roots {
        let per_root = root
            .components()
            .count()
            .saturating_add(WATCH_ROOT_PER_PATH_FD_OVERHEAD);
        estimated_fds = estimated_fds.saturating_add(per_root);
        if estimated_fds > WATCH_ROOT_ESTIMATED_FD_BUDGET {
            return false;
        }
    }
    true
}

/// 通过成对的 `Arc` retain/release 回调创建 FSEventStream，避免建流失败时的双释放或泄漏：
/// CoreFoundation 在早期参数校验失败时不调用 release，而在拷贝 context 后的失败路径上会先调用 release
/// 再返回 NULL。若携带 `WatchRoot` 建流失败，则在保留调用方 `Arc` 引用的前提下剥离该标志重试一次。
///
/// 安全性：`StreamContext` 内含 `Send + !Sync` 的 `mpsc::Sender`，调用方在 `start_stream_on_queue`
/// 启动回调前即释放本地 `Arc`，后续所有回调都在串行派发队列上执行，且 `Stream::drop` 通过
/// `dispatch_sync_f(drained)` 等到所有在途回调完成后才释放流并触发最后一次引用计数归零。
unsafe fn create_stream_with_fallback(
    flags: fs::FSEventStreamCreateFlags,
    ctx: Arc<StreamContext>,
    mut create: impl FnMut(
        *const fs::FSEventStreamContext,
        fs::FSEventStreamCreateFlags,
    ) -> fs::FSEventStreamRef,
) -> fs::FSEventStreamRef {
    let context = fs::FSEventStreamContext {
        version: 0,
        info: Arc::as_ptr(&ctx) as *mut c_void,
        retain: Some(retain_context),
        release: Some(release_context),
        copy_description: None,
    };
    let mut stream = create(&context, flags);
    if stream.is_null() && (flags & fs::kFSEventStreamCreateFlagWatchRoot) != 0 {
        eprintln!("[Lokii] FSEventStreamCreate failed with WatchRoot; retrying without WatchRoot");
        stream = create(&context, flags & !fs::kFSEventStreamCreateFlagWatchRoot);
    }
    drop(ctx);
    stream
}

/// 运行中的流；Drop 即停止。
pub(crate) struct Stream {
    stream: fs::FSEventStreamRef,
    queue: *mut c_void,
}

// 流只会被创建、持有和停止，不会跨线程并发调用。
unsafe impl Send for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            fs::FSEventStreamStop(self.stream);
            fs::FSEventStreamInvalidate(self.stream);
            // 串行队列上排一个空任务并等它跑完：此前已派发的回调都已结束，再释放回调用的发送端。
            dispatch_sync_f(self.queue, std::ptr::null_mut(), drained);
            fs::FSEventStreamRelease(self.stream);
            dispatch_release(self.queue);
        }
    }
}

/// 查询路径所在文件系统在内核挂载表中的真实挂载根（`statfs.f_mntonname`），零磁盘 I/O。
fn real_mount_root_for(path: &Path) -> Option<PathBuf> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) };
    if ret != 0 {
        return None;
    }
    let bytes = unsafe { CStr::from_ptr(stat.f_mntonname.as_ptr()) }.to_bytes();
    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

unsafe fn start_stream_on_queue(stream: fs::FSEventStreamRef) -> Option<Stream> {
    let attr = dispatch_queue_attr_make_with_qos_class(
        std::ptr::null(),
        QOS_CLASS_USER_INITIATED,
        0,
    );
    let queue = dispatch_queue_create(c"lokii.fsevents".as_ptr(), attr);
    if queue.is_null() {
        fs::FSEventStreamRelease(stream);
        return None;
    }
    FSEventStreamSetDispatchQueue(stream, queue);
    let stream = Stream { stream, queue };
    (fs::FSEventStreamStart(stream.stream) != 0).then_some(stream)
}

/// 从 `since`（事件 ID，或 `kFSEventStreamEventIdSinceNow`）起监听 `roots`，事件按批投递到 `tx`。
/// 从历史 ID 起流时，先收到历史事件，再收到带 [`HISTORY_DONE`] 的哨兵，之后是实时事件。
pub(crate) fn watch(
    roots: &[PathBuf],
    since: u64,
    tx: std::sync::mpsc::Sender<Vec<Event>>,
) -> Option<Stream> {
    if roots.is_empty() {
        return None;
    }
    unsafe {
        let array = cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 0, &cf::kCFTypeArrayCallBacks);
        if array.is_null() {
            return None;
        }
        for root in roots {
            let Ok(c_path) = CString::new(root.as_os_str().as_bytes()) else {
                continue;
            };
            let string = cf::CFStringCreateWithCString(
                cf::kCFAllocatorDefault,
                c_path.as_ptr(),
                cf::kCFStringEncodingUTF8,
            );
            if !string.is_null() {
                cf::CFArrayAppendValue(array, string);
                cf::CFRelease(string);
            }
        }
        if cf::CFArrayGetCount(array) == 0 {
            cf::CFRelease(array);
            return None;
        }
        let mut create_flags = fs::kFSEventStreamCreateFlagFileEvents
            | fs::kFSEventStreamCreateFlagNoDefer
            | fs::kFSEventStreamCreateFlagUseCFTypes
            | CREATE_FLAG_USE_EXTENDED_DATA;
        if should_enable_watch_root(roots) {
            create_flags |= fs::kFSEventStreamCreateFlagWatchRoot;
        }
        let ctx = Arc::new(StreamContext {
            tx,
            mount_root: None,
        });
        let stream = create_stream_with_fallback(create_flags, ctx, |context, flags| {
            fs::FSEventStreamCreate(
                cf::kCFAllocatorDefault,
                on_stream_events,
                context,
                array,
                since,
                0.05,
                flags,
            )
        });
        cf::CFRelease(array);
        if stream.is_null() {
            eprintln!("[Lokii] FSEventStreamCreate failed for {} roots", roots.len());
            return None;
        }
        start_stream_on_queue(stream)
    }
}

/// 通过设备级 `FSEventStreamCreateRelativeToDevice` 监听指定卷（或其相对子目录），
/// 天然隔离启动卷挂载点 `ItemCreated` 幽灵事件，并与主机级流共享同一全局事件 ID 空间。
///
/// 仅当 `mount_root` 与内核 `statfs.f_mntonname` 真实挂载点一致且 `dev != 0` 时建流，
/// 否则返回 `None` 供调用方安全回退到主机级 [`watch`]。
pub(crate) fn watch_device(
    mount_root: &Path,
    relative_subpath: &str,
    since: u64,
    tx: std::sync::mpsc::Sender<Vec<Event>>,
) -> Option<Stream> {
    use std::os::unix::fs::MetadataExt;

    let real_mount = real_mount_root_for(mount_root)?;
    if !crate::path_utils::paths_equal_ci(&real_mount, mount_root) {
        return None;
    }

    let dev = std::fs::metadata(mount_root).ok()?.dev() as libc::dev_t;
    if dev == 0 {
        return None;
    }

    let rel = relative_subpath.trim_matches('/');
    let c_rel = CString::new(rel).ok()?;

    unsafe {
        let array = cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 1, &cf::kCFTypeArrayCallBacks);
        if array.is_null() {
            return None;
        }
        let string = cf::CFStringCreateWithCString(
            cf::kCFAllocatorDefault,
            c_rel.as_ptr(),
            cf::kCFStringEncodingUTF8,
        );
        if string.is_null() {
            cf::CFRelease(array);
            return None;
        }
        cf::CFArrayAppendValue(array, string);
        cf::CFRelease(string);

        let mut create_flags = fs::kFSEventStreamCreateFlagFileEvents
            | fs::kFSEventStreamCreateFlagNoDefer
            | fs::kFSEventStreamCreateFlagUseCFTypes
            | CREATE_FLAG_USE_EXTENDED_DATA;
        // 卷内子路径根启用 WatchRoot 以感知子目录原位替换；整卷挂载点不启用，避免挂载生命周期噪声。
        if !rel.is_empty() {
            create_flags |= fs::kFSEventStreamCreateFlagWatchRoot;
        }
        let ctx = Arc::new(StreamContext {
            tx,
            mount_root: Some(mount_root.to_path_buf()),
        });
        let stream = create_stream_with_fallback(create_flags, ctx, |context, flags| {
            fs::FSEventStreamCreateRelativeToDevice(
                cf::kCFAllocatorDefault,
                on_stream_events,
                context,
                dev,
                array,
                since,
                0.05,
                flags,
            )
        });
        cf::CFRelease(array);
        if stream.is_null() {
            return None;
        }
        start_stream_on_queue(stream)
    }
}

/// 通过主机路径级 `FSEventStreamCreate` 监听已挂载网络卷（或卷内子目录）。
///
/// 网络共享在 macOS 上不支持设备级相对事件流（`FSEventStreamCreateRelativeToDevice` 收不到事件），
/// 因此使用主机路径流并以 1.0 秒合并窗口且不启用 `NoDefer` 控制回调频次；
/// 仅在监听卷内子目录时启用 `WatchRoot`，避免整卷挂载生命周期事件干扰。
pub(crate) fn watch_network(
    root: &Path,
    is_subpath: bool,
    tx: std::sync::mpsc::Sender<Vec<Event>>,
) -> Option<Stream> {
    let c_path = CString::new(root.as_os_str().as_bytes()).ok()?;
    unsafe {
        let array = cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 1, &cf::kCFTypeArrayCallBacks);
        if array.is_null() {
            return None;
        }
        let string = cf::CFStringCreateWithCString(
            cf::kCFAllocatorDefault,
            c_path.as_ptr(),
            cf::kCFStringEncodingUTF8,
        );
        if string.is_null() {
            cf::CFRelease(array);
            return None;
        }
        cf::CFArrayAppendValue(array, string);
        cf::CFRelease(string);

        let mut create_flags = fs::kFSEventStreamCreateFlagFileEvents
            | fs::kFSEventStreamCreateFlagUseCFTypes
            | CREATE_FLAG_USE_EXTENDED_DATA;
        if is_subpath {
            create_flags |= fs::kFSEventStreamCreateFlagWatchRoot;
        }
        let ctx = Arc::new(StreamContext {
            tx,
            mount_root: None,
        });
        let stream = create_stream_with_fallback(create_flags, ctx, |context, flags| {
            fs::FSEventStreamCreate(
                cf::kCFAllocatorDefault,
                on_stream_events,
                context,
                array,
                SINCE_NOW,
                1.0,
                flags,
            )
        });
        cf::CFRelease(array);
        if stream.is_null() {
            return None;
        }
        start_stream_on_queue(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn collect_until(
        rx: &std::sync::mpsc::Receiver<Vec<Event>>,
        done: impl Fn(&[Event]) -> bool,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&events) && Instant::now() < deadline {
            if let Ok(batch) = rx.recv_timeout(Duration::from_millis(100)) {
                events.extend(batch);
            }
        }
        events
    }

    #[test]
    fn live_stream_delivers_ids_and_inodes() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let _stream = watch(std::slice::from_ref(&root), fs::kFSEventStreamEventIdSinceNow, tx).expect("stream");
        std::thread::sleep(Duration::from_millis(200));
        let file = root.join("live.txt");
        std::fs::write(&file, "x").unwrap();
        let inode = std::fs::metadata(&file).unwrap().ino();

        let events = collect_until(&rx, |events| events.iter().any(|e| e.path == file));
        let event = events.iter().find(|e| e.path == file).expect("event for file");
        assert!(event.id > 0 && event.flags & ITEM_CREATED != 0, "{event:?}");
        assert_eq!(event.inode, Some(inode));
    }

    #[test]
    fn stream_from_checkpoint_replays_history_then_signals_done() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let since = current_event_id();
        let file = root.join("before.txt");
        std::fs::write(&file, "x").unwrap();
        // 给系统 fseventsd 守护进程留出足够时间将写事件提交至历史日志数据库，避免历史流开启时漏读
        std::thread::sleep(Duration::from_millis(300));

        let (tx, rx) = std::sync::mpsc::channel();
        let _stream = watch(std::slice::from_ref(&root), since, tx).expect("stream");
        let events = collect_until(&rx, |events| {
            events.iter().any(|e| e.flags & HISTORY_DONE != 0)
        });
        let done = events.iter().position(|e| e.flags & HISTORY_DONE != 0);
        let seen = events.iter().position(|e| e.path == file);
        assert!(matches!((seen, done), (Some(s), Some(d)) if s < d), "{events:?}");
    }

    #[test]
    fn journal_uuid_for_path_returns_uuid_for_local_dir_and_none_for_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        let uuid = journal_uuid_for_path(dir.path());
        assert!(
            uuid.as_ref().is_some_and(|s| !s.is_empty()),
            "expected non-empty FSEvents journal UUID for local temp dir, got {uuid:?}"
        );
        let missing = dir.path().join("definitely_missing_123456");
        assert_eq!(journal_uuid_for_path(&missing), None);
    }

    #[test]
    fn cf_string_path_handles_short_cjk_and_long_paths() {
        let long_path = format!("/Users/dev/{}/end.txt", "segment_0123456789/".repeat(80));
        assert!(long_path.len() > 1024);
        let cases = [
            "/Users/dev/project/main.rs",
            "/Users/测试用户/工作空间/年度报告.pdf",
            long_path.as_str(),
        ];
        unsafe {
            assert_eq!(cf_string_path(std::ptr::null_mut()), None);
            for expected in cases {
                let c_str = CString::new(expected).unwrap();
                let cf_str = cf::CFStringCreateWithCString(
                    cf::kCFAllocatorDefault,
                    c_str.as_ptr(),
                    cf::kCFStringEncodingUTF8,
                );
                assert!(!cf_str.is_null());
                let parsed = cf_string_path(cf_str);
                cf::CFRelease(cf_str);
                assert_eq!(parsed, Some(PathBuf::from(expected)));
            }
        }
    }

    #[test]
    fn join_device_relative_joins_onto_mount_root_without_duplicating_subpath() {
        let mount = Path::new("/Volumes/WorkDisk");
        assert_eq!(
            join_device_relative(mount, PathBuf::from("")),
            PathBuf::from("/Volumes/WorkDisk")
        );
        assert_eq!(
            join_device_relative(mount, PathBuf::from("/")),
            PathBuf::from("/Volumes/WorkDisk")
        );
        assert_eq!(
            join_device_relative(mount, PathBuf::from("sub/after.txt")),
            PathBuf::from("/Volumes/WorkDisk/sub/after.txt")
        );
        assert_eq!(
            join_device_relative(mount, PathBuf::from("/sub/after.txt")),
            PathBuf::from("/Volumes/WorkDisk/sub/after.txt")
        );
    }

    #[test]
    fn watch_device_replays_history_and_joins_subpath_without_duplication() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let mount_root = real_mount_root_for(&sub).expect("real mount root");
        // macOS APFS 数据卷通过 firmlink 挂接 /private/var 等目录：
        // statfs 返回真实挂载点 /System/Volumes/Data，而设备相对路径去掉根斜杠即为卷内路径。
        let rel_sub = sub
            .strip_prefix(&mount_root)
            .or_else(|_| sub.strip_prefix("/"))
            .expect("temp dir under its mount root")
            .to_string_lossy()
            .to_string();
        let expected_sub = mount_root.join(&rel_sub);

        // 非真实挂载根应安全返回 None，以便调用方回退到主机流
        let (fallback_tx, _fallback_rx) = std::sync::mpsc::channel();
        assert!(watch_device(&sub, "", SINCE_NOW, fallback_tx).is_none());

        let since = current_event_id();
        let hist_file = sub.join("before.txt");
        let expected_hist = expected_sub.join("before.txt");
        std::fs::write(&hist_file, "hist").unwrap();
        std::thread::sleep(Duration::from_millis(300));

        let (tx, rx) = std::sync::mpsc::channel();
        let _stream = watch_device(&mount_root, &rel_sub, since, tx).expect("device stream");
        let hist_events = collect_until(&rx, |events| {
            events.iter().any(|e| e.flags & HISTORY_DONE != 0)
        });
        let done_pos = hist_events.iter().position(|e| e.flags & HISTORY_DONE != 0);
        let hist_pos = hist_events.iter().position(|e| e.path == expected_hist);
        assert!(
            matches!((hist_pos, done_pos), (Some(h), Some(d)) if h < d),
            "expected {expected_hist:?} before HISTORY_DONE, got {hist_events:?}"
        );

        let live_file = sub.join("after.txt");
        let expected_live = expected_sub.join("after.txt");
        std::fs::write(&live_file, "live").unwrap();
        let live_ino = std::fs::metadata(&live_file).unwrap().ino();
        let live_events =
            collect_until(&rx, |events| events.iter().any(|e| e.path == expected_live));
        let live_ev = live_events
            .iter()
            .find(|e| e.path == expected_live)
            .expect("live device event for after.txt");
        assert!(live_ev.id > 0 && live_ev.flags & ITEM_CREATED != 0, "{live_ev:?}");
        assert_eq!(live_ev.inode, Some(live_ino));
    }

    #[test]
    fn watch_emits_root_changed_when_watched_root_is_replaced_in_place() {
        let dir = tempfile::TempDir::new().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let target = base.join("out");
        let backup = base.join("out.old");
        let fresh = base.join("new_out");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::write(fresh.join("fresh.txt"), "new").unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let _stream = watch(std::slice::from_ref(&target), SINCE_NOW, tx).expect("watch stream");
        std::thread::sleep(Duration::from_millis(150));

        std::fs::rename(&target, &backup).unwrap();
        std::fs::rename(&fresh, &target).unwrap();

        let events = collect_until(&rx, |evts| {
            evts.iter().any(|e| e.flags & ROOT_CHANGED != 0)
        });
        assert!(
            events.iter().any(|e| e.flags & ROOT_CHANGED != 0),
            "WatchRoot stream must deliver ROOT_CHANGED on in-place root replacement, got {events:?}"
        );
    }

    #[test]
    fn watch_network_delivers_live_events_for_directory() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let _stream = watch_network(&root, false, tx).expect("network stream");
        std::thread::sleep(Duration::from_millis(200));

        let file = root.join("net_file.txt");
        std::fs::write(&file, "hello").unwrap();

        let events = collect_until(&rx, |events| events.iter().any(|e| e.path == file));
        assert!(
            events.iter().any(|e| e.path == file),
            "watch_network must deliver events for {file:?}, got {events:?}"
        );
    }

    #[test]
    fn create_stream_with_fallback_handles_late_cf_failure_without_double_free_or_leak() {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = Arc::new(StreamContext {
            tx,
            mount_root: None,
        });
        unsafe {
            let empty_array =
                cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 0, &cf::kCFTypeArrayCallBacks);
            assert!(!empty_array.is_null());
            let stream = create_stream_with_fallback(
                fs::kFSEventStreamCreateFlagFileEvents | fs::kFSEventStreamCreateFlagUseCFTypes,
                ctx,
                |context, flags| {
                    fs::FSEventStreamCreate(
                        cf::kCFAllocatorDefault,
                        on_stream_events,
                        context,
                        empty_array,
                        SINCE_NOW,
                        0.05,
                        flags,
                    )
                },
            );
            cf::CFRelease(empty_array);
            assert!(stream.is_null());
        }
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn create_stream_with_fallback_handles_early_cf_failure_without_leak() {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = Arc::new(StreamContext {
            tx,
            mount_root: None,
        });
        unsafe {
            let array =
                cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 1, &cf::kCFTypeArrayCallBacks);
            assert!(!array.is_null());
            let c_rel = CString::new("").unwrap();
            let string = cf::CFStringCreateWithCString(
                cf::kCFAllocatorDefault,
                c_rel.as_ptr(),
                cf::kCFStringEncodingUTF8,
            );
            assert!(!string.is_null());
            cf::CFArrayAppendValue(array, string);
            cf::CFRelease(string);
            let stream = create_stream_with_fallback(
                fs::kFSEventStreamCreateFlagFileEvents | fs::kFSEventStreamCreateFlagUseCFTypes,
                ctx,
                |context, flags| {
                    fs::FSEventStreamCreateRelativeToDevice(
                        cf::kCFAllocatorDefault,
                        on_stream_events,
                        context,
                        0,
                        array,
                        SINCE_NOW,
                        0.05,
                        flags,
                    )
                },
            );
            cf::CFRelease(array);
            assert!(stream.is_null());
        }
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn create_stream_with_fallback_retries_without_watch_root_on_failure() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let c_path = CString::new(root.as_os_str().as_bytes()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = Arc::new(StreamContext {
            tx,
            mount_root: None,
        });
        let mut attempts = 0usize;
        let stream = unsafe {
            let array =
                cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 1, &cf::kCFTypeArrayCallBacks);
            assert!(!array.is_null());
            let string = cf::CFStringCreateWithCString(
                cf::kCFAllocatorDefault,
                c_path.as_ptr(),
                cf::kCFStringEncodingUTF8,
            );
            assert!(!string.is_null());
            cf::CFArrayAppendValue(array, string);
            cf::CFRelease(string);

            let raw = create_stream_with_fallback(
                fs::kFSEventStreamCreateFlagFileEvents
                    | fs::kFSEventStreamCreateFlagNoDefer
                    | fs::kFSEventStreamCreateFlagUseCFTypes
                    | fs::kFSEventStreamCreateFlagWatchRoot
                    | CREATE_FLAG_USE_EXTENDED_DATA,
                ctx,
                |context, flags| {
                    attempts += 1;
                    if attempts == 1 {
                        assert_ne!(flags & fs::kFSEventStreamCreateFlagWatchRoot, 0);
                        // 模拟 CoreFoundation 在拷贝 context 后失败并提前调用 retain/release
                        let c = &*context;
                        if let Some(retain) = c.retain {
                            retain(c.info);
                        }
                        if let Some(release) = c.release {
                            release(c.info);
                        }
                        std::ptr::null_mut()
                    } else {
                        assert_eq!(flags & fs::kFSEventStreamCreateFlagWatchRoot, 0);
                        fs::FSEventStreamCreate(
                            cf::kCFAllocatorDefault,
                            on_stream_events,
                            context,
                            array,
                            SINCE_NOW,
                            0.05,
                            flags,
                        )
                    }
                },
            );
            cf::CFRelease(array);
            assert!(!raw.is_null());
            start_stream_on_queue(raw).expect("stream started after fallback")
        };
        assert_eq!(attempts, 2);
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(stream);
        // FSEventStreamRelease 可能在后台清理线程上异步触发最后一次 context.release（实测约 1ms 内完成），
        // 这里使用带超时的 recv 等待发送端断开，既验证无泄漏又避免同步竞态。
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn watch_returns_none_and_drops_sender_when_all_roots_invalid() {
        let invalid = PathBuf::from(OsStr::from_bytes(b"/tmp/\0bad"));
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(watch(std::slice::from_ref(&invalid), SINCE_NOW, tx).is_none());
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn should_enable_watch_root_respects_fd_budget() {
        assert!(!should_enable_watch_root(&[]));
        let few = vec![
            PathBuf::from("/"),
            PathBuf::from("/System/Applications"),
            PathBuf::from("/System/Cryptexes/App/System/Applications"),
        ];
        assert!(should_enable_watch_root(&few));

        let many: Vec<PathBuf> = (0..50)
            .map(|i| PathBuf::from(format!("/Users/test/item_{i}")))
            .collect();
        assert!(!should_enable_watch_root(&many));

        let deep: Vec<PathBuf> = (0..6)
            .map(|i| PathBuf::from(format!("/a/b/c/d/e/f/g/h/i/j/k/dir_{i}")))
            .collect();
        assert!(!should_enable_watch_root(&deep));
    }

    #[test]
    fn watch_many_roots_succeeds_without_watch_root_fd_explosion_and_delivers_events() {
        let dir = tempfile::TempDir::new().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let mut dirs = Vec::with_capacity(20);
        for i in 0..20 {
            let sub = base.join(format!("sub_{i:02}"));
            std::fs::create_dir_all(&sub).unwrap();
            dirs.push(sub);
        }

        let open_fds_before = std::fs::read_dir("/dev/fd").unwrap().count();
        let (tx, rx) = std::sync::mpsc::channel();
        let stream = watch(&dirs, SINCE_NOW, tx);
        assert!(stream.is_some(), "watch with 20 roots must succeed");
        let open_fds_during = std::fs::read_dir("/dev/fd").unwrap().count();
        let fd_delta = open_fds_during.saturating_sub(open_fds_before);
        assert!(
            fd_delta < 60,
            "expected WatchRoot disabled for 20 roots; fd delta was {fd_delta} (before={open_fds_before}, during={open_fds_during})"
        );

        std::thread::sleep(Duration::from_millis(150));
        let probe = dirs[10].join("probe.txt");
        std::fs::write(&probe, "ok").unwrap();
        let events = collect_until(&rx, |evts| evts.iter().any(|e| e.path == probe));
        assert!(
            events.iter().any(|e| e.path == probe),
            "expected live event for {probe:?}, got {events:?}"
        );
        drop(stream);
    }
}
