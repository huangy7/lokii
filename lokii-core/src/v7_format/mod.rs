mod accessors;
mod dir_reader;
mod reader;
mod writer;

pub use reader::MmapV7Base;
pub(crate) use writer::{stream_v7_payload, V7WritePayload};

// 分段只读 mmap v7 缓存二进制格式与零拷贝访问原语。
//
// 文件整体采用 64 字节固定头 + 分段目录表 + 8 字节对齐数据段 + 8 字节尾校验结构，
// 打开时仅校验头/目录/尾哨兵，按需由内核页缓存换入热列/查询段，避免全量堆解码与常驻内存膨胀。

use std::cmp::Ordering;
use std::io::{self, Write};

use crate::compact_index::{HotRecord, IndexError, NameStaticMeta, FLAG_CSR_MIXED_HIDDEN};
use crate::dir_tree::{
    cmp_seg_against_folded, seg_folded_starts_with, DirSubtreeRange, StackOrHeapPath, StackStrBuf,
    DIR_FLAG_HIDDEN, DIR_FLAG_LIVE, DIR_FLAG_ROOT_SLASH, DIR_NONE,
};
use crate::memory::MmapFile;
use crate::string_pool::{hash_ascii_lower_64, hash_str_64, NameSignature};

const _: () = assert!(cfg!(target_endian = "little"));
const _: () = assert!(std::mem::size_of::<NameStaticMeta>() == 8);

#[inline]
pub(crate) fn fold_hash_32(h: u64) -> u32 {
    (h ^ (h >> 32)) as u32
}

pub(crate) const CACHE_VERSION_MMAP_V7: u32 = 7;
pub(super) const CACHE_MAGIC: &[u8; 4] = b"LOKI";
pub(super) const FOOTER_MAGIC: &[u8; 4] = b"LK7E";
pub(super) const HEADER_SIZE: usize = 64;
pub(super) const TOC_ENTRY_SIZE: usize = 24;
pub(super) const FOOTER_SIZE: usize = 8;

pub(crate) const HEADER_FLAG_HAS_SNAPSHOT: u32 = 1 << 0;
pub(crate) const HEADER_FLAG_WIDE_HOT_RECORDS: u32 = 1 << 1;

pub(crate) const SEC_SCOPE_SNAPSHOT: u32 = 1;
pub(crate) const SEC_HOT_RECORDS: u32 = 2;
pub(crate) const SEC_REC_SIZE: u32 = 3;
pub(crate) const SEC_REC_MODIFIED: u32 = 4;
pub(crate) const SEC_REC_CREATED: u32 = 5;
pub(crate) const SEC_NAMES: u32 = 6;
pub(crate) const SEC_FOLDED_NAMES: u32 = 7;
pub(crate) const SEC_DIR_TREE: u32 = 8;
pub(crate) const SEC_EXTENSIONS: u32 = 9;
pub(crate) const SEC_RAW_PATHS: u32 = 10;
pub(crate) const SEC_NAME_CSR: u32 = 11;
pub(crate) const SEC_NAME_META: u32 = 12;
pub(crate) const SEC_COL_SIGS: u32 = 13;
pub(crate) const SEC_RANKED_AUX: u32 = 14;

pub(crate) const EXT_FLAGS_EXT_MASK: u32 = (1 << 30) - 1;
pub(crate) const EXT_FLAGS_IS_DIR: u32 = 1 << 30;
pub(crate) const EXT_FLAGS_RAW_PATH: u32 = 1 << 31;

#[derive(Debug)]
pub(crate) enum V7Error {
    Io(io::Error),
    BadFormat(&'static str),
    InvalidIndex(IndexError),
}

impl std::fmt::Display for V7Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "v7 cache I/O error: {e}"),
            Self::BadFormat(msg) => write!(f, "invalid v7 cache format: {msg}"),
            Self::InvalidIndex(e) => write!(f, "invalid v7 index invariant: {e}"),
        }
    }
}

impl std::error::Error for V7Error {}

