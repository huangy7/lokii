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
const CACHE_MAGIC: &[u8; 4] = b"LOKI";
const FOOTER_MAGIC: &[u8; 4] = b"LK7E";
const HEADER_SIZE: usize = 64;
const TOC_ENTRY_SIZE: usize = 24;
const FOOTER_SIZE: usize = 8;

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
struct ColdColSpans {
    span: SectionSpan,
    record_count: usize,
    overflow_count: usize,
    overflow_ords_off: usize,
    overflow_vals_off: usize,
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
    fn get(&self, mmap: &MmapFile, ordinal: usize) -> u64 {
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
struct StringTableSpans {
    offsets_abs: usize,
    offsets_len: usize,
    data_abs: usize,
    data_len: usize,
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
    fn get<'a>(&self, mmap: &'a MmapFile, idx: usize) -> Option<&'a str> {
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
struct FoldedSpans {
    count: usize,
    name_ids_off: usize,
    strings: StringTableSpans,
}

#[derive(Clone, Copy, Debug)]
struct DirTreeSpans {
    dir_count: usize,
    root_empty: Option<u32>,
    root_slash: Option<u32>,
    children_len: usize,
    parent_off: usize,
    seg_id_off: usize,
    subtree_end_off: usize,
    direct_refs_off: usize,
    depth_off: usize,
    flags_off: usize,
    children_off_off: usize,
    children_ids_off: usize,
    segs: StringTableSpans,
}

#[derive(Clone, Copy, Debug)]
struct CsrSpans {
    span: SectionSpan,
    name_count: usize,
    multi_pool_len: usize,
    mixed_count: usize,
    slots_off: usize,
    multi_pool_off: usize,
    mixed_ids_off: usize,
    mixed_lens_off: usize,
}

#[derive(Clone, Copy, Debug)]
struct RankedAuxSpans {
    span: SectionSpan,
    name_count: usize,
    empty_ext_count: usize,
    ext_key_count: usize,
    ext_ids_count: usize,
    exact_count: usize,
    anomaly_count: usize,
    ext_keys_off: usize,
    exact_hashes_off: usize,
    head_off_off: usize,
    head_names_off: usize,
    empty_ext_off: usize,
    ext_off_off: usize,
    ext_ids_off: usize,
    exact_name_ids_off: usize,
    anomalies_off: usize,
}

/// 分段只读 mmap v7 基线索引：持有内核映射及经过严格边界/对齐校验的各段视图。
pub struct MmapV7Base {
    mmap: MmapFile,
    checkpoint: Option<(u64, u64)>,
    snapshot_span: Option<SectionSpan>,
    data_sections: [(u32, SectionSpan); 13],
    record_count: usize,
    name_count: usize,
    dir_count: usize,
    ext_count: usize,
    raw_path_count: usize,
    col_words: usize,
    // Hot records
    hot_span: SectionSpan,
    hot_is_wide: bool,
    hot_path_off: usize,
    hot_ext_flags_off: usize,
    // Cold columns
    col_size: ColdColSpans,
    col_modified: ColdColSpans,
    col_created: ColdColSpans,
    // String & tree sections
    names: StringTableSpans,
    folded: FoldedSpans,
    dir_tree: DirTreeSpans,
    extensions: StringTableSpans,
    raw_paths: StringTableSpans,
    // Query indexes
    csr: CsrSpans,
    name_meta_span: SectionSpan,
    col_sigs_span: SectionSpan,
    col_sigs_planes_off: usize,
    col_sigs_active_planes: usize,
    ranked_aux: RankedAuxSpans,
}

impl MmapV7Base {
    pub(crate) fn open(mmap: MmapFile) -> Result<Self, V7Error> {
        let file_len = mmap.len();
        if file_len < HEADER_SIZE + FOOTER_SIZE {
            return Err(V7Error::BadFormat("v7 file smaller than header + footer"));
        }
        let header = mmap
            .slice_bytes(0, HEADER_SIZE)
            .ok_or(V7Error::BadFormat("header OOB"))?;
        if &header[0..4] != CACHE_MAGIC {
            return Err(V7Error::BadFormat("invalid magic bytes"));
        }
        let version = read_u32_le(header, 4);
        if version != CACHE_VERSION_MMAP_V7 {
            return Err(V7Error::BadFormat("unexpected version"));
        }
        let cp_event_id = read_u64_le(header, 8);
        let cp_fingerprint = read_u64_le(header, 16);
        let section_count = read_u32_le(header, 24) as usize;
        let flags = read_u32_le(header, 28);
        let record_count = read_u32_le(header, 32) as usize;
        let name_count = read_u32_le(header, 36) as usize;
        let dir_count = read_u32_le(header, 40) as usize;
        let ext_count = read_u32_le(header, 44) as usize;
        let raw_path_count = read_u32_le(header, 48) as usize;
        let col_words = read_u32_le(header, 52) as usize;
        let total_file_size = read_u64_le(header, 56) as usize;

        if total_file_size != file_len {
            return Err(V7Error::BadFormat("v7 total_file_size mismatch"));
        }
        if section_count == 0 || section_count > 32 {
            return Err(V7Error::BadFormat("invalid v7 section count"));
        }
        if col_words != name_count.div_ceil(64) {
            return Err(V7Error::BadFormat("col_words mismatch with name_count"));
        }

        let toc_bytes_len = section_count
            .checked_mul(TOC_ENTRY_SIZE)
            .ok_or(V7Error::BadFormat("toc length overflow"))?;
        let toc_end = HEADER_SIZE
            .checked_add(toc_bytes_len)
            .ok_or(V7Error::BadFormat("toc end overflow"))?;
        let data_end = file_len - FOOTER_SIZE;
        if toc_end > data_end {
            return Err(V7Error::BadFormat("toc overlaps footer"));
        }

        let footer = mmap
            .slice_bytes(data_end, FOOTER_SIZE)
            .ok_or(V7Error::BadFormat("footer OOB"))?;
        if &footer[0..4] != FOOTER_MAGIC {
            return Err(V7Error::BadFormat("invalid footer magic"));
        }
        let expected_hash = read_u32_le(footer, 4);
        let toc_slice = mmap
            .slice_bytes(HEADER_SIZE, toc_bytes_len)
            .ok_or(V7Error::BadFormat("toc bytes OOB"))?;
        let actual_hash = fnv1a_32_header_toc(header, toc_slice);
        if expected_hash != actual_hash {
            return Err(V7Error::BadFormat("v7 header/toc checksum mismatch"));
        }

        let mut sections: [Option<SectionSpan>; 16] = [None; 16];
        let mut prev_end = toc_end;
        for idx in 0..section_count {
            let entry = &toc_slice[idx * TOC_ENTRY_SIZE..(idx + 1) * TOC_ENTRY_SIZE];
            let tag = read_u32_le(entry, 0) as usize;
            let offset_u64 = read_u64_le(entry, 8);
            let len_u64 = read_u64_le(entry, 16);
            let offset = usize::try_from(offset_u64)
                .map_err(|_| V7Error::BadFormat("section offset overflow"))?;
            let len = usize::try_from(len_u64)
                .map_err(|_| V7Error::BadFormat("section len overflow"))?;
            if offset % 8 != 0 || offset < prev_end {
                return Err(V7Error::BadFormat("unaligned or overlapping section"));
            }
            let end = offset
                .checked_add(len)
                .ok_or(V7Error::BadFormat("section end overflow"))?;
            if end > data_end {
                return Err(V7Error::BadFormat("section extends past footer"));
            }
            prev_end = end;
            if tag == 0 || tag >= sections.len() {
                return Err(V7Error::BadFormat("unknown section tag"));
            }
            if sections[tag].is_some() {
                return Err(V7Error::BadFormat("duplicate section tag"));
            }
            sections[tag] = Some(SectionSpan { offset, len });
        }

        let req_sec = |tag: u32, msg: &'static str| -> Result<SectionSpan, V7Error> {
            sections[tag as usize].ok_or(V7Error::BadFormat(msg))
        };

        let snapshot_span = if (flags & HEADER_FLAG_HAS_SNAPSHOT) != 0 {
            Some(req_sec(SEC_SCOPE_SNAPSHOT, "missing snapshot section")?)
        } else {
            sections[SEC_SCOPE_SNAPSHOT as usize]
        };

        // SEC_HOT_RECORDS
        let hot_span = req_sec(SEC_HOT_RECORDS, "missing SEC_HOT_RECORDS")?;
        let hot_is_wide = (flags & HEADER_FLAG_WIDE_HOT_RECORDS) != 0;
        let (hot_path_off, hot_ext_flags_off) = if hot_is_wide {
            let hot_col_bytes = record_count
                .checked_mul(4)
                .ok_or(V7Error::BadFormat("hot col bytes overflow"))?;
            let p_off = hot_col_bytes;
            let ef_off = p_off
                .checked_add(hot_col_bytes)
                .ok_or(V7Error::BadFormat("hot path off overflow"))?;
            let hot_needed = ef_off
                .checked_add(hot_col_bytes)
                .ok_or(V7Error::BadFormat("hot ext off overflow"))?;
            if hot_needed > hot_span.len {
                return Err(V7Error::BadFormat("SEC_HOT_RECORDS too small"));
            }
            mmap.slice_pod::<u32>(hot_span.offset, record_count)
                .ok_or(V7Error::BadFormat("hot_name misaligned"))?;
            mmap.slice_pod::<u32>(hot_span.offset + p_off, record_count)
                .ok_or(V7Error::BadFormat("hot_path misaligned"))?;
            mmap.slice_pod::<u32>(hot_span.offset + ef_off, record_count)
                .ok_or(V7Error::BadFormat("hot_ext_flags misaligned"))?;
            (p_off, ef_off)
        } else {
            let packed_bytes = record_count
                .checked_mul(8)
                .ok_or(V7Error::BadFormat("hot packed bytes overflow"))?;
            if packed_bytes > hot_span.len {
                return Err(V7Error::BadFormat("SEC_HOT_RECORDS packed too small"));
            }
            mmap.slice_pod::<u64>(hot_span.offset, record_count)
                .ok_or(V7Error::BadFormat("hot packed misaligned"))?;
            (0, 0)
        };

        // Cold columns
        let col_size = ColdColSpans::parse(
            &mmap,
            req_sec(SEC_REC_SIZE, "missing SEC_REC_SIZE")?,
            record_count,
        )?;
        let col_modified = ColdColSpans::parse(
            &mmap,
            req_sec(SEC_REC_MODIFIED, "missing SEC_REC_MODIFIED")?,
            record_count,
        )?;
        let col_created = ColdColSpans::parse(
            &mmap,
            req_sec(SEC_REC_CREATED, "missing SEC_REC_CREATED")?,
            record_count,
        )?;

        // String tables
        let sec_names = req_sec(SEC_NAMES, "missing SEC_NAMES")?;
        let names = StringTableSpans::parse(&mmap, sec_names.offset, sec_names.len, name_count)?;

        let sec_folded = req_sec(SEC_FOLDED_NAMES, "missing SEC_FOLDED_NAMES")?;
        if sec_folded.len < 8 {
            return Err(V7Error::BadFormat("SEC_FOLDED_NAMES too small"));
        }
        let folded_count = read_u32_le(
            mmap.slice_bytes(sec_folded.offset, 4)
                .ok_or(V7Error::BadFormat("folded count OOB"))?,
            0,
        ) as usize;
        let folded_ids_off = 8usize;
        let folded_ids_bytes = folded_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("folded ids overflow"))?;
        let folded_strs_off = folded_ids_off
            .checked_add(folded_ids_bytes)
            .ok_or(V7Error::BadFormat("folded strs off overflow"))?;
        if folded_strs_off > sec_folded.len {
            return Err(V7Error::BadFormat("SEC_FOLDED_NAMES truncated"));
        }
        mmap.slice_pod::<u32>(sec_folded.offset + folded_ids_off, folded_count)
            .ok_or(V7Error::BadFormat("folded ids misaligned"))?;
        let folded_strings = StringTableSpans::parse(
            &mmap,
            sec_folded.offset + folded_strs_off,
            sec_folded.len - folded_strs_off,
            folded_count,
        )?;
        let folded = FoldedSpans {
            count: folded_count,
            name_ids_off: sec_folded.offset + folded_ids_off,
            strings: folded_strings,
        };

        // SEC_DIR_TREE
        let sec_dir = req_sec(SEC_DIR_TREE, "missing SEC_DIR_TREE")?;
        if sec_dir.len < 16 {
            return Err(V7Error::BadFormat("SEC_DIR_TREE too small"));
        }
        let dir_hdr = mmap
            .slice_bytes(sec_dir.offset, 16)
            .ok_or(V7Error::BadFormat("dir header OOB"))?;
        let root_empty_raw = read_u32_le(dir_hdr, 0);
        let root_slash_raw = read_u32_le(dir_hdr, 4);
        let children_len = read_u32_le(dir_hdr, 8) as usize;
        let seg_count = read_u32_le(dir_hdr, 12) as usize;
        let root_empty = (root_empty_raw != DIR_NONE).then_some(root_empty_raw);
        let root_slash = (root_slash_raw != DIR_NONE).then_some(root_slash_raw);
        if root_empty.is_some_and(|r| r as usize >= dir_count)
            || root_slash.is_some_and(|r| r as usize >= dir_count)
        {
            return Err(V7Error::BadFormat("dir tree root OOB"));
        }
        let d_u32 = dir_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("dir_count u32 overflow"))?;
        let parent_off = sec_dir.offset + 16;
        let seg_id_off = parent_off + d_u32;
        let subtree_end_off = seg_id_off + d_u32;
        let direct_refs_off = subtree_end_off + d_u32;
        let depth_off = direct_refs_off + d_u32;
        let flags_off = depth_off + dir_count;
        let meta_pad_end = depth_off
            + (dir_count * 2)
                .checked_next_multiple_of(4)
                .ok_or(V7Error::BadFormat("dir meta pad overflow"))?;
        let children_off_off = meta_pad_end;
        let children_off_bytes = (dir_count + 1)
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("children_off overflow"))?;
        let children_ids_off = children_off_off + children_off_bytes;
        let children_ids_bytes = children_len
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("children_ids overflow"))?;
        let segs_off = children_ids_off + children_ids_bytes;
        let sec_dir_end = sec_dir.offset + sec_dir.len;
        if segs_off > sec_dir_end {
            return Err(V7Error::BadFormat("SEC_DIR_TREE truncated"));
        }
        mmap.slice_pod::<u32>(parent_off, dir_count)
            .ok_or(V7Error::BadFormat("dir parent misaligned"))?;
        mmap.slice_pod::<u32>(seg_id_off, dir_count)
            .ok_or(V7Error::BadFormat("dir seg_id misaligned"))?;
        mmap.slice_pod::<u32>(subtree_end_off, dir_count)
            .ok_or(V7Error::BadFormat("dir subtree_end misaligned"))?;
        mmap.slice_pod::<u32>(direct_refs_off, dir_count)
            .ok_or(V7Error::BadFormat("dir direct_refs misaligned"))?;
        let children_offs = mmap
            .slice_pod::<u32>(children_off_off, dir_count + 1)
            .ok_or(V7Error::BadFormat("dir children_off misaligned"))?;
        if children_offs[0] != 0 || children_offs[dir_count] as usize != children_len {
            return Err(V7Error::BadFormat("dir children_off boundary mismatch"));
        }
        mmap.slice_pod::<u32>(children_ids_off, children_len)
            .ok_or(V7Error::BadFormat("dir children_ids misaligned"))?;
        let dir_segs = StringTableSpans::parse(&mmap, segs_off, sec_dir_end - segs_off, seg_count)?;
        let dir_tree = DirTreeSpans {
            dir_count,
            root_empty,
            root_slash,
            children_len,
            parent_off,
            seg_id_off,
            subtree_end_off,
            direct_refs_off,
            depth_off,
            flags_off,
            children_off_off,
            children_ids_off,
            segs: dir_segs,
        };

        let sec_ext = req_sec(SEC_EXTENSIONS, "missing SEC_EXTENSIONS")?;
        let extensions = StringTableSpans::parse(&mmap, sec_ext.offset, sec_ext.len, ext_count)?;

        let sec_raw = req_sec(SEC_RAW_PATHS, "missing SEC_RAW_PATHS")?;
        let raw_paths = StringTableSpans::parse(&mmap, sec_raw.offset, sec_raw.len, raw_path_count)?;

        // SEC_NAME_CSR
        let csr_span = req_sec(SEC_NAME_CSR, "missing SEC_NAME_CSR")?;
        if csr_span.len < 12 {
            return Err(V7Error::BadFormat("SEC_NAME_CSR too small"));
        }
        let csr_hdr = mmap
            .slice_bytes(csr_span.offset, 12)
            .ok_or(V7Error::BadFormat("csr hdr OOB"))?;
        let multi_pool_len = read_u32_le(csr_hdr, 0) as usize;
        let mixed_count = read_u32_le(csr_hdr, 4) as usize;
        let slots_off = 12usize;
        let slots_bytes = name_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("csr slots overflow"))?;
        let multi_pool_off = slots_off
            .checked_add(slots_bytes)
            .ok_or(V7Error::BadFormat("csr multi_pool off overflow"))?;
        let multi_pool_bytes = multi_pool_len
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("csr multi_pool len overflow"))?;
        let mixed_ids_off = multi_pool_off
            .checked_add(multi_pool_bytes)
            .ok_or(V7Error::BadFormat("csr mixed_ids off overflow"))?;
        let mixed_bytes = mixed_count
            .checked_mul(4)
            .ok_or(V7Error::BadFormat("csr mixed_count overflow"))?;
        let mixed_lens_off = mixed_ids_off
            .checked_add(mixed_bytes)
            .ok_or(V7Error::BadFormat("csr mixed_lens off overflow"))?;
        let csr_end = mixed_lens_off
            .checked_add(mixed_bytes)
            .ok_or(V7Error::BadFormat("csr end overflow"))?;
        if csr_end > csr_span.len {
            return Err(V7Error::BadFormat("SEC_NAME_CSR truncated"));
        }
        mmap.slice_pod::<u32>(csr_span.offset + slots_off, name_count)
            .ok_or(V7Error::BadFormat("csr slots misaligned"))?;
        mmap.slice_pod::<u32>(csr_span.offset + multi_pool_off, multi_pool_len)
            .ok_or(V7Error::BadFormat("csr multi_pool misaligned"))?;
        mmap.slice_pod::<u32>(csr_span.offset + mixed_ids_off, mixed_count)
            .ok_or(V7Error::BadFormat("csr mixed_ids misaligned"))?;
        mmap.slice_pod::<u32>(csr_span.offset + mixed_lens_off, mixed_count)
            .ok_or(V7Error::BadFormat("csr mixed_lens misaligned"))?;
        let csr = CsrSpans {
            span: csr_span,
            name_count,
            multi_pool_len,
            mixed_count,
            slots_off,
            multi_pool_off,
            mixed_ids_off,
            mixed_lens_off,
        };

        // SEC_NAME_META
        let name_meta_span = req_sec(SEC_NAME_META, "missing SEC_NAME_META")?;
        if name_meta_span.len < name_count * std::mem::size_of::<NameStaticMeta>() {
            return Err(V7Error::BadFormat("SEC_NAME_META truncated"));
        }
        mmap.slice_pod::<NameStaticMeta>(name_meta_span.offset, name_count)
            .ok_or(V7Error::BadFormat("SEC_NAME_META misaligned"))?;

        // SEC_COL_SIGS: [u32; 128] popcounts + [u16; 128] plane_slots + active planes
        let col_sigs_span = req_sec(SEC_COL_SIGS, "missing SEC_COL_SIGS")?;
        let col_sigs_planes_off = 512usize + 256usize;
        if col_sigs_span.len < col_sigs_planes_off {
            return Err(V7Error::BadFormat("SEC_COL_SIGS too small"));
        }
        mmap.slice_pod::<u32>(col_sigs_span.offset, 128)
            .ok_or(V7Error::BadFormat("col_sigs popcounts misaligned"))?;
        let plane_slots = mmap
            .slice_pod::<u16>(col_sigs_span.offset + 512, 128)
            .ok_or(V7Error::BadFormat("col_sigs plane_slots misaligned"))?;
        let mut active_planes = 0usize;
        for &slot in plane_slots {
            if slot != u16::MAX {
                if (slot as usize) >= 128 {
                    return Err(V7Error::BadFormat("col_sigs plane_slot OOB"));
                }
                active_planes = active_planes.max(slot as usize + 1);
            }
        }
        let planes_u64_count = active_planes
            .checked_mul(col_words)
            .ok_or(V7Error::BadFormat("col_sigs planes count overflow"))?;
        let planes_bytes = planes_u64_count
            .checked_mul(8)
            .ok_or(V7Error::BadFormat("col_sigs planes bytes overflow"))?;
        if col_sigs_planes_off + planes_bytes > col_sigs_span.len {
            return Err(V7Error::BadFormat("SEC_COL_SIGS truncated"));
        }
        mmap.slice_pod::<u64>(col_sigs_span.offset + col_sigs_planes_off, planes_u64_count)
            .ok_or(V7Error::BadFormat("col_sigs planes misaligned"))?;

        // SEC_RANKED_AUX
        let aux_span = req_sec(SEC_RANKED_AUX, "missing SEC_RANKED_AUX")?;
        if aux_span.len < 24 {
            return Err(V7Error::BadFormat("SEC_RANKED_AUX too small"));
        }
        let aux_hdr = mmap
            .slice_bytes(aux_span.offset, 24)
            .ok_or(V7Error::BadFormat("aux hdr OOB"))?;
        let empty_ext_count = read_u32_le(aux_hdr, 0) as usize;
        let ext_key_count = read_u32_le(aux_hdr, 4) as usize;
        let ext_ids_count = read_u32_le(aux_hdr, 8) as usize;
        let exact_count = read_u32_le(aux_hdr, 12) as usize;
        let anomaly_count = read_u32_le(aux_hdr, 16) as usize;
        let ext_keys_off = 24usize;
        let exact_hashes_off = ext_keys_off + ext_key_count * 8;
        let head_off_off = exact_hashes_off + exact_count * 4;
        let head_names_off = head_off_off + 257 * 4;
        let empty_ext_off = head_names_off + name_count * 4;
        let ext_off_count = ext_key_count + 1;
        let ext_off_off = empty_ext_off + empty_ext_count * 4;
        let ext_ids_off = ext_off_off + ext_off_count * 4;
        let exact_name_ids_off = ext_ids_off + ext_ids_count * 4;
        let anomalies_off = exact_name_ids_off + exact_count * 4;
        let aux_end = anomalies_off + anomaly_count * 4;
        if aux_end > aux_span.len {
            return Err(V7Error::BadFormat("SEC_RANKED_AUX truncated"));
        }
        mmap.slice_pod::<u64>(aux_span.offset + ext_keys_off, ext_key_count)
            .ok_or(V7Error::BadFormat("ext_keys misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + exact_hashes_off, exact_count)
            .ok_or(V7Error::BadFormat("exact_hashes misaligned"))?;
        let head_offs = mmap
            .slice_pod::<u32>(aux_span.offset + head_off_off, 257)
            .ok_or(V7Error::BadFormat("head_off misaligned"))?;
        if head_offs[0] != 0 || head_offs[256] as usize != name_count {
            return Err(V7Error::BadFormat("head_off boundary mismatch"));
        }
        mmap.slice_pod::<u32>(aux_span.offset + head_names_off, name_count)
            .ok_or(V7Error::BadFormat("head_names misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + empty_ext_off, empty_ext_count)
            .ok_or(V7Error::BadFormat("empty_ext misaligned"))?;
        let ext_offs = mmap
            .slice_pod::<u32>(aux_span.offset + ext_off_off, ext_off_count)
            .ok_or(V7Error::BadFormat("ext_off misaligned"))?;
        if ext_offs[0] != 0 || ext_offs[ext_key_count] as usize != ext_ids_count {
            return Err(V7Error::BadFormat("ext_off boundary mismatch"));
        }
        mmap.slice_pod::<u32>(aux_span.offset + ext_ids_off, ext_ids_count)
            .ok_or(V7Error::BadFormat("ext_ids misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + exact_name_ids_off, exact_count)
            .ok_or(V7Error::BadFormat("exact_name_ids misaligned"))?;
        mmap.slice_pod::<u32>(aux_span.offset + anomalies_off, anomaly_count)
            .ok_or(V7Error::BadFormat("anomalies misaligned"))?;

        let ranked_aux = RankedAuxSpans {
            span: aux_span,
            name_count,
            empty_ext_count,
            ext_key_count,
            ext_ids_count,
            exact_count,
            anomaly_count,
            ext_keys_off,
            exact_hashes_off,
            head_off_off,
            head_names_off,
            empty_ext_off,
            ext_off_off,
            ext_ids_off,
            exact_name_ids_off,
            anomalies_off,
        };

        let checkpoint = if cp_event_id != 0 {
            Some((cp_event_id, cp_fingerprint))
        } else {
            None
        };

        Ok(Self {
            mmap,
            checkpoint,
            snapshot_span,
            data_sections: [
                (SEC_HOT_RECORDS, hot_span),
                (SEC_REC_SIZE, col_size.span),
                (SEC_REC_MODIFIED, col_modified.span),
                (SEC_REC_CREATED, col_created.span),
                (SEC_NAMES, sec_names),
                (SEC_FOLDED_NAMES, sec_folded),
                (SEC_DIR_TREE, sec_dir),
                (SEC_EXTENSIONS, sec_ext),
                (SEC_RAW_PATHS, sec_raw),
                (SEC_NAME_CSR, csr_span),
                (SEC_NAME_META, name_meta_span),
                (SEC_COL_SIGS, col_sigs_span),
                (SEC_RANKED_AUX, aux_span),
            ],
            record_count,
            name_count,
            dir_count,
            ext_count,
            raw_path_count,
            col_words,
            hot_span,
            hot_is_wide,
            hot_path_off,
            hot_ext_flags_off,
            col_size,
            col_modified,
            col_created,
            names,
            folded,
            dir_tree,
            extensions,
            raw_paths,
            csr,
            name_meta_span,
            col_sigs_span,
            col_sigs_planes_off,
            col_sigs_active_planes: active_planes,
            ranked_aux,
        })
    }

    #[inline]
    pub(crate) fn mmap_bytes_len(&self) -> usize {
        self.mmap.len()
    }

    /// 当运行期增量层为空时直接流式复用已对齐的不可变数据段，仅重写头/目录表/快照/尾校验。
    pub(crate) fn write_clean_copy<W: Write>(
        &self,
        writer: &mut W,
        checkpoint: Option<(u64, u64)>,
        scope_snapshot_json: Option<&[u8]>,
    ) -> Result<(), V7Error> {
        let has_snapshot = scope_snapshot_json.is_some();
        let section_count = if has_snapshot { 14 } else { 13 };
        let mut cursor = align8_len(HEADER_SIZE + section_count * TOC_ENTRY_SIZE);
        let mut toc: [(u32, usize, usize); 14] = [(0, 0, 0); 14];
        let mut toc_len = 0usize;

        if let Some(snap) = scope_snapshot_json {
            toc[toc_len] = (SEC_SCOPE_SNAPSHOT, cursor, snap.len());
            toc_len += 1;
            cursor += align8_len(snap.len());
        }
        for &(tag, span) in &self.data_sections {
            toc[toc_len] = (tag, cursor, span.len);
            toc_len += 1;
            cursor += align8_len(span.len);
        }

        let total_file_size = (cursor + FOOTER_SIZE) as u64;
        let (cp_event_id, cp_fp) = checkpoint.unwrap_or((0, 0));
        let flags = (if has_snapshot { HEADER_FLAG_HAS_SNAPSHOT } else { 0 })
            | (if self.hot_is_wide {
                HEADER_FLAG_WIDE_HOT_RECORDS
            } else {
                0
            });
        let mut hdr = [0u8; HEADER_SIZE];
        hdr[0..4].copy_from_slice(CACHE_MAGIC);
        hdr[4..8].copy_from_slice(&CACHE_VERSION_MMAP_V7.to_le_bytes());
        hdr[8..16].copy_from_slice(&cp_event_id.to_le_bytes());
        hdr[16..24].copy_from_slice(&cp_fp.to_le_bytes());
        hdr[24..28].copy_from_slice(&(toc_len as u32).to_le_bytes());
        hdr[28..32].copy_from_slice(&flags.to_le_bytes());
        hdr[32..36].copy_from_slice(&(self.record_count as u32).to_le_bytes());
        hdr[36..40].copy_from_slice(&(self.name_count as u32).to_le_bytes());
        hdr[40..44].copy_from_slice(&(self.dir_count as u32).to_le_bytes());
        hdr[44..48].copy_from_slice(&(self.ext_count as u32).to_le_bytes());
        hdr[48..52].copy_from_slice(&(self.raw_path_count as u32).to_le_bytes());
        hdr[52..56].copy_from_slice(&(self.col_words as u32).to_le_bytes());
        hdr[56..64].copy_from_slice(&total_file_size.to_le_bytes());

        let mut toc_bytes = Vec::with_capacity(toc_len * TOC_ENTRY_SIZE);
        for &(tag, off, len) in &toc[..toc_len] {
            toc_bytes.extend_from_slice(&tag.to_le_bytes());
            toc_bytes.extend_from_slice(&0u32.to_le_bytes());
            toc_bytes.extend_from_slice(&(off as u64).to_le_bytes());
            toc_bytes.extend_from_slice(&(len as u64).to_le_bytes());
        }
        let header_toc_hash = fnv1a_32_header_toc(&hdr, &toc_bytes);

        writer.write_all(&hdr)?;
        writer.write_all(&toc_bytes)?;
        let after_toc = HEADER_SIZE + toc_bytes.len();
        let first_off = toc[0].1;
        if first_off > after_toc {
            write_zero_pad(writer, first_off - after_toc)?;
        }

        if let Some(snap) = scope_snapshot_json {
            writer.write_all(snap)?;
            write_zero_pad(writer, align8_len(snap.len()) - snap.len())?;
        }
        for &(_tag, span) in &self.data_sections {
            let bytes = self
                .mmap
                .slice_bytes(span.offset, span.len)
                .ok_or(V7Error::BadFormat("clean copy section OOB"))?;
            writer.write_all(bytes)?;
            write_zero_pad(writer, align8_len(span.len) - span.len)?;
        }

        writer.write_all(FOOTER_MAGIC)?;
        writer.write_all(&header_toc_hash.to_le_bytes())?;
        Ok(())
    }

    #[inline]
    pub(crate) fn checkpoint(&self) -> Option<(u64, u64)> {
        self.checkpoint
    }

    #[inline]
    pub(crate) fn scope_snapshot_bytes(&self) -> Option<&[u8]> {
        let span = self.snapshot_span?;
        self.mmap.slice_bytes(span.offset, span.len)
    }

    #[inline]
    pub(crate) fn record_count(&self) -> usize {
        self.record_count
    }

    #[inline]
    pub(crate) fn name_count(&self) -> usize {
        self.name_count
    }

    #[inline]
    pub(crate) fn dir_count(&self) -> usize {
        self.dir_count
    }

    #[inline]
    pub(crate) fn ext_count(&self) -> usize {
        self.ext_count
    }

    #[inline]
    pub(crate) fn raw_path_count(&self) -> usize {
        self.raw_path_count
    }

    #[inline(always)]
    pub(crate) fn hot_record(&self, ordinal: usize) -> Option<HotRecord> {
        if ordinal >= self.record_count {
            return None;
        }
        if !self.hot_is_wide {
            let packed = unsafe {
                self.mmap
                    .slice_pod_unchecked::<u64>(self.hot_span.offset, self.record_count)
            };
            let w = packed[ordinal];
            Some(HotRecord {
                name: (w & 0x00FF_FFFF) as u32,
                path: ((w >> 24) & 0x00FF_FFFF) as u32,
                extension: ((w >> 48) & 0x3FFF) as u32,
                is_dir: ((w >> 62) & 1) != 0,
                raw_path: ((w >> 63) & 1) != 0,
            })
        } else {
            let names = unsafe {
                self.mmap
                    .slice_pod_unchecked::<u32>(self.hot_span.offset, self.record_count)
            };
            let paths = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.hot_span.offset + self.hot_path_off,
                    self.record_count,
                )
            };
            let ef = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.hot_span.offset + self.hot_ext_flags_off,
                    self.record_count,
                )
            };
            let bits = ef[ordinal];
            Some(HotRecord {
                name: names[ordinal],
                path: paths[ordinal],
                extension: bits & EXT_FLAGS_EXT_MASK,
                is_dir: (bits & EXT_FLAGS_IS_DIR) != 0,
                raw_path: (bits & EXT_FLAGS_RAW_PATH) != 0,
            })
        }
    }

    pub(crate) fn section_sizes(&self) -> Vec<(&'static str, usize)> {
        let mut out = Vec::with_capacity(self.data_sections.len() + 1);
        if let Some(span) = self.snapshot_span {
            out.push(("scope_snapshot", span.len));
        }
        for &(tag, span) in &self.data_sections {
            let label = match tag {
                SEC_HOT_RECORDS => "hot_records",
                SEC_REC_SIZE => "rec_size",
                SEC_REC_MODIFIED => "rec_modified",
                SEC_REC_CREATED => "rec_created",
                SEC_NAMES => "names",
                SEC_FOLDED_NAMES => "folded_names",
                SEC_DIR_TREE => "dir_tree",
                SEC_EXTENSIONS => "extensions",
                SEC_RAW_PATHS => "raw_paths",
                SEC_NAME_CSR => "name_csr",
                SEC_NAME_META => "name_meta",
                SEC_COL_SIGS => "col_sigs",
                SEC_RANKED_AUX => "ranked_aux",
                _ => "unknown",
            };
            out.push((label, span.len));
        }
        out
    }

    #[inline]
    pub(crate) fn size(&self, ordinal: usize) -> u64 {
        if ordinal >= self.record_count {
            return 0;
        }
        self.col_size.get(&self.mmap, ordinal)
    }

    #[inline]
    pub(crate) fn modified(&self, ordinal: usize) -> u64 {
        if ordinal >= self.record_count {
            return 0;
        }
        self.col_modified.get(&self.mmap, ordinal)
    }

    #[inline]
    pub(crate) fn created_at(&self, ordinal: usize) -> u64 {
        if ordinal >= self.record_count {
            return 0;
        }
        self.col_created.get(&self.mmap, ordinal)
    }

    #[inline]
    pub(crate) fn name_text(&self, name_id: u32) -> Option<&str> {
        self.names.get(&self.mmap, name_id as usize)
    }

    #[inline]
    pub(crate) fn folded_name(&self, name_id: u32) -> Option<&str> {
        if self.folded.count == 0 {
            return None;
        }
        let ids = unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.folded.name_ids_off, self.folded.count)
        };
        let pos = ids.binary_search(&name_id).ok()?;
        self.folded.strings.get(&self.mmap, pos)
    }

    #[inline]
    pub(crate) fn ext_text(&self, ext_id: u32) -> Option<&str> {
        self.extensions.get(&self.mmap, ext_id as usize)
    }

    #[inline]
    pub(crate) fn raw_path_text(&self, raw_id: u32) -> Option<&str> {
        self.raw_paths.get(&self.mmap, raw_id as usize)
    }

    #[inline]
    pub(crate) fn lookup_extension(&self, ext: &str) -> Option<u32> {
        if self.ext_count == 0 {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.ext_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let s = self.extensions.get(&self.mmap, mid)?;
            match s.cmp(ext) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(mid as u32),
            }
        }
        None
    }

    #[inline]
    pub(crate) fn lookup_name_exact(&self, name: &str) -> Option<u32> {
        let hash = if name.is_ascii() {
            hash_ascii_lower_64(name.as_bytes())
        } else {
            let folded = crate::cjk::fold_cow(name);
            hash_str_64(folded.as_ref())
        };
        for &id in self.exact_bucket(hash) {
            if self.name_text(id) == Some(name) {
                return Some(id);
            }
        }
        None
    }

    #[inline(always)]
    pub(crate) fn name_meta(&self, name_id: u32) -> NameStaticMeta {
        self.name_meta_slice()[name_id as usize]
    }

    #[inline(always)]
    pub(crate) fn name_meta_slice(&self) -> &[NameStaticMeta] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<NameStaticMeta>(self.name_meta_span.offset, self.name_count)
        }
    }

    #[inline(always)]
    pub(crate) fn col_popcounts(&self) -> &[u32; 128] {
        let slice = unsafe { self.mmap.slice_pod_unchecked::<u32>(self.col_sigs_span.offset, 128) };
        slice.try_into().expect("validated col_sigs popcounts")
    }

    #[inline(always)]
    pub(crate) fn col_plane_slots(&self) -> &[u16; 128] {
        let slice = unsafe {
            self.mmap
                .slice_pod_unchecked::<u16>(self.col_sigs_span.offset + 512, 128)
        };
        slice.try_into().expect("validated col_sigs plane_slots")
    }

    #[inline(always)]
    pub(crate) fn col_planes(&self) -> &[u64] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u64>(
                self.col_sigs_span.offset + self.col_sigs_planes_off,
                self.col_sigs_active_planes * self.col_words,
            )
        }
    }

    #[inline(always)]
    pub(crate) fn col_words(&self) -> usize {
        self.col_words
    }

    #[inline]
    pub(crate) fn reconstruct_sig_at(&self, name_id: u32) -> NameSignature {
        let pos = name_id as usize;
        if pos >= self.name_count || self.col_words == 0 {
            return NameSignature::default();
        }
        let w = pos >> 6;
        let bit_mask = 1u64 << (pos & 63);
        let planes = self.col_planes();
        let slots = self.col_plane_slots();
        let words = self.col_words;
        let mut lo = 0u64;
        let mut hi = 0u64;
        for b in 0..64usize {
            let s = slots[b];
            if s != u16::MAX && (planes[(s as usize) * words + w] & bit_mask) != 0 {
                lo |= 1u64 << b;
            }
        }
        for b in 0..64usize {
            let s = slots[64 + b];
            if s != u16::MAX && (planes[(s as usize) * words + w] & bit_mask) != 0 {
                hi |= 1u64 << b;
            }
        }
        NameSignature::from_raw_words(lo, hi)
    }

    #[inline]
    pub(crate) fn csr_bucket_parts(&self, name_id: u32) -> (&[u32], usize) {
        let slot = name_id as usize;
        if slot >= self.csr.name_count {
            return (&[], 0);
        }
        let slots = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.csr.span.offset + self.csr.slots_off,
                self.csr.name_count,
            )
        };
        let val = slots[slot];
        let entries = if (val & 0x8000_0000) == 0 {
            &slots[slot..slot + 1]
        } else {
            let off = (val & 0x7FFF_FFFF) as usize;
            let pool = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.csr.span.offset + self.csr.multi_pool_off,
                    self.csr.multi_pool_len,
                )
            };
            let Some(&len) = pool.get(off) else {
                return (&[], 0);
            };
            pool.get(off + 1..off + 1 + len as usize).unwrap_or(&[])
        };
        let meta = self.name_meta_slice()[slot];
        let non_hidden_len = if meta.max_non_hidden_adj == i16::MIN {
            0
        } else if (meta.flags & FLAG_CSR_MIXED_HIDDEN) == 0 {
            entries.len()
        } else {
            let mixed_ids = unsafe {
                self.mmap.slice_pod_unchecked::<u32>(
                    self.csr.span.offset + self.csr.mixed_ids_off,
                    self.csr.mixed_count,
                )
            };
            match mixed_ids.binary_search(&name_id) {
                Ok(pos) => {
                    let mixed_lens = unsafe {
                        self.mmap.slice_pod_unchecked::<u32>(
                            self.csr.span.offset + self.csr.mixed_lens_off,
                            self.csr.mixed_count,
                        )
                    };
                    mixed_lens[pos] as usize
                }
                Err(_) => entries.len(),
            }
        };
        (entries, non_hidden_len.min(entries.len()))
    }

    #[inline]
    pub(crate) fn head_bucket(&self, head: u8) -> &[u32] {
        let offs = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.head_off_off,
                257,
            )
        };
        let start = offs[head as usize] as usize;
        let end = offs[head as usize + 1] as usize;
        let names = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.head_names_off,
                self.ranked_aux.name_count,
            )
        };
        names.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn empty_ext_names(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.empty_ext_off,
                self.ranked_aux.empty_ext_count,
            )
        }
    }

    #[inline]
    pub(crate) fn ext_bucket(&self, ext_hash: u64) -> &[u32] {
        if self.ranked_aux.ext_key_count == 0 {
            return &[];
        }
        let keys = unsafe {
            self.mmap.slice_pod_unchecked::<u64>(
                self.ranked_aux.span.offset + self.ranked_aux.ext_keys_off,
                self.ranked_aux.ext_key_count,
            )
        };
        let Ok(pos) = keys.binary_search(&ext_hash) else {
            return &[];
        };
        let offs = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.ext_off_off,
                self.ranked_aux.ext_key_count + 1,
            )
        };
        let start = offs[pos] as usize;
        let end = offs[pos + 1] as usize;
        let ids = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.ext_ids_off,
                self.ranked_aux.ext_ids_count,
            )
        };
        ids.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn exact_bucket(&self, hash64: u64) -> &[u32] {
        if self.ranked_aux.exact_count == 0 {
            return &[];
        }
        let hash32 = fold_hash_32(hash64);
        let hashes = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.exact_hashes_off,
                self.ranked_aux.exact_count,
            )
        };
        let start = hashes.partition_point(|&h| h < hash32);
        if start >= hashes.len() || hashes[start] != hash32 {
            return &[];
        }
        let mut end = start + 1;
        while end < hashes.len() && hashes[end] == hash32 {
            end += 1;
        }
        let ids = unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.exact_name_ids_off,
                self.ranked_aux.exact_count,
            )
        };
        ids.get(start..end).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn case_sensitive_head_anomalies(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.ranked_aux.span.offset + self.ranked_aux.anomalies_off,
                self.ranked_aux.anomaly_count,
            )
        }
    }

    // --- 目录树只读零拷贝原语 ---

    #[inline(always)]
    fn dir_parents(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.parent_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    fn dir_seg_ids(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.seg_id_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    fn dir_subtree_ends(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.subtree_end_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    fn dir_direct_refs_slice(&self) -> &[u32] {
        unsafe {
            self.mmap
                .slice_pod_unchecked::<u32>(self.dir_tree.direct_refs_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    fn dir_depths(&self) -> &[u8] {
        unsafe {
            self.mmap
                .slice_bytes_unchecked(self.dir_tree.depth_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    fn dir_flags(&self) -> &[u8] {
        unsafe {
            self.mmap
                .slice_bytes_unchecked(self.dir_tree.flags_off, self.dir_tree.dir_count)
        }
    }

    #[inline(always)]
    fn dir_children_offs(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.dir_tree.children_off_off,
                self.dir_tree.dir_count + 1,
            )
        }
    }

    #[inline(always)]
    fn dir_children_ids(&self) -> &[u32] {
        unsafe {
            self.mmap.slice_pod_unchecked::<u32>(
                self.dir_tree.children_ids_off,
                self.dir_tree.children_len,
            )
        }
    }

    #[inline]
    fn dir_seg_str(&self, dir_id: u32) -> &str {
        let seg_ids = self.dir_seg_ids();
        let Some(&sid) = seg_ids.get(dir_id as usize) else {
            return "";
        };
        if sid == DIR_NONE {
            return "";
        }
        self.dir_tree.segs.get(&self.mmap, sid as usize).unwrap_or("")
    }

    #[inline]
    pub(crate) fn dir_direct_refs(&self, dir_id: u32) -> usize {
        self.dir_direct_refs_slice()
            .get(dir_id as usize)
            .copied()
            .unwrap_or(0) as usize
    }

    #[inline]
    pub(crate) fn dir_meta(&self, dir_id: u32) -> Option<(usize, bool)> {
        let idx = dir_id as usize;
        if idx >= self.dir_tree.dir_count {
            return None;
        }
        let flags = self.dir_flags()[idx];
        if (flags & DIR_FLAG_LIVE) == 0 {
            return None;
        }
        let depth = self.dir_depths()[idx] as usize;
        Some((depth, (flags & DIR_FLAG_HIDDEN) != 0))
    }

    pub(crate) fn dir_format_node_into(&self, dir_id: u32, out: &mut String) {
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let flags = self.dir_flags();
        let mut cur_id = dir_id;
        let mut segs: [u32; 64] = [DIR_NONE; 64];
        let mut seg_len = 0usize;
        let mut extra: Vec<u32> = Vec::new();
        let mut has_leading_slash = false;

        loop {
            let idx = cur_id as usize;
            if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                break;
            }
            let parent = parents[idx];
            if parent == DIR_NONE {
                has_leading_slash = (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0;
                break;
            }
            let sid = seg_ids[idx];
            if extra.is_empty() && seg_len < segs.len() {
                segs[seg_len] = sid;
                seg_len += 1;
            } else {
                if extra.is_empty() {
                    extra.extend_from_slice(&segs[..seg_len]);
                }
                extra.push(sid);
            }
            cur_id = parent;
        }

        if has_leading_slash {
            out.push('/');
        }
        let iter: &[u32] = if extra.is_empty() {
            &segs[..seg_len]
        } else {
            &extra
        };
        for &sid in iter.iter().rev() {
            if let Some(seg) = self.dir_tree.segs.get(&self.mmap, sid as usize) {
                out.push_str(seg);
                out.push('/');
            }
        }
    }

    pub(crate) fn dir_format_into_stack_or_heap<const N: usize>(
        &self,
        dir_id: u32,
        out: &mut StackOrHeapPath<N>,
    ) {
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let flags = self.dir_flags();
        let mut cur_id = dir_id;
        let mut segs: [u32; 64] = [DIR_NONE; 64];
        let mut seg_len = 0usize;
        let mut extra: Vec<u32> = Vec::new();
        let mut has_leading_slash = false;

        loop {
            let idx = cur_id as usize;
            if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                break;
            }
            let parent = parents[idx];
            if parent == DIR_NONE {
                has_leading_slash = (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0;
                break;
            }
            let sid = seg_ids[idx];
            if extra.is_empty() && seg_len < segs.len() {
                segs[seg_len] = sid;
                seg_len += 1;
            } else {
                if extra.is_empty() {
                    extra.extend_from_slice(&segs[..seg_len]);
                }
                extra.push(sid);
            }
            cur_id = parent;
        }

        if has_leading_slash {
            out.push_str("/");
        }
        let iter: &[u32] = if extra.is_empty() {
            &segs[..seg_len]
        } else {
            &extra
        };
        for &sid in iter.iter().rev() {
            if let Some(seg) = self.dir_tree.segs.get(&self.mmap, sid as usize) {
                out.push_str(seg);
                out.push_str("/");
            }
        }
    }

    pub(crate) fn dir_equals_bytes(&self, dir_id: u32, target: &[u8]) -> bool {
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let flags = self.dir_flags();
        let mut idx = dir_id as usize;
        if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
            return false;
        }
        if parents[idx] == DIR_NONE {
            return if (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0 {
                target == b"/"
            } else {
                target.is_empty()
            };
        }
        let mut rem = target;
        while parents[idx] != DIR_NONE {
            let Some(stripped) = rem.strip_suffix(b"/") else {
                return false;
            };
            let Some(seg) = self.dir_tree.segs.get(&self.mmap, seg_ids[idx] as usize) else {
                return false;
            };
            let Some(next_rem) = stripped.strip_suffix(seg.as_bytes()) else {
                return false;
            };
            rem = next_rem;
            idx = parents[idx] as usize;
            if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                return false;
            }
        }
        if (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0 {
            rem == b"/"
        } else {
            rem.is_empty()
        }
    }

    pub(crate) fn dir_starts_with_bytes(&self, dir_id: u32, prefix: &[u8]) -> bool {
        if prefix.len() <= 256 {
            let parents = self.dir_parents();
            let seg_ids = self.dir_seg_ids();
            let flags = self.dir_flags();
            let mut segs: [u32; 64] = [DIR_NONE; 64];
            let mut seg_len = 0usize;
            let mut cur_id = dir_id;
            let mut stack = StackStrBuf::<256>::new();
            let mut overflow = false;
            let mut has_leading_slash = false;
            loop {
                let idx = cur_id as usize;
                if idx >= self.dir_tree.dir_count || (flags[idx] & DIR_FLAG_LIVE) == 0 {
                    overflow = true;
                    break;
                }
                if parents[idx] == DIR_NONE {
                    has_leading_slash = (flags[idx] & DIR_FLAG_ROOT_SLASH) != 0;
                    break;
                }
                if seg_len >= segs.len() {
                    overflow = true;
                    break;
                }
                segs[seg_len] = seg_ids[idx];
                seg_len += 1;
                cur_id = parents[idx];
            }
            if !overflow && (!has_leading_slash || stack.push_bytes(b"/")) {
                let mut ok = true;
                for &sid in segs[..seg_len].iter().rev() {
                    let Some(seg) = self.dir_tree.segs.get(&self.mmap, sid as usize) else {
                        ok = false;
                        break;
                    };
                    if !stack.push_bytes(seg.as_bytes()) || !stack.push_bytes(b"/") {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return stack.as_bytes().starts_with(prefix);
                }
            }
        }
        let mut buf = String::new();
        self.dir_format_node_into(dir_id, &mut buf);
        buf.as_bytes().starts_with(prefix)
    }

    pub(crate) fn dir_find_node(&self, parent: &str) -> Option<u32> {
        let starts_slash = parent.starts_with('/');
        let mut cur = if starts_slash {
            self.dir_tree.root_slash?
        } else {
            self.dir_tree.root_empty?
        };
        let children_offs = self.dir_children_offs();
        let children_ids = self.dir_children_ids();
        if !(parent.is_empty() || parent == "/") {
            let without_leading = parent.strip_prefix('/').unwrap_or(parent);
            let body = without_leading.strip_suffix('/').unwrap_or(without_leading);
            for seg in body.split('/') {
                let c_start = *children_offs.get(cur as usize)? as usize;
                let c_end = *children_offs.get(cur as usize + 1)? as usize;
                let children = children_ids.get(c_start..c_end)?;
                if children.is_empty() {
                    return None;
                }
                let folded_seg = crate::cjk::fold_cow(seg);
                let pos = children.partition_point(|&cid| {
                    cmp_seg_against_folded(self.dir_seg_str(cid), folded_seg.as_ref())
                        == Ordering::Less
                });
                let mut found = None;
                for &cid in &children[pos..] {
                    let cseg = self.dir_seg_str(cid);
                    if cseg == seg {
                        found = Some(cid);
                        break;
                    }
                    if cmp_seg_against_folded(cseg, folded_seg.as_ref()) != Ordering::Equal {
                        break;
                    }
                }
                cur = found?;
            }
        }
        Some(cur)
    }

    pub(crate) fn dir_find_live(&self, parent: &str) -> Option<u32> {
        let cur = self.dir_find_node(parent)?;
        let flag = *self.dir_flags().get(cur as usize)?;
        ((flag & DIR_FLAG_LIVE) != 0).then_some(cur)
    }

    /// 精确大小写匹配目录前缀（须以 `/` 开头且不含 `//`），返回其在 DFS 序中的连续区间 `[start, end)`。
    /// 即使目标节点自身 `DIR_FLAG_LIVE == 0`（仅含更深层后代目录），也会返回完整子树范围。
    pub(crate) fn dir_find_exact_subtree_range(&self, prefix: &str) -> Option<(u32, u32)> {
        if !prefix.starts_with('/') || prefix.contains("//") {
            return None;
        }
        let node = self.dir_find_node(prefix)?;
        let end = *self.dir_subtree_ends().get(node as usize)?;
        (end > node).then_some((node, end))
    }

    pub(crate) fn dir_find_subtree_ranges_folded(&self, folded_abs_prefix: &str) -> Vec<DirSubtreeRange> {
        let mut out = Vec::new();
        if !folded_abs_prefix.starts_with('/') {
            return out;
        }
        let Some(root_dfs) = self.dir_tree.root_slash else {
            return out;
        };
        let subtree_ends = self.dir_subtree_ends();
        let rem = &folded_abs_prefix[1..];
        if rem.is_empty() {
            out.push(DirSubtreeRange {
                dfs_start: root_dfs,
                dfs_end: subtree_ends[root_dfs as usize],
                root_is_direct: true,
            });
            return out;
        }
        let last_exact = rem.ends_with('/');
        let body = rem.strip_suffix('/').unwrap_or(rem);
        let segs: Vec<&str> = body.split('/').collect();
        let children_offs = self.dir_children_offs();
        let children_ids = self.dir_children_ids();

        let mut frontier = vec![root_dfs];
        let mut next_frontier = Vec::new();
        for (depth_idx, &target) in segs.iter().enumerate() {
            let is_last = depth_idx + 1 == segs.len();
            next_frontier.clear();
            for &parent_dfs in &frontier {
                let c_start = children_offs[parent_dfs as usize] as usize;
                let c_end = children_offs[parent_dfs as usize + 1] as usize;
                let children = &children_ids[c_start..c_end];
                if children.is_empty() {
                    continue;
                }
                let pos = children.partition_point(|&c_dfs| {
                    cmp_seg_against_folded(self.dir_seg_str(c_dfs), target) == Ordering::Less
                });
                for &c_dfs in &children[pos..] {
                    let seg = self.dir_seg_str(c_dfs);
                    let in_match = if is_last && !last_exact {
                        seg_folded_starts_with(seg, target)
                    } else {
                        cmp_seg_against_folded(seg, target) == Ordering::Equal
                    };
                    if !in_match {
                        break;
                    }
                    if is_last {
                        out.push(DirSubtreeRange {
                            dfs_start: c_dfs,
                            dfs_end: subtree_ends[c_dfs as usize],
                            root_is_direct: last_exact,
                        });
                    } else {
                        next_frontier.push(c_dfs);
                    }
                }
            }
            if frontier.is_empty() || (!is_last && next_frontier.is_empty()) {
                return out;
            }
            std::mem::swap(&mut frontier, &mut next_frontier);
        }
        out
    }

    pub(crate) fn dir_dfs_subtree_chunks(&self, max_chunk: usize) -> Vec<(usize, usize)> {
        let total = self.dir_tree.dir_count;
        if total == 0 {
            return Vec::new();
        }
        let target = max_chunk.max(1);
        let subtree_ends = self.dir_subtree_ends();
        let children_offs = self.dir_children_offs();
        let mut ranges = Vec::new();
        let mut cur = 0usize;
        while cur < total {
            let sub_end = subtree_ends[cur] as usize;
            if sub_end - cur <= target || children_offs[cur] == children_offs[cur + 1] {
                ranges.push((cur, sub_end));
                cur = sub_end;
                continue;
            }
            ranges.push((cur, cur + 1));
            cur += 1;
        }
        ranges
    }

    pub(crate) fn dir_eval_dfs_collect<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        hits: &mut Vec<(u32, T)>,
    ) {
        self.dir_eval_dfs_collect_with(start_dfs, end_dfs, keep, eval, &|_, refs| refs > 0, hits);
    }

    pub(crate) fn dir_eval_dfs_collect_with<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        has_refs: &impl Fn(u32, u32) -> bool,
        hits: &mut Vec<(u32, T)>,
    ) {
        self.dir_eval_dfs_walk(start_dfs, end_dfs, eval, has_refs, &mut |dir_id, val| {
            if keep(val) {
                hits.push((dir_id, val));
            }
        });
    }

    pub(crate) fn dir_eval_dfs<T: Copy>(
        &self,
        default: T,
        eval: impl FnMut(&str) -> (T, bool),
    ) -> Vec<T> {
        self.dir_eval_dfs_with(default, eval, |_, refs| refs > 0)
    }

    pub(crate) fn dir_eval_dfs_with<T: Copy>(
        &self,
        default: T,
        mut eval: impl FnMut(&str) -> (T, bool),
        has_refs: impl Fn(u32, u32) -> bool,
    ) -> Vec<T> {
        let mut out = vec![default; self.dir_tree.dir_count];
        self.dir_eval_dfs_walk(0, self.dir_tree.dir_count, &mut eval, &has_refs, &mut |dir_id, val| {
            if let Some(slot) = out.get_mut(dir_id as usize) {
                *slot = val;
            }
        });
        out
    }

    fn dir_eval_dfs_walk<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        eval: &mut impl FnMut(&str) -> (T, bool),
        has_refs: &impl Fn(u32, u32) -> bool,
        emit: &mut impl FnMut(u32, T),
    ) {
        let total = self.dir_tree.dir_count;
        let end_clamped = end_dfs.min(total);
        if start_dfs >= end_clamped {
            return;
        }
        let parents = self.dir_parents();
        let seg_ids = self.dir_seg_ids();
        let subtree_ends = self.dir_subtree_ends();
        let direct_refs = self.dir_direct_refs_slice();
        let flags = self.dir_flags();

        let mut path_buf = String::with_capacity(256);
        let mut depth_lens: Vec<usize> = Vec::with_capacity(64);
        let mut parent_end_stack: Vec<usize> = Vec::with_capacity(64);

        let mut i = start_dfs;
        while i < end_clamped {
            while let Some(&prev_end) = parent_end_stack.last() {
                if i < prev_end {
                    break;
                }
                parent_end_stack.pop();
                if let Some(prev_len) = depth_lens.pop() {
                    path_buf.truncate(prev_len);
                }
            }

            let dir_id = i as u32;
            let saved_len = path_buf.len();
            if parents[i] == DIR_NONE {
                if (flags[i] & DIR_FLAG_ROOT_SLASH) != 0 {
                    path_buf.push('/');
                }
            } else if parent_end_stack.is_empty() {
                self.dir_format_node_into(dir_id, &mut path_buf);
            } else {
                if let Some(seg) = self.dir_tree.segs.get(&self.mmap, seg_ids[i] as usize) {
                    path_buf.push_str(seg);
                }
                path_buf.push('/');
            }

            let node_end = subtree_ends[i] as usize;
            // 基线直接引用为零但增量层在当前目录（含根目录）新增了记录时，必须触发评估并产出结果。
            let node_has_refs = has_refs(dir_id, direct_refs[i]);
            let eval_this = node_has_refs || parents[i] != DIR_NONE;
            if eval_this {
                let (val, subtree_constant) = eval(&path_buf);
                if subtree_constant {
                    let fill_end = node_end.min(end_clamped);
                    for (sub_idx, &refs) in direct_refs[i..fill_end].iter().enumerate() {
                        let sub_id = (i + sub_idx) as u32;
                        if has_refs(sub_id, refs) {
                            emit(sub_id, val);
                        }
                    }
                    path_buf.truncate(saved_len);
                    i = fill_end;
                    continue;
                }
                if node_has_refs {
                    emit(dir_id, val);
                }
            }

            if i + 1 < node_end && i + 1 < end_clamped {
                depth_lens.push(saved_len);
                parent_end_stack.push(node_end);
            } else {
                path_buf.truncate(saved_len);
            }
            i += 1;
        }
    }
}

/// 供 `CompactIndex` 生成分段 v7 缓存的紧凑输入视图。
pub(crate) struct V7WritePayload<'a> {
    pub(crate) checkpoint: Option<(u64, u64)>,
    pub(crate) scope_snapshot_json: Option<&'a [u8]>,
    pub(crate) record_count: u32,
    pub(crate) name_count: u32,
    pub(crate) dir_count: u32,
    pub(crate) ext_count: u32,
    pub(crate) raw_path_count: u32,
    pub(crate) col_words: u32,
    // Hot
    pub(crate) hot_packed: Option<&'a [u64]>,
    pub(crate) hot_name: &'a [u32],
    pub(crate) hot_path: &'a [u32],
    pub(crate) hot_ext_flags: &'a [u32],
    // Cold
    pub(crate) size_lo: &'a [u32],
    pub(crate) size_ov_ords: &'a [u32],
    pub(crate) size_ov_vals: &'a [u64],
    pub(crate) modified_lo: &'a [u32],
    pub(crate) modified_ov_ords: &'a [u32],
    pub(crate) modified_ov_vals: &'a [u64],
    pub(crate) created_lo: &'a [u32],
    pub(crate) created_ov_ords: &'a [u32],
    pub(crate) created_ov_vals: &'a [u64],
    // Strings
    pub(crate) names: &'a [&'a str],
    pub(crate) folded_ids: &'a [u32],
    pub(crate) folded_strs: &'a [&'a str],
    // DirTree in DFS preorder
    pub(crate) dir_root_empty: Option<u32>,
    pub(crate) dir_root_slash: Option<u32>,
    pub(crate) dir_parent: &'a [u32],
    pub(crate) dir_seg_id: &'a [u32],
    pub(crate) dir_subtree_end: &'a [u32],
    pub(crate) dir_direct_refs: &'a [u32],
    pub(crate) dir_depth: &'a [u8],
    pub(crate) dir_flags: &'a [u8],
    pub(crate) dir_children_off: &'a [u32],
    pub(crate) dir_children_ids: &'a [u32],
    pub(crate) dir_segs: &'a [&'a str],
    // Ext & RawPaths
    pub(crate) exts: &'a [&'a str],
    pub(crate) raw_paths: &'a [&'a str],
    // CSR
    pub(crate) csr_slots: &'a [u32],
    pub(crate) csr_multi_pool: &'a [u32],
    pub(crate) csr_mixed_ids: &'a [u32],
    pub(crate) csr_mixed_lens: &'a [u32],
    // NameMeta & ColSigs
    pub(crate) name_meta: &'a [NameStaticMeta],
    pub(crate) col_popcounts: &'a [u32; 128],
    pub(crate) col_plane_slots: &'a [u16; 128],
    pub(crate) col_planes: &'a [u64],
    // RankedAux
    pub(crate) head_off: &'a [u32; 257],
    pub(crate) head_names: &'a [u32],
    pub(crate) empty_ext_names: &'a [u32],
    pub(crate) ext_keys: &'a [u64],
    pub(crate) ext_off: &'a [u32],
    pub(crate) ext_ids: &'a [u32],
    pub(crate) exact_hashes: &'a [u32],
    pub(crate) exact_name_ids: &'a [u32],
    pub(crate) anomalies: &'a [u32],
}