impl From<io::Error> for V7Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<IndexError> for V7Error {
    fn from(e: IndexError) -> Self {
        Self::InvalidIndex(e)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SectionSpan {
    pub(crate) offset: usize,
    pub(crate) len: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ColdColSpans {
    pub(super) span: SectionSpan,
    pub(super) record_count: usize,
    pub(super) overflow_count: usize,
    pub(super) overflow_ords_off: usize,
    pub(super) overflow_vals_off: usize,
}

impl ColdColSpans {
    fn parse(mmap: &MmapFile, span: SectionSpan, record_count: usize) -> Result<Self, V7Error> {
        let lo_bytes = record_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("cold col size overflow"))?;
        let hdr_off = lo_bytes;
        let header_end = hdr_off
            .checked_add(8)
            .ok_or(V7Error::BadFormat("cold col header overflow"))?;
        if header_end > span.len {
            return Err(V7Error::BadFormat("truncated cold col section"));
        }
        let count_bytes = mmap
            .slice_bytes(span.offset + hdr_off, 4)
            .ok_or(V7Error::BadFormat("cold col count OOB"))?;
        let overflow_count = u32::from_le_bytes(count_bytes.try_into().unwrap()) as usize;
        let ords_off = header_end;
        let ords_bytes = overflow_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("cold col overflow count"))?;
        let vals_off = align8_usize(
            ords_off
                .checked_add(ords_bytes)
                .ok_or(V7Error::BadFormat("cold col overflow vals offset"))?,
        )?;
        let vals_bytes = overflow_count
            .checked_mul(8)
            .ok_or(V7Error::BadFormat("cold col overflow vals len"))?;
        let end = vals_off
            .checked_add(vals_bytes)
            .ok_or(V7Error::BadFormat("cold col end overflow"))?;
        if end > span.len {
            return Err(V7Error::BadFormat("cold col overflow table OOB"));
        }
        mmap.slice_pod::<u32>(span.offset, record_count)
            .ok_or(V7Error::BadFormat("cold col lo slice misaligned"))?;
        mmap.slice_pod::<u32>(span.offset + ords_off, overflow_count)
            .ok_or(V7Error::BadFormat("cold col overflow ords misaligned"))?;
        mmap.slice_pod::<u64>(span.offset + vals_off, overflow_count)
            .ok_or(V7Error::BadFormat("cold col overflow vals misaligned"))?;
        Ok(Self {
            span,
            record_count,
            overflow_count,
            overflow_ords_off: ords_off,
            overflow_vals_off: vals_off,
        })
    }

    #[inline]
    pub(super) fn get(&self, mmap: &MmapFile, ordinal: usize) -> u64 {
        let lo = unsafe { mmap.slice_pod_unchecked::<u32>(self.span.offset, self.record_count) }
            [ordinal];
        if lo != u32::MAX {
            return lo as u64;
        }
        if self.overflow_count == 0 {
            return u32::MAX as u64;
        }
        let ords = unsafe {
            mmap.slice_pod_unchecked::<u32>(
                self.span.offset + self.overflow_ords_off,
                self.overflow_count,
            )
        };
        if let Ok(pos) = ords.binary_search(&(ordinal as u32)) {
            let vals = unsafe {
                mmap.slice_pod_unchecked::<u64>(
                    self.span.offset + self.overflow_vals_off,
                    self.overflow_count,
                )
            };
            return vals[pos];
        }
        u32::MAX as u64
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct StringTableSpans {
    pub(super) offsets_abs: usize,
    pub(super) offsets_len: usize,
    pub(super) data_abs: usize,
    pub(super) data_len: usize,
}

impl StringTableSpans {
    fn parse(mmap: &MmapFile, abs_off: usize, avail_len: usize, count: usize) -> Result<Self, V7Error> {
        let offsets_len = count
            .checked_add(1)
            .ok_or(V7Error::BadFormat("string count overflow"))?;
        let off_bytes = offsets_len
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("string offset bytes overflow"))?;
        if off_bytes > avail_len {
            return Err(V7Error::BadFormat("string table offsets OOB"));
        }
        let offsets = mmap
            .slice_pod::<u32>(abs_off, offsets_len)
            .ok_or(V7Error::BadFormat("string offsets misaligned"))?;
        let data_len = avail_len - off_bytes;
        let first_off = offsets[0] as usize;
        let last_off = offsets[count] as usize;
        if first_off != 0 || last_off > data_len {
            return Err(V7Error::BadFormat("string offsets exceed data section"));
        }
        Ok(Self {
            offsets_abs: abs_off,
            offsets_len,
            data_abs: abs_off + off_bytes,
            data_len,
        })
    }

    #[inline]
    pub(super) fn get<'a>(&self, mmap: &'a MmapFile, idx: usize) -> Option<&'a str> {
        if idx + 1 >= self.offsets_len {
            return None;
        }
        let offsets = unsafe { mmap.slice_pod_unchecked::<u32>(self.offsets_abs, self.offsets_len) };
        let start = offsets[idx] as usize;
        let end = offsets[idx + 1] as usize;
        if start > end || end > self.data_len {
            return None;
        }
        let bytes = unsafe { mmap.slice_bytes_unchecked(self.data_abs + start, end - start) };
        debug_assert!(std::str::from_utf8(bytes).is_ok());
        Some(unsafe { std::str::from_utf8_unchecked(bytes) })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FoldedSpans {
    pub(super) count: usize,
    pub(super) name_ids_off: usize,
    pub(super) strings: StringTableSpans,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DirTreeSpans {
    pub(super) dir_count: usize,
    pub(super) root_empty: Option<u32>,
    pub(super) root_slash: Option<u32>,
    pub(super) children_len: usize,
    pub(super) parent_off: usize,
    pub(super) seg_id_off: usize,
    pub(super) subtree_end_off: usize,
    pub(super) direct_refs_off: usize,
    pub(super) depth_off: usize,
    pub(super) flags_off: usize,
    pub(super) children_off_off: usize,
    pub(super) children_ids_off: usize,
    pub(super) segs: StringTableSpans,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CsrSpans {
    pub(super) span: SectionSpan,
    pub(super) name_count: usize,
    pub(super) multi_pool_len: usize,
    pub(super) mixed_count: usize,
    pub(super) slots_off: usize,
    pub(super) multi_pool_off: usize,
    pub(super) mixed_ids_off: usize,
    pub(super) mixed_lens_off: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RankedAuxSpans {
    pub(super) span: SectionSpan,
    pub(super) name_count: usize,
    pub(super) empty_ext_count: usize,
    pub(super) ext_key_count: usize,
    pub(super) ext_ids_count: usize,
    pub(super) exact_count: usize,
    pub(super) anomaly_count: usize,
    pub(super) ext_keys_off: usize,
    pub(super) exact_hashes_off: usize,
    pub(super) head_off_off: usize,
    pub(super) head_names_off: usize,
    pub(super) empty_ext_off: usize,
    pub(super) ext_off_off: usize,
    pub(super) ext_ids_off: usize,
    pub(super) exact_name_ids_off: usize,
    pub(super) anomalies_off: usize,
}


#[inline]
pub(super) fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
}

#[inline]
pub(super) fn read_u64_le(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap())
}

#[inline]
pub(super) fn align8_len(len: usize) -> usize {
    (len + 7) & !7
}

#[inline]
pub(super) fn align8_usize(len: usize) -> Result<usize, V7Error> {
    len.checked_add(7)
        .map(|v| v & !7)
        .ok_or(V7Error::BadFormat("alignment overflow"))
}

pub(super) fn fnv1a_32_header_toc(header: &[u8], toc: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for &b in header.iter().chain(toc.iter()) {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

pub(super) fn write_zero_pad<W: Write>(writer: &mut W, len: usize) -> io::Result<()> {
    pub(super) const ZEROS: [u8; 64] = [0u8; 64];
    let mut rem = len;
    while rem > 0 {
        let take = rem.min(ZEROS.len());
        writer.write_all(&ZEROS[..take])?;
        rem -= take;
    }
    Ok(())
}

#[inline]
pub(super) fn write_u32_slice<W: Write>(writer: &mut W, slice: &[u32]) -> io::Result<()> {
    if slice.is_empty() {
        return Ok(());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice))
    };
    writer.write_all(bytes)
}

#[inline]
pub(super) fn write_u64_slice<W: Write>(writer: &mut W, slice: &[u64]) -> io::Result<()> {
    if slice.is_empty() {
        return Ok(());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice))
    };
    writer.write_all(bytes)
}

#[inline]
pub(super) fn write_str_slice_bytes<W: Write>(writer: &mut W, strs: &[&str]) -> io::Result<()> {
    for &s in strs {
        if !s.is_empty() {
            writer.write_all(s.as_bytes())?;
        }
    }
    Ok(())
}