struct StrTableMeasure {
    offsets: Vec<u32>,
    data_bytes: usize,
}

fn measure_str_table(strs: &[&str]) -> Result<StrTableMeasure, V7Error> {
    let mut offsets = Vec::with_capacity(strs.len() + 1);
    offsets.push(0u32);
    let mut total = 0usize;
    for &s in strs {
        total = total
            .checked_add(s.len())
            .ok_or(V7Error::InvalidIndex(IndexError::IdOverflow))?;
        let off = u32::try_from(total)
            .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
        offsets.push(off);
    }
    Ok(StrTableMeasure {
        offsets,
        data_bytes: total,
    })
}

fn cold_col_byte_len(record_count: usize, ov_count: usize) -> usize {
    let before_vals = record_count * 4 + 8 + ov_count * 4;
    let vals_off = align8_len(before_vals);
    vals_off + ov_count * 8
}

fn write_cold_col<W: Write>(
    writer: &mut W,
    lo: &[u32],
    ov_ords: &[u32],
    ov_vals: &[u64],
) -> Result<(), V7Error> {
    write_u32_slice(writer, lo)?;
    let ov_count = u32::try_from(ov_ords.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&ov_count.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u32_slice(writer, ov_ords)?;
    let before_vals = lo.len() * 4 + 8 + ov_ords.len() * 4;
    let padded = align8_len(before_vals);
    if padded > before_vals {
        writer.write_all(&[0u8; 8][..padded - before_vals])?;
    }
    write_u64_slice(writer, ov_vals)?;
    Ok(())
}

pub(crate) fn stream_v7_payload<W: Write>(
    writer: &mut W,
    p: &V7WritePayload<'_>,
) -> Result<(), V7Error> {
    let rec_n = p.record_count as usize;
    let name_n = p.name_count as usize;
    let dir_n = p.dir_count as usize;

    let names_m = measure_str_table(p.names)?;
    let folded_m = measure_str_table(p.folded_strs)?;
    let segs_m = measure_str_table(p.dir_segs)?;
    let exts_m = measure_str_table(p.exts)?;
    let raws_m = measure_str_table(p.raw_paths)?;

    let mut toc: [(u32, usize, usize); 14] = [(0, 0, 0); 14];
    let mut toc_len = 0usize;

    let has_snapshot = p.scope_snapshot_json.is_some();
    let section_count = if has_snapshot { 14 } else { 13 };
    let mut cursor = align8_len(HEADER_SIZE + section_count * TOC_ENTRY_SIZE);

    let mut push_sec = |tag: u32, raw_len: usize| {
        let aligned_len = align8_len(raw_len);
        toc[toc_len] = (tag, cursor, raw_len);
        toc_len += 1;
        cursor += aligned_len;
    };

    if let Some(snap) = p.scope_snapshot_json {
        push_sec(SEC_SCOPE_SNAPSHOT, snap.len());
    }
    let hot_raw_len = if p.hot_packed.is_some() {
        rec_n * 8
    } else {
        rec_n * 12
    };
    push_sec(SEC_HOT_RECORDS, hot_raw_len);
    push_sec(SEC_REC_SIZE, cold_col_byte_len(rec_n, p.size_ov_ords.len()));
    push_sec(
        SEC_REC_MODIFIED,
        cold_col_byte_len(rec_n, p.modified_ov_ords.len()),
    );
    push_sec(
        SEC_REC_CREATED,
        cold_col_byte_len(rec_n, p.created_ov_ords.len()),
    );
    push_sec(SEC_NAMES, names_m.offsets.len() * 4 + names_m.data_bytes);
    push_sec(
        SEC_FOLDED_NAMES,
        8 + p.folded_ids.len() * 4 + folded_m.offsets.len() * 4 + folded_m.data_bytes,
    );
    let dir_meta_bytes = (dir_n * 2).next_multiple_of(4);
    let dir_len = 16
        + dir_n * 16
        + dir_meta_bytes
        + p.dir_children_off.len() * 4
        + p.dir_children_ids.len() * 4
        + segs_m.offsets.len() * 4
        + segs_m.data_bytes;
    push_sec(SEC_DIR_TREE, dir_len);
    push_sec(SEC_EXTENSIONS, exts_m.offsets.len() * 4 + exts_m.data_bytes);
    push_sec(SEC_RAW_PATHS, raws_m.offsets.len() * 4 + raws_m.data_bytes);
    let csr_len = 12
        + name_n * 4
        + p.csr_multi_pool.len() * 4
        + p.csr_mixed_ids.len() * 4
        + p.csr_mixed_lens.len() * 4;
    push_sec(SEC_NAME_CSR, csr_len);
    push_sec(SEC_NAME_META, name_n * std::mem::size_of::<NameStaticMeta>());
    push_sec(SEC_COL_SIGS, 768 + p.col_planes.len() * 8);
    let ranked_aux_len = 24
        + p.ext_keys.len() * 8
        + p.exact_hashes.len() * 4
        + p.head_off.len() * 4
        + p.head_names.len() * 4
        + p.empty_ext_names.len() * 4
        + p.ext_off.len() * 4
        + p.ext_ids.len() * 4
        + p.exact_name_ids.len() * 4
        + p.anomalies.len() * 4;
    push_sec(SEC_RANKED_AUX, ranked_aux_len);

    let total_file_size = (cursor + FOOTER_SIZE) as u64;

    // 1. Header (64 bytes)
    let (cp_event_id, cp_fp) = p.checkpoint.unwrap_or((0, 0));
    let flags = (if has_snapshot { HEADER_FLAG_HAS_SNAPSHOT } else { 0 })
        | (if p.hot_packed.is_none() {
            HEADER_FLAG_WIDE_HOT_RECORDS
        } else {
            0
        });
    let mut hdr = [0u8; HEADER_SIZE];
    hdr[0..4].copy_from_slice(CACHE_MAGIC);
    hdr[4..8].copy_from_slice(&CACHE_VERSION_MMAP_V7.to_le_bytes());
    hdr[8..16].copy_from_slice(&cp_event_id.to_le_bytes());
    hdr[16..24].copy_from_slice(&cp_fp.to_le_bytes());
    hdr[24..28].copy_from_slice(&(toc_len as u32).to_le_bytes());
    hdr[28..32].copy_from_slice(&flags.to_le_bytes());
    hdr[32..36].copy_from_slice(&p.record_count.to_le_bytes());
    hdr[36..40].copy_from_slice(&p.name_count.to_le_bytes());
    hdr[40..44].copy_from_slice(&p.dir_count.to_le_bytes());
    hdr[44..48].copy_from_slice(&p.ext_count.to_le_bytes());
    hdr[48..52].copy_from_slice(&p.raw_path_count.to_le_bytes());
    hdr[52..56].copy_from_slice(&p.col_words.to_le_bytes());
    hdr[56..64].copy_from_slice(&total_file_size.to_le_bytes());

    let mut toc_bytes = Vec::with_capacity(toc_len * TOC_ENTRY_SIZE);
    for &(tag, off, len) in &toc[..toc_len] {
        toc_bytes.extend_from_slice(&tag.to_le_bytes());
        toc_bytes.extend_from_slice(&0u32.to_le_bytes());
        toc_bytes.extend_from_slice(&(off as u64).to_le_bytes());
        toc_bytes.extend_from_slice(&(len as u64).to_le_bytes());
    }
    let header_toc_hash = fnv1a_32_header_toc(&hdr, &toc_bytes);

    writer.write_all(&hdr)?;
    writer.write_all(&toc_bytes)?;
    let after_toc = HEADER_SIZE + toc_bytes.len();
    let first_off = toc[0].1;
    if first_off > after_toc {
        write_zero_pad(writer, first_off - after_toc)?;
    }

    // 2. Stream sections in TOC order
    if let Some(snap) = p.scope_snapshot_json {
        writer.write_all(snap)?;
        write_zero_pad(writer, align8_len(snap.len()) - snap.len())?;
    }

    // SEC_HOT_RECORDS
    if let Some(packed) = p.hot_packed {
        write_u64_slice(writer, packed)?;
    } else {
        write_u32_slice(writer, p.hot_name)?;
        write_u32_slice(writer, p.hot_path)?;
        write_u32_slice(writer, p.hot_ext_flags)?;
        write_zero_pad(writer, align8_len(hot_raw_len) - hot_raw_len)?;
    }

    // Cold cols
    write_cold_col(writer, p.size_lo, p.size_ov_ords, p.size_ov_vals)?;
    let s_raw = cold_col_byte_len(rec_n, p.size_ov_ords.len());
    write_zero_pad(writer, align8_len(s_raw) - s_raw)?;

    write_cold_col(writer, p.modified_lo, p.modified_ov_ords, p.modified_ov_vals)?;
    let m_raw = cold_col_byte_len(rec_n, p.modified_ov_ords.len());
    write_zero_pad(writer, align8_len(m_raw) - m_raw)?;

    write_cold_col(writer, p.created_lo, p.created_ov_ords, p.created_ov_vals)?;
    let c_raw = cold_col_byte_len(rec_n, p.created_ov_ords.len());
    write_zero_pad(writer, align8_len(c_raw) - c_raw)?;

    // SEC_NAMES
    write_u32_slice(writer, &names_m.offsets)?;
    write_str_slice_bytes(writer, p.names)?;
    let n_raw = names_m.offsets.len() * 4 + names_m.data_bytes;
    write_zero_pad(writer, align8_len(n_raw) - n_raw)?;

    // SEC_FOLDED_NAMES
    let f_count = u32::try_from(p.folded_ids.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&f_count.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u32_slice(writer, p.folded_ids)?;
    write_u32_slice(writer, &folded_m.offsets)?;
    write_str_slice_bytes(writer, p.folded_strs)?;
    let f_raw = 8 + p.folded_ids.len() * 4 + folded_m.offsets.len() * 4 + folded_m.data_bytes;
    write_zero_pad(writer, align8_len(f_raw) - f_raw)?;

    // SEC_DIR_TREE
    let r_empty = p.dir_root_empty.unwrap_or(DIR_NONE);
    let r_slash = p.dir_root_slash.unwrap_or(DIR_NONE);
    let c_len = u32::try_from(p.dir_children_ids.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    let s_len = u32::try_from(p.dir_segs.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&r_empty.to_le_bytes())?;
    writer.write_all(&r_slash.to_le_bytes())?;
    writer.write_all(&c_len.to_le_bytes())?;
    writer.write_all(&s_len.to_le_bytes())?;
    write_u32_slice(writer, p.dir_parent)?;
    write_u32_slice(writer, p.dir_seg_id)?;
    write_u32_slice(writer, p.dir_subtree_end)?;
    write_u32_slice(writer, p.dir_direct_refs)?;
    writer.write_all(p.dir_depth)?;
    writer.write_all(p.dir_flags)?;
    if dir_meta_bytes > dir_n * 2 {
        write_zero_pad(writer, dir_meta_bytes - dir_n * 2)?;
    }
    write_u32_slice(writer, p.dir_children_off)?;
    write_u32_slice(writer, p.dir_children_ids)?;
    write_u32_slice(writer, &segs_m.offsets)?;
    write_str_slice_bytes(writer, p.dir_segs)?;
    write_zero_pad(writer, align8_len(dir_len) - dir_len)?;

    // SEC_EXTENSIONS
    write_u32_slice(writer, &exts_m.offsets)?;
    write_str_slice_bytes(writer, p.exts)?;
    let e_raw = exts_m.offsets.len() * 4 + exts_m.data_bytes;
    write_zero_pad(writer, align8_len(e_raw) - e_raw)?;

    // SEC_RAW_PATHS
    write_u32_slice(writer, &raws_m.offsets)?;
    write_str_slice_bytes(writer, p.raw_paths)?;
    let w_raw = raws_m.offsets.len() * 4 + raws_m.data_bytes;
    write_zero_pad(writer, align8_len(w_raw) - w_raw)?;

    // SEC_NAME_CSR
    let mp_len_u32 = u32::try_from(p.csr_multi_pool.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    let mx_cnt_u32 = u32::try_from(p.csr_mixed_ids.len())
        .map_err(|_| V7Error::InvalidIndex(IndexError::IdOverflow))?;
    writer.write_all(&mp_len_u32.to_le_bytes())?;
    writer.write_all(&mx_cnt_u32.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u32_slice(writer, p.csr_slots)?;
    write_u32_slice(writer, p.csr_multi_pool)?;
    write_u32_slice(writer, p.csr_mixed_ids)?;
    write_u32_slice(writer, p.csr_mixed_lens)?;
    write_zero_pad(writer, align8_len(csr_len) - csr_len)?;

    // SEC_NAME_META
    let meta_bytes = unsafe {
        std::slice::from_raw_parts(
            p.name_meta.as_ptr() as *const u8,
            p.name_meta.len() * std::mem::size_of::<NameStaticMeta>(),
        )
    };
    writer.write_all(meta_bytes)?;
    write_zero_pad(writer, align8_len(meta_bytes.len()) - meta_bytes.len())?;

    // SEC_COL_SIGS
    write_u32_slice(writer, p.col_popcounts)?;
    let mut slots_bytes = [0u8; 256];
    for (idx, &slot) in p.col_plane_slots.iter().enumerate() {
        slots_bytes[idx * 2..idx * 2 + 2].copy_from_slice(&slot.to_le_bytes());
    }
    writer.write_all(&slots_bytes)?;
    write_u64_slice(writer, p.col_planes)?;
    let sig_raw = 768 + p.col_planes.len() * 8;
    write_zero_pad(writer, align8_len(sig_raw) - sig_raw)?;

    // SEC_RANKED_AUX
    let empty_ext_c = p.empty_ext_names.len() as u32;
    let ext_key_c = p.ext_keys.len() as u32;
    let ext_ids_c = p.ext_ids.len() as u32;
    let exact_c = p.exact_hashes.len() as u32;
    let anomaly_c = p.anomalies.len() as u32;
    writer.write_all(&empty_ext_c.to_le_bytes())?;
    writer.write_all(&ext_key_c.to_le_bytes())?;
    writer.write_all(&ext_ids_c.to_le_bytes())?;
    writer.write_all(&exact_c.to_le_bytes())?;
    writer.write_all(&anomaly_c.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    write_u64_slice(writer, p.ext_keys)?;
    write_u32_slice(writer, p.exact_hashes)?;
    write_u32_slice(writer, p.head_off)?;
    write_u32_slice(writer, p.head_names)?;
    write_u32_slice(writer, p.empty_ext_names)?;
    write_u32_slice(writer, p.ext_off)?;
    write_u32_slice(writer, p.ext_ids)?;
    write_u32_slice(writer, p.exact_name_ids)?;
    write_u32_slice(writer, p.anomalies)?;
    write_zero_pad(writer, align8_len(ranked_aux_len) - ranked_aux_len)?;

    // 3. Footer (8 bytes)
    writer.write_all(FOOTER_MAGIC)?;
    writer.write_all(&header_toc_hash.to_le_bytes())?;
    Ok(())
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap())
}

#[inline]
fn align8_len(len: usize) -> usize {
    (len + 7) & !7
}

#[inline]
fn align8_usize(len: usize) -> Result<usize, V7Error> {
    len.checked_add(7)
        .map(|v| v & !7)
        .ok_or(V7Error::BadFormat("alignment overflow"))
}

fn fnv1a_32_header_toc(header: &[u8], toc: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for &b in header.iter().chain(toc.iter()) {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn write_zero_pad<W: Write>(writer: &mut W, len: usize) -> io::Result<()> {
    const ZEROS: [u8; 64] = [0u8; 64];
    let mut rem = len;
    while rem > 0 {
        let take = rem.min(ZEROS.len());
        writer.write_all(&ZEROS[..take])?;
        rem -= take;
    }
    Ok(())
}

#[inline]
fn write_u32_slice<W: Write>(writer: &mut W, slice: &[u32]) -> io::Result<()> {
    if slice.is_empty() {
        return Ok(());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice))
    };
    writer.write_all(bytes)
}

#[inline]
fn write_u64_slice<W: Write>(writer: &mut W, slice: &[u64]) -> io::Result<()> {
    if slice.is_empty() {
        return Ok(());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice))
    };
    writer.write_all(bytes)
}

#[inline]
fn write_str_slice_bytes<W: Write>(writer: &mut W, strs: &[&str]) -> io::Result<()> {
    for &s in strs {
        if !s.is_empty() {
            writer.write_all(s.as_bytes())?;
        }
    }
    Ok(())
}
