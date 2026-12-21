use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::indexer::FileEntry;
use crate::string_pool::StringPool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryId(pub usize);

/// 指定目录下单个直接子项的轻量快照，供网络卷浅层目录差量对账使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectChildSnapshot {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
}

fn normalize_parent_prefix(dir: &str) -> Option<std::borrow::Cow<'_, str>> {
    if dir.is_empty() {
        return None;
    }
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() {
        Some(std::borrow::Cow::Borrowed("/"))
    } else {
        Some(std::borrow::Cow::Owned(format!("{trimmed}/")))
    }
}

fn strip_dir_trailing_slash(prefix: &str) -> String {
    if prefix == "/" {
        "/".to_string()
    } else {
        prefix.trim_end_matches('/').to_owned()
    }
}

fn dir_prefix_eq_case_insensitive(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

fn record_ci_dir_candidate(matched: &mut Option<String>, candidate: String) -> bool {
    match matched.as_deref() {
        None => {
            *matched = Some(candidate);
            true
        }
        Some(prev) if prev == candidate => true,
        Some(_) => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexError {
    IdOverflow,
    InvalidReference,
    ReferenceOverflow,
}

impl fmt::Display for IndexError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "compact index error: {self:?}")
    }
}

impl std::error::Error for IndexError {}

pub(crate) fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(ordinal) => path.split_at(ordinal + 1),
        None => ("", path),
    }
}

/// Rewrite `entry` for a rename of `old` to `new`.
///
/// `prefix` must be `old` followed by `/`. The renamed entry itself moves to
/// `new`; descendants keep their suffix and are reparented under `new`.
fn rewrite_rename(entry: &mut FileEntry, old: &str, new: &str, prefix: &str) {
    if entry.path == old {
        entry.path = new.to_owned();
        if let Some(name) = std::path::Path::new(new).file_name() {
            entry.name = name.to_string_lossy().into_owned();
        }
        entry.extension = if entry.is_dir {
            String::new()
        } else {
            std::path::Path::new(&entry.name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
    } else if let Some(suffix) = entry.path.strip_prefix(prefix) {
        entry.path = format!("{new}/{suffix}");
    }
}

/// Whether `path` is one of `names` or sits below one of the `/`-terminated
/// prefixes in `names`.
///
/// Only `/`-boundary prefixes can match, so walking the path's own component
/// boundaries costs O(depth) hash lookups instead of one comparison per name.
fn touches_path(path: &str, names: &HashSet<&str>) -> bool {
    if names.contains(path) {
        return true;
    }
    let mut end = path.len();
    while end > 0 {
        let trimmed = path[..end].trim_end_matches('/');
        match trimmed.rfind('/') {
            Some(ordinal) => {
                end = ordinal + 1;
                if names.contains(&path[..end]) {
                    return true;
                }
            }
            None => break,
        }
    }
    false
}

/// Whether `affected_masks` marked the pool entry `ordinal`. Empty masks mark
/// nothing, so a batch that carried no paths never has to build them.
fn marked(mask: &[bool], ordinal: u32) -> bool {
    mask.get(ordinal as usize).copied().unwrap_or(false)
}

pub(crate) const TOMBSTONE_NAME_ID: u32 = u32::MAX;
const TOMBSTONE_DEFER_MIN_RECORDS: usize = 4_096;
const TOMBSTONE_COMPACT_ABS: usize = 16_384;
const OVERLAY_COMPACT_LIMIT: usize = 2_048;

#[derive(Clone, Copy, bitcode::Encode, bitcode::Decode)]
pub struct CompactRecord {
    pub(crate) name: u32,
    /// 父目录池槽位；原始路径记录则为路径池槽位。
    pub(crate) path: u32,
    pub(crate) extension: u32,
    pub(crate) raw_path: bool,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: u64,
    pub(crate) created_at: u64,
}

impl CompactRecord {
    #[inline]
    pub(crate) fn is_tombstone(&self) -> bool {
        self.name == TOMBSTONE_NAME_ID
    }

    #[cfg(test)]
    pub(crate) fn from_raw_parts(is_dir: bool, extension: u32) -> Self {
        Self {
            name: 0,
            path: 0,
            extension,
            raw_path: false,
            is_dir,
            size: 0,
            modified: 0,
            created_at: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HotRecord {
    pub(crate) name: u32,
    pub(crate) path: u32,
    pub(crate) extension: u32,
    pub(crate) raw_path: bool,
    pub(crate) is_dir: bool,
}

impl HotRecord {
    #[inline]
    pub(crate) fn from_compact(record: &CompactRecord) -> Self {
        Self {
            name: record.name,
            path: record.path,
            extension: record.extension,
            raw_path: record.raw_path,
            is_dir: record.is_dir,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RecordStore<'a> {
    Heap(&'a [CompactRecord]),
    MmapV7(&'a MmapV7State),
}

#[allow(dead_code)]
impl<'a> RecordStore<'a> {
    #[inline]
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Heap(records) => records.len(),
            Self::MmapV7(state) => state.total_record_slots(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(crate) fn is_tombstone(self, ordinal: usize) -> bool {
        match self {
            Self::Heap(records) => records
                .get(ordinal)
                .map_or(true, CompactRecord::is_tombstone),
            Self::MmapV7(state) => state.is_tombstone(ordinal),
        }
    }

    #[inline]
    pub(crate) fn get_hot(self, ordinal: usize) -> Option<HotRecord> {
        match self {
            Self::Heap(records) => {
                let rec = records.get(ordinal)?;
                if rec.is_tombstone() {
                    return None;
                }
                Some(HotRecord::from_compact(rec))
            }
            Self::MmapV7(state) => state.get_hot(ordinal),
        }
    }

    #[inline]
    pub(crate) fn size(self, ordinal: usize) -> u64 {
        match self {
            Self::Heap(records) => records.get(ordinal).map_or(0, |r| r.size),
            Self::MmapV7(state) => state.size(ordinal),
        }
    }

    #[inline]
    pub(crate) fn modified(self, ordinal: usize) -> u64 {
        match self {
            Self::Heap(records) => records.get(ordinal).map_or(0, |r| r.modified),
            Self::MmapV7(state) => state.modified(ordinal),
        }
    }

    #[inline]
    pub(crate) fn created_at(self, ordinal: usize) -> u64 {
        match self {
            Self::Heap(records) => records.get(ordinal).map_or(0, |r| r.created_at),
            Self::MmapV7(state) => state.created_at(ordinal),
        }
    }
}

pub use crate::dir_tree::{DirTree, ParentRef};

#[derive(Clone, Copy)]
pub struct EntryView<'a> {
    pub name: &'a str,
    pub parent: ParentRef<'a>,
    pub extension: &'a str,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
    pub created_at: u64,
    raw_path: Option<&'a str>,
}

impl<'a> EntryView<'a> {
    /// 基于外部实时扫描到的元数据字段构造只读条目视图，供未索引目录兜底列举复用过滤器。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        name: &'a str,
        parent: &'a str,
        extension: &'a str,
        is_dir: bool,
        size: u64,
        modified: u64,
        created_at: u64,
    ) -> Self {
        Self {
            name,
            parent: ParentRef::Slice(parent),
            extension,
            is_dir,
            size,
            modified,
            created_at,
            raw_path: None,
        }
    }

    #[inline]
    pub(crate) fn raw_path(&self) -> Option<&'a str> {
        self.raw_path
    }

    #[inline]
    pub fn parent_into(&self, output: &mut String) {
        output.clear();
        self.parent.format_into(output);
    }

    #[inline]
    pub fn parent_cow(&self) -> std::borrow::Cow<'a, str> {
        self.parent.to_cow()
    }

    pub fn path_into(&self, output: &mut String) {
        output.clear();
        if let Some(path) = self.raw_path {
            output.push_str(path);
        } else {
            self.parent.format_into(output);
            output.push_str(self.name);
        }
    }

    pub fn path_equals(&self, path: &str) -> bool {
        match self.raw_path {
            Some(raw) => raw == path,
            None => path
                .strip_suffix(self.name)
                .is_some_and(|prefix| self.parent.equals_bytes(prefix.as_bytes())),
        }
    }

    pub fn path_starts_with(&self, prefix: &str) -> bool {
        match self.raw_path {
            Some(raw) => raw.starts_with(prefix),
            None => {
                if self.parent.starts_with_bytes(prefix.as_bytes()) {
                    return true;
                }
                let mut parent_buf = String::new();
                self.parent.format_into(&mut parent_buf);
                if prefix.len() <= parent_buf.len() {
                    return false;
                }
                prefix
                    .strip_prefix(parent_buf.as_str())
                    .is_some_and(|suffix| self.name.starts_with(suffix))
            }
        }
    }

    pub fn materialize(&self) -> FileEntry {
        let mut path = String::new();
        self.path_into(&mut path);
        FileEntry {
            name: self.name.into(),
            path,
            is_dir: self.is_dir,
            size: self.size,
            modified: self.modified,
            created_at: self.created_at,
            extension: self.extension.into(),
        }
    }
}

#[derive(Default)]
pub(crate) struct CsrBucket<'a> {
    pub(crate) entries: &'a [u32],
    pub(crate) non_hidden_len: usize,
    pub(crate) is_sorted_base: bool,
}

const FLAG_IS_NAME_HIDDEN: u8 = 1 << 0;
const FLAG_HAS_DIR: u8 = 1 << 1;
const FLAG_IS_APP_BUNDLE: u8 = 1 << 2;
const FLAG_IS_ASCII: u8 = 1 << 3;
pub(crate) const FLAG_CSR_MIXED_HIDDEN: u8 = 1 << 4;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NameStaticMeta {
    /// 非隐藏父目录集合下的最大 record_adj；若该名全为隐藏父记录，则为 i16::MIN
    pub(crate) max_non_hidden_adj: i16,
    /// 全量记录（含隐藏父目录）下的最大 record_adj；无活跃记录时为 i16::MIN
    pub(crate) max_any_adj: i16,
    /// `ranking::len_penalty(orig_name) ∈ [-3200, 0]`
    pub(crate) len_penalty: i16,
    /// `fold_str(orig_name)` 首字节（空串记为 0）
    pub(crate) folded_head: u8,
    /// 标志位：`IS_NAME_HIDDEN | HAS_DIR | IS_APP_BUNDLE | IS_ASCII`
    pub(crate) flags: u8,
}

const _: () = assert!(std::mem::size_of::<NameStaticMeta>() == 8);

impl NameStaticMeta {
    #[inline]
    pub(crate) fn is_name_hidden(self) -> bool {
        (self.flags & FLAG_IS_NAME_HIDDEN) != 0
    }

    #[inline]
    pub(crate) fn has_dir(self) -> bool {
        (self.flags & FLAG_HAS_DIR) != 0
    }

    #[inline]
    pub(crate) fn is_ascii(self) -> bool {
        (self.flags & FLAG_IS_ASCII) != 0
    }

    /// 计算 `targets_hidden == false` 下该唯一名的精准静态基键 `(hidden_demoted, static_adj)`。
    #[inline]
    pub(crate) fn static_exact_key(self) -> (bool, i64) {
        if !self.is_name_hidden() && self.max_non_hidden_adj != i16::MIN {
            (
                false,
                self.len_penalty as i64 + self.max_non_hidden_adj as i64,
            )
        } else {
            (true, self.len_penalty as i64 + self.max_any_adj as i64)
        }
    }

    /// `targets_hidden == true` 时隐藏降权恒豁免，返回全局最大可能静态调整分。
    #[inline]
    pub(crate) fn static_targets_hidden_adj(self) -> i64 {
        self.len_penalty as i64 + self.max_any_adj as i64
    }
}

pub(crate) struct ColumnarSignatures {
    pub(crate) words: usize,
    /// 128 个平铺位平面：`planes[bit * words + word_idx]`
    pub(crate) planes: Vec<u64>,
    /// 每个特征位在当前全局名表中的置位数，供按稀缺度升序短路重排。
    pub(crate) popcounts: [u32; 128],
}

#[derive(Clone, Copy)]
pub(crate) struct ColumnarRef<'a> {
    pub(crate) words: usize,
    pub(crate) planes: &'a [u64],
    pub(crate) popcounts: &'a [u32; 128],
    pub(crate) plane_slots: Option<&'a [u16; 128]>,
}

impl ColumnarSignatures {
    #[inline]
    pub(crate) fn as_ref(&self) -> ColumnarRef<'_> {
        ColumnarRef {
            words: self.words,
            planes: &self.planes,
            popcounts: &self.popcounts,
            plane_slots: None,
        }
    }

    fn build(ranked_names: &[u32], qi: &QueryIndex) -> Self {
        let words = ranked_names.len().div_ceil(64);
        let mut planes = vec![0u64; 128 * words];
        let mut popcounts = [0u32; 128];
        if words > 0 {
            for (rank_pos, &name_id) in ranked_names.iter().enumerate() {
                let (mut lo, mut hi) = qi.signature_at(name_id).raw_words();
                let w = rank_pos >> 6;
                let mask = 1u64 << (rank_pos & 63);
                while lo != 0 {
                    let b = lo.trailing_zeros() as usize;
                    lo &= lo - 1;
                    planes[b * words + w] |= mask;
                    popcounts[b] += 1;
                }
                while hi != 0 {
                    let b = 64 + hi.trailing_zeros() as usize;
                    hi &= hi - 1;
                    planes[b * words + w] |= mask;
                    popcounts[b] += 1;
                }
            }
        }
        Self {
            words,
            planes,
            popcounts,
        }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.planes.capacity() * 8
    }
}

pub(crate) struct ColumnarQueryPlan {
    base_offs: [usize; 55],
    base_len: u8,
    extra_offs: [usize; 73],
    extra_len: u8,
    cjk_off: Option<usize>,
    relax_cjk: bool,
    impossible: bool,
    force_cjk_only: bool,
}

impl ColumnarQueryPlan {
    pub(crate) fn compile(
        col: ColumnarRef<'_>,
        req: crate::string_pool::NameSignature,
    ) -> Self {
        const CHARS_MASK: u64 = (1u64 << 55) - 1;
        const LETTERS_MASK: u64 = 0x3FF_FFFFu64;

        let slot_off = |b: u8| -> Option<usize> {
            if let Some(slots) = col.plane_slots {
                let slot = slots[b as usize];
                (slot != u16::MAX).then_some((slot as usize) * col.words)
            } else if col.popcounts[b as usize] > 0 {
                Some((b as usize) * col.words)
            } else {
                None
            }
        };

        let (lo, hi) = req.raw_words();
        let mut base_bits = [0u8; 55];
        let mut base_len = 0usize;
        let mut extra_bits = [0u8; 73];
        let mut extra_len = 0usize;

        let mut base_word = lo & CHARS_MASK;
        while base_word != 0 {
            let b = base_word.trailing_zeros() as u8;
            base_word &= base_word - 1;
            base_bits[base_len] = b;
            base_len += 1;
        }
        base_bits[..base_len].sort_unstable_by_key(|&b| col.popcounts[b as usize]);

        let mut base_offs = [0usize; 55];
        let mut impossible = false;
        for (idx, &b) in base_bits[..base_len].iter().enumerate() {
            match slot_off(b) {
                Some(off) => base_offs[idx] = off,
                None => {
                    impossible = true;
                    break;
                }
            }
        }

        let mut extra_lo = lo >> 55;
        while extra_lo != 0 {
            let b = 55 + extra_lo.trailing_zeros() as u8;
            extra_lo &= extra_lo - 1;
            extra_bits[extra_len] = b;
            extra_len += 1;
        }
        let mut extra_hi = hi;
        while extra_hi != 0 {
            let b = 64 + extra_hi.trailing_zeros() as u8;
            extra_hi &= extra_hi - 1;
            extra_bits[extra_len] = b;
            extra_len += 1;
        }
        extra_bits[..extra_len].sort_unstable_by_key(|&b| col.popcounts[b as usize]);

        let relax_cjk = (lo & LETTERS_MASK) != 0 && extra_len > 0;
        let cjk_off = if relax_cjk { slot_off(52) } else { None };
        let mut extra_offs = [0usize; 73];
        let mut force_cjk_only = false;

        if !impossible && extra_len > 0 {
            for (idx, &b) in extra_bits[..extra_len].iter().enumerate() {
                match slot_off(b) {
                    Some(off) => extra_offs[idx] = off,
                    None => {
                        if relax_cjk {
                            if cjk_off.is_some() {
                                force_cjk_only = true;
                            } else {
                                impossible = true;
                            }
                        } else {
                            impossible = true;
                        }
                        break;
                    }
                }
            }
        }

        Self {
            base_offs,
            base_len: base_len as u8,
            extra_offs,
            extra_len: extra_len as u8,
            cjk_off,
            relax_cjk,
            impossible,
            force_cjk_only,
        }
    }

    #[inline]
    pub(crate) fn is_unconstrained(&self) -> bool {
        self.base_len == 0 && self.extra_len == 0
    }

    #[inline]
    pub(crate) fn match_word(&self, col: ColumnarRef<'_>, word_idx: usize, valid_mask: u64) -> u64 {
        if self.impossible {
            return 0;
        }
        let mut base = valid_mask;
        for &off in &self.base_offs[..self.base_len as usize] {
            base &= col.planes[off + word_idx];
            if base == 0 {
                return 0;
            }
        }
        if self.force_cjk_only {
            return match self.cjk_off {
                Some(cjk_off) => base & col.planes[cjk_off + word_idx],
                None => 0,
            };
        }
        if self.extra_len == 0 {
            return base;
        }
        if !self.relax_cjk {
            for &off in &self.extra_offs[..self.extra_len as usize] {
                base &= col.planes[off + word_idx];
                if base == 0 {
                    return 0;
                }
            }
            return base;
        }
        let cjk = match self.cjk_off {
            Some(cjk_off) => base & col.planes[cjk_off + word_idx],
            None => 0,
        };
        let mut non_cjk = base & !cjk;
        if non_cjk != 0 {
            for &off in &self.extra_offs[..self.extra_len as usize] {
                non_cjk &= col.planes[off + word_idx];
                if non_cjk == 0 {
                    break;
                }
            }
        }
        cjk | non_cjk
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn matches_pos(&self, col: ColumnarRef<'_>, rank_pos: usize) -> bool {
        let word_idx = rank_pos >> 6;
        if word_idx >= col.words {
            return false;
        }
        let bit_mask = 1u64 << (rank_pos & 63);
        self.match_word(col, word_idx, bit_mask) != 0
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) enum OrderedNameIds<'a> {
    Slice(&'a [u32]),
    IdentityRange { start: u32, end: u32 },
}

#[allow(dead_code)]
impl<'a> OrderedNameIds<'a> {
    #[inline]
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Slice(s) => s.len(),
            Self::IdentityRange { start, end } => end.saturating_sub(start) as usize,
        }
    }

    #[inline]
    pub(crate) fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(crate) fn first(self) -> Option<u32> {
        match self {
            Self::Slice(s) => s.first().copied(),
            Self::IdentityRange { start, end } => (start < end).then_some(start),
        }
    }

    #[inline]
    pub(crate) fn get(self, idx: usize) -> Option<u32> {
        match self {
            Self::Slice(s) => s.get(idx).copied(),
            Self::IdentityRange { start, end } => {
                let cand = (start as usize).checked_add(idx)?;
                (cand < end as usize).then_some(cand as u32)
            }
        }
    }

    #[inline]
    pub(crate) fn slice(self, start: usize, end: usize) -> Self {
        match self {
            Self::Slice(s) => {
                let s_clamped = start.min(s.len());
                let e_clamped = end.min(s.len()).max(s_clamped);
                Self::Slice(&s[s_clamped..e_clamped])
            }
            Self::IdentityRange { start: base, end: cap } => {
                let avail = cap.saturating_sub(base) as usize;
                let s_clamped = start.min(avail) as u32;
                let e_clamped = end.min(avail).max(start.min(avail)) as u32;
                Self::IdentityRange {
                    start: base + s_clamped,
                    end: base + e_clamped,
                }
            }
        }
    }

    #[inline]
    pub(crate) fn iter(self) -> OrderedNameIdsIter<'a> {
        OrderedNameIdsIter {
            source: self,
            pos: 0,
            len: self.len(),
        }
    }
}

pub(crate) struct OrderedNameIdsIter<'a> {
    source: OrderedNameIds<'a>,
    pos: usize,
    len: usize,
}

impl Iterator for OrderedNameIdsIter<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        if self.pos >= self.len {
            return None;
        }
        let val = match self.source {
            OrderedNameIds::Slice(s) => s[self.pos],
            OrderedNameIds::IdentityRange { start, .. } => start + self.pos as u32,
        };
        self.pos += 1;
        Some(val)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len - self.pos;
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for OrderedNameIdsIter<'_> {}

#[derive(Clone)]
pub(crate) enum RankedHandle {
    Heap(std::sync::Arc<RankedIndex>),
    MmapV7(std::sync::Arc<crate::v7_format::MmapV7Base>),
}

#[allow(dead_code)]
impl RankedHandle {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Heap(r) => r.ranked_names.len(),
            Self::MmapV7(base) => base.name_count(),
        }
    }

    #[inline]
    pub(crate) fn rank_name_id(&self, rank_pos: usize) -> u32 {
        match self {
            Self::Heap(r) => r.ranked_names[rank_pos],
            Self::MmapV7(_) => rank_pos as u32,
        }
    }

    #[inline]
    pub(crate) fn ordered_all(&self) -> OrderedNameIds<'_> {
        match self {
            Self::Heap(r) => OrderedNameIds::Slice(&r.ranked_names),
            Self::MmapV7(base) => OrderedNameIds::IdentityRange {
                start: 0,
                end: base.name_count() as u32,
            },
        }
    }

    #[inline]
    pub(crate) fn name_meta(&self, name_id: u32) -> NameStaticMeta {
        match self {
            Self::Heap(r) => r.name_meta[name_id as usize],
            Self::MmapV7(base) => base.name_meta(name_id),
        }
    }

    #[inline]
    pub(crate) fn col_sigs(&self) -> ColumnarRef<'_> {
        match self {
            Self::Heap(r) => r.col_sigs.as_ref(),
            Self::MmapV7(base) => ColumnarRef {
                words: base.col_words(),
                planes: base.col_planes(),
                popcounts: base.col_popcounts(),
                plane_slots: Some(base.col_plane_slots()),
            },
        }
    }

    #[inline]
    pub(crate) fn head_bucket(&self, head: u8) -> &[u32] {
        match self {
            Self::Heap(r) => r.head_bucket(head),
            Self::MmapV7(base) => base.head_bucket(head),
        }
    }

    #[inline]
    pub(crate) fn empty_ext_names(&self) -> &[u32] {
        match self {
            Self::Heap(r) => &r.empty_ext_names,
            Self::MmapV7(base) => base.empty_ext_names(),
        }
    }

    #[inline]
    pub(crate) fn ext_bucket(&self, ext_hash: u64) -> &[u32] {
        match self {
            Self::Heap(r) => r.ext_bucket(ext_hash),
            Self::MmapV7(base) => base.ext_bucket(ext_hash),
        }
    }

    #[inline]
    pub(crate) fn exact_bucket(&self, hash64: u64) -> &[u32] {
        match self {
            Self::Heap(r) => r.exact_bucket(hash64),
            Self::MmapV7(base) => base.exact_bucket(hash64),
        }
    }

    #[inline]
    pub(crate) fn case_sensitive_head_anomalies(&self) -> &[u32] {
        match self {
            Self::Heap(r) => &r.case_sensitive_head_anomalies,
            Self::MmapV7(base) => base.case_sensitive_head_anomalies(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum QueryView<'a> {
    Heap(&'a QueryIndex),
    MmapV7(&'a MmapV7State),
}

#[allow(dead_code)]
impl<'a> QueryView<'a> {
    #[inline]
    pub(crate) fn slot_count(self) -> usize {
        match self {
            Self::Heap(q) => q.slot_count(),
            Self::MmapV7(state) => state.name_slot_count(),
        }
    }

    #[inline]
    pub(crate) fn entries(self, name_id: u32) -> &'a [u32] {
        match self {
            Self::Heap(q) => q.entries(name_id),
            Self::MmapV7(state) => state.entries_for_name(name_id),
        }
    }

    #[inline]
    pub(crate) fn bucket(self, name_id: u32) -> CsrBucket<'a> {
        match self {
            Self::Heap(q) => q.bucket(name_id),
            Self::MmapV7(state) => state.bucket_for_name(name_id),
        }
    }

    #[inline]
    pub(crate) fn folded(self, name_id: u32) -> Option<&'a str> {
        match self {
            Self::Heap(q) => q.folded(name_id),
            Self::MmapV7(state) => state.folded_for_name(name_id),
        }
    }

    #[inline]
    pub(crate) fn has_overlay(self) -> bool {
        match self {
            Self::Heap(q) => q.has_overlay(),
            Self::MmapV7(state) => !state.overlay_names.is_empty(),
        }
    }

    #[inline(always)]
    pub(crate) fn is_overlay_name(self, name_id: u32) -> bool {
        match self {
            Self::Heap(q) => q.is_overlay_name(name_id),
            Self::MmapV7(state) => {
                !state.overlay_name_set.is_empty() && state.overlay_name_set.contains(&name_id)
            }
        }
    }

    #[inline]
    pub(crate) fn overlay_names(self) -> &'a [u32] {
        match self {
            Self::Heap(q) => q.overlay_names(),
            Self::MmapV7(state) => &state.overlay_names,
        }
    }

    #[inline]
    pub(crate) fn is_ready(self, name_id: u32) -> bool {
        match self {
            Self::Heap(q) => q.is_ready(name_id),
            Self::MmapV7(state) => state.is_name_ready(name_id),
        }
    }

    #[inline]
    pub(crate) fn signature_at(self, name_id: u32) -> crate::string_pool::NameSignature {
        match self {
            Self::Heap(q) => q.signature_at(name_id),
            Self::MmapV7(state) => state.signature_at(name_id),
        }
    }

    #[inline]
    pub(crate) fn matches_sig(
        self,
        name_id: u32,
        req: crate::string_pool::NameSignature,
        col_plan: Option<&ColumnarQueryPlan>,
    ) -> bool {
        match self {
            Self::Heap(q) => q.signature_at(name_id).contains(req),
            Self::MmapV7(state) => state.matches_sig(name_id, req, col_plan),
        }
    }
}

pub(crate) struct RankedIndex {
    pub(crate) name_meta: Vec<NameStaticMeta>,
    pub(crate) ranked_names: Vec<u32>,
    pub(crate) col_sigs: ColumnarSignatures,
    pub(crate) empty_ext_names: Vec<u32>,
    pub(crate) head_off: [u32; 257],
    pub(crate) head_names: Vec<u32>,
    pub(crate) ext_keys: Vec<u64>,
    pub(crate) ext_off: Vec<u32>,
    pub(crate) ext_ids: Vec<u32>,
    pub(crate) exact_hashes: Vec<u64>,
    pub(crate) exact_name_ids: Vec<u32>,
    pub(crate) case_sensitive_head_anomalies: Vec<u32>,
}

impl RankedIndex {
    #[inline]
    pub(crate) fn ext_bucket(&self, ext_hash: u64) -> &[u32] {
        let Ok(pos) = self.ext_keys.binary_search(&ext_hash) else {
            return &[];
        };
        let start = self.ext_off[pos] as usize;
        let end = self.ext_off[pos + 1] as usize;
        &self.ext_ids[start..end]
    }

    #[inline]
    pub(crate) fn head_bucket(&self, head: u8) -> &[u32] {
        let start = self.head_off[head as usize] as usize;
        let end = self.head_off[head as usize + 1] as usize;
        &self.head_names[start..end]
    }

    #[inline]
    pub(crate) fn exact_bucket(&self, hash: u64) -> &[u32] {
        let start = self.exact_hashes.partition_point(|&h| h < hash);
        let len = self.exact_hashes[start..]
            .iter()
            .take_while(|&&h| h == hash)
            .count();
        &self.exact_name_ids[start..start + len]
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.name_meta.capacity() * std::mem::size_of::<NameStaticMeta>()
            + self.ranked_names.capacity() * 4
            + self.col_sigs.estimated_bytes()
            + self.empty_ext_names.capacity() * 4
            + std::mem::size_of::<[u32; 257]>()
            + self.head_names.capacity() * 4
            + self.ext_keys.capacity() * 8
            + self.ext_off.capacity() * 4
            + self.ext_ids.capacity() * 4
            + self.exact_hashes.capacity() * 8
            + self.exact_name_ids.capacity() * 4
            + self.case_sensitive_head_anomalies.capacity() * 4
    }

    fn build(index: &HeapIndex, qi: &QueryIndex) -> Self {
        let slots = qi.slot_count();
        let records = &index.records;
        let csr = qi.ensure_csr(
            records,
            slots,
            &index.names,
            &index.parents,
            &index.extensions,
            &index.raw_paths,
        );
        let empty_ext_id = index.extensions.find("");

        let default_meta = NameStaticMeta {
            max_non_hidden_adj: i16::MIN,
            max_any_adj: i16::MIN,
            len_penalty: 0,
            folded_head: 0,
            flags: 0,
        };
        let mut name_meta = vec![default_meta; slots];
        let mut ranked_names = Vec::with_capacity(slots);

        for name_id in 0..slots as u32 {
            let Some(name) = index.names.get(name_id) else {
                continue;
            };
            let bucket = csr.bucket(name_id);
            if bucket.entries.is_empty() {
                continue;
            }
            let is_app_bundle = crate::search::ranking::is_app_bundle_name(name);
            let is_name_hidden = name.starts_with('.');
            let is_ascii = name.is_ascii();
            let len_penalty = crate::search::ranking::len_penalty(name) as i16;
            let folded_head = if is_ascii {
                name.as_bytes().first().map_or(0, |b| b.to_ascii_lowercase())
            } else if let Some(folded) = qi.folded(name_id) {
                folded.as_bytes().first().copied().unwrap_or(0)
            } else {
                name.as_bytes().first().copied().unwrap_or(0)
            };

            let mut max_non_hidden = i16::MIN;
            let mut max_any = i16::MIN;
            let mut has_dir = false;

            if index.tombstone_count == 0 && bucket.is_sorted_base {
                has_dir = (csr
                    .bucket_flags
                    .get(name_id as usize)
                    .copied()
                    .unwrap_or(0)
                    & CSR_BUCKET_HAS_DIR)
                    != 0;
                if bucket.non_hidden_len > 0 {
                    if let Some(rec) = records.get(bucket.entries[0] as usize) {
                        let (depth, _) =
                            record_parent_meta_fast(rec, &index.parents, &index.raw_paths);
                        let adj = compute_record_adj(depth, rec.is_dir, is_app_bundle) as i16;
                        max_non_hidden = adj;
                        max_any = adj;
                    }
                }
                if bucket.non_hidden_len < bucket.entries.len() {
                    if let Some(rec) = records.get(bucket.entries[bucket.non_hidden_len] as usize) {
                        let (depth, _) =
                            record_parent_meta_fast(rec, &index.parents, &index.raw_paths);
                        let adj = compute_record_adj(depth, rec.is_dir, is_app_bundle) as i16;
                        max_any = max_any.max(adj);
                    }
                }
            } else {
                for &ord in bucket.entries {
                    let Some(rec) = records.get(ord as usize) else {
                        continue;
                    };
                    if rec.is_tombstone() {
                        continue;
                    }
                    if rec.is_dir {
                        has_dir = true;
                    }
                    let (depth, parent_hidden) =
                        record_parent_meta_fast(rec, &index.parents, &index.raw_paths);
                    let adj = compute_record_adj(depth, rec.is_dir, is_app_bundle) as i16;
                    if !parent_hidden {
                        max_non_hidden = max_non_hidden.max(adj);
                    }
                    max_any = max_any.max(adj);
                }
            }

            if max_any == i16::MIN {
                continue;
            }

            let mut flags = 0u8;
            if is_name_hidden {
                flags |= FLAG_IS_NAME_HIDDEN;
            }
            if has_dir {
                flags |= FLAG_HAS_DIR;
            }
            if is_app_bundle {
                flags |= FLAG_IS_APP_BUNDLE;
            }
            if is_ascii {
                flags |= FLAG_IS_ASCII;
            }

            name_meta[name_id as usize] = NameStaticMeta {
                max_non_hidden_adj: max_non_hidden,
                max_any_adj: max_any,
                len_penalty,
                folded_head,
                flags,
            };
            ranked_names.push(name_id);
        }

        ranked_names.sort_unstable_by(|&left_id, &right_id| {
            let left_meta = name_meta[left_id as usize];
            let right_meta = name_meta[right_id as usize];
            let (left_hid, left_adj) = left_meta.static_exact_key();
            let (right_hid, right_adj) = right_meta.static_exact_key();
            left_hid
                .cmp(&right_hid)
                .then_with(|| right_adj.cmp(&left_adj))
                .then_with(|| {
                    let ln = index.names.get(left_id).unwrap_or("");
                    let rn = index.names.get(right_id).unwrap_or("");
                    ln.cmp(rn)
                })
                .then_with(|| left_id.cmp(&right_id))
        });

        let col_sigs = ColumnarSignatures::build(&ranked_names, qi);

        // 一次线性扫 ranked_names 构建 head_buckets、ext_names、empty_ext_names、exact_stem_table 与 case_sensitive_head_anomalies
        let mut head_counts = [0u32; 256];
        for &name_id in &ranked_names {
            let head = name_meta[name_id as usize].folded_head;
            head_counts[head as usize] += 1;
        }
        let mut head_off = [0u32; 257];
        for i in 0..256 {
            head_off[i + 1] = head_off[i] + head_counts[i];
        }
        let mut head_cursor = [0u32; 256];
        head_cursor.copy_from_slice(&head_off[..256]);
        let mut head_names = vec![0u32; ranked_names.len()];

        let mut empty_ext_names = Vec::new();
        #[repr(C)]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        struct HashIdPair {
            hash: u64,
            id: u32,
            _pad: u32,
        }
        let mut ext_pairs = crate::memory::TempPodBuf::<HashIdPair>::with_capacity(ranked_names.len());
        let mut exact_pairs =
            crate::memory::TempPodBuf::<HashIdPair>::with_capacity(ranked_names.len() * 2);
        let mut case_sensitive_head_anomalies = Vec::new();

        for (rank_pos, &name_id) in ranked_names.iter().enumerate() {
            let meta = name_meta[name_id as usize];
            let head = meta.folded_head as usize;
            let dst = head_cursor[head] as usize;
            head_names[dst] = name_id;
            head_cursor[head] += 1;

            if csr.bucket_has_empty_ext(name_id, records, empty_ext_id) {
                empty_ext_names.push(name_id);
            }

            let orig = index.names.get(name_id).unwrap_or("");
            if meta.is_ascii() {
                if let Some((_stem, ext)) = orig.rsplit_once('.') {
                    if !ext.is_empty() {
                        let eh = crate::string_pool::hash_ascii_lower_64(ext.as_bytes());
                        ext_pairs.push(HashIdPair {
                            hash: eh,
                            id: rank_pos as u32,
                            _pad: 0,
                        });
                    }
                }
                exact_pairs.push(HashIdPair {
                    hash: crate::string_pool::hash_ascii_lower_64(orig.as_bytes()),
                    id: name_id,
                    _pad: 0,
                });
                if let Some(stem) = crate::search::ranking::valid_stem(orig) {
                    exact_pairs.push(HashIdPair {
                        hash: crate::string_pool::hash_ascii_lower_64(stem.as_bytes()),
                        id: name_id,
                        _pad: 0,
                    });
                }
            } else {
                let folded = qi.folded(name_id).unwrap_or(orig);
                if let Some((_stem, ext)) = folded.rsplit_once('.') {
                    if !ext.is_empty() {
                        let eh = crate::string_pool::hash_str_64(ext);
                        ext_pairs.push(HashIdPair {
                            hash: eh,
                            id: rank_pos as u32,
                            _pad: 0,
                        });
                    }
                }
                exact_pairs.push(HashIdPair {
                    hash: crate::string_pool::hash_str_64(folded),
                    id: name_id,
                    _pad: 0,
                });
                if let Some(stem) = crate::search::ranking::valid_stem(folded) {
                    exact_pairs.push(HashIdPair {
                        hash: crate::string_pool::hash_str_64(stem),
                        id: name_id,
                        _pad: 0,
                    });
                }

                let nfc_simp = crate::cjk::normalize_and_simplify_cow(orig);
                if let Some(first_ch) = nfc_simp.chars().next() {
                    let mut ch_buf = [0u8; 4];
                    let first_str = first_ch.encode_utf8(&mut ch_buf);
                    let expected_head = crate::cjk::fold_cow(first_str)
                        .as_bytes()
                        .first()
                        .copied()
                        .unwrap_or(0);
                    if expected_head != meta.folded_head {
                        case_sensitive_head_anomalies.push(name_id);
                    }
                }
            }
        }

        // 按 (ext_hash, rank_pos) 排序以精确保持各扩展名桶与全局 ranked_names 顺序一致
        ext_pairs.sort_unstable();
        let mut ext_keys = Vec::new();
        let mut ext_off = Vec::with_capacity(1);
        let mut ext_ids = Vec::with_capacity(ext_pairs.len());
        ext_off.push(0);
        for (idx, pair) in ext_pairs.as_slice().iter().enumerate() {
            let hash = pair.hash;
            let rank_pos = pair.id;
            if idx == 0 || ext_keys.last().copied() != Some(hash) {
                if idx > 0 {
                    ext_off.push(ext_ids.len() as u32);
                }
                ext_keys.push(hash);
            }
            ext_ids.push(ranked_names[rank_pos as usize]);
        }
        drop(ext_pairs);
        if !ext_keys.is_empty() {
            ext_off.push(ext_ids.len() as u32);
        }

        exact_pairs.sort_unstable();
        exact_pairs.dedup();
        let mut exact_hashes = Vec::with_capacity(exact_pairs.len());
        let mut exact_name_ids = Vec::with_capacity(exact_pairs.len());
        for pair in exact_pairs.as_slice() {
            exact_hashes.push(pair.hash);
            exact_name_ids.push(pair.id);
        }
        drop(exact_pairs);

        Self {
            name_meta,
            ranked_names,
            col_sigs,
            empty_ext_names,
            head_off,
            head_names,
            ext_keys,
            ext_off,
            ext_ids,
            exact_hashes,
            exact_name_ids,
            case_sensitive_head_anomalies,
        }
    }
}

#[inline]
fn compute_record_adj(depth: usize, is_dir: bool, is_app_bundle: bool) -> i64 {
    let depth_penalty =
        -((depth.min(crate::search::ranking::MAX_DEPTH)) as i64) * crate::search::ranking::DEPTH_PENALTY_STEP;
    let dir_bonus = if is_dir {
        crate::search::ranking::DIR_BONUS
    } else {
        0
    };
    let app_bonus = if is_dir && is_app_bundle {
        crate::search::ranking::APP_BUNDLE_BONUS
    } else {
        0
    };
    depth_penalty + dir_bonus + app_bonus
}

#[inline]
fn record_parent_meta_fast(
    record: &CompactRecord,
    parents: &DirTree,
    raw_paths: &StringPool,
) -> (usize, bool) {
    if !record.raw_path {
        parents.meta(record.path).unwrap_or((0, false))
    } else {
        let parent = raw_paths
            .get(record.path)
            .map_or("", |p| split_path(p).0);
        (parent_depth(parent), is_parent_hidden(parent.as_bytes()))
    }
}

const CSR_BUCKET_HAS_DIR: u8 = 1 << 0;
const CSR_BUCKET_HAS_EMPTY_EXT: u8 = 1 << 1;

#[derive(Default)]
struct CsrTable {
    /// Base CSR 构建时覆盖的 `records` 前缀长度（`0..base_records_len`）。
    base_records_len: usize,
    /// 是否存在发生在 `0..base_records_len` 范围内的改名、改父路径或属性修改。
    has_base_mutations: bool,
    /// 每个名字池槽位对应的记录下标列表（CSR 扁平存储，桶内按 `(parent_hidden ASC, record_adj DESC, ordinal ASC)` 预排）。
    name_entries_off: Vec<u32>,
    name_entries: Vec<u32>,
    /// 每个 Base CSR 桶中 `parent_hidden == false` 前导段长度。
    non_hidden_len: Vec<u32>,
    /// 每个 Base CSR 桶标志位（`CSR_BUCKET_HAS_DIR | CSR_BUCKET_HAS_EMPTY_EXT`）。
    bucket_flags: Vec<u8>,
    /// 增量追加或原地改名/脏桶迁移后的 `name_id -> ordinals` 列表；
    /// 命中此表的 `name_id` 不走预排桶早停。
    overflow_entries: std::collections::HashMap<u32, Vec<u32>>,
}

impl CsrTable {
    #[inline]
    fn base_slice(&self, name_id: u32) -> &[u32] {
        let slot = name_id as usize;
        let (Some(&start), Some(&end)) = (
            self.name_entries_off.get(slot),
            self.name_entries_off.get(slot + 1),
        ) else {
            return &[];
        };
        &self.name_entries[start as usize..end as usize]
    }

    #[inline]
    fn entries(&self, name_id: u32) -> &[u32] {
        if !self.overflow_entries.is_empty() {
            if let Some(list) = self.overflow_entries.get(&name_id) {
                return list.as_slice();
            }
        }
        self.base_slice(name_id)
    }

    #[inline]
    fn bucket(&self, name_id: u32) -> CsrBucket<'_> {
        if !self.overflow_entries.is_empty() {
            if let Some(list) = self.overflow_entries.get(&name_id) {
                return CsrBucket {
                    entries: list.as_slice(),
                    non_hidden_len: 0,
                    is_sorted_base: false,
                };
            }
        }
        let entries = self.base_slice(name_id);
        let non_hidden_len = self
            .non_hidden_len
            .get(name_id as usize)
            .copied()
            .unwrap_or(0) as usize;
        CsrBucket {
            entries,
            non_hidden_len: non_hidden_len.min(entries.len()),
            is_sorted_base: true,
        }
    }

    #[inline]
    fn bucket_has_empty_ext(
        &self,
        name_id: u32,
        records: &[CompactRecord],
        empty_ext_id: Option<u32>,
    ) -> bool {
        let Some(eid) = empty_ext_id else {
            return false;
        };
        if !self.overflow_entries.is_empty() {
            if let Some(list) = self.overflow_entries.get(&name_id) {
                return list
                    .iter()
                    .any(|&ord| records.get(ord as usize).is_some_and(|r| r.extension == eid));
            }
        }
        (self.bucket_flags.get(name_id as usize).copied().unwrap_or(0) & CSR_BUCKET_HAS_EMPTY_EXT)
            != 0
    }

    /// 原地复用 `name_entries_off` 完成计数、前缀和与游标写入，并按 `(parent_hidden ASC, record_adj DESC, ordinal ASC)` 预排每个桶。
    fn rebuild(
        &mut self,
        records: &[CompactRecord],
        slots: usize,
        names: &StringPool,
        parents: &DirTree,
        extensions: &StringPool,
        raw_paths: &StringPool,
    ) {
        let empty_ext_id = extensions.find("");
        self.overflow_entries.clear();
        self.has_base_mutations = false;
        self.base_records_len = records.len();

        self.name_entries_off.clear();
        self.name_entries_off.resize(slots + 2, 0);
        for record in records {
            if record.is_tombstone() {
                continue;
            }
            if let Some(slot) = self.name_entries_off.get_mut(record.name as usize + 2) {
                *slot += 1;
            }
        }

        let mut total = 0u32;
        for slot in &mut self.name_entries_off[1..=slots + 1] {
            total += *slot;
            *slot = total;
        }

        let live_total = total as usize;
        self.name_entries.clear();
        if self.name_entries.capacity() < live_total {
            self.name_entries
                .reserve_exact(live_total - self.name_entries.capacity());
        }
        self.name_entries.resize(live_total, 0);
        for (ordinal, record) in records.iter().enumerate() {
            if record.is_tombstone() {
                continue;
            }
            if let Some(cursor) = self.name_entries_off.get_mut(record.name as usize + 1) {
                self.name_entries[*cursor as usize] = ordinal as u32;
                *cursor += 1;
            }
        }
        self.name_entries_off.truncate(slots + 1);

        self.non_hidden_len.clear();
        self.non_hidden_len.resize(slots, 0);
        self.bucket_flags.clear();
        self.bucket_flags.resize(slots, 0);

        let mut sort_buf: Vec<u64> = Vec::new();
        for name_id in 0..slots {
            let start = self.name_entries_off[name_id] as usize;
            let end = self.name_entries_off[name_id + 1] as usize;
            let len = end - start;
            if len == 0 {
                continue;
            }
            if len == 1 {
                let ord = self.name_entries[start] as usize;
                let rec = &records[ord];
                let (_, parent_hidden) = record_parent_meta_fast(rec, parents, raw_paths);
                self.non_hidden_len[name_id] = u32::from(!parent_hidden);
                let mut flags = 0u8;
                if rec.is_dir {
                    flags |= CSR_BUCKET_HAS_DIR;
                }
                if empty_ext_id == Some(rec.extension) {
                    flags |= CSR_BUCKET_HAS_EMPTY_EXT;
                }
                self.bucket_flags[name_id] = flags;
                continue;
            }

            let is_app_bundle = names
                .get(name_id as u32)
                .is_some_and(crate::search::ranking::is_app_bundle_name);
            let mut has_dir = false;
            let mut has_empty_ext = false;
            sort_buf.clear();
            for &ord in &self.name_entries[start..end] {
                let rec = &records[ord as usize];
                if rec.is_dir {
                    has_dir = true;
                }
                if empty_ext_id == Some(rec.extension) {
                    has_empty_ext = true;
                }
                let (depth, parent_hidden) = record_parent_meta_fast(rec, parents, raw_paths);
                let adj = compute_record_adj(depth, rec.is_dir, is_app_bundle);
                let inv_adj = (3_800i64 - adj) as u64;
                let packed =
                    (u64::from(parent_hidden) << 47) | (inv_adj << 32) | u64::from(ord);
                sort_buf.push(packed);
            }
            sort_buf.sort_unstable();
            let mut non_hidden = 0u32;
            for (offset, &packed) in sort_buf.iter().enumerate() {
                self.name_entries[start + offset] = packed as u32;
                if (packed >> 47) == 0 {
                    non_hidden += 1;
                }
            }
            self.non_hidden_len[name_id] = non_hidden;
            let mut flags = 0u8;
            if has_dir {
                flags |= CSR_BUCKET_HAS_DIR;
            }
            if has_empty_ext {
                flags |= CSR_BUCKET_HAS_EMPTY_EXT;
            }
            self.bucket_flags[name_id] = flags;
        }
    }

    fn append_record(&mut self, name_id: u32, ordinal: u32) {
        if let Some(list) = self.overflow_entries.get_mut(&name_id) {
            list.push(ordinal);
            return;
        }
        let base = self.base_slice(name_id);
        let mut list = Vec::with_capacity(base.len() + 1);
        list.extend_from_slice(base);
        list.push(ordinal);
        self.overflow_entries.insert(name_id, list);
    }

    fn mark_bucket_unsorted(&mut self, name_id: u32, ordinal: u32) {
        if (ordinal as usize) < self.base_records_len {
            self.has_base_mutations = true;
        }
        if !self.overflow_entries.contains_key(&name_id) {
            let base = self.base_slice(name_id).to_vec();
            self.overflow_entries.insert(name_id, base);
        }
    }

    fn replace_record_name(&mut self, ordinal: u32, old_name: u32, new_name: u32) {
        if old_name == new_name {
            return;
        }
        if (ordinal as usize) < self.base_records_len {
            self.has_base_mutations = true;
        }
        if !self.overflow_entries.contains_key(&old_name) {
            let base = self.base_slice(old_name).to_vec();
            self.overflow_entries.insert(old_name, base);
        }
        if let Some(old_list) = self.overflow_entries.get_mut(&old_name) {
            if let Some(pos) = old_list.iter().position(|&o| o == ordinal) {
                old_list.swap_remove(pos);
            }
        }
        if !self.overflow_entries.contains_key(&new_name) {
            let base = self.base_slice(new_name).to_vec();
            self.overflow_entries.insert(new_name, base);
        }
        if let Some(new_list) = self.overflow_entries.get_mut(&new_name) {
            if !new_list.contains(&ordinal) {
                new_list.push(ordinal);
            }
        }
    }

    fn remove_record(&mut self, name_id: u32, ordinal: u32) {
        if (ordinal as usize) < self.base_records_len {
            self.has_base_mutations = true;
        }
        if !self.overflow_entries.contains_key(&name_id) {
            let base = self.base_slice(name_id).to_vec();
            self.overflow_entries.insert(name_id, base);
        }
        if let Some(list) = self.overflow_entries.get_mut(&name_id) {
            if let Some(pos) = list.iter().position(|&o| o == ordinal) {
                list.swap_remove(pos);
            }
        }
    }

    fn rebuild_overflow(&mut self, records: &[CompactRecord]) {
        self.overflow_entries.clear();
        for (offset, record) in records[self.base_records_len..].iter().enumerate() {
            if record.is_tombstone() {
                continue;
            }
            let ordinal = (self.base_records_len + offset) as u32;
            self.append_record(record.name, ordinal);
        }
    }

    fn clear_name(&mut self, name_id: u32) {
        if self.base_slice(name_id).is_empty() {
            self.overflow_entries.remove(&name_id);
        } else {
            self.overflow_entries.insert(name_id, Vec::new());
        }
    }

    fn estimated_bytes(&self) -> usize {
        let overflow_bytes: usize = self
            .overflow_entries
            .values()
            .map(|list| list.capacity() * 4 + std::mem::size_of::<Vec<u32>>() + 8)
            .sum();
        self.name_entries_off.capacity() * 4
            + self.name_entries.capacity() * 4
            + self.non_hidden_len.capacity() * 4
            + self.bucket_flags.capacity()
            + overflow_bytes
    }
}

/// 零分配统计父路径中的非空目录层级数。
#[inline]
pub(crate) fn parent_depth(parent: &str) -> usize {
    let mut count = 0usize;
    let mut in_seg = false;
    for &b in parent.as_bytes() {
        if b == b'/' || b == b'\\' {
            in_seg = false;
        } else if !in_seg {
            in_seg = true;
            count += 1;
        }
    }
    count
}

/// 零分配检测父路径任意段是否以 `.` 开头（即位于隐藏目录子树下）。
#[inline]
pub(crate) fn is_parent_hidden(parent_bytes: &[u8]) -> bool {
    parent_bytes.first() == Some(&b'.') || parent_bytes.windows(2).any(|w| w == b"/.")
}

#[derive(Default)]
pub(crate) struct ParentCsr {
    pub(crate) parent_entries_off: Vec<u32>,
    pub(crate) parent_entries: Vec<u32>,
    pub(crate) overflow_entries: std::collections::HashMap<u32, Vec<u32>>,
    pub(crate) raw_path_ordinals: Vec<u32>,
}

impl ParentCsr {
    #[inline]
    pub(crate) fn base_slice(&self, parent_id: u32) -> &[u32] {
        let slot = parent_id as usize;
        let (Some(&start), Some(&end)) = (
            self.parent_entries_off.get(slot),
            self.parent_entries_off.get(slot + 1),
        ) else {
            return &[];
        };
        &self.parent_entries[start as usize..end as usize]
    }

    #[inline]
    pub(crate) fn parent_slices(&self, parent_id: u32) -> (&[u32], &[u32]) {
        let base = self.base_slice(parent_id);
        let overflow = if !self.overflow_entries.is_empty() {
            self.overflow_entries
                .get(&parent_id)
                .map_or(&[][..], Vec::as_slice)
        } else {
            &[]
        };
        (base, overflow)
    }

    fn rebuild(&mut self, records: &[CompactRecord], parents: &DirTree) {
        self.overflow_entries.clear();
        self.raw_path_ordinals.clear();
        let parent_slots = parents.slot_len();
        self.parent_entries_off.clear();
        self.parent_entries_off.resize(parent_slots + 2, 0);

        let mut pooled_count = 0usize;
        for (ordinal, record) in records.iter().enumerate() {
            if record.is_tombstone() {
                continue;
            }
            if record.raw_path {
                self.raw_path_ordinals.push(ordinal as u32);
            } else if let Some(slot) = self.parent_entries_off.get_mut(record.path as usize + 2) {
                *slot += 1;
                pooled_count += 1;
            }
        }

        let mut total = 0u32;
        for slot in &mut self.parent_entries_off[1..=parent_slots + 1] {
            total += *slot;
            *slot = total;
        }

        self.parent_entries.clear();
        if self.parent_entries.capacity() < pooled_count {
            self.parent_entries
                .reserve_exact(pooled_count - self.parent_entries.capacity());
        }
        self.parent_entries.resize(pooled_count, 0);
        for (ordinal, record) in records.iter().enumerate() {
            if record.is_tombstone() {
                continue;
            }
            if !record.raw_path {
                if let Some(cursor) = self.parent_entries_off.get_mut(record.path as usize + 1) {
                    self.parent_entries[*cursor as usize] = ordinal as u32;
                    *cursor += 1;
                }
            }
        }
        self.parent_entries_off.truncate(parent_slots + 1);
    }

    fn remove_record(&mut self, parent_id: u32, ordinal: u32, raw_path: bool) {
        if raw_path {
            if let Some(pos) = self.raw_path_ordinals.iter().position(|&o| o == ordinal) {
                self.raw_path_ordinals.swap_remove(pos);
            }
        } else if let Some(list) = self.overflow_entries.get_mut(&parent_id) {
            if let Some(pos) = list.iter().position(|&o| o == ordinal) {
                list.swap_remove(pos);
            }
        }
    }

    fn estimated_bytes(&self) -> usize {
        let overflow_bytes: usize = self
            .overflow_entries
            .values()
            .map(|list| list.capacity() * 4 + std::mem::size_of::<Vec<u32>>() + 8)
            .sum();
        self.parent_entries_off.capacity() * 4
            + self.parent_entries.capacity() * 4
            + self.raw_path_ordinals.capacity() * 4
            + overflow_bytes
    }
}

pub(crate) struct QueryIndex {
    /// 按需构建并支持增量溢出的 CSR 反表。
    csr: std::sync::OnceLock<CsrTable>,
    /// 当发生中间记录删除使 CSR 失效时，回收 `CsrTable` 以在下一次查询时零分配复用容量。
    csr_scratch: std::sync::Mutex<Option<CsrTable>>,
    /// 查询期按需惰性构建的父目录 CSR 与折叠字典序父目录索引。
    parent_csr: std::sync::OnceLock<ParentCsr>,
    /// 父目录 CSR 失效时回收缓冲以便下次零分配重建。
    parent_csr_scratch: std::sync::Mutex<Option<ParentCsr>>,
    /// 按名字池槽位索引的签名；槽位复用时会清空，下次新增按需重算。
    signatures: Vec<crate::string_pool::NameSignature>,
    /// `signatures` 的有效位；签名本身可能全零，不能拿零值当“未计算”。
    signature_ready: Vec<u64>,
    /// 静态上界有序多级索引表（按 `static_exact_key` 排序 + 首字节/扩展名/精确名加速结构）。
    ranked: std::sync::Mutex<Option<std::sync::Arc<RankedIndex>>>,
    /// 增量变更名字覆盖集：延迟失效期间仅在此记录增删改涉及的 `name_id`，与基线 `RankedIndex` 隔离求值。
    overlay_names: Vec<u32>,
    /// `overlay_names` 的 O(1) 位图索引；基线扫描凭此跳过已被覆盖集接管的槽位。
    overlay_bitset: Vec<u64>,
    /// 仅缓存“小写折叠后与原串不同”的非 ASCII 名字；CJK 小写恒等，不再复制一份。
    folded_non_ascii: std::collections::HashMap<u32, Box<str>>,
}

impl Default for QueryIndex {
    fn default() -> Self {
        Self {
            csr: std::sync::OnceLock::new(),
            csr_scratch: std::sync::Mutex::new(None),
            parent_csr: std::sync::OnceLock::new(),
            parent_csr_scratch: std::sync::Mutex::new(None),
            signatures: Vec::new(),
            signature_ready: Vec::new(),
            ranked: std::sync::Mutex::new(None),
            overlay_names: Vec::new(),
            overlay_bitset: Vec::new(),
            folded_non_ascii: std::collections::HashMap::new(),
        }
    }
}

impl QueryIndex {
    fn build(
        records: &[CompactRecord],
        names: &crate::string_pool::StringPool,
        parents: &DirTree,
        extensions: &crate::string_pool::StringPool,
        raw_paths: &crate::string_pool::StringPool,
    ) -> Self {
        let mut index = Self::default();
        let slots = names.slot_len();
        index
            .signatures
            .resize(slots, crate::string_pool::NameSignature::default());
        index.signature_ready.resize(slots.div_ceil(64), 0);

        for name_id in 0..slots as u32 {
            if let Some(name) = names.get(name_id) {
                index.set_name(name_id, name);
            }
        }

        let mut table = CsrTable::default();
        table.rebuild(
            records,
            slots,
            names,
            parents,
            extensions,
            raw_paths,
        );
        let _ = index.csr.set(table);
        index
    }

    #[inline]
    fn ensure_csr(
        &self,
        records: &[CompactRecord],
        slots: usize,
        names: &StringPool,
        parents: &DirTree,
        extensions: &StringPool,
        raw_paths: &StringPool,
    ) -> &CsrTable {
        self.csr.get_or_init(|| {
            let mut table = self
                .csr_scratch
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .unwrap_or_default();
            table.rebuild(
                records,
                slots,
                names,
                parents,
                extensions,
                raw_paths,
            );
            table
        })
    }

    fn invalidate_csr(&mut self) {
        if let Some(mut table) = self.csr.take() {
            table.overflow_entries.clear();
            table.has_base_mutations = false;
            *self
                .csr_scratch
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(table);
        }
    }

    #[inline]
    fn ensure_parent_csr(&self, records: &[CompactRecord], parents: &DirTree) -> &ParentCsr {
        self.parent_csr.get_or_init(|| {
            let mut table = self
                .parent_csr_scratch
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .unwrap_or_default();
            table.rebuild(records, parents);
            table
        })
    }

    fn invalidate_parent_csr(&mut self) {
        if let Some(mut table) = self.parent_csr.take() {
            table.overflow_entries.clear();
            table.raw_path_ordinals.clear();
            *self
                .parent_csr_scratch
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(table);
        }
    }

    pub(crate) fn slot_count(&self) -> usize {
        self.signatures.len()
    }

    fn set_ready(&mut self, name_id: u32) {
        let slot = name_id as usize;
        let word = slot / 64;
        if word >= self.signature_ready.len() {
            self.signature_ready.resize(word + 1, 0);
        }
        self.signature_ready[word] |= 1u64 << (slot % 64);
    }

    pub(crate) fn folded(&self, name_id: u32) -> Option<&str> {
        self.folded_non_ascii.get(&name_id).map(|text| text.as_ref())
    }

    /// 热路径使用：直接读槽位签名。调用方需先用 `is_ready` 兜住全零签名，
    /// 或者确认该槽位一定有条目（构建/刷新保证存活槽位已计算）。
    pub(crate) fn signature_at(&self, name_id: u32) -> crate::string_pool::NameSignature {
        self.signatures
            .get(name_id as usize)
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn is_ready(&self, name_id: u32) -> bool {
        let slot = name_id as usize;
        self.signature_ready
            .get(slot / 64)
            .is_some_and(|word| word & (1u64 << (slot % 64)) != 0)
    }

    #[inline]
    pub(crate) fn entries(&self, name_id: u32) -> &[u32] {
        self.csr.get().map_or(&[], |table| table.entries(name_id))
    }

    #[inline]
    pub(crate) fn bucket(&self, name_id: u32) -> CsrBucket<'_> {
        self.csr.get().map_or(
            CsrBucket {
                entries: &[],
                non_hidden_len: 0,
                is_sorted_base: false,
            },
            |table| table.bucket(name_id),
        )
    }

    fn set_name(&mut self, name_id: u32, name: &str) {
        let folded = if name.is_ascii() || !crate::cjk::needs_fold(name) {
            None
        } else {
            Some(crate::cjk::fold_str(name).into_boxed_str())
        };
        let slot = name_id as usize;
        if slot >= self.signatures.len() {
            self.signatures
                .resize(slot + 1, crate::string_pool::NameSignature::default());
        }
        self.signatures[slot] =
            crate::string_pool::NameSignature::from_name(name, folded.as_deref());
        self.set_ready(name_id);
        match folded {
            Some(folded) => {
                self.folded_non_ascii.insert(name_id, folded);
            }
            None => {
                self.folded_non_ascii.remove(&name_id);
            }
        }
    }

    fn clear_name(&mut self, name_id: u32) {
        self.clear_name_with_policy(name_id, false);
    }

    fn clear_name_with_policy(&mut self, name_id: u32, defer_ranked: bool) {
        let slot = name_id as usize;
        if let Some(signature) = self.signatures.get_mut(slot) {
            *signature = crate::string_pool::NameSignature::default();
        }
        let word = slot / 64;
        if let Some(word) = self.signature_ready.get_mut(word) {
            *word &= !(1u64 << (slot % 64));
        }
        self.folded_non_ascii.remove(&name_id);
        if let Some(csr) = self.csr.get_mut() {
            csr.clear_name(name_id);
        }
        if defer_ranked && self.has_ranked() {
            self.mark_overlay_name(name_id);
            if self.overlay_names.len() > OVERLAY_COMPACT_LIMIT {
                self.invalidate_ranked();
            }
        } else {
            self.invalidate_ranked();
        }
    }

    #[inline]
    fn has_ranked(&mut self) -> bool {
        self.ranked
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    #[inline]
    pub(crate) fn has_overlay(&self) -> bool {
        !self.overlay_names.is_empty()
    }

    #[inline]
    pub(crate) fn overlay_names(&self) -> &[u32] {
        &self.overlay_names
    }

    #[inline]
    pub(crate) fn is_overlay_name(&self, name_id: u32) -> bool {
        let slot = name_id as usize;
        self.overlay_bitset
            .get(slot / 64)
            .is_some_and(|word| (word & (1u64 << (slot % 64))) != 0)
    }

    fn mark_overlay_name(&mut self, name_id: u32) {
        if self.is_overlay_name(name_id) {
            return;
        }
        let slot = name_id as usize;
        let word = slot / 64;
        if word >= self.overlay_bitset.len() {
            self.overlay_bitset.resize(word + 1, 0);
        }
        self.overlay_bitset[word] |= 1u64 << (slot % 64);
        self.overlay_names.push(name_id);
    }

    fn invalidate_ranked(&mut self) {
        let ranked = self
            .ranked
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *ranked = None;
        self.overlay_names.clear();
        self.overlay_bitset.clear();
    }

    /// 仅为本批次新注册的记录补算文件名签名与非 ASCII 折叠缓存；`RankedIndex` 随变更按需惰性失效，避免独占写锁耗时。
    fn register_records(
        &mut self,
        records: &[CompactRecord],
        names: &crate::string_pool::StringPool,
    ) {
        let slots = names.slot_len();
        if self.signatures.len() < slots {
            self.signatures
                .resize(slots, crate::string_pool::NameSignature::default());
        }
        let words = slots.div_ceil(64);
        if self.signature_ready.len() < words {
            self.signature_ready.resize(words, 0);
        }

        for record in records {
            let name_id = record.name;
            if !self.is_ready(name_id) {
                if let Some(name) = names.get(name_id) {
                    self.set_name(name_id, name);
                }
            }
        }
    }

    fn estimated_bytes(&self) -> usize {
        let folded_bytes: usize = self
            .folded_non_ascii
            .values()
            .map(|text| text.len() + std::mem::size_of::<Box<str>>() + 16)
            .sum();
        let ranked_bytes = self
            .ranked
            .lock()
            .ok()
            .and_then(|ranked| ranked.as_ref().map(|r| r.estimated_bytes()))
            .unwrap_or(0);
        let csr_bytes = self.csr.get().map_or_else(
            || {
                self.csr_scratch
                    .lock()
                    .ok()
                    .and_then(|scratch| scratch.as_ref().map(CsrTable::estimated_bytes))
                    .unwrap_or(0)
            },
            CsrTable::estimated_bytes,
        );
        let parent_csr_bytes = self.parent_csr.get().map_or_else(
            || {
                self.parent_csr_scratch
                    .lock()
                    .ok()
                    .and_then(|scratch| scratch.as_ref().map(ParentCsr::estimated_bytes))
                    .unwrap_or(0)
            },
            ParentCsr::estimated_bytes,
        );
        csr_bytes
            + parent_csr_bytes
            + self.signatures.capacity() * std::mem::size_of::<crate::string_pool::NameSignature>()
            + self.signature_ready.capacity() * 8
            + self.overlay_names.capacity() * 4
            + self.overlay_bitset.capacity() * 8
            + folded_bytes
            + ranked_bytes
    }
}

pub(crate) struct HeapIndex {
    pub(crate) records: Vec<CompactRecord>,
    pub(crate) tombstone_count: usize,
    pub(crate) names: StringPool,
    pub(crate) parents: DirTree,
    pub(crate) extensions: StringPool,
    pub(crate) raw_paths: StringPool,
    pub(crate) query_index: std::sync::OnceLock<QueryIndex>,
}

impl Default for HeapIndex {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            tombstone_count: 0,
            names: StringPool::default(),
            parents: DirTree::default(),
            extensions: StringPool::default(),
            raw_paths: StringPool::default(),
            query_index: std::sync::OnceLock::new(),
        }
    }
}

#[derive(Debug, serde::Serialize)]
pub struct IndexMemoryStats {
    pub records_bytes: usize,
    pub pools_estimated_bytes: usize,
    /// 查询侧 CSR、签名与折叠串的估算值；这部分此前不在统计口径内。
    pub query_index_bytes: usize,
    pub total_estimated_bytes: usize,
}

/// 拥有型缓存载荷结构：供线格式一致性单元测试与 `examples/migration_profile` 基准工具使用，
/// 生产热启动路径已全面切换为零拷贝 [`BorrowedCacheIndex`]。
#[allow(dead_code)]
#[derive(bitcode::Encode, bitcode::Decode)]
pub(crate) struct CacheIndex {
    names: Vec<String>,
    parents: Vec<String>,
    extensions: Vec<String>,
    raw_paths: Vec<String>,
    records: Vec<CompactRecord>,
}

/// 与 [`CacheIndex`] 字段顺序一致、线格式相同；直接借用池内文本，存盘时不再为每个串单独分配一份。
#[derive(bitcode::Encode)]
struct CacheIndexRef<'a> {
    names: Vec<&'a str>,
    parents: Vec<&'a str>,
    extensions: Vec<&'a str>,
    raw_paths: Vec<&'a str>,
    records: Vec<CompactRecord>,
}

/// 紧凑池无空洞时的四表借用视图：保留 `CacheIndexRef` 复用。

/// 与 [`CacheIndex`] 线格式完全一致的零拷贝解码视图：直接借用原始文件缓冲中的字符串切片，
/// 交由 [`StringPool::from_cache`] 一步转入 `Box<str>`，消除热启动期数十万次临时 `String` 堆分配。
#[derive(bitcode::Decode)]
pub(crate) struct BorrowedCacheIndex<'a> {
    names: Vec<&'a str>,
    parents: Vec<&'a str>,
    extensions: Vec<&'a str>,
    raw_paths: Vec<&'a str>,
    records: Vec<CompactRecord>,
}

#[derive(bitcode::Decode)]
pub(crate) struct BorrowedFileEntry<'a> {
    name: &'a str,
    path: &'a str,
    is_dir: bool,
    size: u64,
    modified: u64,
    created_at: u64,
    extension: &'a str,
}

impl<'a> From<&'a FileEntry> for BorrowedFileEntry<'a> {
    fn from(entry: &'a FileEntry) -> Self {
        Self {
            name: &entry.name,
            path: &entry.path,
            is_dir: entry.is_dir,
            size: entry.size,
            modified: entry.modified,
            created_at: entry.created_at,
            extension: &entry.extension,
        }
    }
}

#[derive(Default)]
struct CompiledPathMatcher {
    subtree_parents: Vec<bool>,
    fast_subtree_pids: Option<Vec<u32>>,
    exact_parents: Vec<bool>,
    exact_ids: HashSet<(u32, u32)>,
    raw_matches: Vec<bool>,
}

impl CompiledPathMatcher {
    fn new_empty() -> Self {
        Self {
            subtree_parents: Vec::new(),
            fast_subtree_pids: None,
            exact_parents: Vec::new(),
            exact_ids: HashSet::new(),
            raw_matches: Vec::new(),
        }
    }

    #[inline]
    fn has_subtree(&self) -> bool {
        !self.subtree_parents.is_empty()
            || self
                .fast_subtree_pids
                .as_ref()
                .is_some_and(|pids| !pids.is_empty())
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !self.has_subtree()
            && self.exact_ids.is_empty()
            && self.raw_matches.is_empty()
    }

    #[inline]
    fn matches(&self, record: &CompactRecord) -> bool {
        if record.raw_path {
            marked(&self.raw_matches, record.path)
        } else {
            let subtree_hit = match self.fast_subtree_pids {
                Some(ref pids) => pids.binary_search(&record.path).is_ok(),
                None => marked(&self.subtree_parents, record.path),
            };
            subtree_hit
                || (marked(&self.exact_parents, record.path)
                    && self.exact_ids.contains(&(record.path, record.name)))
        }
    }
}

#[derive(Default)]
pub(crate) struct InternHints {
    name: Option<u32>,
    extension: Option<u32>,
    parent: Option<u32>,
    raw_path: Option<u32>,
}

impl HeapIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_entries(entries: impl IntoIterator<Item = FileEntry>) -> Result<Self, IndexError> {
        let mut index = Self::new();
        let entries = entries.into_iter();
        index.records.reserve(entries.size_hint().0);
        for entry in entries {
            index.push(entry)?;
        }
        Ok(index)
    }

    fn acquire(&mut self, entry: &FileEntry) -> Result<CompactRecord, IndexError> {
        self.acquire_borrowed(&BorrowedFileEntry::from(entry))
    }

    pub(crate) fn from_borrowed_entries<'a>(
        entries: impl IntoIterator<Item = BorrowedFileEntry<'a>>,
    ) -> Result<Self, IndexError> {
        let mut index = Self::new();
        let entries = entries.into_iter();
        index.records.reserve(entries.size_hint().0);
        let mut hints = InternHints::default();
        for entry in entries {
            let record = index.acquire_borrowed_with_hints(&entry, &mut hints)?;
            index.records.push(record);
        }
        Ok(index)
    }

    fn acquire_borrowed(
        &mut self,
        entry: &BorrowedFileEntry<'_>,
    ) -> Result<CompactRecord, IndexError> {
        self.acquire_borrowed_with_hints(entry, &mut InternHints::default())
    }

    fn acquire_borrowed_with_hints(
        &mut self,
        entry: &BorrowedFileEntry<'_>,
        hints: &mut InternHints,
    ) -> Result<CompactRecord, IndexError> {
        let name = self.names.intern_with_hint(entry.name, &mut hints.name)?;
        let extension = match self
            .extensions
            .intern_with_hint(entry.extension, &mut hints.extension)
        {
            Ok(id) => id,
            Err(error) => {
                self.names.release(name);
                return Err(error);
            }
        };
        let parent = entry.path.strip_suffix(entry.name).filter(|parent| {
            !entry.name.is_empty()
                && !entry.name.contains('/')
                && (parent.is_empty() || parent.ends_with('/'))
        });
        let raw_path = parent.is_none();
        let path = match parent {
            Some(parent) => self.parents.intern_with_hint(parent, &mut hints.parent),
            None => self
                .raw_paths
                .intern_with_hint(entry.path, &mut hints.raw_path),
        };
        let path = match path {
            Ok(id) => id,
            Err(error) => {
                self.names.release(name);
                self.extensions.release(extension);
                return Err(error);
            }
        };
        Ok(CompactRecord {
            name,
            path,
            extension,
            raw_path,
            is_dir: entry.is_dir,
            size: entry.size,
            modified: entry.modified,
            created_at: entry.created_at,
        })
    }

    fn release(&mut self, record: CompactRecord) {
        self.release_with_policy(record, false);
    }

    fn release_with_policy(&mut self, record: CompactRecord, defer_ranked: bool) {
        if record.is_tombstone() {
            return;
        }
        self.names.release(record.name);
        self.extensions.release(record.extension);
        if record.raw_path {
            self.raw_paths.release(record.path);
        } else {
            self.parents.release(record.path);
            if self.parents.ref_count(record.path) == 0 {
                if let Some(index) = self.query_index.get_mut() {
                    index.invalidate_parent_csr();
                }
            }
        }
        // 槽位可能随后被新名字复用；旧签名/折叠串必须先失效，
        // 否则下一次查询会把新名字当成旧名字的缓存。
        if self.names.ref_count(record.name) == 0 {
            if let Some(index) = self.query_index.get_mut() {
                index.clear_name_with_policy(record.name, defer_ranked);
            }
        }
    }

    /// Release every record staged for a batch that is being abandoned.
    fn release_all(&mut self, records: impl IntoIterator<Item = CompactRecord>) {
        for record in records {
            self.release(record);
        }
    }

    fn tombstone_ordinal(&mut self, ordinal: usize) {
        let old = self.records[ordinal];
        if old.is_tombstone() {
            return;
        }
        self.records[ordinal].name = TOMBSTONE_NAME_ID;
        self.tombstone_count += 1;
        let defer_ranked = self.records.len() > TOMBSTONE_DEFER_MIN_RECORDS;
        if let Some(qi) = self.query_index.get_mut() {
            let mut need_invalidate_csr = false;
            if let Some(csr) = qi.csr.get_mut() {
                csr.remove_record(old.name, ordinal as u32);
                need_invalidate_csr = csr.overflow_entries.len() > 8_192;
            }
            if need_invalidate_csr {
                qi.invalidate_csr();
            }
            if defer_ranked && qi.has_ranked() {
                qi.mark_overlay_name(old.name);
                if qi.overlay_names.len() > OVERLAY_COMPACT_LIMIT {
                    qi.invalidate_ranked();
                }
            } else {
                qi.invalidate_ranked();
            }
            if let Some(pcsr) = qi.parent_csr.get_mut() {
                pcsr.remove_record(old.path, ordinal as u32, old.raw_path);
            }
        }
        self.release_with_policy(old, defer_ranked);
    }

    #[inline]
    fn should_compact_tombstones(&self) -> bool {
        self.tombstone_count > 0
            && (self.records.len() <= TOMBSTONE_DEFER_MIN_RECORDS
                || self.tombstone_count >= TOMBSTONE_COMPACT_ABS
                || self.tombstone_count.saturating_mul(8) >= self.records.len())
    }

    pub(crate) fn compact_tombstones(&mut self) {
        if self.tombstone_count == 0 {
            return;
        }
        let orig_len = self.records.len();
        self.records.retain(|record| !record.is_tombstone());
        self.tombstone_count = 0;
        if let Some(qi) = self.query_index.get_mut() {
            qi.invalidate_csr();
            qi.invalidate_parent_csr();
            qi.invalidate_ranked();
        }
        if orig_len >= 65_536 {
            crate::memory::release_allocator_memory();
        }
    }

    #[inline]
    fn maybe_compact_tombstones(&mut self) {
        if self.should_compact_tombstones() {
            self.compact_tombstones();
        }
    }

    fn on_records_appended(&mut self, base_ordinal: usize, added: &[CompactRecord]) {
        if added.is_empty() {
            return;
        }
        let defer_ranked =
            self.records.len().max(base_ordinal + added.len()) > TOMBSTONE_DEFER_MIN_RECORDS;
        let Self {
            query_index,
            names,
            ..
        } = self;
        if let Some(index) = query_index.get_mut() {
            index.register_records(added, names);
            if defer_ranked && index.has_ranked() {
                for record in added {
                    index.mark_overlay_name(record.name);
                }
                if index.overlay_names.len() > OVERLAY_COMPACT_LIMIT {
                    index.invalidate_ranked();
                }
            } else {
                index.invalidate_ranked();
            }
            if let Some(csr) = index.csr.get_mut() {
                for (offset, record) in added.iter().enumerate() {
                    csr.append_record(record.name, (base_ordinal + offset) as u32);
                }
                if csr.overflow_entries.len() > 8192 {
                    index.invalidate_csr();
                }
            }
            if let Some(pcsr) = index.parent_csr.get_mut() {
                let mut invalidate = false;
                for (offset, record) in added.iter().enumerate() {
                    let ordinal = (base_ordinal + offset) as u32;
                    if record.raw_path {
                        pcsr.raw_path_ordinals.push(ordinal);
                    } else if !pcsr.base_slice(record.path).is_empty() {
                        pcsr.overflow_entries
                            .entry(record.path)
                            .or_default()
                            .push(ordinal);
                        if pcsr.overflow_entries.len() > 4_096 {
                            invalidate = true;
                            break;
                        }
                    } else {
                        invalidate = true;
                        break;
                    }
                }
                if invalidate {
                    index.invalidate_parent_csr();
                }
            }
        }
    }

    fn on_records_removed(&mut self, first_removed: usize) {
        let Self {
            query_index,
            records,
            ..
        } = self;
        if let Some(index) = query_index.get_mut() {
            if let Some(csr) = index.csr.get_mut() {
                if !csr.has_base_mutations && first_removed >= csr.base_records_len {
                    csr.rebuild_overflow(records);
                } else {
                    index.invalidate_csr();
                }
            }
            index.invalidate_ranked();
            index.invalidate_parent_csr();
        }
    }

    fn ensure_query_index(&self) -> &QueryIndex {
        let index = self.query_index.get_or_init(|| {
            QueryIndex::build(
                &self.records,
                &self.names,
                &self.parents,
                &self.extensions,
                &self.raw_paths,
            )
        });
        index.ensure_csr(
            &self.records,
            self.names.slot_len(),
            &self.names,
            &self.parents,
            &self.extensions,
            &self.raw_paths,
        );
        index
    }

    #[inline]
    pub(crate) fn ranked_index(&self) -> std::sync::Arc<RankedIndex> {
        let qi = self.ensure_query_index();
        {
            let guard = qi
                .ranked
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(ranked) = guard.as_ref() {
                return std::sync::Arc::clone(ranked);
            }
        }
        let built = std::sync::Arc::new(RankedIndex::build(self, qi));
        let mut guard = qi
            .ranked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.as_ref() {
            return std::sync::Arc::clone(existing);
        }
        *guard = Some(std::sync::Arc::clone(&built));
        built
    }

    #[inline]
    pub(crate) fn record_name_hot(&self, hot: HotRecord) -> &str {
        if hot.raw_path {
            self.raw_paths
                .get(hot.path)
                .map_or("", |p| split_path(p).1)
        } else {
            self.names.get(hot.name).unwrap_or("")
        }
    }

    #[inline]
    pub(crate) fn record_parent_cow_hot(&self, hot: HotRecord) -> std::borrow::Cow<'_, str> {
        if hot.raw_path {
            std::borrow::Cow::Borrowed(
                self.raw_paths
                    .get(hot.path)
                    .map_or("", |p| split_path(p).0),
            )
        } else {
            self.parents
                .parent_ref(hot.path)
                .map_or(std::borrow::Cow::Borrowed(""), |p| p.to_cow())
        }
    }

    #[inline]
    pub(crate) fn record_parent_meta_hot(&self, hot: HotRecord) -> (usize, bool) {
        if !hot.raw_path {
            self.parents.meta(hot.path).unwrap_or((0, false))
        } else {
            let parent = self
                .raw_paths
                .get(hot.path)
                .map_or("", |p| split_path(p).0);
            (parent_depth(parent), is_parent_hidden(parent.as_bytes()))
        }
    }

    #[inline]
    pub(crate) fn query_index(&self) -> &QueryIndex {
        self.ensure_query_index()
    }

    #[inline]
    pub(crate) fn name_text(&self, name_id: u32) -> Option<&str> {
        self.names.get(name_id)
    }

    /// 在后台线程预热查询侧索引，避免用户第一次按键为构建 CSR/签名/`RankedIndex` 付费。
    pub fn warm_query_index(&self) {
        let _ = self.ensure_query_index();
        let _ = self.ranked_index();
    }

    #[doc(hidden)]
    pub fn debug_ranked_identity(&self) -> usize {
        std::sync::Arc::as_ptr(&self.ranked_index()) as usize
    }

    #[inline]
    pub(crate) fn name_entry(&self, name_id: u32) -> Option<(&str, Option<&str>)> {
        let name = self.names.get(name_id)?;
        let folded = if name.is_ascii() {
            None
        } else {
            self.ensure_query_index()
                .folded_non_ascii
                .get(&name_id)
                .map(|text| text.as_ref())
        };
        Some((name, folded))
    }

    #[inline]
    pub(crate) fn parent_csr(&self) -> &ParentCsr {
        self.ensure_query_index()
            .ensure_parent_csr(&self.records, &self.parents)
    }

    #[inline]
    pub(crate) fn parent_csr_if_ready(&self) -> Option<&ParentCsr> {
        self.query_index
            .get()
            .and_then(|qi| qi.parent_csr.get())
    }

    #[inline]
    pub(crate) fn parent_into(&self, parent_id: u32, output: &mut String) -> bool {
        self.parents.format_into(parent_id, output)
    }

    #[inline]
    pub(crate) fn parent_slot_len(&self) -> usize {
        self.parents.slot_len()
    }

    #[inline]
    pub(crate) fn parent_ref_count(&self, parent_id: u32) -> usize {
        self.parents.ref_count(parent_id)
    }

    pub fn push(&mut self, entry: FileEntry) -> Result<(), IndexError> {
        let record = self.acquire(&entry)?;
        let base_ordinal = self.records.len();
        self.records.push(record);
        self.on_records_appended(base_ordinal, std::slice::from_ref(&record));
        Ok(())
    }

    /// 流式借用写入单条记录，复用同目录 InternHints 避免构建中间 FileEntry 堆分配与重复父目录哈希查找。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_borrowed_with_hints(
        &mut self,
        name: &str,
        path: &str,
        is_dir: bool,
        size: u64,
        modified: u64,
        created_at: u64,
        extension: &str,
        hints: &mut InternHints,
    ) -> Result<(), IndexError> {
        let entry = BorrowedFileEntry {
            name,
            path,
            is_dir,
            size,
            modified,
            created_at,
            extension,
        };
        let record = self.acquire_borrowed_with_hints(&entry, hints)?;
        let base_ordinal = self.records.len();
        self.records.push(record);
        self.on_records_appended(base_ordinal, std::slice::from_ref(&record));
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.records.len().saturating_sub(self.tombstone_count)
    }

    fn record_view(&self, record: &CompactRecord) -> Option<EntryView<'_>> {
        if record.is_tombstone() {
            return None;
        }
        let (parent, raw_path) = if record.raw_path {
            let raw = self.raw_paths.get(record.path)?;
            (ParentRef::Slice(""), Some(raw))
        } else {
            (self.parents.parent_ref(record.path)?, None)
        };
        Some(EntryView {
            name: self.names.get(record.name)?,
            parent,
            raw_path,
            extension: self.extensions.get(record.extension)?,
            is_dir: record.is_dir,
            size: record.size,
            modified: record.modified,
            created_at: record.created_at,
        })
    }

    pub fn view(&self, id: EntryId) -> Option<EntryView<'_>> {
        self.record_view(self.records.get(id.0)?)
    }

    pub fn iter(&self) -> impl Iterator<Item = (EntryId, EntryView<'_>)> {
        self.records
            .iter()
            .enumerate()
            .filter_map(|(ordinal, record)| {
                self.record_view(record)
                    .map(|view| (EntryId(ordinal), view))
            })
    }

    #[cfg(test)]
    pub fn records(&self) -> &[CompactRecord] {
        &self.records
    }

    /// O(1) 获取记录父目录的 `(depth, is_hidden)` 排序元数据：
    /// 池化记录直接读取目录树节点内置字节标记，原始路径或未命中槽位安全回退现场计算。
    #[cfg(test)]
    #[inline]
    pub(crate) fn record_parent_meta(
        &self,
        record: &CompactRecord,
        _query_index: &QueryIndex,
    ) -> (usize, bool) {
        record_parent_meta_fast(record, &self.parents, &self.raw_paths)
    }

    /// 查找扩展名在池中的槽位编号。
    /// 纯 ASCII 走哈希槽直查；非 ASCII 若字面未命中，则按 Unicode NFC 与大小写折叠回退匹配（如 `.café` 命中 NFD 槽位）。
    pub fn extension_id(&self, ext: &str) -> Option<u32> {
        if let Some(id) = self.extensions.find(ext) {
            return Some(id);
        }
        if ext.is_ascii() {
            return None;
        }
        let target = crate::cjk::fold_cow(ext);
        self.extensions
            .find_matching(|slot| !slot.is_ascii() && crate::cjk::fold_cow(slot) == target)
    }

    /// 评估扩展名池中的每个槽位是否满足谓词条件，产出与池容量等长的布尔位图。
    pub fn evaluate_extensions(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        self.extensions.matching_ids(predicate)
    }

    pub(crate) fn evaluate_parents_dfs<T: Copy>(
        &self,
        default: T,
        eval: impl FnMut(&str) -> (T, bool),
    ) -> Vec<T> {
        self.parents.eval_dfs(default, eval)
    }

    pub(crate) fn collect_subtree_parent_mask(&self, patterns: &[&str]) -> Vec<bool> {
        let tree = &self.parents;
        let dfs = tree.dfs_index();
        let mut mask = vec![false; tree.slot_len()];
        for &pat in patterns {
            for range in tree.find_subtree_ranges_folded(pat) {
                for &dir_id in &dfs.dfs_order[range.dfs_start as usize..range.dfs_end as usize] {
                    mask[dir_id as usize] = true;
                }
            }
        }
        mask
    }

    pub(crate) fn for_each_subtree_parent_folded(
        &self,
        folded_pattern: &str,
        mut visit: impl FnMut(u32, bool),
    ) {
        let tree = &self.parents;
        let dfs = tree.dfs_index();
        for range in tree.find_subtree_ranges_folded(folded_pattern) {
            for idx in range.dfs_start..range.dfs_end {
                let pid = dfs.dfs_order[idx as usize];
                let is_direct = idx == range.dfs_start && range.root_is_direct;
                visit(pid, is_direct);
            }
        }
    }

    pub(crate) fn dfs_subtree_chunks(&self, max_chunk: usize) -> Vec<(usize, usize)> {
        self.parents.dfs_subtree_chunks(max_chunk)
    }

    pub(crate) fn eval_dfs_collect_chunk<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        hits: &mut Vec<(u32, T)>,
    ) {
        let dfs = self.parents.dfs_index();
        self.parents
            .eval_dfs_collect(dfs, start_dfs, end_dfs, keep, eval, hits);
    }

    /// 评估名字池中的每个槽位是否满足谓词条件，产出与名字池等长的布尔位图。
    pub(crate) fn evaluate_name_mask(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        self.names.matching_ids(predicate)
    }

    /// 评估原始路径池中的每个槽位是否满足谓词条件，产出与原始路径池等长的布尔位图。
    pub(crate) fn evaluate_raw_path_mask(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        self.raw_paths.matching_ids(predicate)
    }

    pub fn remove_matching(&mut self, predicate: impl FnMut(EntryView<'_>) -> bool) -> usize {
        let (removed, first_removed) = self.remove_without_refresh(predicate);
        if let Some(first_removed) = first_removed {
            self.on_records_removed(first_removed);
        }
        removed
    }

    /// 按精确路径集合 O(1) 查表删除记录，避免对百万记录逐条执行 `paths.iter().any(...)`。
    pub fn remove_exact_paths(&mut self, paths: &HashSet<String>) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let mut exact_parents: Vec<bool> = Vec::new();
        let mut exact_ids: HashSet<(u32, u32)> = HashSet::with_capacity(paths.len());
        for path in paths {
            let (parent, name) = split_path(path);
            if !name.is_empty() {
                if let (Some(pid), Some(nid)) = (self.parents.find(parent), self.names.find(name)) {
                    let p_idx = pid as usize;
                    if p_idx >= exact_parents.len() {
                        exact_parents.resize(p_idx + 1, false);
                    }
                    exact_parents[p_idx] = true;
                    exact_ids.insert((pid, nid));
                }
            }
        }
        let raw_matches = if self.raw_paths.len() > 0 {
            self.raw_paths.matching_ids(|raw| paths.contains(raw))
        } else {
            Vec::new()
        };
        if exact_ids.is_empty() && !raw_matches.iter().any(|&matched| matched) {
            return 0;
        }
        if self.records.len() > TOMBSTONE_DEFER_MIN_RECORDS
            && self.raw_paths.len() == 0
            && self
                .query_index
                .get()
                .and_then(|qi| qi.csr.get())
                .is_some()
        {
            let mut matched_ordinals = Vec::new();
            if let Some(csr) = self.query_index.get().and_then(|qi| qi.csr.get()) {
                for &(pid, nid) in &exact_ids {
                    for &ord in csr.entries(nid) {
                        if let Some(rec) = self.records.get(ord as usize) {
                            if !rec.is_tombstone() && !rec.raw_path && rec.path == pid {
                                matched_ordinals.push(ord as usize);
                            }
                        }
                    }
                }
            }
            matched_ordinals.sort_unstable();
            matched_ordinals.dedup();
            let removed = matched_ordinals.len();
            for ord in matched_ordinals {
                self.tombstone_ordinal(ord);
            }
            self.maybe_compact_tombstones();
            return removed;
        }
        let (removed, first_removed) = self.remove_records_matching(|_, record| {
            if record.raw_path {
                marked(&raw_matches, record.path)
            } else {
                marked(&exact_parents, record.path) && exact_ids.contains(&(record.path, record.name))
            }
        });
        if let Some(first_removed) = first_removed {
            self.on_records_removed(first_removed);
        }
        removed
    }

    fn remove_without_refresh(
        &mut self,
        mut predicate: impl FnMut(EntryView<'_>) -> bool,
    ) -> (usize, Option<usize>) {
        self.remove_records_matching(|index, record| {
            index.record_view(record).is_some_and(&mut predicate)
        })
    }

    fn remove_records_matching(
        &mut self,
        mut predicate: impl FnMut(&Self, &CompactRecord) -> bool,
    ) -> (usize, Option<usize>) {
        let mut retained = 0;
        let mut removed = 0;
        let mut first_removed = None;
        let count = self.records.len();
        for ordinal in 0..count {
            let record = self.records[ordinal];
            if record.is_tombstone() {
                self.tombstone_count -= 1;
                if first_removed.is_none() {
                    first_removed = Some(ordinal);
                }
                continue;
            }
            if predicate(self, &record) {
                if first_removed.is_none() {
                    first_removed = Some(ordinal);
                }
                removed += 1;
                self.release(record);
            } else {
                self.records[retained] = record;
                retained += 1;
            }
        }
        self.records.truncate(retained);
        (removed, first_removed)
    }

    pub fn add_entries(&mut self, entries: Vec<FileEntry>) -> Result<(), IndexError> {
        let mut staged = Vec::with_capacity(entries.len());
        self.records.reserve_exact(entries.len());
        for entry in entries {
            match self.acquire(&entry) {
                Ok(record) => staged.push(record),
                Err(error) => {
                    self.release_all(staged);
                    return Err(error);
                }
            }
        }
        let base_ordinal = self.records.len();
        self.on_records_appended(base_ordinal, &staged);
        self.records.extend(staged);
        Ok(())
    }

    pub fn upsert_batch(
        &mut self,
        entries: Vec<FileEntry>,
        predicate: impl FnMut(EntryView<'_>) -> bool,
    ) -> Result<usize, IndexError> {
        let mut staged = Vec::with_capacity(entries.len());
        for entry in entries {
            match self.acquire(&entry) {
                Ok(record) => staged.push(record),
                Err(error) => {
                    self.release_all(staged);
                    return Err(error);
                }
            }
        }
        let (removed, first_removed) = self.remove_without_refresh(predicate);
        if let Some(first_removed) = first_removed {
            self.on_records_removed(first_removed);
        }
        let base_ordinal = self.records.len();
        self.on_records_appended(base_ordinal, &staged);
        self.records.reserve_exact(staged.len());
        self.records.extend(staged);
        Ok(removed)
    }

    pub fn rename_prefix(&mut self, old: &str, new: &str) -> Result<usize, IndexError> {
        let prefix = format!("{old}/");
        let (old_parent, old_name) = split_path(old);
        let affected = self
            .parents
            .matching_ids(|parent| parent.starts_with(&prefix) || parent == old_parent);
        let raw_affected = self
            .raw_paths
            .matching_ids(|path| path == old || path.starts_with(&prefix));
        let mut staged = Vec::new();
        for ordinal in 0..self.records.len() {
            let record = self.records[ordinal];
            if record.is_tombstone() {
                continue;
            }
            if record.raw_path {
                if !raw_affected[record.path as usize] {
                    continue;
                }
            } else {
                if !affected[record.path as usize] {
                    continue;
                }
                let parent_is_old = self
                    .parents
                    .parent_ref(record.path)
                    .is_some_and(|p| p.equals_bytes(old_parent.as_bytes()));
                if parent_is_old && self.names.get(record.name) != Some(old_name) {
                    continue;
                }
            }
            let view = self.view(EntryId(ordinal)).unwrap();
            if !view.path_equals(old) && !view.path_starts_with(&prefix) {
                continue;
            }
            let mut entry = view.materialize();
            rewrite_rename(&mut entry, old, new, &prefix);
            match self.acquire(&entry) {
                Ok(record) => staged.push((ordinal, record)),
                Err(error) => {
                    self.release_all(staged.into_iter().map(|(_, record)| record));
                    return Err(error);
                }
            }
        }
        let count = staged.len();
        let defer_ranked = self.records.len() > TOMBSTONE_DEFER_MIN_RECORDS;
        for (ordinal, record) in staged {
            let previous = std::mem::replace(&mut self.records[ordinal], record);
            let parent_or_raw_changed =
                previous.raw_path != record.raw_path || previous.path != record.path;
            let meta_changed = previous.is_dir != record.is_dir || parent_or_raw_changed;
            if let Some(index) = self.query_index.get_mut() {
                let mut need_invalidate_csr = false;
                if let Some(csr) = index.csr.get_mut() {
                    if previous.name != record.name {
                        csr.replace_record_name(ordinal as u32, previous.name, record.name);
                        need_invalidate_csr = csr.overflow_entries.len() > 8192;
                    } else if meta_changed {
                        csr.mark_bucket_unsorted(record.name, ordinal as u32);
                        need_invalidate_csr = csr.overflow_entries.len() > 8192;
                    }
                }
                if need_invalidate_csr {
                    index.invalidate_csr();
                }
                if defer_ranked && index.has_ranked() {
                    index.mark_overlay_name(previous.name);
                    index.mark_overlay_name(record.name);
                    if index.overlay_names.len() > OVERLAY_COMPACT_LIMIT {
                        index.invalidate_ranked();
                    }
                } else {
                    index.invalidate_ranked();
                }
            }
            self.release_with_policy(previous, defer_ranked);
            let parent_changed =
                !record.raw_path && (previous.raw_path || previous.path != record.path);
            if previous.name != record.name || parent_changed || parent_or_raw_changed {
                let Self {
                    query_index,
                    names,
                    ..
                } = self;
                if let Some(index) = query_index.get_mut() {
                    if previous.name != record.name {
                        index.register_records(std::slice::from_ref(&record), names);
                    }
                    if parent_or_raw_changed {
                        index.invalidate_parent_csr();
                    }
                }
            }
        }
        Ok(count)
    }

    /// 将属于 `old_root` 挂载域的所有条目原子重锚定至 `new_root`。
    ///
    /// 步骤包括：
    /// 1. 规范化路径并构建带尾随斜杠的目录边界前缀；
    /// 2. 重映射 `parents` 与 `raw_paths` 字符串池并重建哈希表与冲突链；
    /// 3. 若已构建 `QueryIndex`，原地刷新 `parent_meta` 并增量更新挂载根条目的名称与 CSR，保留全部签名免全量重建；
    /// 4. 若在极罕见碰撞场景下无法原地完成，无损回退至全量物化重构，确保 100% 满足校验不变量。
    pub fn rebase_mount_root(&mut self, old_root: &str, new_root: &str) -> Result<usize, IndexError> {
        let old_clean = old_root.trim_end_matches('/');
        let new_clean = new_root.trim_end_matches('/');
        if old_clean == new_clean {
            return Ok(0);
        }

        let res = self.rebase_in_place(old_clean, new_clean);
        if let Ok(count) = res {
            if self.validate().is_ok() {
                return Ok(count);
            }
        }

        self.rebase_fallback(old_clean, new_clean)
    }

    fn rebase_in_place(&mut self, old_clean: &str, new_clean: &str) -> Result<usize, IndexError> {
        self.compact_tombstones();
        let case_insensitive = cfg!(target_os = "macos");
        let old_prefix = format!("{old_clean}/");
        let new_prefix = format!("{new_clean}/");

        // 先处理体量极小的 raw_paths 再处理 parents，降低碰撞回退时的部分变更概率
        let raw_remapped = self
            .raw_paths
            .remap_prefix(old_clean, new_clean, case_insensitive)?;
        let parents_remapped = self
            .parents
            .remap_prefix(&old_prefix, &new_prefix, case_insensitive)?;

        // 保留已预热的 QueryIndex（签名/CSR/折叠表）；深度与隐藏标记已内置于 DirNode 并随 rebase_prefix 原地重算
        if parents_remapped > 0 || raw_remapped > 0 {
            if let Some(index) = self.query_index.get_mut() {
                index.invalidate_csr();
                index.invalidate_ranked();
                index.invalidate_parent_csr();
            }
        }

        let (old_parent, old_leaf) = split_path(old_clean);
        let (new_parent, new_leaf) = split_path(new_clean);

        let is_match = |a: &str, b: &str| {
            if case_insensitive {
                a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
            } else {
                a == b
            }
        };

        let parent_is_new_subtree = self
            .parents
            .matching_ids(|parent| parent.starts_with(&new_prefix));
        let raw_is_new = if self.raw_paths.len() > 0 {
            self.raw_paths
                .matching_ids(|raw| raw == new_clean || raw.starts_with(&new_prefix))
        } else {
            Vec::new()
        };
        let old_parent_ids = self
            .parents
            .matching_ids(|parent| is_match(parent, old_parent));
        let old_name_ids = self.names.matching_ids(|name| is_match(name, old_leaf));
        let has_root_candidate =
            old_parent_ids.iter().any(|&matched| matched) && old_name_ids.iter().any(|&matched| matched);
        let existing_new_parent_id = self.parents.find(new_parent);
        let existing_new_name_id = self.names.find(new_leaf);

        let mut count = 0usize;
        for ord in 0..self.records.len() {
            let mut record = self.records[ord];
            if record.raw_path {
                if marked(&raw_is_new, record.path) {
                    count += 1;
                }
                continue;
            }

            if has_root_candidate
                && marked(&old_parent_ids, record.path)
                && marked(&old_name_ids, record.name)
            {
                let prev_name = record.name;
                let prev_parent = record.path;
                let name_changed = old_leaf != new_leaf;
                let parent_changed = old_parent != new_parent;
                if name_changed {
                    let new_name = self.names.intern(new_leaf)?;
                    record.name = new_name;
                    self.records[ord].name = new_name;
                    if let Some(index) = self.query_index.get_mut() {
                        if let Some(csr) = index.csr.get_mut() {
                            csr.replace_record_name(ord as u32, prev_name, new_name);
                        }
                    }
                    self.names.release(prev_name);
                    if self.names.ref_count(prev_name) == 0 {
                        if let Some(index) = self.query_index.get_mut() {
                            index.clear_name(prev_name);
                        }
                    }
                }
                if parent_changed {
                    let new_p = self.parents.intern(new_parent)?;
                    record.path = new_p;
                    self.records[ord].path = new_p;
                    self.parents.release(prev_parent);
                }
                if name_changed || parent_changed {
                    let Self {
                        query_index,
                        names,
                        ..
                    } = self;
                    if let Some(index) = query_index.get_mut() {
                        if name_changed {
                            index.register_records(std::slice::from_ref(&record), names);
                        }
                        if parent_changed {
                            index.invalidate_csr();
                            index.invalidate_parent_csr();
                        }
                        index.invalidate_ranked();
                    }
                }
                if self
                    .parents
                    .parent_ref(record.path)
                    .is_some_and(|p| p.equals_bytes(new_parent.as_bytes()))
                    && self.names.get(record.name) == Some(new_leaf)
                {
                    count += 1;
                }
                continue;
            }

            if marked(&parent_is_new_subtree, record.path)
                || (existing_new_parent_id == Some(record.path)
                    && existing_new_name_id == Some(record.name))
            {
                count += 1;
            }
        }

        Ok(count)
    }

    fn rebase_fallback(&mut self, old_clean: &str, new_clean: &str) -> Result<usize, IndexError> {
        let old_prefix = format!("{old_clean}/");
        let new_prefix = format!("{new_clean}/");
        let mut entries = Vec::with_capacity(self.records.len());
        let old_path = std::path::Path::new(old_clean);
        let old_comps: Vec<String> = old_path
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        for (_id, view) in self.iter() {
            let mut entry = view.materialize();
            let entry_path = std::path::Path::new(&entry.path);
            if view.path_equals(old_clean)
                || (cfg!(target_os = "macos")
                    && (entry.path.eq_ignore_ascii_case(old_clean)
                        || entry_path
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                            .eq(old_comps.iter().cloned())))
            {
                entry.path = new_clean.to_string();
                if let Some(name) = std::path::Path::new(new_clean).file_name() {
                    entry.name = name.to_string_lossy().into_owned();
                }
            } else if let Some(suffix) = entry.path.strip_prefix(&old_prefix) {
                entry.path = format!("{new_clean}/{suffix}");
            } else if cfg!(target_os = "macos")
                && entry
                    .path
                    .as_bytes()
                    .get(..old_prefix.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(old_prefix.as_bytes()))
            {
                // 字节前缀已与有效 UTF-8 串 old_prefix 按 ASCII 忽略大小写完全匹配，
                // 因此 old_prefix.len() 必然落在 UTF-8 字符边界上，不会触发切片越界 panic。
                let suffix = &entry.path[old_prefix.len()..];
                entry.path = format!("{new_clean}/{suffix}");
            } else if cfg!(target_os = "macos") {
                let entry_comps: Vec<_> = entry_path.components().collect();
                if entry_comps.len() > old_comps.len()
                    && entry_comps
                        .iter()
                        .take(old_comps.len())
                        .zip(old_comps.iter())
                        .all(|(c, target)| c.as_os_str().to_string_lossy().to_lowercase() == *target)
                {
                    let mut rebuilt = std::path::PathBuf::from(new_clean);
                    for comp in entry_comps.into_iter().skip(old_comps.len()) {
                        rebuilt.push(comp.as_os_str());
                    }
                    entry.path = rebuilt.to_string_lossy().into_owned();
                }
            }
            entries.push(entry);
        }
        *self = Self::from_entries(entries)?;

        let mut count = 0;
        for ord in 0..self.records.len() {
            let view = self.view(EntryId(ord)).ok_or(IndexError::InvalidReference)?;
            if view.path_equals(new_clean) || view.path_starts_with(&new_prefix) {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Bitmasks over the parent and raw-path pools marking every entry a batch
    /// of `paths` can touch: each path itself, or anything below it.
    ///
    /// Records reach the pools by reference, so the loops that walk the record
    /// list pay one array read each instead of one comparison per record per
    /// path. The saving tracks how far the pools deduplicate — on a tree where
    /// every file sits in a directory of its own the pools are as long as the
    /// record list, and the walk is no cheaper than comparing directly.
    ///
    /// An empty `paths` yields empty masks, which `marked` reads as "nothing is
    /// touched": walking both pools to build all-false masks would cost more
    /// than the loop the masks exist to speed up.
    fn affected_masks(&self, paths: &[&str]) -> (Vec<bool>, Vec<bool>) {
        if paths.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let prefixes: Vec<String> = paths.iter().map(|path| format!("{path}/")).collect();
        let mut names: HashSet<&str> = HashSet::with_capacity(2 * paths.len());
        let mut exact_parents: HashSet<&str> = HashSet::with_capacity(paths.len());
        for &path in paths {
            names.insert(path);
            exact_parents.insert(split_path(path).0);
        }
        names.extend(prefixes.iter().map(String::as_str));
        let parents = self
            .parents
            .matching_ids(|parent| exact_parents.contains(parent) || touches_path(parent, &names));
        let raw = self
            .raw_paths
            .matching_ids(|path| touches_path(path, &names));
        (parents, raw)
    }

    /// 将一组待删除或待排除的路径预编译为 O(1) 查表结构：
    /// - `subtree_parents` 仅标记严格位于某路径子树下（`parent.starts_with("{path}/")`）的父目录；
    /// - `exact_ids` 将单路径精确匹配预解析为 `(parent_id, name_id)` 整数对，消除同目录存活文件的字符串比对。
    fn compile_path_matcher(&self, paths: &[String]) -> CompiledPathMatcher {
        if paths.is_empty() {
            return CompiledPathMatcher::new_empty();
        }
        let prefixes: Vec<String> = paths.iter().map(|path| format!("{path}/")).collect();
        let any_trailing_slash = paths.iter().any(|path| path.ends_with('/'));
        let mut subtree_parents = Vec::new();
        let mut fast_subtree_pids: Option<Vec<u32>> = None;

        if !any_trailing_slash
            && self.raw_paths.len() == 0
            && paths.len() <= 64
            && paths.iter().all(|p| !p.is_empty() && p.starts_with('/') && !p.contains("//"))
        {
            let mut pids = Vec::new();
            for prefix in &prefixes {
                pids.extend(self.parents.find_exact_subtree_pids(prefix));
            }
            if pids.len() > 1 {
                pids.sort_unstable();
                pids.dedup();
            }
            fast_subtree_pids = Some(pids);
        }
        if fast_subtree_pids.is_none() {
            let prefix_set: HashSet<&str> = prefixes.iter().map(String::as_str).collect();
            let scanned = self.parents.matching_ids(|parent| {
                if any_trailing_slash {
                    prefixes.iter().any(|prefix| parent.starts_with(prefix))
                } else {
                    touches_path(parent, &prefix_set)
                }
            });
            if scanned.iter().any(|&matched| matched) {
                subtree_parents = scanned;
            }
        }

        let mut exact_parents: Vec<bool> = Vec::new();
        let mut exact_ids: HashSet<(u32, u32)> = HashSet::with_capacity(paths.len());
        for path in paths {
            let (parent, name) = split_path(path);
            if !name.is_empty() {
                if let (Some(pid), Some(nid)) = (self.parents.find(parent), self.names.find(name)) {
                    let p_idx = pid as usize;
                    if p_idx >= exact_parents.len() {
                        exact_parents.resize(p_idx + 1, false);
                    }
                    exact_parents[p_idx] = true;
                    exact_ids.insert((pid, nid));
                }
            }
        }

        let raw_matches = if self.raw_paths.len() > 0 {
            let prefix_set: HashSet<&str> = prefixes.iter().map(String::as_str).collect();
            let exact_set: HashSet<&str> = paths.iter().map(String::as_str).collect();
            self.raw_paths.matching_ids(|raw| {
                exact_set.contains(raw)
                    || if any_trailing_slash {
                        prefixes.iter().any(|prefix| raw.starts_with(prefix))
                    } else {
                        touches_path(raw, &prefix_set)
                    }
            })
        } else {
            Vec::new()
        };
        let has_raw = raw_matches.iter().any(|&matched| matched);

        CompiledPathMatcher {
            subtree_parents,
            fast_subtree_pids,
            exact_parents,
            exact_ids,
            raw_matches: if has_raw { raw_matches } else { Vec::new() },
        }
    }

    pub fn apply_event_batch(
        &mut self,
        renames: &[(String, String)],
        excluded: &[String],
        removes: &[String],
        creates: Vec<FileEntry>,
    ) -> Result<(usize, usize), IndexError> {
        let mut replacements = Vec::new();
        let rename_prefixes: Vec<_> = renames.iter().map(|(old, _)| format!("{old}/")).collect();
        if !renames.is_empty() {
            let csr_ready = self
                .query_index
                .get()
                .and_then(|qi| qi.csr.get())
                .is_some();
            let pcsr_ready = self
                .query_index
                .get()
                .and_then(|qi| qi.parent_csr.get())
                .is_some();

            // 大索引且只有精确单条目重命名（无子树父目录、无 raw_path）时，直取 CSR 桶内候选，免去全表遍历。
            let mut targeted_rename_ordinals: Option<Vec<usize>> = None;
            if self.records.len() > TOMBSTONE_DEFER_MIN_RECORDS
                && self.raw_paths.len() == 0
                && renames.len() <= 16
                && csr_ready
                && rename_prefixes
                    .iter()
                    .all(|p| !p.is_empty() && p.starts_with('/') && !p.contains("//"))
                && renames.iter().all(|(o, _)| !o.ends_with('/'))
            {
                let _ = pcsr_ready;
                let has_any_subtree = rename_prefixes
                    .iter()
                    .any(|prefix| self.parents.find_live_node(prefix).is_some());
                if !has_any_subtree {
                    let csr = self
                        .query_index
                        .get()
                        .and_then(|qi| qi.csr.get())
                        .expect("checked csr_ready");
                    let mut cands = Vec::new();
                    for (old, _) in renames {
                        let (old_parent, old_name) = split_path(old);
                        if let (Some(pid), Some(nid)) =
                            (self.parents.find(old_parent), self.names.find(old_name))
                        {
                            for &ord in csr.entries(nid) {
                                if let Some(rec) = self.records.get(ord as usize) {
                                    if !rec.is_tombstone() && !rec.raw_path && rec.path == pid {
                                        cands.push(ord as usize);
                                    }
                                }
                            }
                        }
                    }
                    cands.sort_unstable();
                    cands.dedup();
                    targeted_rename_ordinals = Some(cands);
                }
            }

            let mut rename_hints = InternHints::default();
            if let Some(cands) = targeted_rename_ordinals {
                for ordinal in cands {
                    let Some(view) = self.view(EntryId(ordinal)) else {
                        continue;
                    };
                    let mut changed = None;
                    for ((old, new), prefix) in renames.iter().zip(&rename_prefixes) {
                        let mut entry = match changed.take() {
                            Some(entry) => entry,
                            None if view.path_equals(old) || view.path_starts_with(prefix) => {
                                view.materialize()
                            }
                            None => continue,
                        };
                        rewrite_rename(&mut entry, old, new, prefix);
                        changed = Some(entry);
                    }
                    if let Some(entry) = changed {
                        match self.acquire_borrowed_with_hints(
                            &BorrowedFileEntry::from(&entry),
                            &mut rename_hints,
                        ) {
                            Ok(record) => replacements.push((ordinal, record)),
                            Err(error) => {
                                self.release_all(replacements.into_iter().map(|(_, record)| record));
                                return Err(error);
                            }
                        }
                    }
                }
            } else {
                let old_paths: Vec<&str> = renames.iter().map(|(old, _)| old.as_str()).collect();
                let (affected_parents, affected_raw_paths) = self.affected_masks(&old_paths);
                for ordinal in 0..self.records.len() {
                    let record = self.records[ordinal];
                    if record.is_tombstone() {
                        continue;
                    }
                    let affected = if record.raw_path {
                        marked(&affected_raw_paths, record.path)
                    } else {
                        marked(&affected_parents, record.path)
                    };
                    if !affected {
                        continue;
                    }
                    let view = self.view(EntryId(ordinal)).unwrap();
                    let mut changed = None;
                    for ((old, new), prefix) in renames.iter().zip(&rename_prefixes) {
                        let mut entry = match changed.take() {
                            Some(entry) => entry,
                            None if view.path_equals(old) || view.path_starts_with(prefix) => {
                                view.materialize()
                            }
                            None => continue,
                        };
                        rewrite_rename(&mut entry, old, new, prefix);
                        changed = Some(entry);
                    }
                    if let Some(entry) = changed {
                        match self.acquire_borrowed_with_hints(
                            &BorrowedFileEntry::from(&entry),
                            &mut rename_hints,
                        ) {
                            Ok(record) => replacements.push((ordinal, record)),
                            Err(error) => {
                                self.release_all(replacements.into_iter().map(|(_, record)| record));
                                return Err(error);
                            }
                        }
                    }
                }
            }
        }
        let mut additions = Vec::with_capacity(creates.len());
        let mut create_hints = InternHints::default();
        for entry in &creates {
            match self.acquire_borrowed_with_hints(
                &BorrowedFileEntry::from(entry),
                &mut create_hints,
            ) {
                Ok(record) => additions.push(record),
                Err(error) => {
                    self.release_all(replacements.into_iter().map(|(_, record)| record));
                    self.release_all(additions);
                    return Err(error);
                }
            }
        }
        let defer_ranked_renames = self.records.len() > TOMBSTONE_DEFER_MIN_RECORDS;
        for (ordinal, replacement) in replacements {
            let previous = std::mem::replace(&mut self.records[ordinal], replacement);
            let parent_or_raw_changed =
                previous.raw_path != replacement.raw_path || previous.path != replacement.path;
            let meta_changed = previous.is_dir != replacement.is_dir || parent_or_raw_changed;
            if let Some(index) = self.query_index.get_mut() {
                let mut need_invalidate_csr = false;
                if let Some(csr) = index.csr.get_mut() {
                    if previous.name != replacement.name {
                        csr.replace_record_name(ordinal as u32, previous.name, replacement.name);
                        need_invalidate_csr = csr.overflow_entries.len() > 8192;
                    } else if meta_changed {
                        csr.mark_bucket_unsorted(replacement.name, ordinal as u32);
                        need_invalidate_csr = csr.overflow_entries.len() > 8192;
                    }
                }
                if need_invalidate_csr {
                    index.invalidate_csr();
                }
                if defer_ranked_renames && index.has_ranked() {
                    index.mark_overlay_name(previous.name);
                    index.mark_overlay_name(replacement.name);
                    if index.overlay_names.len() > OVERLAY_COMPACT_LIMIT {
                        index.invalidate_ranked();
                    }
                } else {
                    index.invalidate_ranked();
                }
            }
            self.release_with_policy(previous, defer_ranked_renames);
            let parent_changed = !replacement.raw_path
                && (previous.raw_path || previous.path != replacement.path);
            if previous.name != replacement.name || parent_changed || parent_or_raw_changed {
                let Self {
                    query_index,
                    names,
                    ..
                } = self;
                if let Some(index) = query_index.get_mut() {
                    if previous.name != replacement.name {
                        index.register_records(std::slice::from_ref(&replacement), names);
                    }
                    if parent_or_raw_changed {
                        index.invalidate_parent_csr();
                    }
                }
            }
        }

        // 统计本批次 additions 对每个 parent 槽位的引用数；只有当池中总引用数大于本批次引用数时，
        // 说明旧记录列表 `self.records` 中才可能存在使用该 parent 的条目。
        let mut batch_parent_counts: Vec<u32> = Vec::new();
        for record in &additions {
            if !record.raw_path {
                let p_idx = record.path as usize;
                if p_idx >= batch_parent_counts.len() {
                    batch_parent_counts.resize(p_idx + 1, 0);
                }
                batch_parent_counts[p_idx] += 1;
            }
        }
        let mut upsert_parents: Vec<bool> = Vec::new();
        let mut upsert_ids: HashSet<(u32, u32)> = HashSet::new();
        for record in &additions {
            if !record.raw_path {
                let p_idx = record.path as usize;
                let parent_in_existing =
                    self.parents.ref_count(record.path) > batch_parent_counts[p_idx] as usize;
                let name_in_existing = self.names.ref_count(record.name) > 1;
                if parent_in_existing && name_in_existing {
                    if p_idx >= upsert_parents.len() {
                        upsert_parents.resize(p_idx + 1, false);
                    }
                    upsert_parents[p_idx] = true;
                    upsert_ids.insert((record.path, record.name));
                }
            } else if let Some(raw) = self.raw_paths.get(record.path) {
                // 原始路径新增若与既有池化记录同路径，直接预解析为 (parent_id, name_id) 并入 O(1) 查表
                let (parent, name) = split_path(raw);
                if !name.is_empty() {
                    if let (Some(pid), Some(nid)) =
                        (self.parents.find(parent), self.names.find(name))
                    {
                        let p_idx = pid as usize;
                        if p_idx >= upsert_parents.len() {
                            upsert_parents.resize(p_idx + 1, false);
                        }
                        upsert_parents[p_idx] = true;
                        upsert_ids.insert((pid, nid));
                    }
                }
            }
        }

        let raw_upsert_mask = if self.raw_paths.len() > 0 && !additions.is_empty() {
            let mut raw_exact: HashSet<u32> = HashSet::new();
            let mut addition_keys: HashSet<(std::borrow::Cow<'_, str>, &str)> =
                HashSet::with_capacity(additions.len());
            for record in &additions {
                if record.raw_path {
                    raw_exact.insert(record.path);
                    if let Some(raw) = self.raw_paths.get(record.path) {
                        let (p, n) = split_path(raw);
                        addition_keys.insert((std::borrow::Cow::Borrowed(p), n));
                    }
                } else if let (Some(parent), Some(name)) =
                    (self.parents.parent_ref(record.path), self.names.get(record.name))
                {
                    addition_keys.insert((parent.to_cow(), name));
                }
            }
            let mask: Vec<bool> = (0..self.raw_paths.slot_len())
                .map(|slot| {
                    let id = slot as u32;
                    raw_exact.contains(&id)
                        || self.raw_paths.get(id).is_some_and(|raw| {
                            let (p, n) = split_path(raw);
                            addition_keys.contains(&(std::borrow::Cow::Borrowed(p), n))
                        })
                })
                .collect();
            if mask.iter().any(|&matched| matched) {
                mask
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        let excluded_matcher = self.compile_path_matcher(excluded);
        let remove_matcher = self.compile_path_matcher(removes);
        let has_excluded = !excluded_matcher.is_empty();
        let has_removes = !remove_matcher.is_empty();
        let has_upserts = !upsert_ids.is_empty() || !raw_upsert_mask.is_empty();

        // 大索引优先走 O(1) CSR/ParentCsr 墓碑直删与延迟压缩，免去移动数十 MB 记录数组；
        // 小索引仍保持就地紧凑移位，确保轻量变更直接保持密集序号。
        let mut first_removed: Option<usize> = None;
        let mut removed = 0usize;
        if has_excluded || has_removes || has_upserts {
            if self.records.len() > TOMBSTONE_DEFER_MIN_RECORDS {
                let csr_ready = self
                    .query_index
                    .get()
                    .and_then(|qi| qi.csr.get())
                    .is_some();
                let pcsr_ready = self
                    .query_index
                    .get()
                    .and_then(|qi| qi.parent_csr.get())
                    .is_some();
                let raw_needed = !excluded_matcher.raw_matches.is_empty()
                    || !remove_matcher.raw_matches.is_empty()
                    || !raw_upsert_mask.is_empty();
                let can_targeted = csr_ready
                    && (!excluded_matcher.has_subtree() || pcsr_ready)
                    && (!remove_matcher.has_subtree() || pcsr_ready)
                    && (!raw_needed || pcsr_ready);

                if can_targeted {
                    let mut cand_ordinals: Vec<u32> = Vec::new();
                    if let Some(qi) = self.query_index.get() {
                        if let Some(csr) = qi.csr.get() {
                            for &(pid, nid) in excluded_matcher
                                .exact_ids
                                .iter()
                                .chain(&remove_matcher.exact_ids)
                                .chain(&upsert_ids)
                            {
                                for &ord in csr.entries(nid) {
                                    if let Some(rec) = self.records.get(ord as usize) {
                                        if !rec.is_tombstone() && !rec.raw_path && rec.path == pid {
                                            cand_ordinals.push(ord);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(pcsr) = qi.parent_csr.get() {
                            for matcher in [&excluded_matcher, &remove_matcher] {
                                if matcher.has_subtree() {
                                    if let Some(ref pids) = matcher.fast_subtree_pids {
                                        for &pid in pids {
                                            let (base, overflow) = pcsr.parent_slices(pid);
                                            cand_ordinals.extend_from_slice(base);
                                            cand_ordinals.extend_from_slice(overflow);
                                        }
                                    } else {
                                        for (pid, &m) in matcher.subtree_parents.iter().enumerate() {
                                            if m {
                                                let (base, overflow) =
                                                    pcsr.parent_slices(pid as u32);
                                                cand_ordinals.extend_from_slice(base);
                                                cand_ordinals.extend_from_slice(overflow);
                                            }
                                        }
                                    }
                                }
                            }
                            if raw_needed {
                                cand_ordinals.extend_from_slice(&pcsr.raw_path_ordinals);
                            }
                        }
                    }
                    cand_ordinals.sort_unstable();
                    cand_ordinals.dedup();
                    for ord in cand_ordinals {
                        let ord_usize = ord as usize;
                        let Some(&record) = self.records.get(ord_usize) else {
                            continue;
                        };
                        if record.is_tombstone() {
                            continue;
                        }
                        let drop_excluded = has_excluded && excluded_matcher.matches(&record);
                        let drop_removed = !drop_excluded
                            && ((has_upserts
                                && if record.raw_path {
                                    marked(&raw_upsert_mask, record.path)
                                } else {
                                    marked(&upsert_parents, record.path)
                                        && upsert_ids.contains(&(record.path, record.name))
                                })
                                || (has_removes && remove_matcher.matches(&record)));
                        if drop_excluded || drop_removed {
                            if drop_removed {
                                removed += 1;
                            }
                            self.tombstone_ordinal(ord_usize);
                        }
                    }
                } else {
                    let count = self.records.len();
                    for ordinal in 0..count {
                        let record = self.records[ordinal];
                        if record.is_tombstone() {
                            continue;
                        }
                        let drop_excluded = has_excluded && excluded_matcher.matches(&record);
                        let drop_removed = !drop_excluded
                            && ((has_upserts
                                && if record.raw_path {
                                    marked(&raw_upsert_mask, record.path)
                                } else {
                                    marked(&upsert_parents, record.path)
                                        && upsert_ids.contains(&(record.path, record.name))
                                })
                                || (has_removes && remove_matcher.matches(&record)));
                        if drop_excluded || drop_removed {
                            if drop_removed {
                                removed += 1;
                            }
                            self.tombstone_ordinal(ordinal);
                        }
                    }
                }
            } else {
                let mut retained = 0usize;
                let count = self.records.len();
                for ordinal in 0..count {
                    let record = self.records[ordinal];
                    if record.is_tombstone() {
                        self.tombstone_count -= 1;
                        if first_removed.is_none() {
                            first_removed = Some(ordinal);
                        }
                        continue;
                    }
                    let drop_excluded = has_excluded && excluded_matcher.matches(&record);
                    let drop_removed = !drop_excluded
                        && ((has_upserts
                            && if record.raw_path {
                                marked(&raw_upsert_mask, record.path)
                            } else {
                                marked(&upsert_parents, record.path)
                                    && upsert_ids.contains(&(record.path, record.name))
                            })
                            || (has_removes && remove_matcher.matches(&record)));
                    if drop_excluded || drop_removed {
                        if first_removed.is_none() {
                            first_removed = Some(ordinal);
                        }
                        if drop_removed {
                            removed += 1;
                        }
                        self.release(record);
                    } else {
                        self.records[retained] = record;
                        retained += 1;
                    }
                }
                self.records.truncate(retained);
            }
        }

        if let Some(first_removed) = first_removed {
            self.on_records_removed(first_removed);
        }
        let added = additions.len();
        let base_ordinal = self.records.len();
        self.on_records_appended(base_ordinal, &additions);
        self.records.reserve_exact(added);
        self.records.extend(additions);
        self.maybe_compact_tombstones();
        Ok((added, removed))
    }

    /// Retains only records whose full path satisfies `keep(path, is_dir)` and
    /// immediately compacts query indexes.
    pub fn retain_paths(&mut self, mut keep: impl FnMut(&str, bool) -> bool) -> usize {
        if self.records.is_empty() {
            return 0;
        }
        let mut path_buf = String::with_capacity(256);
        let mut first_removed = None;
        let mut removed = 0usize;
        let mut retained = 0usize;
        let count = self.records.len();

        for ordinal in 0..count {
            let record = self.records[ordinal];
            if record.is_tombstone() {
                self.tombstone_count -= 1;
                if first_removed.is_none() {
                    first_removed = Some(ordinal);
                }
                continue;
            }
            let keep_record = if record.raw_path {
                let raw = self.raw_paths.get(record.path).unwrap_or("");
                keep(raw, record.is_dir)
            } else {
                let name = self.names.get(record.name).unwrap_or("");
                path_buf.clear();
                self.parents.format_into(record.path, &mut path_buf);
                path_buf.push_str(name);
                keep(&path_buf, record.is_dir)
            };

            if keep_record {
                self.records[retained] = record;
                retained += 1;
            } else {
                if first_removed.is_none() {
                    first_removed = Some(ordinal);
                }
                removed += 1;
                self.release(record);
            }
        }
        self.records.truncate(retained);
        if let Some(first_removed) = first_removed {
            self.on_records_removed(first_removed);
        }
        removed
    }

    /// 索引里是否有以 `dir` 为父目录的条目。
    pub fn has_children(&self, dir: &str) -> bool {
        self.parents.find(&format!("{dir}/")).is_some()
    }

    /// 获取目录下当前索引的全部直接子项快照，不含更深层后代。
    /// 目录未命中且无原始路径记录时直接返回空集合，不触发惰性 `ParentCsr` 构建。
    pub fn direct_children(&self, dir: &str) -> Vec<DirectChildSnapshot> {
        let Some(prefix) = normalize_parent_prefix(dir) else {
            return Vec::new();
        };
        let pid = self.parents.find(prefix.as_ref());
        let has_raw = self.raw_paths.len() > 0;
        if pid.is_none() && !has_raw {
            return Vec::new();
        }
        let pcsr = self.parent_csr();
        let mut out = Vec::new();
        if let Some(pid) = pid {
            let (base_s, ov_s) = pcsr.parent_slices(pid);
            out.reserve(base_s.len() + ov_s.len());
            for &ord in base_s.iter().chain(ov_s.iter()) {
                let Some(record) = self.records.get(ord as usize) else {
                    continue;
                };
                if record.is_tombstone() || record.raw_path || record.path != pid {
                    continue;
                }
                let Some(name) = self.names.get(record.name) else {
                    continue;
                };
                out.push(DirectChildSnapshot {
                    name: name.to_owned(),
                    is_dir: record.is_dir,
                    size: record.size,
                    modified: record.modified,
                });
            }
        }
        if has_raw {
            let prefix_ref = prefix.as_ref();
            for &ord in &pcsr.raw_path_ordinals {
                let Some(record) = self.records.get(ord as usize) else {
                    continue;
                };
                if record.is_tombstone() || !record.raw_path {
                    continue;
                }
                let Some(raw) = self.raw_paths.get(record.path) else {
                    continue;
                };
                let (p, n) = split_path(raw);
                if p == prefix_ref && !n.is_empty() {
                    out.push(DirectChildSnapshot {
                        name: n.to_owned(),
                        is_dir: record.is_dir,
                        size: record.size,
                        modified: record.modified,
                    });
                }
            }
        }
        out
    }

    /// 解析索引中与 `dir` 大小写无关等价的唯一规范目录路径（不含末尾 `/`；根目录为 `"/"`）。
    ///
    /// 先走 O(深度) 精确匹配；未命中时退化为折叠目录树定位。若索引中同时存在两个仅大小写不同的目录，
    /// 视为大小写敏感文件系统上的歧义场景并返回 `None`。
    pub fn resolve_dir_path_ci(&self, dir: &str) -> Option<String> {
        let prefix = normalize_parent_prefix(dir)?;
        let prefix_ref = prefix.as_ref();
        if self.parents.find(prefix_ref).is_some() {
            return Some(strip_dir_trailing_slash(prefix_ref));
        }

        let mut matched: Option<String> = None;
        if prefix_ref != "/" {
            let folded = crate::cjk::fold_str(prefix_ref);
            let ranges = self.parents.find_subtree_ranges_folded(&folded);
            if !ranges.is_empty() {
                let dfs = self.parents.dfs_index();
                let mut buf = String::with_capacity(prefix_ref.len());
                for range in ranges {
                    let Some(&pid) = dfs.dfs_order.get(range.dfs_start as usize) else {
                        continue;
                    };
                    if self.parents.ref_count(pid) == 0 {
                        continue;
                    }
                    buf.clear();
                    self.parents.format_into(pid, &mut buf);
                    if dir_prefix_eq_case_insensitive(&buf, prefix_ref)
                        && !record_ci_dir_candidate(&mut matched, buf.clone())
                    {
                        return None;
                    }
                }
            }
        }

        if self.raw_paths.len() > 0 {
            let pcsr = self.parent_csr();
            for &ord in &pcsr.raw_path_ordinals {
                let Some(record) = self.records.get(ord as usize) else {
                    continue;
                };
                if record.is_tombstone() || !record.raw_path {
                    continue;
                }
                let Some(raw) = self.raw_paths.get(record.path) else {
                    continue;
                };
                let (p, n) = split_path(raw);
                if !n.is_empty()
                    && dir_prefix_eq_case_insensitive(p, prefix_ref)
                    && !record_ci_dir_candidate(&mut matched, p.to_owned())
                {
                    return None;
                }
            }
        }

        matched.map(|m| strip_dir_trailing_slash(&m))
    }

    pub fn pool_counts(&self) -> (usize, usize, usize, usize) {
        (
            self.names.len(),
            self.parents.active_len(),
            self.extensions.len(),
            self.raw_paths.len(),
        )
    }

    pub fn memory_stats(&self) -> IndexMemoryStats {
        let records_bytes = self.records.capacity() * std::mem::size_of::<CompactRecord>();
        let pools_estimated_bytes = self.names.estimated_bytes()
            + self.parents.estimated_bytes()
            + self.extensions.estimated_bytes()
            + self.raw_paths.estimated_bytes();
        let query_index_bytes = self
            .query_index
            .get()
            .map_or(0, |index| index.estimated_bytes());
        IndexMemoryStats {
            records_bytes,
            pools_estimated_bytes,
            query_index_bytes,
            total_estimated_bytes: records_bytes + pools_estimated_bytes + query_index_bytes,
        }
    }

    pub fn validate(&self) -> Result<(), IndexError> {
        let mut names = self.names.reference_counts();
        let mut parents = vec![0u32; self.parents.slot_len()];
        let mut extensions = self.extensions.reference_counts();
        let mut raw_paths = self.raw_paths.reference_counts();
        let mut actual_tombstones = 0usize;
        for record in &self.records {
            if record.is_tombstone() {
                actual_tombstones += 1;
                continue;
            }
            self.record_view(record)
                .ok_or(IndexError::InvalidReference)?;
            names[record.name as usize] += 1;
            extensions[record.extension as usize] += 1;
            if record.raw_path {
                raw_paths[record.path as usize] += 1;
            } else {
                parents[record.path as usize] += 1;
            }
        }
        if actual_tombstones != self.tombstone_count {
            return Err(IndexError::InvalidReference);
        }
        self.names.validate_references(&names)?;
        self.parents.validate_references(&parents)?;
        self.extensions.validate_references(&extensions)?;
        self.raw_paths.validate_references(&raw_paths)
    }

    /// 编码为缓存负载，读取侧用 [`BorrowedCacheIndex`] 或 [`CacheIndex`] 解码。
    pub(crate) fn encode_cache(&self) -> Vec<u8> {
        let (names, name_ids) = self.names.cache_strings();
        let (parents_owned, parent_ids) = self.parents.cache_strings();
        let parents: Vec<&str> = parents_owned.iter().map(String::as_str).collect();
        let (extensions, extension_ids) = self.extensions.cache_strings();
        let (raw_paths, raw_ids) = self.raw_paths.cache_strings();
        let records: Vec<CompactRecord> = self
            .records
            .iter()
            .filter(|record| !record.is_tombstone())
            .map(|record| CompactRecord {
                name: name_ids[record.name as usize],
                extension: extension_ids[record.extension as usize],
                path: if record.raw_path {
                    raw_ids[record.path as usize]
                } else {
                    parent_ids[record.path as usize]
                },
                ..*record
            })
            .collect();
        bitcode::encode(&CacheIndexRef {
            names,
            parents,
            extensions,
            raw_paths,
            records,
        })
    }

    #[allow(dead_code)]
    pub(crate) fn from_cache(cache: CacheIndex) -> Result<Self, IndexError> {
        Self::from_cache_parts(
            cache.names,
            cache.parents,
            cache.extensions,
            cache.raw_paths,
            cache.records,
        )
    }

    pub(crate) fn from_borrowed_cache(cache: BorrowedCacheIndex<'_>) -> Result<Self, IndexError> {
        Self::from_cache_parts(
            cache.names,
            cache.parents,
            cache.extensions,
            cache.raw_paths,
            cache.records,
        )
    }

    fn from_cache_parts<S>(
        cache_names: Vec<S>,
        cache_parents: Vec<S>,
        cache_extensions: Vec<S>,
        cache_raw_paths: Vec<S>,
        mut records: Vec<CompactRecord>,
    ) -> Result<Self, IndexError>
    where
        S: AsRef<str> + Into<Box<str>>,
    {
        for record in &records {
            if !record.raw_path {
                let name = cache_names
                    .get(record.name as usize)
                    .ok_or(IndexError::InvalidReference)?
                    .as_ref();
                let parent = cache_parents
                    .get(record.path as usize)
                    .ok_or(IndexError::InvalidReference)?
                    .as_ref();
                if name.is_empty()
                    || name.contains('/')
                    || (!parent.is_empty() && !parent.ends_with('/'))
                {
                    return Err(IndexError::InvalidReference);
                }
            }
        }
        let mut names = vec![0u32; cache_names.len()];
        let mut parents_refs = vec![0u32; cache_parents.len()];
        let mut extensions = vec![0u32; cache_extensions.len()];
        let mut raw_paths = vec![0u32; cache_raw_paths.len()];
        for record in &records {
            let n = names
                .get_mut(record.name as usize)
                .ok_or(IndexError::InvalidReference)?;
            *n = n.checked_add(1).ok_or(IndexError::ReferenceOverflow)?;
            let e = extensions
                .get_mut(record.extension as usize)
                .ok_or(IndexError::InvalidReference)?;
            *e = e.checked_add(1).ok_or(IndexError::ReferenceOverflow)?;
            let paths = if record.raw_path {
                &mut raw_paths
            } else {
                &mut parents_refs
            };
            let p = paths
                .get_mut(record.path as usize)
                .ok_or(IndexError::InvalidReference)?;
            *p = p.checked_add(1).ok_or(IndexError::ReferenceOverflow)?;
        }
        let mut dir_tree = DirTree::default();
        dir_tree.reserve_lookup(cache_parents.len());
        let mut parent_id_map = Vec::with_capacity(cache_parents.len());
        for (parent, &refs) in cache_parents.iter().zip(&parents_refs) {
            parent_id_map.push(dir_tree.intern_with_refs(parent.as_ref(), refs)?);
        }
        for record in &mut records {
            if !record.raw_path {
                record.path = parent_id_map[record.path as usize];
            }
        }
        Ok(Self {
            records,
            tombstone_count: 0,
            names: StringPool::from_cache(cache_names, names)?,
            parents: dir_tree,
            extensions: StringPool::from_cache(cache_extensions, extensions)?,
            raw_paths: StringPool::from_cache(cache_raw_paths, raw_paths)?,
            query_index: std::sync::OnceLock::new(),
        })
    }

    fn clone_live_compacted(&self) -> Result<Self, IndexError> {
        let mut out = Self::default();
        let live = self.len();
        out.records.reserve(live);
        out.names.reserve_lookup(self.names.len());
        out.parents.reserve_lookup(self.parents.active_len());
        out.extensions.reserve_lookup(self.extensions.len());
        out.raw_paths.reserve_lookup(self.raw_paths.len());
        let mut hints = InternHints::default();
        for record in &self.records {
            if record.is_tombstone() {
                continue;
            }
            let Some(view) = self.record_view(record) else {
                continue;
            };
            let mut full_path = String::new();
            view.path_into(&mut full_path);
            let entry = BorrowedFileEntry {
                name: view.name,
                path: &full_path,
                is_dir: view.is_dir,
                size: view.size,
                modified: view.modified,
                created_at: view.created_at,
                extension: view.extension,
            };
            let rec = out.acquire_borrowed_with_hints(&entry, &mut hints)?;
            out.records.push(rec);
        }
        Ok(out)
    }

    fn write_v7<W: std::io::Write>(
        &self,
        writer: &mut W,
        checkpoint: Option<(u64, u64)>,
        scope_snapshot_json: Option<&[u8]>,
    ) -> Result<(), crate::v7_format::V7Error> {
        let qi = self.ensure_query_index();
        let csr = qi.ensure_csr(
            &self.records,
            self.names.slot_len(),
            &self.names,
            &self.parents,
            &self.extensions,
            &self.raw_paths,
        );
        if self.tombstone_count > 0
            || qi.has_overlay()
            || csr.has_base_mutations
            || !csr.overflow_entries.is_empty()
            || csr.base_records_len != self.records.len()
        {
            let compacted = self.clone_live_compacted()?;
            return compacted.write_v7_clean(writer, checkpoint, scope_snapshot_json);
        }
        self.write_v7_clean(writer, checkpoint, scope_snapshot_json)
    }

    fn write_v7_clean<W: std::io::Write>(
        &self,
        writer: &mut W,
        checkpoint: Option<(u64, u64)>,
        scope_snapshot_json: Option<&[u8]>,
    ) -> Result<(), crate::v7_format::V7Error> {
        let qi = self.ensure_query_index();
        let ranked = self.ranked_index();
        let csr = qi.ensure_csr(
            &self.records,
            self.names.slot_len(),
            &self.names,
            &self.parents,
            &self.extensions,
            &self.raw_paths,
        );

        let rec_count = u32::try_from(self.records.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;
        let name_count = u32::try_from(ranked.ranked_names.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;

        // 1. Remap active extensions in strict lexicographical order for O(log E) mmap lookup
        let ext_slots = self.extensions.slot_len();
        let mut ext_pairs: Vec<(u32, &str)> = Vec::with_capacity(self.extensions.len());
        for old_ext in 0..ext_slots as u32 {
            if self.extensions.ref_count(old_ext) > 0 {
                if let Some(s) = self.extensions.get(old_ext) {
                    ext_pairs.push((old_ext, s));
                }
            }
        }
        ext_pairs.sort_unstable_by(|a, b| a.1.cmp(b.1));
        if ext_pairs.len() >= (1 << 30) {
            return Err(crate::v7_format::V7Error::InvalidIndex(
                IndexError::IdOverflow,
            ));
        }
        let mut old_to_new_ext = vec![u32::MAX; ext_slots];
        let mut exts_strs: Vec<&str> = Vec::with_capacity(ext_pairs.len());
        for (new_id, (old_id, s)) in ext_pairs.into_iter().enumerate() {
            old_to_new_ext[old_id as usize] = new_id as u32;
            exts_strs.push(s);
        }
        let ext_count = exts_strs.len() as u32;

        // 2. Remap active raw_paths
        let raw_slots = self.raw_paths.slot_len();
        let mut old_to_new_raw = vec![u32::MAX; raw_slots];
        let mut raw_strs: Vec<&str> = Vec::with_capacity(self.raw_paths.len());
        for old_raw in 0..raw_slots as u32 {
            if self.raw_paths.ref_count(old_raw) > 0 {
                if let Some(s) = self.raw_paths.get(old_raw) {
                    old_to_new_raw[old_raw as usize] = raw_strs.len() as u32;
                    raw_strs.push(s);
                }
            }
        }
        let raw_path_count = u32::try_from(raw_strs.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;

        // 3. Remap names in ranked_names order (`new_name_id == rank_pos`) + compact SEC_NAME_CSR
        let name_slots = self.names.slot_len();
        let mut old_to_new_name = vec![u32::MAX; name_slots];
        let mut names_strs: Vec<&str> = Vec::with_capacity(ranked.ranked_names.len());
        let mut name_meta: Vec<NameStaticMeta> = Vec::with_capacity(ranked.ranked_names.len());
        let mut folded_ids: Vec<u32> = Vec::new();
        let mut folded_strs: Vec<&str> = Vec::new();
        let mut csr_slots: Vec<u32> = Vec::with_capacity(ranked.ranked_names.len());
        let mut csr_multi_pool: Vec<u32> = Vec::new();
        let mut csr_mixed_ids: Vec<u32> = Vec::new();
        let mut csr_mixed_lens: Vec<u32> = Vec::new();

        for (new_id_usize, &old_id) in ranked.ranked_names.iter().enumerate() {
            let new_id = new_id_usize as u32;
            old_to_new_name[old_id as usize] = new_id;
            let name_str = self.names.get(old_id).unwrap_or("");
            names_strs.push(name_str);
            let mut meta = ranked.name_meta[old_id as usize];
            if !meta.is_ascii() {
                if let Some(f) = qi.folded(old_id) {
                    folded_ids.push(new_id);
                    folded_strs.push(f);
                }
            }
            let bucket = csr.bucket(old_id);
            if bucket.non_hidden_len > 0 && bucket.non_hidden_len < bucket.entries.len() {
                meta.flags |= FLAG_CSR_MIXED_HIDDEN;
                csr_mixed_ids.push(new_id);
                csr_mixed_lens.push(bucket.non_hidden_len as u32);
            }
            name_meta.push(meta);

            if bucket.entries.len() == 1 && bucket.entries[0] < 0x8000_0000 {
                csr_slots.push(bucket.entries[0]);
            } else {
                if csr_multi_pool.len() >= 0x8000_0000 {
                    return Err(crate::v7_format::V7Error::InvalidIndex(
                        IndexError::IdOverflow,
                    ));
                }
                csr_slots.push(0x8000_0000 | (csr_multi_pool.len() as u32));
                csr_multi_pool.push(bucket.entries.len() as u32);
                csr_multi_pool.extend_from_slice(bucket.entries);
            }
        }

        // 4. DirTree in DFS preorder (`new_dir_id == dfs_pos`)
        let dfs = self.parents.dfs_index();
        let dir_count = u32::try_from(dfs.len())
            .map_err(|_| crate::v7_format::V7Error::InvalidIndex(IndexError::IdOverflow))?;
        let mut dir_parent = Vec::with_capacity(dfs.len());
        let mut dir_seg_id = Vec::with_capacity(dfs.len());
        let mut dir_direct_refs = Vec::with_capacity(dfs.len());
        let mut dir_depth = Vec::with_capacity(dfs.len());
        let mut dir_flags = Vec::with_capacity(dfs.len());
        let mut old_to_new_seg: HashMap<u32, u32> = HashMap::new();
        let mut dir_segs: Vec<&str> = Vec::new();
        for &old_dir in &dfs.dfs_order {
            let (old_parent, old_seg, direct_refs, depth, flags) = self
                .parents
                .node_raw(old_dir)
                .ok_or(crate::v7_format::V7Error::BadFormat("missing dir node"))?;
            let new_parent = if old_parent == crate::dir_tree::DIR_NONE {
                crate::dir_tree::DIR_NONE
            } else {
                dfs.dfs_pos[old_parent as usize]
            };
            let new_seg = if old_seg == crate::dir_tree::DIR_NONE {
                crate::dir_tree::DIR_NONE
            } else if let Some(&mapped) = old_to_new_seg.get(&old_seg) {
                mapped
            } else {
                let sid = dir_segs.len() as u32;
                let s = self
                    .parents
                    .seg_text(old_seg)
                    .ok_or(crate::v7_format::V7Error::BadFormat("missing dir segment"))?;
                dir_segs.push(s);
                old_to_new_seg.insert(old_seg, sid);
                sid
            };
            dir_parent.push(new_parent);
            dir_seg_id.push(new_seg);
            dir_direct_refs.push(direct_refs);
            dir_depth.push(depth);
            dir_flags.push(flags);
        }
        let dir_root_empty = self
            .parents
            .root_empty_id()
            .map(|id| dfs.dfs_pos[id as usize])
            .filter(|&p| p != crate::dir_tree::DIR_NONE);
        let dir_root_slash = self
            .parents
            .root_slash_id()
            .map(|id| dfs.dfs_pos[id as usize])
            .filter(|&p| p != crate::dir_tree::DIR_NONE);

        // 5. Split hot & cold record columns
        let r_len = self.records.len();
        let use_packed_hot = name_count < (1 << 24)
            && dir_count < (1 << 24)
            && raw_path_count < (1 << 24)
            && ext_count < (1 << 14);
        let mut hot_packed = if use_packed_hot {
            Vec::with_capacity(r_len)
        } else {
            Vec::new()
        };
        let mut hot_name = if use_packed_hot {
            Vec::new()
        } else {
            Vec::with_capacity(r_len)
        };
        let mut hot_path = if use_packed_hot {
            Vec::new()
        } else {
            Vec::with_capacity(r_len)
        };
        let mut hot_ext_flags = if use_packed_hot {
            Vec::new()
        } else {
            Vec::with_capacity(r_len)
        };
        let mut size_lo = Vec::with_capacity(r_len);
        let mut size_ov_ords = Vec::new();
        let mut size_ov_vals = Vec::new();
        let mut modified_lo = Vec::with_capacity(r_len);
        let mut modified_ov_ords = Vec::new();
        let mut modified_ov_vals = Vec::new();
        let mut created_lo = Vec::with_capacity(r_len);
        let mut created_ov_ords = Vec::new();
        let mut created_ov_vals = Vec::new();

        for (ord, rec) in self.records.iter().enumerate() {
            let new_name = old_to_new_name[rec.name as usize];
            debug_assert_ne!(new_name, u32::MAX);

            let new_path = if rec.raw_path {
                old_to_new_raw[rec.path as usize]
            } else {
                dfs.dfs_pos[rec.path as usize]
            };
            debug_assert_ne!(new_path, u32::MAX);

            let new_ext = old_to_new_ext[rec.extension as usize];
            debug_assert_ne!(new_ext, u32::MAX);

            if use_packed_hot {
                let w = (new_name as u64)
                    | ((new_path as u64) << 24)
                    | ((new_ext as u64) << 48)
                    | ((rec.is_dir as u64) << 62)
                    | ((rec.raw_path as u64) << 63);
                hot_packed.push(w);
            } else {
                hot_name.push(new_name);
                hot_path.push(new_path);
                let mut ef = new_ext;
                if rec.is_dir {
                    ef |= crate::v7_format::EXT_FLAGS_IS_DIR;
                }
                if rec.raw_path {
                    ef |= crate::v7_format::EXT_FLAGS_RAW_PATH;
                }
                hot_ext_flags.push(ef);
            }

            let ord_u32 = ord as u32;
            if rec.size >= u32::MAX as u64 {
                size_lo.push(u32::MAX);
                size_ov_ords.push(ord_u32);
                size_ov_vals.push(rec.size);
            } else {
                size_lo.push(rec.size as u32);
            }
            if rec.modified >= u32::MAX as u64 {
                modified_lo.push(u32::MAX);
                modified_ov_ords.push(ord_u32);
                modified_ov_vals.push(rec.modified);
            } else {
                modified_lo.push(rec.modified as u32);
            }
            if rec.created_at >= u32::MAX as u64 {
                created_lo.push(u32::MAX);
                created_ov_ords.push(ord_u32);
                created_ov_vals.push(rec.created_at);
            } else {
                created_lo.push(rec.created_at as u32);
            }
        }

        // 6. Remap RankedAux
        let head_names: Vec<u32> = ranked
            .head_names
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        let empty_ext_names: Vec<u32> = ranked
            .empty_ext_names
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        let ext_ids: Vec<u32> = ranked
            .ext_ids
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        let anomalies: Vec<u32> = ranked
            .case_sensitive_head_anomalies
            .iter()
            .map(|&id| old_to_new_name[id as usize])
            .collect();
        #[repr(C)]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        struct Hash32IdPair {
            hash: u32,
            id: u32,
        }
        let mut exact_pairs =
            crate::memory::TempPodBuf::<Hash32IdPair>::with_capacity(ranked.exact_hashes.len());
        for (&h, &id) in ranked.exact_hashes.iter().zip(&ranked.exact_name_ids) {
            exact_pairs.push(Hash32IdPair {
                hash: crate::v7_format::fold_hash_32(h),
                id: old_to_new_name[id as usize],
            });
        }
        exact_pairs.sort_unstable();
        exact_pairs.dedup();
        let mut exact_hashes = Vec::with_capacity(exact_pairs.len());
        let mut exact_name_ids = Vec::with_capacity(exact_pairs.len());
        for pair in exact_pairs.as_slice() {
            exact_hashes.push(pair.hash);
            exact_name_ids.push(pair.id);
        }
        drop(exact_pairs);

        let mut col_plane_slots = [u16::MAX; 128];
        let mut active_planes = 0usize;
        for (b, &pop) in ranked.col_sigs.popcounts.iter().enumerate() {
            if pop > 0 {
                col_plane_slots[b] = active_planes as u16;
                active_planes += 1;
            }
        }
        let col_words = ranked.col_sigs.words;
        let mut col_planes_packed = Vec::with_capacity(active_planes * col_words);
        if col_words > 0 {
            for (b, &slot) in col_plane_slots.iter().enumerate() {
                if slot != u16::MAX {
                    let start = b * col_words;
                    col_planes_packed
                        .extend_from_slice(&ranked.col_sigs.planes[start..start + col_words]);
                }
            }
        }

        let dir_children_off: &[u32] = if dfs.children_off.is_empty() {
            &[0]
        } else {
            &dfs.children_off
        };
        debug_assert_eq!(dir_children_off.len(), dir_count as usize + 1);

        let payload = crate::v7_format::V7WritePayload {
            checkpoint,
            scope_snapshot_json,
            record_count: rec_count,
            name_count,
            dir_count,
            ext_count,
            raw_path_count,
            col_words: col_words as u32,
            hot_packed: use_packed_hot.then_some(hot_packed.as_slice()),
            hot_name: &hot_name,
            hot_path: &hot_path,
            hot_ext_flags: &hot_ext_flags,
            size_lo: &size_lo,
            size_ov_ords: &size_ov_ords,
            size_ov_vals: &size_ov_vals,
            modified_lo: &modified_lo,
            modified_ov_ords: &modified_ov_ords,
            modified_ov_vals: &modified_ov_vals,
            created_lo: &created_lo,
            created_ov_ords: &created_ov_ords,
            created_ov_vals: &created_ov_vals,
            names: &names_strs,
            folded_ids: &folded_ids,
            folded_strs: &folded_strs,
            dir_root_empty,
            dir_root_slash,
            dir_parent: &dir_parent,
            dir_seg_id: &dir_seg_id,
            dir_subtree_end: &dfs.subtree_end,
            dir_direct_refs: &dir_direct_refs,
            dir_depth: &dir_depth,
            dir_flags: &dir_flags,
            dir_children_off,
            dir_children_ids: &dfs.children_dfs,
            dir_segs: &dir_segs,
            exts: &exts_strs,
            raw_paths: &raw_strs,
            csr_slots: &csr_slots,
            csr_multi_pool: &csr_multi_pool,
            csr_mixed_ids: &csr_mixed_ids,
            csr_mixed_lens: &csr_mixed_lens,
            name_meta: &name_meta,
            col_popcounts: &ranked.col_sigs.popcounts,
            col_plane_slots: &col_plane_slots,
            col_planes: &col_planes_packed,
            head_off: &ranked.head_off,
            head_names: &head_names,
            empty_ext_names: &empty_ext_names,
            ext_keys: &ranked.ext_keys,
            ext_off: &ranked.ext_off,
            ext_ids: &ext_ids,
            exact_hashes: &exact_hashes,
            exact_name_ids: &exact_name_ids,
            anomalies: &anomalies,
        };
        crate::v7_format::stream_v7_payload(writer, &payload)
    }
}

const MMAP_DELTA_MAX_RECORDS: usize = 16_384;
const MMAP_DELTA_MAX_OVERLAY_NAMES: usize = 4_096;

/// 只读 mmap 基线之上的运行期增量变更层（墓碑位图、小批增删改写及叠加 CSR/签名表）。
pub(crate) struct MmapV7State {
    pub(crate) base: std::sync::Arc<crate::v7_format::MmapV7Base>,
    tombstone_bits: Vec<u64>,
    tombstone_count: usize,
    delta_records: Vec<CompactRecord>,
    delta_tombstone_count: usize,
    delta_names: StringPool,
    delta_parents: DirTree,
    delta_extensions: StringPool,
    delta_raw_paths: StringPool,
    delta_dir_ref_adj: HashMap<u32, i32>,
    tombstoned_base_exts: HashSet<u32>,
    dead_base_exts: parking_lot::RwLock<HashSet<u32>>,
    pub(crate) overlay_names: Vec<u32>,
    pub(crate) overlay_name_set: HashSet<u32>,
    overlay_entries: HashMap<u32, Vec<u32>>,
    pub(crate) delta_sigs: HashMap<u32, crate::string_pool::NameSignature>,
    delta_folded: HashMap<u32, Box<str>>,
    parent_csr: std::sync::OnceLock<ParentCsr>,
}

impl MmapV7State {
    fn from_base(base: std::sync::Arc<crate::v7_format::MmapV7Base>) -> Self {
        Self {
            base,
            tombstone_bits: Vec::new(),
            tombstone_count: 0,
            delta_records: Vec::new(),
            delta_tombstone_count: 0,
            delta_names: StringPool::default(),
            delta_parents: DirTree::default(),
            delta_extensions: StringPool::default(),
            delta_raw_paths: StringPool::default(),
            delta_dir_ref_adj: HashMap::new(),
            tombstoned_base_exts: HashSet::new(),
            dead_base_exts: parking_lot::RwLock::new(HashSet::new()),
            overlay_names: Vec::new(),
            overlay_name_set: HashSet::new(),
            overlay_entries: HashMap::new(),
            delta_sigs: HashMap::new(),
            delta_folded: HashMap::new(),
            parent_csr: std::sync::OnceLock::new(),
        }
    }

    #[inline]
    fn has_delta(&self) -> bool {
        self.tombstone_count > 0 || !self.delta_records.is_empty()
    }

    #[inline]
    fn should_materialize_delta(&self) -> bool {
        self.delta_records.len() + self.tombstone_count >= MMAP_DELTA_MAX_RECORDS
            || self.overlay_names.len() > MMAP_DELTA_MAX_OVERLAY_NAMES
    }

    #[inline]
    fn len(&self) -> usize {
        self.base
            .record_count()
            .saturating_sub(self.tombstone_count)
            + self
                .delta_records
                .len()
                .saturating_sub(self.delta_tombstone_count)
    }

    #[inline]
    pub(crate) fn total_record_slots(&self) -> usize {
        self.base.record_count() + self.delta_records.len()
    }

    #[inline]
    pub(crate) fn name_slot_count(&self) -> usize {
        self.base.name_count() + self.delta_names.slot_len()
    }

    #[inline]
    fn base_is_tombstoned(&self, ord: usize) -> bool {
        !self.tombstone_bits.is_empty()
            && ((self.tombstone_bits[ord >> 6] >> (ord & 63)) & 1) != 0
    }

    #[inline]
    pub(crate) fn is_tombstone(&self, ordinal: usize) -> bool {
        let r0 = self.base.record_count();
        if ordinal < r0 {
            self.base_is_tombstoned(ordinal)
        } else {
            self.delta_records
                .get(ordinal - r0)
                .map_or(true, CompactRecord::is_tombstone)
        }
    }

    #[inline(always)]
    pub(crate) fn get_hot(&self, ordinal: usize) -> Option<HotRecord> {
        let r0 = self.base.record_count();
        if ordinal < r0 {
            if self.tombstone_count != 0 && self.base_is_tombstoned(ordinal) {
                return None;
            }
            return self.base.hot_record(ordinal);
        }
        let rec = self.delta_records.get(ordinal - r0)?;
        if rec.is_tombstone() {
            return None;
        }
        Some(HotRecord::from_compact(rec))
    }

    #[inline]
    pub(crate) fn size(&self, ordinal: usize) -> u64 {
        let r0 = self.base.record_count();
        if ordinal < r0 {
            self.base.size(ordinal)
        } else {
            self.delta_records.get(ordinal - r0).map_or(0, |r| r.size)
        }
    }

    #[inline]
    pub(crate) fn modified(&self, ordinal: usize) -> u64 {
        let r0 = self.base.record_count();
        if ordinal < r0 {
            self.base.modified(ordinal)
        } else {
            self.delta_records
                .get(ordinal - r0)
                .map_or(0, |r| r.modified)
        }
    }

    #[inline]
    pub(crate) fn created_at(&self, ordinal: usize) -> u64 {
        let r0 = self.base.record_count();
        if ordinal < r0 {
            self.base.created_at(ordinal)
        } else {
            self.delta_records
                .get(ordinal - r0)
                .map_or(0, |r| r.created_at)
        }
    }

    #[inline]
    fn name_text(&self, name_id: u32) -> Option<&str> {
        let n0 = self.base.name_count() as u32;
        if name_id < n0 {
            self.base.name_text(name_id)
        } else {
            self.delta_names.get(name_id - n0)
        }
    }

    #[inline]
    fn ext_text(&self, ext_id: u32) -> Option<&str> {
        let e0 = self.base.ext_count() as u32;
        if ext_id < e0 {
            self.base.ext_text(ext_id)
        } else {
            self.delta_extensions.get(ext_id - e0)
        }
    }

    #[inline]
    fn raw_path_text(&self, raw_id: u32) -> Option<&str> {
        let w0 = self.base.raw_path_count() as u32;
        if raw_id < w0 {
            self.base.raw_path_text(raw_id)
        } else {
            self.delta_raw_paths.get(raw_id - w0)
        }
    }

    #[inline]
    fn dir_ref_only(&self, path_id: u32) -> Option<ParentRef<'_>> {
        let d0 = self.base.dir_count() as u32;
        if path_id < d0 {
            Some(ParentRef::MmapDirNode {
                base: &self.base,
                dir_id: path_id,
            })
        } else {
            self.delta_parents.parent_ref(path_id - d0)
        }
    }

    #[inline]
    fn format_parent_into(&self, path_id: u32, out: &mut String) -> bool {
        if let Some(parent) = self.dir_ref_only(path_id) {
            parent.format_into(out);
            true
        } else {
            false
        }
    }

    #[inline]
    fn record_name_hot(&self, hot: HotRecord) -> &str {
        if hot.raw_path {
            self.raw_path_text(hot.path)
                .map_or("", |p| split_path(p).1)
        } else {
            self.name_text(hot.name).unwrap_or("")
        }
    }

    #[inline]
    fn record_parent_cow_hot(&self, hot: HotRecord) -> std::borrow::Cow<'_, str> {
        if hot.raw_path {
            std::borrow::Cow::Borrowed(
                self.raw_path_text(hot.path)
                    .map_or("", |p| split_path(p).0),
            )
        } else {
            self.dir_ref_only(hot.path)
                .map_or(std::borrow::Cow::Borrowed(""), |p| p.to_cow())
        }
    }

    #[inline]
    fn record_parent_meta_hot(&self, hot: HotRecord) -> (usize, bool) {
        if !hot.raw_path {
            let d0 = self.base.dir_count() as u32;
            if hot.path < d0 {
                self.base.dir_meta(hot.path).unwrap_or((0, false))
            } else {
                self.delta_parents
                    .meta(hot.path - d0)
                    .unwrap_or((0, false))
            }
        } else {
            let parent = self
                .raw_path_text(hot.path)
                .map_or("", |p| split_path(p).0);
            (parent_depth(parent), is_parent_hidden(parent.as_bytes()))
        }
    }

    fn view(&self, ordinal: usize) -> Option<EntryView<'_>> {
        let hot = self.get_hot(ordinal)?;
        let (parent, raw_path) = if hot.raw_path {
            let raw = self.raw_path_text(hot.path)?;
            (ParentRef::Slice(""), Some(raw))
        } else {
            (self.dir_ref_only(hot.path)?, None)
        };
        Some(EntryView {
            name: self.name_text(hot.name)?,
            parent,
            raw_path,
            extension: self.ext_text(hot.extension)?,
            is_dir: hot.is_dir,
            size: self.size(ordinal),
            modified: self.modified(ordinal),
            created_at: self.created_at(ordinal),
        })
    }

    #[inline]
    pub(crate) fn entries_for_name(&self, name_id: u32) -> &[u32] {
        if !self.overlay_name_set.is_empty() && self.overlay_name_set.contains(&name_id) {
            self.overlay_entries
                .get(&name_id)
                .map_or(&[][..], Vec::as_slice)
        } else if (name_id as usize) < self.base.name_count() {
            self.base.csr_bucket_parts(name_id).0
        } else {
            &[]
        }
    }

    #[inline]
    pub(crate) fn bucket_for_name(&self, name_id: u32) -> CsrBucket<'_> {
        if !self.overlay_name_set.is_empty() && self.overlay_name_set.contains(&name_id) {
            CsrBucket {
                entries: self
                    .overlay_entries
                    .get(&name_id)
                    .map_or(&[][..], Vec::as_slice),
                non_hidden_len: 0,
                is_sorted_base: false,
            }
        } else if (name_id as usize) < self.base.name_count() {
            let (entries, non_hidden_len) = self.base.csr_bucket_parts(name_id);
            CsrBucket {
                entries,
                non_hidden_len,
                is_sorted_base: true,
            }
        } else {
            CsrBucket::default()
        }
    }

    #[inline]
    pub(crate) fn folded_for_name(&self, name_id: u32) -> Option<&str> {
        let n0 = self.base.name_count() as u32;
        if name_id < n0 {
            self.base.folded_name(name_id)
        } else {
            self.delta_folded.get(&name_id).map(|b| b.as_ref())
        }
    }

    #[inline]
    pub(crate) fn is_name_ready(&self, name_id: u32) -> bool {
        let n0 = self.base.name_count() as u32;
        if name_id < n0 {
            if !self.overlay_name_set.is_empty() && self.overlay_name_set.contains(&name_id) {
                !self
                    .overlay_entries
                    .get(&name_id)
                    .is_none_or(Vec::is_empty)
            } else {
                true
            }
        } else {
            self.delta_sigs.contains_key(&name_id)
                && !self
                    .overlay_entries
                    .get(&name_id)
                    .is_none_or(Vec::is_empty)
        }
    }

    #[inline]
    pub(crate) fn signature_at(&self, name_id: u32) -> crate::string_pool::NameSignature {
        if !self.delta_sigs.is_empty() {
            if let Some(&sig) = self.delta_sigs.get(&name_id) {
                return sig;
            }
        }
        if (name_id as usize) < self.base.name_count() {
            self.base.reconstruct_sig_at(name_id)
        } else {
            crate::string_pool::NameSignature::default()
        }
    }

    #[inline(always)]
    pub(crate) fn matches_sig(
        &self,
        name_id: u32,
        req: crate::string_pool::NameSignature,
        col_plan: Option<&ColumnarQueryPlan>,
    ) -> bool {
        if req == crate::string_pool::NameSignature::default() {
            return true;
        }
        if !self.delta_sigs.is_empty() {
            if let Some(&sig) = self.delta_sigs.get(&name_id) {
                return sig.contains(req);
            }
        }
        if (name_id as usize) < self.base.name_count() {
            if let Some(plan) = col_plan {
                let col = ColumnarRef {
                    words: self.base.col_words(),
                    planes: self.base.col_planes(),
                    popcounts: self.base.col_popcounts(),
                    plane_slots: Some(self.base.col_plane_slots()),
                };
                return plan.matches_pos(col, name_id as usize);
            }
            return self.base.reconstruct_sig_at(name_id).contains(req);
        }
        false
    }

    #[inline]
    fn name_entry(&self, name_id: u32) -> Option<(&str, Option<&str>)> {
        let name = self.name_text(name_id)?;
        let folded = if name.is_ascii() {
            None
        } else {
            self.folded_for_name(name_id)
        };
        Some((name, folded))
    }

    #[inline]
    fn parent_slot_len(&self) -> usize {
        self.base.dir_count() + self.delta_parents.slot_len()
    }

    #[inline]
    fn parent_ref_count(&self, pid: u32) -> usize {
        let d0 = self.base.dir_count() as u32;
        if pid < d0 {
            let base_refs = self.base.dir_direct_refs(pid) as i64;
            let adj = self.delta_dir_ref_adj.get(&pid).copied().unwrap_or(0) as i64;
            (base_refs + adj).max(0) as usize
        } else {
            self.delta_parents.ref_count(pid - d0)
        }
    }

    #[inline]
    fn parent_into(&self, pid: u32, out: &mut String) -> bool {
        if self.parent_ref_count(pid) == 0 {
            out.clear();
            return false;
        }
        let d0 = self.base.dir_count() as u32;
        if pid < d0 {
            out.clear();
            self.base.dir_format_node_into(pid, out);
            true
        } else {
            self.delta_parents.format_into(pid - d0, out)
        }
    }

    fn parent_csr(&self) -> &ParentCsr {
        self.parent_csr.get_or_init(|| {
            let mut table = ParentCsr::default();
            let p_slots = self.parent_slot_len();
            table.parent_entries_off.resize(p_slots + 2, 0);
            let total = self.total_record_slots();
            let mut pooled = 0usize;
            for ord in 0..total {
                let Some(hot) = self.get_hot(ord) else {
                    continue;
                };
                if hot.raw_path {
                    table.raw_path_ordinals.push(ord as u32);
                } else if let Some(slot) = table.parent_entries_off.get_mut(hot.path as usize + 2) {
                    *slot += 1;
                    pooled += 1;
                }
            }
            let mut acc = 0u32;
            for slot in &mut table.parent_entries_off[1..=p_slots + 1] {
                acc += *slot;
                *slot = acc;
            }
            table.parent_entries.resize(pooled, 0);
            for ord in 0..total {
                let Some(hot) = self.get_hot(ord) else {
                    continue;
                };
                if !hot.raw_path {
                    if let Some(cursor) = table.parent_entries_off.get_mut(hot.path as usize + 1) {
                        table.parent_entries[*cursor as usize] = ord as u32;
                        *cursor += 1;
                    }
                }
            }
            table.parent_entries_off.truncate(p_slots + 1);
            table
        })
    }

    fn base_ext_has_live(&self, base_id: u32, ext_text: &str) -> bool {
        if self.tombstone_count == 0 || !self.tombstoned_base_exts.contains(&base_id) {
            return true;
        }
        if self
            .delta_records
            .iter()
            .any(|r| !r.is_tombstone() && r.extension == base_id)
        {
            return true;
        }
        if self.dead_base_exts.read().contains(&base_id) {
            return false;
        }
        let probe_names = if ext_text.is_empty() {
            self.base.empty_ext_names()
        } else {
            let folded = crate::cjk::fold_cow(ext_text);
            self.base
                .ext_bucket(crate::string_pool::hash_str_64(folded.as_ref()))
        };
        for &name_id in probe_names {
            for &ord in self.entries_for_name(name_id) {
                if self
                    .get_hot(ord as usize)
                    .is_some_and(|h| h.extension == base_id)
                {
                    return true;
                }
            }
        }
        let base_live = (0..self.base.record_count()).any(|ord| {
            !self.base_is_tombstoned(ord)
                && self
                    .base
                    .hot_record(ord)
                    .is_some_and(|h| h.extension == base_id)
        });
        if !base_live {
            self.dead_base_exts.write().insert(base_id);
        }
        base_live
    }

    fn extension_id(&self, ext: &str) -> Option<u32> {
        if let Some(id) = self.base.lookup_extension(ext) {
            if self.base_ext_has_live(id, ext) {
                return Some(id);
            }
        }
        let e0 = self.base.ext_count() as u32;
        if let Some(local) = self.delta_extensions.find(ext) {
            return Some(e0 + local);
        }
        if ext.is_ascii() {
            return None;
        }
        let target = crate::cjk::fold_cow(ext);
        for id in 0..self.base.ext_count() as u32 {
            if let Some(slot) = self.base.ext_text(id) {
                if !slot.is_ascii()
                    && crate::cjk::fold_cow(slot) == target
                    && self.base_ext_has_live(id, slot)
                {
                    return Some(id);
                }
            }
        }
        self.delta_extensions
            .find_matching(|slot| !slot.is_ascii() && crate::cjk::fold_cow(slot) == target)
            .map(|local| e0 + local)
    }

    fn evaluate_extensions(&self, mut predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        let e0 = self.base.ext_count();
        let e_delta = self.delta_extensions.slot_len();
        let mut out = vec![false; e0 + e_delta];
        for id in 0..e0 {
            if let Some(s) = self.base.ext_text(id as u32) {
                out[id] = predicate(s);
            }
        }
        if e_delta > 0 {
            let delta_mask = self.delta_extensions.matching_ids(predicate);
            out[e0..].copy_from_slice(&delta_mask);
        }
        out
    }

    fn evaluate_name_mask(&self, mut predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        let n0 = self.base.name_count();
        let n_delta = self.delta_names.slot_len();
        let mut out = vec![false; n0 + n_delta];
        for id in 0..n0 {
            if let Some(s) = self.base.name_text(id as u32) {
                out[id] = predicate(s);
            }
        }
        if n_delta > 0 {
            let delta_mask = self.delta_names.matching_ids(predicate);
            out[n0..].copy_from_slice(&delta_mask);
        }
        out
    }

    fn evaluate_raw_path_mask(&self, mut predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        let w0 = self.base.raw_path_count();
        let w_delta = self.delta_raw_paths.slot_len();
        let mut out = vec![false; w0 + w_delta];
        for id in 0..w0 {
            if let Some(s) = self.base.raw_path_text(id as u32) {
                out[id] = predicate(s);
            }
        }
        if w_delta > 0 {
            let delta_mask = self.delta_raw_paths.matching_ids(predicate);
            out[w0..].copy_from_slice(&delta_mask);
        }
        out
    }

    fn evaluate_parents_dfs<T: Copy>(
        &self,
        default: T,
        mut eval: impl FnMut(&str) -> (T, bool),
    ) -> Vec<T> {
        let d0 = self.base.dir_count();
        let d_delta = self.delta_parents.slot_len();
        let mut out = if self.delta_dir_ref_adj.is_empty() {
            self.base.dir_eval_dfs(default, &mut eval)
        } else {
            self.base.dir_eval_dfs_with(default, &mut eval, |dir_id, base_refs| {
                let adj = self.delta_dir_ref_adj.get(&dir_id).copied().unwrap_or(0) as i64;
                (base_refs as i64 + adj) > 0
            })
        };
        if d_delta > 0 {
            let delta_out = self.delta_parents.eval_dfs(default, eval);
            out.extend_from_slice(&delta_out);
        }
        debug_assert_eq!(out.len(), d0 + d_delta);
        out
    }

    fn collect_subtree_parent_mask(&self, patterns: &[&str]) -> Vec<bool> {
        let d0 = self.base.dir_count();
        let d_delta = self.delta_parents.slot_len();
        let mut mask = vec![false; d0 + d_delta];
        for &pat in patterns {
            for range in self.base.dir_find_subtree_ranges_folded(pat) {
                for dir_id in range.dfs_start..range.dfs_end {
                    mask[dir_id as usize] = true;
                }
            }
            if d_delta > 0 {
                let dfs = self.delta_parents.dfs_index();
                for range in self.delta_parents.find_subtree_ranges_folded(pat) {
                    for &local_id in &dfs.dfs_order[range.dfs_start as usize..range.dfs_end as usize] {
                        mask[d0 + local_id as usize] = true;
                    }
                }
            }
        }
        mask
    }

    fn for_each_subtree_parent_folded(&self, folded_pattern: &str, mut visit: impl FnMut(u32, bool)) {
        for range in self.base.dir_find_subtree_ranges_folded(folded_pattern) {
            for idx in range.dfs_start..range.dfs_end {
                visit(idx, idx == range.dfs_start && range.root_is_direct);
            }
        }
        if self.delta_parents.slot_len() > 0 {
            let d0 = self.base.dir_count() as u32;
            let dfs = self.delta_parents.dfs_index();
            for range in self.delta_parents.find_subtree_ranges_folded(folded_pattern) {
                for idx in range.dfs_start..range.dfs_end {
                    let local_id = dfs.dfs_order[idx as usize];
                    visit(d0 + local_id, idx == range.dfs_start && range.root_is_direct);
                }
            }
        }
    }

    fn dfs_subtree_chunks(&self, max_chunk: usize) -> Vec<(usize, usize)> {
        let mut chunks = self.base.dir_dfs_subtree_chunks(max_chunk);
        if self.delta_parents.slot_len() > 0 {
            let d0 = self.base.dir_count();
            for (s, e) in self.delta_parents.dfs_subtree_chunks(max_chunk) {
                chunks.push((d0 + s, d0 + e));
            }
        }
        chunks
    }

    fn eval_dfs_collect_chunk<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        hits: &mut Vec<(u32, T)>,
    ) {
        let d0 = self.base.dir_count();
        if start_dfs < d0 {
            if self.delta_dir_ref_adj.is_empty() {
                self.base
                    .dir_eval_dfs_collect(start_dfs, end_dfs.min(d0), keep, eval, hits);
            } else {
                self.base.dir_eval_dfs_collect_with(
                    start_dfs,
                    end_dfs.min(d0),
                    keep,
                    eval,
                    &|dir_id, base_refs| {
                        let adj = self.delta_dir_ref_adj.get(&dir_id).copied().unwrap_or(0) as i64;
                        (base_refs as i64 + adj) > 0
                    },
                    hits,
                );
            }
        } else if self.delta_parents.slot_len() > 0 {
            let d0_u32 = d0 as u32;
            let dfs = self.delta_parents.dfs_index();
            let mut local_hits = Vec::new();
            self.delta_parents.eval_dfs_collect(
                dfs,
                start_dfs - d0,
                end_dfs - d0,
                keep,
                eval,
                &mut local_hits,
            );
            for (local_id, val) in local_hits {
                hits.push((d0_u32 + local_id, val));
            }
        }
    }

    fn has_children(&self, dir: &str) -> bool {
        let clean = format!("{dir}/");
        if let Some(pid) = self.base.dir_find_live(&clean) {
            if self.parent_ref_count(pid) > 0 {
                return true;
            }
        }
        self.delta_parents.find(&clean).is_some()
    }

    fn direct_children(&self, dir: &str) -> Vec<DirectChildSnapshot> {
        let Some(prefix) = normalize_parent_prefix(dir) else {
            return Vec::new();
        };
        let prefix_ref = prefix.as_ref();
        let mut pids = [0u32; 2];
        let mut pid_len = 0usize;
        if let Some(pid) = self.base.dir_find_live(prefix_ref) {
            if self.parent_ref_count(pid) > 0 {
                pids[pid_len] = pid;
                pid_len += 1;
            }
        }
        if let Some(local) = self.delta_parents.find(prefix_ref) {
            pids[pid_len] = self.base.dir_count() as u32 + local;
            pid_len += 1;
        }
        let has_raw = self.base.raw_path_count() > 0 || self.delta_raw_paths.len() > 0;
        if pid_len == 0 && !has_raw {
            return Vec::new();
        }
        let pcsr = self.parent_csr();
        let mut out = Vec::new();
        for &pid in &pids[..pid_len] {
            let (base_s, ov_s) = pcsr.parent_slices(pid);
            out.reserve(base_s.len() + ov_s.len());
            for &ord in base_s.iter().chain(ov_s.iter()) {
                let ord_usize = ord as usize;
                let Some(hot) = self.get_hot(ord_usize) else {
                    continue;
                };
                if hot.raw_path || hot.path != pid {
                    continue;
                }
                let Some(name) = self.name_text(hot.name) else {
                    continue;
                };
                out.push(DirectChildSnapshot {
                    name: name.to_owned(),
                    is_dir: hot.is_dir,
                    size: self.size(ord_usize),
                    modified: self.modified(ord_usize),
                });
            }
        }
        if has_raw {
            for &ord in &pcsr.raw_path_ordinals {
                let ord_usize = ord as usize;
                let Some(hot) = self.get_hot(ord_usize) else {
                    continue;
                };
                if !hot.raw_path {
                    continue;
                }
                let Some(raw) = self.raw_path_text(hot.path) else {
                    continue;
                };
                let (p, n) = split_path(raw);
                if p == prefix_ref && !n.is_empty() {
                    out.push(DirectChildSnapshot {
                        name: n.to_owned(),
                        is_dir: hot.is_dir,
                        size: self.size(ord_usize),
                        modified: self.modified(ord_usize),
                    });
                }
            }
        }
        out
    }

    fn resolve_dir_path_ci(&self, dir: &str) -> Option<String> {
        let prefix = normalize_parent_prefix(dir)?;
        let prefix_ref = prefix.as_ref();
        if self
            .base
            .dir_find_live(prefix_ref)
            .is_some_and(|pid| self.parent_ref_count(pid) > 0)
            || self.delta_parents.find(prefix_ref).is_some()
        {
            return Some(strip_dir_trailing_slash(prefix_ref));
        }

        let mut matched: Option<String> = None;
        if prefix_ref != "/" {
            let folded = crate::cjk::fold_str(prefix_ref);
            let mut buf = String::with_capacity(prefix_ref.len());
            for range in self.base.dir_find_subtree_ranges_folded(&folded) {
                let pid = range.dfs_start;
                if self.parent_ref_count(pid) == 0 {
                    continue;
                }
                buf.clear();
                self.base.dir_format_node_into(pid, &mut buf);
                if dir_prefix_eq_case_insensitive(&buf, prefix_ref)
                    && !record_ci_dir_candidate(&mut matched, buf.clone())
                {
                    return None;
                }
            }
            let delta_ranges = self.delta_parents.find_subtree_ranges_folded(&folded);
            if !delta_ranges.is_empty() {
                let dfs = self.delta_parents.dfs_index();
                for range in delta_ranges {
                    let Some(&local_pid) = dfs.dfs_order.get(range.dfs_start as usize) else {
                        continue;
                    };
                    if self.delta_parents.ref_count(local_pid) == 0 {
                        continue;
                    }
                    buf.clear();
                    self.delta_parents.format_into(local_pid, &mut buf);
                    if dir_prefix_eq_case_insensitive(&buf, prefix_ref)
                        && !record_ci_dir_candidate(&mut matched, buf.clone())
                    {
                        return None;
                    }
                }
            }
        }

        if self.base.raw_path_count() > 0 || self.delta_raw_paths.len() > 0 {
            let pcsr = self.parent_csr();
            for &ord in &pcsr.raw_path_ordinals {
                let ord_usize = ord as usize;
                let Some(hot) = self.get_hot(ord_usize) else {
                    continue;
                };
                if !hot.raw_path {
                    continue;
                }
                let Some(raw) = self.raw_path_text(hot.path) else {
                    continue;
                };
                let (p, n) = split_path(raw);
                if !n.is_empty()
                    && dir_prefix_eq_case_insensitive(p, prefix_ref)
                    && !record_ci_dir_candidate(&mut matched, p.to_owned())
                {
                    return None;
                }
            }
        }

        matched.map(|m| strip_dir_trailing_slash(&m))
    }

    fn pool_counts(&self) -> (usize, usize, usize, usize) {
        let active_base_dirs = if self.delta_dir_ref_adj.is_empty() {
            self.base.dir_count()
        } else {
            (0..self.base.dir_count() as u32)
                .filter(|&d| self.parent_ref_count(d) > 0)
                .count()
        };
        (
            self.base.name_count() + self.delta_names.len(),
            active_base_dirs + self.delta_parents.active_len(),
            self.base.ext_count() + self.delta_extensions.len(),
            self.base.raw_path_count() + self.delta_raw_paths.len(),
        )
    }

    fn memory_stats(&self) -> IndexMemoryStats {
        let records_bytes = self.delta_records.capacity() * std::mem::size_of::<CompactRecord>()
            + self.tombstone_bits.capacity() * 8;
        let pools_estimated_bytes = self.delta_names.estimated_bytes()
            + self.delta_parents.estimated_bytes()
            + self.delta_extensions.estimated_bytes()
            + self.delta_raw_paths.estimated_bytes();
        let pcsr_bytes = self
            .parent_csr
            .get()
            .map_or(0, ParentCsr::estimated_bytes);
        let folded_bytes: usize = self
            .delta_folded
            .values()
            .map(|b| b.len() + 24)
            .sum();
        let overlay_bytes = self.overlay_names.capacity() * 4
            + self.overlay_entries.capacity() * 32
            + self.overlay_entries.values().map(|v| v.capacity() * 4).sum::<usize>()
            + self.delta_sigs.capacity() * 24
            + folded_bytes
            + pcsr_bytes;
        IndexMemoryStats {
            records_bytes,
            pools_estimated_bytes,
            query_index_bytes: overlay_bytes,
            total_estimated_bytes: records_bytes + pools_estimated_bytes + overlay_bytes,
        }
    }

    fn validate(&self) -> Result<(), IndexError> {
        let total = self.total_record_slots();
        let mut live_tombstones = 0usize;
        for ord in 0..total {
            if self.is_tombstone(ord) {
                if ord < self.base.record_count() {
                    live_tombstones += 1;
                }
                continue;
            }
            let hot = self.get_hot(ord).ok_or(IndexError::InvalidReference)?;
            if !self.is_name_ready(hot.name) {
                return Err(IndexError::InvalidReference);
            }
            self.view(ord).ok_or(IndexError::InvalidReference)?;
        }
        if live_tombstones != self.tombstone_count {
            return Err(IndexError::InvalidReference);
        }
        Ok(())
    }

    fn ensure_overlay_for_base_name(&mut self, name_id: u32) {
        if self.overlay_name_set.insert(name_id) {
            self.overlay_names.push(name_id);
            let mut filtered = Vec::new();
            let base_entries = self.base.csr_bucket_parts(name_id).0;
            for &ord in base_entries {
                if !self.base_is_tombstoned(ord as usize) {
                    filtered.push(ord);
                }
            }
            self.overlay_entries.insert(name_id, filtered);
            self.delta_sigs
                .entry(name_id)
                .or_insert_with(|| self.base.reconstruct_sig_at(name_id));
        }
    }

    fn tombstone_ordinal(&mut self, ordinal: usize) {
        let r0 = self.base.record_count();
        let _ = self.parent_csr.take();
        if ordinal < r0 {
            if self.tombstone_bits.is_empty() {
                self.tombstone_bits.resize(r0.div_ceil(64), 0);
            }
            let word = ordinal >> 6;
            let bit = 1u64 << (ordinal & 63);
            if (self.tombstone_bits[word] & bit) != 0 {
                return;
            }
            self.tombstone_bits[word] |= bit;
            self.tombstone_count += 1;
            if let Some(hot) = self.base.hot_record(ordinal) {
                if !hot.raw_path {
                    *self.delta_dir_ref_adj.entry(hot.path).or_insert(0) -= 1;
                }
                self.tombstoned_base_exts.insert(hot.extension);
                self.ensure_overlay_for_base_name(hot.name);
                if let Some(list) = self.overlay_entries.get_mut(&hot.name) {
                    if let Some(pos) = list.iter().position(|&o| o == ordinal as u32) {
                        list.swap_remove(pos);
                    }
                }
            }
            return;
        }

        let d_idx = ordinal - r0;
        let Some(&old) = self.delta_records.get(d_idx) else {
            return;
        };
        if old.is_tombstone() {
            return;
        }
        self.delta_records[d_idx].name = TOMBSTONE_NAME_ID;
        self.delta_tombstone_count += 1;
        if let Some(list) = self.overlay_entries.get_mut(&old.name) {
            if let Some(pos) = list.iter().position(|&o| o == ordinal as u32) {
                list.swap_remove(pos);
            }
        }
        let n0 = self.base.name_count() as u32;
        if old.name >= n0 {
            self.delta_names.release(old.name - n0);
            if self.delta_names.ref_count(old.name - n0) == 0 {
                self.delta_sigs.remove(&old.name);
                self.delta_folded.remove(&old.name);
            }
        }
        let e0 = self.base.ext_count() as u32;
        if old.extension >= e0 {
            self.delta_extensions.release(old.extension - e0);
        }
        if old.raw_path {
            let w0 = self.base.raw_path_count() as u32;
            if old.path >= w0 {
                self.delta_raw_paths.release(old.path - w0);
            }
        } else {
            let d0 = self.base.dir_count() as u32;
            if old.path < d0 {
                *self.delta_dir_ref_adj.entry(old.path).or_insert(0) -= 1;
            } else {
                self.delta_parents.release(old.path - d0);
            }
        }
    }

    fn release_staged_delta_record(&mut self, rec: CompactRecord) {
        if rec.is_tombstone() {
            return;
        }
        let n0 = self.base.name_count() as u32;
        if rec.name >= n0 {
            self.delta_names.release(rec.name - n0);
        }
        let e0 = self.base.ext_count() as u32;
        if rec.extension >= e0 {
            self.delta_extensions.release(rec.extension - e0);
        }
        if rec.raw_path {
            let w0 = self.base.raw_path_count() as u32;
            if rec.path >= w0 {
                self.delta_raw_paths.release(rec.path - w0);
            }
        } else {
            let d0 = self.base.dir_count() as u32;
            if rec.path >= d0 {
                self.delta_parents.release(rec.path - d0);
            }
        }
    }

    fn acquire_delta_borrowed(
        &mut self,
        entry: &BorrowedFileEntry<'_>,
        hints: &mut InternHints,
    ) -> Result<CompactRecord, IndexError> {
        let n0 = self.base.name_count() as u32;
        let name = if let Some(base_id) = self.base.lookup_name_exact(entry.name) {
            base_id
        } else {
            let mut local_hint = hints.name.and_then(|id| id.checked_sub(n0));
            let local_id = self
                .delta_names
                .intern_with_hint(entry.name, &mut local_hint)?;
            let global = n0 + local_id;
            hints.name = Some(global);
            global
        };

        let e0 = self.base.ext_count() as u32;
        let extension = if let Some(base_id) = self.base.lookup_extension(entry.extension) {
            base_id
        } else {
            let mut local_hint = hints.extension.and_then(|id| id.checked_sub(e0));
            match self
                .delta_extensions
                .intern_with_hint(entry.extension, &mut local_hint)
            {
                Ok(local_id) => {
                    let global = e0 + local_id;
                    hints.extension = Some(global);
                    global
                }
                Err(err) => {
                    if name >= n0 {
                        self.delta_names.release(name - n0);
                    }
                    return Err(err);
                }
            }
        };

        let parent = entry.path.strip_suffix(entry.name).filter(|parent| {
            !entry.name.is_empty()
                && !entry.name.contains('/')
                && (parent.is_empty() || parent.ends_with('/'))
        });
        let raw_path = parent.is_none();
        let path_res = match parent {
            Some(parent_str) => {
                if let Some(base_dir) = self.base.dir_find_live(parent_str) {
                    Ok(base_dir)
                } else {
                    let d0 = self.base.dir_count() as u32;
                    let mut local_hint = hints.parent.and_then(|id| id.checked_sub(d0));
                    self.delta_parents
                        .intern_with_hint(parent_str, &mut local_hint)
                        .map(|local_id| {
                            let global = d0 + local_id;
                            hints.parent = Some(global);
                            global
                        })
                }
            }
            None => {
                let w0 = self.base.raw_path_count() as u32;
                let mut local_hint = hints.raw_path.and_then(|id| id.checked_sub(w0));
                self.delta_raw_paths
                    .intern_with_hint(entry.path, &mut local_hint)
                    .map(|local_id| {
                        let global = w0 + local_id;
                        hints.raw_path = Some(global);
                        global
                    })
            }
        };

        let path = match path_res {
            Ok(id) => id,
            Err(err) => {
                if name >= n0 {
                    self.delta_names.release(name - n0);
                }
                if extension >= e0 {
                    self.delta_extensions.release(extension - e0);
                }
                return Err(err);
            }
        };

        Ok(CompactRecord {
            name,
            path,
            extension,
            raw_path,
            is_dir: entry.is_dir,
            size: entry.size,
            modified: entry.modified,
            created_at: entry.created_at,
        })
    }

    fn append_delta_records(&mut self, staged: Vec<CompactRecord>) {
        if staged.is_empty() {
            return;
        }
        let _ = self.parent_csr.take();
        let n0 = self.base.name_count() as u32;
        let d0 = self.base.dir_count() as u32;
        let base_ord = self.total_record_slots();
        self.delta_records.reserve(staged.len());
        for (i, rec) in staged.into_iter().enumerate() {
            let ord = (base_ord + i) as u32;
            if !rec.raw_path && rec.path < d0 {
                *self.delta_dir_ref_adj.entry(rec.path).or_insert(0) += 1;
            }
            if rec.name < n0 {
                self.ensure_overlay_for_base_name(rec.name);
            } else {
                if self.overlay_name_set.insert(rec.name) {
                    self.overlay_names.push(rec.name);
                }
                // 增量名槽位在旧文件删除释放后可能经空闲栈复用到新文件名，
                // 此时 `overlay_name_set` 仍含该 ID，须按 `delta_sigs` 缺失独立补算签名与折叠串。
                if !self.delta_sigs.contains_key(&rec.name) {
                    if let Some(name_str) = self.delta_names.get(rec.name - n0) {
                        let folded = (!name_str.is_ascii() && crate::cjk::needs_fold(name_str))
                            .then(|| crate::cjk::fold_str(name_str).into_boxed_str());
                        let sig = crate::string_pool::NameSignature::from_name(
                            name_str,
                            folded.as_deref(),
                        );
                        self.delta_sigs.insert(rec.name, sig);
                        match folded {
                            Some(f) => {
                                self.delta_folded.insert(rec.name, f);
                            }
                            None => {
                                self.delta_folded.remove(&rec.name);
                            }
                        }
                    }
                }
            }
            self.overlay_entries.entry(rec.name).or_default().push(ord);
            self.delta_records.push(rec);
        }
    }

    fn push(&mut self, entry: FileEntry) -> Result<(), IndexError> {
        let mut hints = InternHints::default();
        let rec = self.acquire_delta_borrowed(&BorrowedFileEntry::from(&entry), &mut hints)?;
        self.append_delta_records(vec![rec]);
        Ok(())
    }

    fn add_entries(&mut self, entries: Vec<FileEntry>) -> Result<(), IndexError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut staged = Vec::with_capacity(entries.len());
        let mut hints = InternHints::default();
        for entry in &entries {
            match self.acquire_delta_borrowed(&BorrowedFileEntry::from(entry), &mut hints) {
                Ok(rec) => staged.push(rec),
                Err(err) => {
                    for r in staged {
                        self.release_staged_delta_record(r);
                    }
                    return Err(err);
                }
            }
        }
        self.append_delta_records(staged);
        Ok(())
    }

    fn find_exact_name_id(&self, name: &str) -> Option<u32> {
        if let Some(id) = self.base.lookup_name_exact(name) {
            return Some(id);
        }
        self.delta_names
            .find(name)
            .map(|local| self.base.name_count() as u32 + local)
    }

    fn find_exact_parent_id(&self, parent: &str) -> Option<u32> {
        if let Some(id) = self.base.dir_find_live(parent) {
            if self.parent_ref_count(id) > 0 {
                return Some(id);
            }
        }
        self.delta_parents
            .find(parent)
            .map(|local| self.base.dir_count() as u32 + local)
    }

    fn remove_exact_paths(&mut self, paths: &HashSet<String>) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let mut exact_ids: HashSet<(u32, u32)> = HashSet::with_capacity(paths.len());
        for path in paths {
            let (parent, name) = split_path(path);
            if !name.is_empty() {
                if let (Some(pid), Some(nid)) =
                    (self.find_exact_parent_id(parent), self.find_exact_name_id(name))
                {
                    exact_ids.insert((pid, nid));
                }
            }
        }

        let mut matched_ordinals = Vec::new();
        for &(_pid, nid) in &exact_ids {
            let entries = self.entries_for_name(nid);
            for &ord in entries {
                if let Some(hot) = self.get_hot(ord as usize) {
                    if !hot.raw_path && exact_ids.contains(&(hot.path, hot.name)) {
                        matched_ordinals.push(ord as usize);
                    }
                }
            }
        }

        let has_raw = self.base.raw_path_count() > 0 || self.delta_raw_paths.len() > 0;
        if has_raw {
            let pcsr = self.parent_csr();
            for &ord in &pcsr.raw_path_ordinals {
                if let Some(hot) = self.get_hot(ord as usize) {
                    if hot.raw_path {
                        if let Some(raw) = self.raw_path_text(hot.path) {
                            if paths.contains(raw) {
                                matched_ordinals.push(ord as usize);
                            }
                        }
                    }
                }
            }
        }

        matched_ordinals.sort_unstable();
        matched_ordinals.dedup();
        let removed = matched_ordinals.len();
        for ord in matched_ordinals {
            self.tombstone_ordinal(ord);
        }
        removed
    }

    fn rename_prefix(&mut self, old: &str, new: &str) -> Result<Option<usize>, IndexError> {
        if !old.starts_with('/') {
            return Ok(None);
        }
        let prefix = format!("{old}/");
        let (old_parent, old_name) = split_path(old);
        let fold_prefix = crate::cjk::fold_cow(&prefix);
        let mut candidates = Vec::new();

        // Collect all ordinals under `old/` subtree or exact `old` parent+name
        let mut subtree_pids: Vec<u32> = Vec::new();
        self.for_each_subtree_parent_folded(fold_prefix.as_ref(), |pid, _| {
            if self.parent_ref_count(pid) > 0 {
                subtree_pids.push(pid);
            }
        });
        let parent_exact_pid = self.find_exact_parent_id(old_parent);
        let exact_nid = (!old_name.is_empty()).then(|| self.find_exact_name_id(old_name)).flatten();

        if !subtree_pids.is_empty() {
            let pcsr = self.parent_csr();
            for &pid in &subtree_pids {
                let (base_s, ov_s) = pcsr.parent_slices(pid);
                for &ord in base_s.iter().chain(ov_s.iter()) {
                    candidates.push(ord as usize);
                }
            }
        }
        if let (Some(pid), Some(nid)) = (parent_exact_pid, exact_nid) {
            for &ord in self.entries_for_name(nid) {
                if let Some(hot) = self.get_hot(ord as usize) {
                    if !hot.raw_path && hot.path == pid {
                        candidates.push(ord as usize);
                    }
                }
            }
        }
        if self.base.raw_path_count() > 0 || self.delta_raw_paths.len() > 0 {
            let pcsr = self.parent_csr();
            for &ord in &pcsr.raw_path_ordinals {
                candidates.push(ord as usize);
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        if candidates.len() > 1_024 {
            return Ok(None);
        }

        let mut matched_entries = Vec::new();
        for ord in candidates {
            let Some(view) = self.view(ord) else {
                continue;
            };
            if view.path_equals(old) || view.path_starts_with(&prefix) {
                let mut entry = view.materialize();
                rewrite_rename(&mut entry, old, new, &prefix);
                matched_entries.push((ord, entry));
            }
        }
        if matched_entries.len() > 1_024
            || self.delta_records.len() + self.tombstone_count + matched_entries.len() * 2
                >= MMAP_DELTA_MAX_RECORDS
        {
            return Ok(None);
        }

        let mut staged = Vec::with_capacity(matched_entries.len());
        let mut hints = InternHints::default();
        for (_, entry) in &matched_entries {
            match self.acquire_delta_borrowed(&BorrowedFileEntry::from(entry), &mut hints) {
                Ok(rec) => staged.push(rec),
                Err(err) => {
                    for r in staged {
                        self.release_staged_delta_record(r);
                    }
                    return Err(err);
                }
            }
        }
        let count = matched_entries.len();
        for (ord, _) in matched_entries {
            self.tombstone_ordinal(ord);
        }
        self.append_delta_records(staged);
        Ok(Some(count))
    }

    fn collect_exact_subtree_pids(&self, prefix: &str, out: &mut Vec<u32>) {
        if let Some((start, end)) = self.base.dir_find_exact_subtree_range(prefix) {
            for pid in start..end {
                if self.parent_ref_count(pid) > 0 {
                    out.push(pid);
                }
            }
        }
        if self.delta_parents.slot_len() > 0 {
            let d0 = self.base.dir_count() as u32;
            for local_id in self.delta_parents.find_exact_subtree_pids(prefix) {
                let pid = d0 + local_id;
                if self.parent_ref_count(pid) > 0 {
                    out.push(pid);
                }
            }
        }
    }

    /// 检查当前批次是否可能命中任意 `raw_path`（如根目录 `"/"`）。
    /// 当索引仅含极少数 `raw_path`（如 `/` 扫描带来的 1 条根条目）且本次事件未触及时，直接留在 `MmapV7` 增量层，
    /// 避免每次 FSEvents 都因 `raw_path_count > 0` 回退物化为完整堆索引。
    #[allow(clippy::too_many_arguments)]
    fn any_raw_path_touched(
        &self,
        renames: &[(String, String)],
        rename_prefixes: &[String],
        excluded: &[String],
        excluded_prefixes: &[String],
        removes: &[String],
        remove_prefixes: &[String],
        creates: &[FileEntry],
    ) -> bool {
        let base_raws = self.base.raw_path_count();
        let delta_raws = self.delta_raw_paths.len();
        if base_raws == 0 && delta_raws == 0 {
            return false;
        }
        if base_raws + delta_raws > 64 {
            return true;
        }
        let touches = |raw: &str| {
            renames.iter().any(|(old, _)| raw == old)
                || rename_prefixes.iter().any(|pref| raw.starts_with(pref))
                || excluded.iter().any(|p| raw == p)
                || excluded_prefixes.iter().any(|pref| raw.starts_with(pref))
                || removes.iter().any(|p| raw == p)
                || remove_prefixes.iter().any(|pref| raw.starts_with(pref))
                || creates.iter().any(|e| raw == e.path)
        };
        for id in 0..base_raws {
            if let Some(raw) = self.base.raw_path_text(id as u32) {
                if touches(raw) {
                    return true;
                }
            }
        }
        for local in 0..self.delta_raw_paths.slot_len() {
            if let Some(raw) = self.delta_raw_paths.get(local as u32) {
                if touches(raw) {
                    return true;
                }
            }
        }
        false
    }

    fn apply_event_batch(
        &mut self,
        renames: &[(String, String)],
        excluded: &[String],
        removes: &[String],
        creates: Vec<FileEntry>,
    ) -> Result<Option<(usize, usize)>, IndexError> {
        if creates.len() + self.delta_records.len() + self.tombstone_count >= MMAP_DELTA_MAX_RECORDS
        {
            return Ok(None);
        }
        // 非规范路径时安全交回 Heap 完整路径逻辑处理。
        let is_canonical_path =
            |p: &str| !p.is_empty() && p.starts_with('/') && !p.ends_with('/') && !p.contains("//");
        if creates
            .iter()
            .any(|e| e.name.is_empty() || e.path.ends_with('/') || split_path(&e.path).1 != e.name)
            || renames.iter().any(|(old, _)| !is_canonical_path(old))
            || excluded.iter().any(|p| !is_canonical_path(p))
            || removes.iter().any(|p| !is_canonical_path(p))
        {
            return Ok(None);
        }

        let rename_prefixes: Vec<String> = renames.iter().map(|(old, _)| format!("{old}/")).collect();
        let excluded_prefixes: Vec<String> = excluded.iter().map(|p| format!("{p}/")).collect();
        let remove_prefixes: Vec<String> = removes.iter().map(|p| format!("{p}/")).collect();
        if self.any_raw_path_touched(
            renames,
            &rename_prefixes,
            excluded,
            &excluded_prefixes,
            removes,
            &remove_prefixes,
            &creates,
        ) {
            return Ok(None);
        }

        // 1. 收集所有受 renames 影响的候选记录（单文件走精确名桶，非空目录才借 DFS 区间 + parent_csr）。
        let mut rename_cands: Vec<usize> = Vec::new();
        let mut rename_subtree_pids: Vec<u32> = Vec::new();
        for ((old, _), prefix) in renames.iter().zip(&rename_prefixes) {
            let (op, on) = split_path(old);
            if !on.is_empty() {
                if let (Some(pid), Some(nid)) =
                    (self.find_exact_parent_id(op), self.find_exact_name_id(on))
                {
                    for &ord in self.entries_for_name(nid) {
                        if let Some(hot) = self.get_hot(ord as usize) {
                            if !hot.raw_path && hot.path == pid {
                                rename_cands.push(ord as usize);
                            }
                        }
                    }
                }
            }
            self.collect_exact_subtree_pids(prefix, &mut rename_subtree_pids);
        }
        if !rename_subtree_pids.is_empty() {
            rename_subtree_pids.sort_unstable();
            rename_subtree_pids.dedup();
            let pcsr = self.parent_csr();
            for &pid in &rename_subtree_pids {
                let (base_s, ov_s) = pcsr.parent_slices(pid);
                for &ord in base_s.iter().chain(ov_s.iter()) {
                    if self.get_hot(ord as usize).is_some() {
                        rename_cands.push(ord as usize);
                    }
                }
            }
        }
        rename_cands.sort_unstable();
        rename_cands.dedup();
        if self.delta_records.len() + self.tombstone_count + creates.len() + rename_cands.len() * 2
            >= MMAP_DELTA_MAX_RECORDS
        {
            return Ok(None);
        }

        let mut rename_entries: Vec<(usize, FileEntry)> = Vec::with_capacity(rename_cands.len());
        for ord in rename_cands {
            let Some(view) = self.view(ord) else {
                continue;
            };
            let mut changed: Option<FileEntry> = None;
            for ((old, new), prefix) in renames.iter().zip(&rename_prefixes) {
                let mut entry = match changed.take() {
                    Some(entry) => entry,
                    None if view.path_equals(old) || view.path_starts_with(prefix) => {
                        view.materialize()
                    }
                    None => continue,
                };
                rewrite_rename(&mut entry, old, new, prefix);
                changed = Some(entry);
            }
            if let Some(entry) = changed {
                if entry.name.is_empty()
                    || entry.path.ends_with('/')
                    || split_path(&entry.path).1 != entry.name
                {
                    return Ok(None);
                }
                rename_entries.push((ord, entry));
            }
        }

        // 2. 校验改名后目标路径是否与本批 excluded/removes/creates 冲突；极少数交叉情况直接回退 Heap 保全语义。
        if !rename_entries.is_empty() {
            let mut collision_exact: HashSet<&str> =
                HashSet::with_capacity(excluded.len() + removes.len() + creates.len());
            for p in excluded {
                collision_exact.insert(p.as_str());
            }
            for p in removes {
                collision_exact.insert(p.as_str());
            }
            for entry in &creates {
                collision_exact.insert(entry.path.as_str());
            }
            if rename_entries.iter().any(|(_, renamed)| {
                collision_exact.contains(renamed.path.as_str())
                    || excluded_prefixes
                        .iter()
                        .any(|pref| renamed.path.starts_with(pref))
                    || remove_prefixes
                        .iter()
                        .any(|pref| renamed.path.starts_with(pref))
            }) {
                return Ok(None);
            }
        }

        let rename_ordinals: HashSet<usize> =
            rename_entries.iter().map(|&(ord, _)| ord).collect();

        // 3. 收集 excluded 与 removes/upserts 待打墓碑的记录（严格区分 excluded 不计入 removed 返回值）。
        let mut excluded_subtree_pids: Vec<u32> = Vec::new();
        for pref in &excluded_prefixes {
            self.collect_exact_subtree_pids(pref, &mut excluded_subtree_pids);
        }
        let mut remove_subtree_pids: Vec<u32> = Vec::new();
        for pref in &remove_prefixes {
            self.collect_exact_subtree_pids(pref, &mut remove_subtree_pids);
        }

        let mut excluded_ordinals: HashSet<usize> = HashSet::new();
        for path in excluded {
            let (rp, rn) = split_path(path);
            if rn.is_empty() {
                continue;
            }
            if let (Some(pid), Some(nid)) =
                (self.find_exact_parent_id(rp), self.find_exact_name_id(rn))
            {
                for &ord in self.entries_for_name(nid) {
                    let ord_usize = ord as usize;
                    if rename_ordinals.contains(&ord_usize) {
                        continue;
                    }
                    if let Some(hot) = self.get_hot(ord_usize) {
                        if !hot.raw_path && hot.path == pid {
                            excluded_ordinals.insert(ord_usize);
                        }
                    }
                }
            }
        }
        if !excluded_subtree_pids.is_empty() {
            excluded_subtree_pids.sort_unstable();
            excluded_subtree_pids.dedup();
            let pcsr = self.parent_csr();
            for &pid in &excluded_subtree_pids {
                let (base_s, ov_s) = pcsr.parent_slices(pid);
                for &ord in base_s.iter().chain(ov_s.iter()) {
                    let ord_usize = ord as usize;
                    if !rename_ordinals.contains(&ord_usize) && self.get_hot(ord_usize).is_some() {
                        excluded_ordinals.insert(ord_usize);
                    }
                }
            }
        }

        let mut removed_ordinals: HashSet<usize> = HashSet::new();
        for path in removes
            .iter()
            .map(String::as_str)
            .chain(creates.iter().map(|e| e.path.as_str()))
        {
            let (rp, rn) = split_path(path);
            if rn.is_empty() {
                continue;
            }
            if let (Some(pid), Some(nid)) =
                (self.find_exact_parent_id(rp), self.find_exact_name_id(rn))
            {
                for &ord in self.entries_for_name(nid) {
                    let ord_usize = ord as usize;
                    if rename_ordinals.contains(&ord_usize)
                        || excluded_ordinals.contains(&ord_usize)
                    {
                        continue;
                    }
                    if let Some(hot) = self.get_hot(ord_usize) {
                        if !hot.raw_path && hot.path == pid {
                            removed_ordinals.insert(ord_usize);
                        }
                    }
                }
            }
        }
        if !remove_subtree_pids.is_empty() {
            remove_subtree_pids.sort_unstable();
            remove_subtree_pids.dedup();
            let pcsr = self.parent_csr();
            for &pid in &remove_subtree_pids {
                let (base_s, ov_s) = pcsr.parent_slices(pid);
                for &ord in base_s.iter().chain(ov_s.iter()) {
                    let ord_usize = ord as usize;
                    if !rename_ordinals.contains(&ord_usize)
                        && !excluded_ordinals.contains(&ord_usize)
                        && self.get_hot(ord_usize).is_some()
                    {
                        removed_ordinals.insert(ord_usize);
                    }
                }
            }
        }

        let total_new_tombstones =
            rename_entries.len() + excluded_ordinals.len() + removed_ordinals.len();
        let total_new_delta = rename_entries.len() + creates.len();
        if self.delta_records.len() + self.tombstone_count + total_new_tombstones + total_new_delta
            >= MMAP_DELTA_MAX_RECORDS
        {
            return Ok(None);
        }

        // 检查 creates 原子性：全部提前校验获取后再提交删除，保持失败零副作用
        let mut staged_creates = Vec::with_capacity(creates.len() + rename_entries.len());
        let mut hints = InternHints::default();
        for (_, entry) in &rename_entries {
            match self.acquire_delta_borrowed(&BorrowedFileEntry::from(entry), &mut hints) {
                Ok(rec) => staged_creates.push(rec),
                Err(err) => {
                    for r in staged_creates {
                        self.release_staged_delta_record(r);
                    }
                    return Err(err);
                }
            }
        }
        for entry in &creates {
            match self.acquire_delta_borrowed(&BorrowedFileEntry::from(entry), &mut hints) {
                Ok(rec) => staged_creates.push(rec),
                Err(err) => {
                    for r in staged_creates {
                        self.release_staged_delta_record(r);
                    }
                    return Err(err);
                }
            }
        }

        let removed_only_count = removed_ordinals.len();
        for (ord, _) in &rename_entries {
            self.tombstone_ordinal(*ord);
        }
        for ord in excluded_ordinals {
            self.tombstone_ordinal(ord);
        }
        for ord in removed_ordinals {
            self.tombstone_ordinal(ord);
        }
        let added = creates.len();
        self.append_delta_records(staged_creates);
        Ok(Some((added, removed_only_count)))
    }

    /// 将只读 mmap 基线及增量层按可选保留位图物化为可写堆索引。
    /// 通过 `dir_id_map` 缓存源父目录槽位到目标 `DirTree` 槽位的映射，保证每个目录仅格式化并入驻一次。
    fn materialize_filtered(
        &self,
        kept_bits: Option<&[u64]>,
        expected_live: usize,
    ) -> Result<HeapIndex, IndexError> {
        let mut out = HeapIndex::default();
        out.records.reserve(expected_live);
        out.names
            .reserve_lookup(expected_live.min(self.base.name_count() + self.delta_names.len()));
        out.parents.reserve_lookup(
            expected_live.min(self.base.dir_count() + self.delta_parents.active_len()),
        );
        out.extensions
            .reserve_lookup(self.base.ext_count() + self.delta_extensions.len());
        out.raw_paths
            .reserve_lookup(self.base.raw_path_count() + self.delta_raw_paths.len());
        let mut dir_id_map =
            vec![u32::MAX; self.base.dir_count() + self.delta_parents.slot_len()];
        let mut hints = InternHints::default();
        let mut parent_buf = String::with_capacity(256);
        let mut full_path = String::with_capacity(256);
        let total = self.total_record_slots();
        for ord in 0..total {
            if let Some(bits) = kept_bits {
                if (bits[ord >> 6] & (1u64 << (ord & 63))) == 0 {
                    continue;
                }
            }
            let Some(hot) = self.get_hot(ord) else {
                continue;
            };
            if !hot.raw_path {
                if let (Some(name), Some(ext)) =
                    (self.name_text(hot.name), self.ext_text(hot.extension))
                {
                    let pid = hot.path as usize;
                    if !name.is_empty() && !name.contains('/') && pid < dir_id_map.len() {
                        let name_id = out.names.intern_with_hint(name, &mut hints.name)?;
                        let ext_id = match out
                            .extensions
                            .intern_with_hint(ext, &mut hints.extension)
                        {
                            Ok(id) => id,
                            Err(err) => {
                                out.names.release(name_id);
                                return Err(err);
                            }
                        };
                        let mapped = dir_id_map[pid];
                        let parent_id = if mapped != u32::MAX {
                            out.parents.retain_live_id(mapped)
                        } else {
                            parent_buf.clear();
                            if !self.format_parent_into(hot.path, &mut parent_buf) {
                                out.names.release(name_id);
                                out.extensions.release(ext_id);
                                continue;
                            }
                            match out.parents.intern(&parent_buf) {
                                Ok(hid) => {
                                    dir_id_map[pid] = hid;
                                    Ok(hid)
                                }
                                Err(err) => Err(err),
                            }
                        };
                        let parent_id = match parent_id {
                            Ok(id) => id,
                            Err(err) => {
                                out.names.release(name_id);
                                out.extensions.release(ext_id);
                                return Err(err);
                            }
                        };
                        out.records.push(CompactRecord {
                            name: name_id,
                            path: parent_id,
                            extension: ext_id,
                            raw_path: false,
                            is_dir: hot.is_dir,
                            size: self.size(ord),
                            modified: self.modified(ord),
                            created_at: self.created_at(ord),
                        });
                        continue;
                    }
                }
            }
            let Some(view) = self.view(ord) else {
                continue;
            };
            view.path_into(&mut full_path);
            let entry = BorrowedFileEntry {
                name: view.name,
                path: &full_path,
                is_dir: view.is_dir,
                size: view.size,
                modified: view.modified,
                created_at: view.created_at,
                extension: view.extension,
            };
            let rec = out.acquire_borrowed_with_hints(&entry, &mut hints)?;
            out.records.push(rec);
        }
        Ok(out)
    }

    fn materialize_to_heap(&self) -> Result<HeapIndex, IndexError> {
        self.materialize_filtered(None, self.len())
    }

    /// 两阶段只读裁剪：先在紧凑位图中标记存活条目（无任何堆索引分配），
    /// 若无需剔除任何条目则直接返回 `Ok(None)` 维持 mmap 状态；否则仅物化保留集合。
    fn build_pruned_heap(
        &self,
        keep: &mut impl FnMut(&str, bool) -> bool,
    ) -> Result<Option<(HeapIndex, usize)>, IndexError> {
        let total = self.total_record_slots();
        let mut kept_bits = vec![0u64; total.div_ceil(64)];
        let mut retained = 0usize;
        let mut removed = 0usize;
        let mut path_buf = String::with_capacity(256);
        let mut last_pid: Option<u32> = None;
        let mut parent_len = 0usize;
        for ord in 0..total {
            let Some(hot) = self.get_hot(ord) else {
                continue;
            };
            let is_kept = if hot.raw_path {
                let Some(raw) = self.raw_path_text(hot.path) else {
                    continue;
                };
                keep(raw, hot.is_dir)
            } else {
                let Some(name) = self.name_text(hot.name) else {
                    continue;
                };
                if last_pid == Some(hot.path) {
                    path_buf.truncate(parent_len);
                } else {
                    path_buf.clear();
                    if !self.format_parent_into(hot.path, &mut path_buf) {
                        last_pid = None;
                        continue;
                    }
                    parent_len = path_buf.len();
                    last_pid = Some(hot.path);
                }
                path_buf.push_str(name);
                keep(&path_buf, hot.is_dir)
            };
            if is_kept {
                kept_bits[ord >> 6] |= 1u64 << (ord & 63);
                retained += 1;
            } else {
                removed += 1;
            }
        }
        if removed == 0 {
            return Ok(None);
        }
        let heap = self.materialize_filtered(Some(&kept_bits), retained)?;
        Ok(Some((heap, removed)))
    }

    fn encode_cache(&self) -> Vec<u8> {
        let heap = self
            .materialize_to_heap()
            .expect("materialize mmap v7 index for legacy cache encoding");
        heap.encode_cache()
    }
}

enum IndexBacking {
    Heap(Box<HeapIndex>),
    MmapV7(Box<MmapV7State>),
}

pub struct CompactIndex {
    backing: IndexBacking,
}

impl Default for CompactIndex {
    fn default() -> Self {
        Self {
            backing: IndexBacking::Heap(Box::default()),
        }
    }
}

impl CompactIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn from_v7(base: std::sync::Arc<crate::v7_format::MmapV7Base>) -> Self {
        Self {
            backing: IndexBacking::MmapV7(Box::new(MmapV7State::from_base(base))),
        }
    }

    #[inline]
    pub(crate) fn is_mmap_v7(&self) -> bool {
        matches!(self.backing, IndexBacking::MmapV7(_))
    }

    #[inline]
    pub(crate) fn should_remmap_after_persist(&self) -> bool {
        match &self.backing {
            IndexBacking::Heap(_) => true,
            IndexBacking::MmapV7(state) => state.has_delta(),
        }
    }

    #[inline]
    pub fn v7_section_sizes(&self) -> Option<Vec<(&'static str, usize)>> {
        match &self.backing {
            IndexBacking::Heap(_) => None,
            IndexBacking::MmapV7(state) => Some(state.base.section_sizes()),
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn mmap_file_bytes(&self) -> usize {
        match &self.backing {
            IndexBacking::Heap(_) => 0,
            IndexBacking::MmapV7(state) => state.base.mmap_bytes_len(),
        }
    }

    pub fn from_entries(entries: impl IntoIterator<Item = FileEntry>) -> Result<Self, IndexError> {
        HeapIndex::from_entries(entries).map(|heap| Self {
            backing: IndexBacking::Heap(Box::new(heap)),
        })
    }

    pub(crate) fn from_borrowed_entries<'a>(
        entries: impl IntoIterator<Item = BorrowedFileEntry<'a>>,
    ) -> Result<Self, IndexError> {
        HeapIndex::from_borrowed_entries(entries).map(|heap| Self {
            backing: IndexBacking::Heap(Box::new(heap)),
        })
    }

    fn as_heap_mut(&mut self) -> &mut HeapIndex {
        if let IndexBacking::MmapV7(state) = &self.backing {
            let heap = state
                .materialize_to_heap()
                .expect("valid v7 index materialization");
            self.backing = IndexBacking::Heap(Box::new(heap));
        }
        match &mut self.backing {
            IndexBacking::Heap(h) => h,
            IndexBacking::MmapV7(_) => unreachable!(),
        }
    }

    fn maybe_materialize_delta(&mut self) {
        let should = match &self.backing {
            IndexBacking::MmapV7(state) => state.should_materialize_delta(),
            IndexBacking::Heap(_) => false,
        };
        if should {
            let _ = self.as_heap_mut();
        }
    }

    #[inline]
    pub(crate) fn ranked_handle(&self) -> RankedHandle {
        match &self.backing {
            IndexBacking::Heap(h) => RankedHandle::Heap(h.ranked_index()),
            IndexBacking::MmapV7(s) => RankedHandle::MmapV7(std::sync::Arc::clone(&s.base)),
        }
    }

    #[inline]
    pub(crate) fn query_view(&self) -> QueryView<'_> {
        match &self.backing {
            IndexBacking::Heap(h) => QueryView::Heap(h.query_index()),
            IndexBacking::MmapV7(s) => QueryView::MmapV7(s),
        }
    }

    #[inline]
    pub(crate) fn record_store(&self) -> RecordStore<'_> {
        match &self.backing {
            IndexBacking::Heap(h) => RecordStore::Heap(&h.records),
            IndexBacking::MmapV7(s) => RecordStore::MmapV7(s),
        }
    }

    #[inline]
    pub(crate) fn record_name_hot(&self, hot: HotRecord) -> &str {
        match &self.backing {
            IndexBacking::Heap(h) => h.record_name_hot(hot),
            IndexBacking::MmapV7(s) => s.record_name_hot(hot),
        }
    }

    #[inline]
    pub(crate) fn record_parent_cow_hot(&self, hot: HotRecord) -> std::borrow::Cow<'_, str> {
        match &self.backing {
            IndexBacking::Heap(h) => h.record_parent_cow_hot(hot),
            IndexBacking::MmapV7(s) => s.record_parent_cow_hot(hot),
        }
    }

    #[inline]
    pub(crate) fn record_parent_meta_hot(&self, hot: HotRecord) -> (usize, bool) {
        match &self.backing {
            IndexBacking::Heap(h) => h.record_parent_meta_hot(hot),
            IndexBacking::MmapV7(s) => s.record_parent_meta_hot(hot),
        }
    }

    #[inline]
    pub(crate) fn parent_meta(&self, pid: u32) -> (usize, bool) {
        match &self.backing {
            IndexBacking::Heap(h) => h.parents.meta(pid).unwrap_or((0, false)),
            IndexBacking::MmapV7(s) => {
                let d0 = s.base.dir_count() as u32;
                if pid < d0 {
                    s.base.dir_meta(pid).unwrap_or((0, false))
                } else {
                    s.delta_parents.meta(pid - d0).unwrap_or((0, false))
                }
            }
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn query_index(&self) -> &QueryIndex {
        match &self.backing {
            IndexBacking::Heap(h) => h.query_index(),
            IndexBacking::MmapV7(_) => panic!("query_index() is unavailable on MmapV7"),
        }
    }

    #[inline]
    pub(crate) fn name_text(&self, name_id: u32) -> Option<&str> {
        match &self.backing {
            IndexBacking::Heap(h) => h.name_text(name_id),
            IndexBacking::MmapV7(s) => s.name_text(name_id),
        }
    }

    pub fn warm_query_index(&self) {
        if let IndexBacking::Heap(h) = &self.backing {
            h.warm_query_index();
        }
    }

    #[doc(hidden)]
    pub fn debug_ranked_identity(&self) -> usize {
        match &self.backing {
            IndexBacking::Heap(h) => h.debug_ranked_identity(),
            IndexBacking::MmapV7(s) => std::sync::Arc::as_ptr(&s.base) as usize,
        }
    }

    #[inline]
    pub(crate) fn name_entry(&self, name_id: u32) -> Option<(&str, Option<&str>)> {
        match &self.backing {
            IndexBacking::Heap(h) => h.name_entry(name_id),
            IndexBacking::MmapV7(s) => s.name_entry(name_id),
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn entries_for_name(&self, name_id: u32) -> &[u32] {
        self.query_view().entries(name_id)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn bucket_for_name(&self, name_id: u32) -> CsrBucket<'_> {
        self.query_view().bucket(name_id)
    }

    #[inline]
    pub(crate) fn parent_csr(&self) -> &ParentCsr {
        match &self.backing {
            IndexBacking::Heap(h) => h.parent_csr(),
            IndexBacking::MmapV7(s) => s.parent_csr(),
        }
    }

    #[inline]
    pub(crate) fn parent_csr_if_ready(&self) -> Option<&ParentCsr> {
        match &self.backing {
            IndexBacking::Heap(h) => h.parent_csr_if_ready(),
            IndexBacking::MmapV7(s) => s.parent_csr.get(),
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn parents_tree(&self) -> &DirTree {
        match &self.backing {
            IndexBacking::Heap(h) => &h.parents,
            IndexBacking::MmapV7(_) => panic!("parents_tree() is unavailable on MmapV7"),
        }
    }

    #[inline]
    pub(crate) fn parent_into(&self, parent_id: u32, output: &mut String) -> bool {
        match &self.backing {
            IndexBacking::Heap(h) => h.parent_into(parent_id, output),
            IndexBacking::MmapV7(s) => s.parent_into(parent_id, output),
        }
    }

    #[inline]
    pub(crate) fn parent_slot_len(&self) -> usize {
        match &self.backing {
            IndexBacking::Heap(h) => h.parent_slot_len(),
            IndexBacking::MmapV7(s) => s.parent_slot_len(),
        }
    }

    #[inline]
    pub(crate) fn parent_ref_count(&self, parent_id: u32) -> usize {
        match &self.backing {
            IndexBacking::Heap(h) => h.parent_ref_count(parent_id),
            IndexBacking::MmapV7(s) => s.parent_ref_count(parent_id),
        }
    }

    pub fn push(&mut self, entry: FileEntry) -> Result<(), IndexError> {
        match &mut self.backing {
            IndexBacking::Heap(h) => h.push(entry),
            IndexBacking::MmapV7(s) => {
                s.push(entry)?;
                self.maybe_materialize_delta();
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_borrowed_with_hints(
        &mut self,
        name: &str,
        path: &str,
        is_dir: bool,
        size: u64,
        modified: u64,
        created_at: u64,
        extension: &str,
        hints: &mut InternHints,
    ) -> Result<(), IndexError> {
        self.as_heap_mut().push_borrowed_with_hints(
            name, path, is_dir, size, modified, created_at, extension, hints,
        )
    }

    pub fn len(&self) -> usize {
        match &self.backing {
            IndexBacking::Heap(h) => h.len(),
            IndexBacking::MmapV7(s) => s.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn view(&self, id: EntryId) -> Option<EntryView<'_>> {
        match &self.backing {
            IndexBacking::Heap(h) => h.view(id),
            IndexBacking::MmapV7(s) => s.view(id.0),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (EntryId, EntryView<'_>)> {
        let total = self.record_store().len();
        (0..total).filter_map(move |ordinal| {
            self.view(EntryId(ordinal))
                .map(|view| (EntryId(ordinal), view))
        })
    }

    pub fn names(&self) -> impl Iterator<Item = (EntryId, &str)> {
        let total = self.record_store().len();
        (0..total).filter_map(move |ordinal| {
            let store = self.record_store();
            let hot = store.get_hot(ordinal)?;
            self.name_text(hot.name)
                .map(|name| (EntryId(ordinal), name))
        })
    }

    #[cfg(test)]
    pub fn records(&self) -> &[CompactRecord] {
        match &self.backing {
            IndexBacking::Heap(h) => &h.records,
            IndexBacking::MmapV7(_) => panic!("records() slice is unavailable on MmapV7"),
        }
    }

    #[cfg(test)]
    pub fn record_name(&self, record: &CompactRecord) -> &str {
        match &self.backing {
            IndexBacking::Heap(h) => h.record_name_hot(HotRecord::from_compact(record)),
            IndexBacking::MmapV7(_) => panic!("record_name() is unavailable on MmapV7"),
        }
    }

    #[cfg(test)]
    pub fn record_parent_cow(&self, record: &CompactRecord) -> std::borrow::Cow<'_, str> {
        match &self.backing {
            IndexBacking::Heap(h) => h.record_parent_cow_hot(HotRecord::from_compact(record)),
            IndexBacking::MmapV7(_) => panic!("record_parent_cow() is unavailable on MmapV7"),
        }
    }

    pub fn extension_id(&self, ext: &str) -> Option<u32> {
        match &self.backing {
            IndexBacking::Heap(h) => h.extension_id(ext),
            IndexBacking::MmapV7(s) => s.extension_id(ext),
        }
    }

    pub fn evaluate_extensions(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        match &self.backing {
            IndexBacking::Heap(h) => h.evaluate_extensions(predicate),
            IndexBacking::MmapV7(s) => s.evaluate_extensions(predicate),
        }
    }

    pub(crate) fn evaluate_parents_dfs<T: Copy>(
        &self,
        default: T,
        eval: impl FnMut(&str) -> (T, bool),
    ) -> Vec<T> {
        match &self.backing {
            IndexBacking::Heap(h) => h.evaluate_parents_dfs(default, eval),
            IndexBacking::MmapV7(s) => s.evaluate_parents_dfs(default, eval),
        }
    }

    pub(crate) fn collect_subtree_parent_mask(&self, patterns: &[&str]) -> Vec<bool> {
        match &self.backing {
            IndexBacking::Heap(h) => h.collect_subtree_parent_mask(patterns),
            IndexBacking::MmapV7(s) => s.collect_subtree_parent_mask(patterns),
        }
    }

    pub(crate) fn for_each_subtree_parent_folded(
        &self,
        folded_pattern: &str,
        visit: impl FnMut(u32, bool),
    ) {
        match &self.backing {
            IndexBacking::Heap(h) => h.for_each_subtree_parent_folded(folded_pattern, visit),
            IndexBacking::MmapV7(s) => s.for_each_subtree_parent_folded(folded_pattern, visit),
        }
    }

    pub(crate) fn dfs_subtree_chunks(&self, max_chunk: usize) -> Vec<(usize, usize)> {
        match &self.backing {
            IndexBacking::Heap(h) => h.dfs_subtree_chunks(max_chunk),
            IndexBacking::MmapV7(s) => s.dfs_subtree_chunks(max_chunk),
        }
    }

    pub(crate) fn eval_dfs_collect_chunk<T: Copy>(
        &self,
        start_dfs: usize,
        end_dfs: usize,
        keep: impl Fn(T) -> bool,
        eval: &mut impl FnMut(&str) -> (T, bool),
        hits: &mut Vec<(u32, T)>,
    ) {
        match &self.backing {
            IndexBacking::Heap(h) => h.eval_dfs_collect_chunk(start_dfs, end_dfs, keep, eval, hits),
            IndexBacking::MmapV7(s) => {
                s.eval_dfs_collect_chunk(start_dfs, end_dfs, keep, eval, hits);
            }
        }
    }

    pub(crate) fn evaluate_name_mask(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        match &self.backing {
            IndexBacking::Heap(h) => h.evaluate_name_mask(predicate),
            IndexBacking::MmapV7(s) => s.evaluate_name_mask(predicate),
        }
    }

    pub(crate) fn evaluate_raw_path_mask(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        match &self.backing {
            IndexBacking::Heap(h) => h.evaluate_raw_path_mask(predicate),
            IndexBacking::MmapV7(s) => s.evaluate_raw_path_mask(predicate),
        }
    }

    pub fn materialize(&self, id: EntryId) -> Result<FileEntry, IndexError> {
        Ok(self
            .view(id)
            .ok_or(IndexError::InvalidReference)?
            .materialize())
    }

    pub fn path_into(&self, id: EntryId, output: &mut String) -> Result<(), IndexError> {
        self.view(id)
            .ok_or(IndexError::InvalidReference)?
            .path_into(output);
        Ok(())
    }

    pub fn remove_matching(&mut self, predicate: impl FnMut(EntryView<'_>) -> bool) -> usize {
        self.as_heap_mut().remove_matching(predicate)
    }

    pub fn remove_exact_paths(&mut self, paths: &HashSet<String>) -> usize {
        match &mut self.backing {
            IndexBacking::Heap(h) => h.remove_exact_paths(paths),
            IndexBacking::MmapV7(s) => {
                let removed = s.remove_exact_paths(paths);
                self.maybe_materialize_delta();
                removed
            }
        }
    }

    pub fn add_entries(&mut self, entries: Vec<FileEntry>) -> Result<(), IndexError> {
        match &mut self.backing {
            IndexBacking::Heap(h) => h.add_entries(entries),
            IndexBacking::MmapV7(s) => {
                if entries.len() + s.delta_records.len() + s.tombstone_count >= MMAP_DELTA_MAX_RECORDS {
                    return self.as_heap_mut().add_entries(entries);
                }
                s.add_entries(entries)?;
                self.maybe_materialize_delta();
                Ok(())
            }
        }
    }

    pub fn upsert_batch(
        &mut self,
        entries: Vec<FileEntry>,
        predicate: impl FnMut(EntryView<'_>) -> bool,
    ) -> Result<usize, IndexError> {
        self.as_heap_mut().upsert_batch(entries, predicate)
    }

    pub fn rename_prefix(&mut self, old: &str, new: &str) -> Result<usize, IndexError> {
        match &mut self.backing {
            IndexBacking::Heap(h) => h.rename_prefix(old, new),
            IndexBacking::MmapV7(s) => {
                if let Some(count) = s.rename_prefix(old, new)? {
                    self.maybe_materialize_delta();
                    return Ok(count);
                }
                self.as_heap_mut().rename_prefix(old, new)
            }
        }
    }

    pub fn rebase_mount_root(&mut self, old_root: &str, new_root: &str) -> Result<usize, IndexError> {
        self.as_heap_mut().rebase_mount_root(old_root, new_root)
    }

    pub fn apply_event_batch(
        &mut self,
        renames: &[(String, String)],
        excluded: &[String],
        removes: &[String],
        creates: Vec<FileEntry>,
    ) -> Result<(usize, usize), IndexError> {
        let res = match &mut self.backing {
            IndexBacking::Heap(h) => return h.apply_event_batch(renames, excluded, removes, creates),
            IndexBacking::MmapV7(s) => s.apply_event_batch(renames, excluded, removes, creates.clone())?,
        };
        if let Some(counts) = res {
            self.maybe_materialize_delta();
            return Ok(counts);
        }
        self.as_heap_mut()
            .apply_event_batch(renames, excluded, removes, creates)
    }

    pub fn retain_paths(&mut self, keep: impl FnMut(&str, bool) -> bool) -> usize {
        self.as_heap_mut().retain_paths(keep)
    }

    /// 供调用方在持有读锁期间完成 mmap 索引的非阻塞预裁剪。
    /// 返回 `None` 表示当前已是堆态索引；返回 `Some((None, 0))` 表示无需剔除任何条目。
    pub(crate) fn try_build_pruned_mmap_v7(
        &self,
        keep: &mut impl FnMut(&str, bool) -> bool,
    ) -> Option<(Option<Self>, usize)> {
        let IndexBacking::MmapV7(s) = &self.backing else {
            return None;
        };
        match s
            .build_pruned_heap(keep)
            .expect("valid v7 index prune materialization")
        {
            None => Some((None, 0)),
            Some((heap, removed)) => Some((
                Some(Self {
                    backing: IndexBacking::Heap(Box::new(heap)),
                }),
                removed,
            )),
        }
    }

    pub fn has_children(&self, dir: &str) -> bool {
        match &self.backing {
            IndexBacking::Heap(h) => h.has_children(dir),
            IndexBacking::MmapV7(s) => s.has_children(dir),
        }
    }

    pub fn direct_children(&self, dir: &str) -> Vec<DirectChildSnapshot> {
        match &self.backing {
            IndexBacking::Heap(h) => h.direct_children(dir),
            IndexBacking::MmapV7(s) => s.direct_children(dir),
        }
    }

    pub fn resolve_dir_path_ci(&self, dir: &str) -> Option<String> {
        match &self.backing {
            IndexBacking::Heap(h) => h.resolve_dir_path_ci(dir),
            IndexBacking::MmapV7(s) => s.resolve_dir_path_ci(dir),
        }
    }

    pub fn pool_counts(&self) -> (usize, usize, usize, usize) {
        match &self.backing {
            IndexBacking::Heap(h) => h.pool_counts(),
            IndexBacking::MmapV7(s) => s.pool_counts(),
        }
    }

    pub fn memory_stats(&self) -> IndexMemoryStats {
        match &self.backing {
            IndexBacking::Heap(h) => h.memory_stats(),
            IndexBacking::MmapV7(s) => s.memory_stats(),
        }
    }

    pub fn validate(&self) -> Result<(), IndexError> {
        match &self.backing {
            IndexBacking::Heap(h) => h.validate(),
            IndexBacking::MmapV7(s) => s.validate(),
        }
    }

    pub(crate) fn encode_cache(&self) -> Vec<u8> {
        match &self.backing {
            IndexBacking::Heap(h) => h.encode_cache(),
            IndexBacking::MmapV7(s) => s.encode_cache(),
        }
    }

    pub(crate) fn write_v7<W: std::io::Write>(
        &self,
        writer: &mut W,
        checkpoint: Option<(u64, u64)>,
        scope_snapshot_json: Option<&[u8]>,
    ) -> Result<(), crate::v7_format::V7Error> {
        match &self.backing {
            IndexBacking::Heap(h) => h.write_v7(writer, checkpoint, scope_snapshot_json),
            IndexBacking::MmapV7(s) => {
                if !s.has_delta() {
                    return s
                        .base
                        .write_clean_copy(writer, checkpoint, scope_snapshot_json);
                }
                let heap = s.materialize_to_heap()?;
                let large = heap.len() >= 65_536;
                let res = heap.write_v7(writer, checkpoint, scope_snapshot_json);
                drop(heap);
                if large {
                    crate::memory::release_allocator_memory();
                }
                res
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn from_cache(cache: CacheIndex) -> Result<Self, IndexError> {
        HeapIndex::from_cache(cache).map(|heap| Self {
            backing: IndexBacking::Heap(Box::new(heap)),
        })
    }

    pub(crate) fn from_borrowed_cache(cache: BorrowedCacheIndex<'_>) -> Result<Self, IndexError> {
        HeapIndex::from_borrowed_cache(cache).map(|heap| Self {
            backing: IndexBacking::Heap(Box::new(heap)),
        })
    }

    #[allow(dead_code)]
    pub(crate) fn shrink_slots_for_profile(&mut self) {
        let h = self.as_heap_mut();
        h.names.shrink_slots();
        h.parents.shrink_slots();
        h.extensions.shrink_slots();
        h.raw_paths.shrink_slots();
    }

    #[allow(dead_code)]
    pub(crate) fn from_reserved_entries_for_profile<'a>(
        entries: Vec<BorrowedFileEntry<'a>>,
        capacities: [usize; 4],
    ) -> Result<Self, IndexError> {
        let mut h = HeapIndex::default();
        h.names.reserve_lookup(capacities[0]);
        h.parents.reserve_lookup(capacities[1]);
        h.extensions.reserve_lookup(capacities[2]);
        h.raw_paths.reserve_lookup(capacities[3]);
        h.records.reserve(entries.len());
        let mut hints = InternHints::default();
        for entry in entries {
            let record = h.acquire_borrowed_with_hints(&entry, &mut hints)?;
            h.records.push(record);
        }
        Ok(Self {
            backing: IndexBacking::Heap(Box::new(h)),
        })
    }

    #[cfg(test)]
    fn heap(&self) -> &HeapIndex {
        match &self.backing {
            IndexBacking::Heap(h) => h,
            IndexBacking::MmapV7(_) => panic!("expected Heap backing in test"),
        }
    }

    #[cfg(test)]
    fn heap_mut(&mut self) -> &mut HeapIndex {
        self.as_heap_mut()
    }

    #[cfg(test)]
    fn rebase_fallback(&mut self, old_clean: &str, new_clean: &str) -> Result<usize, IndexError> {
        self.heap_mut().rebase_fallback(old_clean, new_clean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_cache_decode_borrows_strings_and_compact_outlives_payload() {
        let originals = vec![
            FileEntry {
                name: "中文.rs".into(),
                path: "/space dir/中文.rs".into(),
                extension: "rs".into(),
                is_dir: false,
                size: u64::MAX,
                modified: u64::MAX,
                created_at: u64::MAX,
            },
            FileEntry {
                name: "alias".into(),
                path: "/actual".into(),
                extension: "".into(),
                is_dir: true,
                size: 0,
                modified: 0,
                created_at: 0,
            },
        ];
        let compact = {
            let payload = bitcode::encode(&originals);
            let decoded: Vec<BorrowedFileEntry<'_>> = bitcode::decode(&payload).unwrap();
            let payload_start = payload.as_ptr() as usize;
            let payload_end = payload_start + payload.len();
            for record in &decoded {
                for text in [record.name, record.path, record.extension] {
                    if !text.is_empty() {
                        assert!((payload_start..payload_end).contains(&(text.as_ptr() as usize)));
                        assert!(text.as_ptr() as usize + text.len() <= payload_end);
                    }
                }
            }
            CompactIndex::from_borrowed_entries(decoded).unwrap()
        };
        for (ordinal, original) in originals.iter().enumerate() {
            assert_eq!(&compact.materialize(EntryId(ordinal)).unwrap(), original);
        }
        compact.validate().unwrap();
    }

    // 经编码再按 CacheIndex 解码：顺带守住借用编码与读取侧的线格式一致。
    fn cache_fixture() -> CacheIndex {
        let encoded = CompactIndex::from_entries([FileEntry {
            name: "main.rs".into(),
            path: "/src/main.rs".into(),
            extension: "rs".into(),
            is_dir: false,
            size: u64::MAX,
            modified: u64::MAX,
            created_at: u64::MAX,
        }])
        .unwrap()
        .encode_cache();
        bitcode::decode(&encoded).unwrap()
    }

    #[test]
    fn borrowed_cache_encoding_matches_owned() {
        let encoded = CompactIndex::from_entries([
            FileEntry {
                name: "main.rs".into(),
                path: "/src/main.rs".into(),
                extension: "rs".into(),
                is_dir: false,
                size: 1,
                modified: 2,
                created_at: 3,
            },
            FileEntry {
                name: "src".into(),
                path: "/src".into(),
                extension: String::new(),
                is_dir: true,
                size: 0,
                modified: 0,
                created_at: 0,
            },
            FileEntry {
                name: "报告\u{1F4C4}.txt".into(),
                path: "/文档/报告\u{1F4C4}.txt".into(),
                extension: "txt".into(),
                is_dir: false,
                size: 4,
                modified: 5,
                created_at: 6,
            },
        ])
        .unwrap()
        .encode_cache();
        let owned: CacheIndex = bitcode::decode(&encoded).unwrap();
        assert_eq!(bitcode::encode(&owned), encoded);
    }

    #[test]
    fn cache_rejects_each_out_of_range_reference() {
        for field in 0..4 {
            let mut cache = cache_fixture();
            match field {
                0 => cache.records[0].name = u32::MAX,
                1 => cache.records[0].extension = u32::MAX,
                2 => cache.records[0].path = u32::MAX,
                _ => cache.records[0].raw_path = true,
            }
            assert!(matches!(
                CompactIndex::from_cache(cache),
                Err(IndexError::InvalidReference)
            ));
        }
    }

    #[test]
    fn cache_rejects_duplicate_and_unused_strings() {
        let mut duplicate = cache_fixture();
        duplicate.names.push(duplicate.names[0].clone());
        let mut second = duplicate.records[0];
        second.name = 1;
        duplicate.records.push(second);
        assert!(matches!(
            CompactIndex::from_cache(duplicate),
            Err(IndexError::InvalidReference)
        ));

        let mut unused = cache_fixture();
        unused.parents.push("/unused/".into());
        assert!(matches!(
            CompactIndex::from_cache(unused),
            Err(IndexError::InvalidReference)
        ));
    }

    #[test]
    fn cache_rejects_invalid_split_path_representation() {
        for field in 0..3 {
            let mut cache = cache_fixture();
            match field {
                0 => cache.parents[0] = "/src".into(),
                1 => cache.names[0] = "sub/main.rs".into(),
                _ => cache.names[0].clear(),
            }
            assert!(matches!(
                CompactIndex::from_cache(cache),
                Err(IndexError::InvalidReference)
            ));
        }
    }

    #[test]
    fn rebase_mount_root_handles_root_entry_subpaths_and_cache_roundtrip() {
        let entries = vec![
            FileEntry {
                name: "Share".into(),
                path: "/Volumes/Share".into(),
                is_dir: true,
                size: 0,
                modified: 10,
                created_at: 1,
                extension: "".into(),
            },
            FileEntry {
                name: "a.txt".into(),
                path: "/Volumes/Share/a.txt".into(),
                is_dir: false,
                size: 5,
                modified: 20,
                created_at: 2,
                extension: "txt".into(),
            },
            FileEntry {
                name: "b.rs".into(),
                path: "/Volumes/Share/sub/b.rs".into(),
                is_dir: false,
                size: 9,
                modified: 30,
                created_at: 3,
                extension: "rs".into(),
            },
        ];
        let mut index = CompactIndex::from_entries(entries).unwrap();
        index.rebase_mount_root("/Volumes/Share", "/Volumes/Share-1").unwrap();
        let encoded = index.encode_cache();
        let cache: CacheIndex = bitcode::decode(&encoded).unwrap();
        let reloaded = CompactIndex::from_cache(cache).unwrap();
        let paths: Vec<String> = (0..reloaded.len())
            .map(|i| reloaded.view(EntryId(i)).unwrap().materialize().path)
            .collect();
        assert!(paths.contains(&"/Volumes/Share-1".to_string()));
        assert!(paths.contains(&"/Volumes/Share-1/a.txt".to_string()));
        assert!(paths.contains(&"/Volumes/Share-1/sub/b.rs".to_string()));
        let hit_paths: Vec<String> = crate::search::path_search::search_index(
            &reloaded,
            &crate::search::path_query::PathQuery::parse_with_case("in:/Volumes/Share-1 b.rs", false).unwrap(),
            &crate::search::CompiledRecordFilter::default(),
            10,
            false,
            false,
        )
        .into_iter()
        .map(|r| r.entry.path)
        .collect();
        assert_eq!(hit_paths, vec!["/Volumes/Share-1/sub/b.rs"]);
    }

    #[test]
    fn rebase_mount_root_reverse_and_boundary_safety() {
        let entries = vec![
            FileEntry {
                name: "Share".into(),
                path: "/Volumes/Share".into(),
                is_dir: true,
                size: 0,
                modified: 10,
                created_at: 1,
                extension: "".into(),
            },
            FileEntry {
                name: "a.txt".into(),
                path: "/Volumes/Share/a.txt".into(),
                is_dir: false,
                size: 5,
                modified: 20,
                created_at: 2,
                extension: "txt".into(),
            },
            FileEntry {
                name: "b.rs".into(),
                path: "/Volumes/Share/sub/b.rs".into(),
                is_dir: false,
                size: 9,
                modified: 30,
                created_at: 3,
                extension: "rs".into(),
            },
            FileEntry {
                name: "other.txt".into(),
                path: "/Volumes/ShareExtra/other.txt".into(),
                is_dir: false,
                size: 3,
                modified: 40,
                created_at: 4,
                extension: "txt".into(),
            },
        ];
        let mut index = CompactIndex::from_entries(entries).unwrap();
        let count = index.rebase_mount_root("/Volumes/Share", "/Volumes/Share-1").unwrap();
        assert_eq!(count, 3);

        // Boundary check: /Volumes/ShareExtra/other.txt must NOT be modified
        let paths: Vec<String> = (0..index.len())
            .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
            .collect();
        assert!(paths.contains(&"/Volumes/ShareExtra/other.txt".to_string()));
        assert!(!paths.contains(&"/Volumes/Share-1Extra/other.txt".to_string()));
        assert!(paths.contains(&"/Volumes/Share-1".to_string()));
        assert!(paths.contains(&"/Volumes/Share-1/a.txt".to_string()));
        assert!(paths.contains(&"/Volumes/Share-1/sub/b.rs".to_string()));

        // Invariants must strictly hold
        index.validate().unwrap();

        // Reverse rebase back to /Volumes/Share
        let reverse_count = index.rebase_mount_root("/Volumes/Share-1", "/Volumes/Share").unwrap();
        assert_eq!(reverse_count, 3);

        let restored_paths: Vec<String> = (0..index.len())
            .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
            .collect();
        assert!(restored_paths.contains(&"/Volumes/Share".to_string()));
        assert!(restored_paths.contains(&"/Volumes/Share/a.txt".to_string()));
        assert!(restored_paths.contains(&"/Volumes/Share/sub/b.rs".to_string()));
        assert!(restored_paths.contains(&"/Volumes/ShareExtra/other.txt".to_string()));

        index.validate().unwrap();
        let encoded = index.encode_cache();
        let cache: CacheIndex = bitcode::decode(&encoded).unwrap();
        let reloaded = CompactIndex::from_cache(cache).unwrap();
        assert_eq!(reloaded.len(), 4);
    }

    #[test]
    fn rebase_fallback_accurate_count_on_rebuilt_records() {
        let entries = vec![
            FileEntry {
                name: "Share".into(),
                path: "/Volumes/Share".into(),
                is_dir: true,
                size: 0,
                modified: 10,
                created_at: 1,
                extension: "".into(),
            },
            FileEntry {
                name: "a.txt".into(),
                path: "/Volumes/Share/a.txt".into(),
                is_dir: false,
                size: 5,
                modified: 20,
                created_at: 2,
                extension: "txt".into(),
            },
            FileEntry {
                name: "other.txt".into(),
                path: "/Volumes/Other/other.txt".into(),
                is_dir: false,
                size: 3,
                modified: 40,
                created_at: 4,
                extension: "txt".into(),
            },
        ];
        let mut index = CompactIndex::from_entries(entries).unwrap();
        let count = index.rebase_fallback("/Volumes/Share", "/Volumes/Share-1").unwrap();
        assert_eq!(count, 2);
        assert_eq!(index.len(), 3);
        index.validate().unwrap();

        let paths: Vec<String> = (0..index.len())
            .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
            .collect();
        assert!(paths.contains(&"/Volumes/Share-1".to_string()));
        assert!(paths.contains(&"/Volumes/Share-1/a.txt".to_string()));
        assert!(paths.contains(&"/Volumes/Other/other.txt".to_string()));
    }

    #[test]
    fn rebase_fallback_handles_multibyte_utf8_at_prefix_length_without_panic() {
        let entries = vec![
            FileEntry {
                name: "a.txt".into(),
                path: "/Volumes/Disk/a.txt".into(),
                is_dir: false,
                size: 5,
                modified: 20,
                created_at: 2,
                extension: "txt".into(),
            },
            FileEntry {
                name: "b.txt".into(),
                // "/Volumes/Disk/" 长度为 14 字节，此处第 14 字节正好落在 '享' 的多字节 UTF-8 编码内部
                path: "/Volumes/共享盘/b.txt".into(),
                is_dir: false,
                size: 8,
                modified: 30,
                created_at: 3,
                extension: "txt".into(),
            },
        ];
        let mut index = CompactIndex::from_entries(entries).unwrap();
        let count = index.rebase_fallback("/Volumes/Disk", "/Volumes/Disk-1").unwrap();
        assert_eq!(count, 1);
        index.validate().unwrap();
        let paths: Vec<String> = (0..index.len())
            .map(|i| index.view(EntryId(i)).unwrap().materialize().path)
            .collect();
        assert!(paths.contains(&"/Volumes/Disk-1/a.txt".to_string()));
        assert!(paths.contains(&"/Volumes/共享盘/b.txt".to_string()));
    }

    #[test]
    fn borrowed_cache_decode_borrows_strings_and_roundtrips_dense_and_sparse() {
        let originals = vec![
            FileEntry {
                name: "main.rs".into(),
                path: "/src/main.rs".into(),
                extension: "rs".into(),
                is_dir: false,
                size: 10,
                modified: 100,
                created_at: 50,
            },
            FileEntry {
                name: "temp.log".into(),
                path: "/tmp/temp.log".into(),
                extension: "log".into(),
                is_dir: false,
                size: 20,
                modified: 200,
                created_at: 60,
            },
            FileEntry {
                name: "中文文档.md".into(),
                path: "/文档/中文文档.md".into(),
                extension: "md".into(),
                is_dir: false,
                size: 30,
                modified: 300,
                created_at: 70,
            },
        ];

        // 1. 紧凑无空洞编码路径（零 records 克隆）+ 零拷贝 BorrowedCacheIndex 解码
        let mut index = CompactIndex::from_entries(originals.clone()).unwrap();
        let dense_encoded = index.encode_cache();
        let dense_reloaded = {
            let borrowed: BorrowedCacheIndex<'_> = bitcode::decode(&dense_encoded).unwrap();
            let start = dense_encoded.as_ptr() as usize;
            let end = start + dense_encoded.len();
            for text in borrowed
                .names
                .iter()
                .chain(&borrowed.parents)
                .chain(&borrowed.extensions)
            {
                if !text.is_empty() {
                    let ptr = text.as_ptr() as usize;
                    assert!((start..end).contains(&ptr));
                    assert!(ptr + text.len() <= end);
                }
            }
            CompactIndex::from_borrowed_cache(borrowed).unwrap()
        };
        dense_reloaded.validate().unwrap();
        assert_eq!(dense_reloaded.len(), originals.len());
        for (i, orig) in originals.iter().enumerate() {
            assert_eq!(&dense_reloaded.materialize(EntryId(i)).unwrap(), orig);
        }

        // 2. 删除中间条目产生池空洞后，稀疏重映射路径编码同样与 CacheIndex 线格式一致
        index.remove_matching(|view| view.name == "temp.log");
        assert!(!index.heap().names.is_dense());
        let sparse_encoded = index.encode_cache();
        let owned: CacheIndex = bitcode::decode(&sparse_encoded).unwrap();
        assert_eq!(bitcode::encode(&owned), sparse_encoded);
        let borrowed: BorrowedCacheIndex<'_> = bitcode::decode(&sparse_encoded).unwrap();
        let sparse_reloaded = CompactIndex::from_borrowed_cache(borrowed).unwrap();
        sparse_reloaded.validate().unwrap();
        assert_eq!(sparse_reloaded.len(), 2);
        assert_eq!(sparse_reloaded.materialize(EntryId(0)).unwrap(), originals[0]);
        assert_eq!(sparse_reloaded.materialize(EntryId(1)).unwrap(), originals[2]);
    }

    #[test]
    fn rebase_mount_root_retains_warmed_query_index_and_updates_parent_meta() {
        let entries = vec![
            FileEntry {
                name: ".HiddenShare".into(),
                path: "/Volumes/.HiddenShare".into(),
                is_dir: true,
                size: 0,
                modified: 10,
                created_at: 1,
                extension: "".into(),
            },
            FileEntry {
                name: "report.pdf".into(),
                path: "/Volumes/.HiddenShare/docs/report.pdf".into(),
                is_dir: false,
                size: 42,
                modified: 20,
                created_at: 2,
                extension: "pdf".into(),
            },
        ];
        let mut index = CompactIndex::from_entries(entries).unwrap();
        index.warm_query_index();
        assert!(index.heap().query_index.get().is_some());

        // 从隐藏 3 层路径重映射到非隐藏 4 层路径，同时改变深度、隐藏标记与挂载根名称
        let count = index
            .rebase_mount_root("/Volumes/.HiddenShare", "/Volumes/Share-1/Nested")
            .unwrap();
        assert_eq!(count, 2);
        assert!(
            index.heap().query_index.get().is_some(),
            "in-place rebase must preserve warmed QueryIndex instead of resetting OnceLock"
        );
        index.validate().unwrap();

        let qi = index.heap().query_index();
        let report_record = index.heap().records()[1];
        let (depth, is_hidden) = index.heap().record_parent_meta(&report_record, qi);
        assert_eq!(depth, 4, "parent /Volumes/Share-1/Nested/docs/ has depth 4");
        assert!(!is_hidden, "rebased parent is no longer hidden");

        // 挂载根记录的新名称应可经 CSR 与签名命中，旧名称已被清理
        let new_root_id = index.heap().names.find("Nested").expect("new root name interned");
        assert_eq!(qi.entries(new_root_id), &[0]);
        assert_eq!(index.heap().names.find(".HiddenShare"), None);
    }

    #[test]
    fn apply_event_batch_exact_sibling_removal_excluded_and_upsert_semantics() {
        let mut entries: Vec<FileEntry> = (0..50)
            .map(|i| FileEntry {
                name: format!("sibling_{i:02}.txt"),
                path: format!("/dir/sibling_{i:02}.txt"),
                is_dir: false,
                size: i as u64,
                modified: 100,
                created_at: 10,
                extension: "txt".into(),
            })
            .collect();
        entries.push(FileEntry {
            name: "drop.rs".into(),
            path: "/excl/drop.rs".into(),
            is_dir: false,
            size: 1,
            modified: 100,
            created_at: 10,
            extension: "rs".into(),
        });
        entries.push(FileEntry {
            name: "raw_alias".into(),
            path: "/dir/raw_target".into(),
            is_dir: false,
            size: 1,
            modified: 100,
            created_at: 10,
            extension: "".into(),
        });

        let mut index = CompactIndex::from_entries(entries).unwrap();
        index.warm_query_index();

        let (added, removed) = index
            .apply_event_batch(
                &[],
                &["/excl".into()],
                &["/dir/sibling_05.txt".into()],
                vec![
                    FileEntry {
                        name: "sibling_10.txt".into(),
                        path: "/dir/sibling_10.txt".into(),
                        is_dir: false,
                        size: 999,
                        modified: 200,
                        created_at: 10,
                        extension: "txt".into(),
                    },
                    FileEntry {
                        name: "raw_target".into(),
                        path: "/dir/raw_target".into(),
                        is_dir: false,
                        size: 777,
                        modified: 200,
                        created_at: 10,
                        extension: "".into(),
                    },
                    FileEntry {
                        name: "brand_new.rs".into(),
                        path: "/dir/brand_new.rs".into(),
                        is_dir: false,
                        size: 12,
                        modified: 200,
                        created_at: 10,
                        extension: "rs".into(),
                    },
                ],
            )
            .unwrap();

        // excluded 剔除 1 条不计入 removed；removes 删 1 条 + upserts 覆写 2 条 = removed 3；creates 3 条
        assert_eq!((added, removed), (3, 3));
        assert_eq!(index.len(), 51);
        index.validate().unwrap();

        // 新增唯一名触发 RankedIndex 惰性失效（不阻塞写锁），待下次 ranked_index() 按需重建
        {
            let qi = index.heap().query_index.get().unwrap();
            assert!(
                qi.ranked.lock().unwrap().is_none(),
                "new unique name should lazily invalidate RankedIndex under write lock"
            );
        }
        let rebuilt = index.heap().ranked_index();
        let new_id = index.heap().names.find("brand_new.rs").unwrap();
        assert!(rebuilt.ranked_names.contains(&new_id));
    }

    #[test]
    fn retain_paths_evicts_pooled_and_raw_records_and_keeps_query_index_valid() {
        let entries = vec![
            FileEntry {
                name: "keep.txt".into(),
                path: "/vol/docs/keep.txt".into(),
                is_dir: false,
                size: 10,
                modified: 100,
                created_at: 10,
                extension: "txt".into(),
            },
            FileEntry {
                name: "drop.txt".into(),
                path: "/vol/secret/drop.txt".into(),
                is_dir: false,
                size: 20,
                modified: 100,
                created_at: 10,
                extension: "txt".into(),
            },
            // Include non-canonical raw_path records (name differs from path basename) on both sides.
            FileEntry {
                name: "raw_keep_alias".into(),
                path: "/vol/docs/raw_keep_target".into(),
                is_dir: true,
                size: 0,
                modified: 100,
                created_at: 10,
                extension: "".into(),
            },
            FileEntry {
                name: "raw_drop_alias".into(),
                path: "/vol/secret/raw_drop_target".into(),
                is_dir: false,
                size: 30,
                modified: 100,
                created_at: 10,
                extension: "".into(),
            },
        ];

        let mut index = CompactIndex::from_entries(entries).unwrap();
        assert_eq!(index.pool_counts(), (4, 2, 2, 2));
        assert_eq!(index.records().iter().filter(|r| r.raw_path).count(), 2);
        index.warm_query_index();

        let removed = index.retain_paths(|path, _| !path.contains("/secret"));
        assert_eq!(removed, 2);
        assert_eq!(index.len(), 2);
        assert_eq!(index.pool_counts(), (2, 1, 2, 1));
        assert_eq!(index.records().iter().filter(|r| r.raw_path).count(), 1);
        index.validate().unwrap();

        assert_eq!(index.heap().names.find("drop.txt"), None);
        assert_eq!(index.heap().names.find("raw_drop_alias"), None);
        let kept_paths: Vec<String> = index.iter().map(|(_, v)| v.materialize().path).collect();
        assert!(kept_paths.contains(&"/vol/docs/keep.txt".to_string()));
        assert!(kept_paths.contains(&"/vol/docs/raw_keep_target".to_string()));

        // Verify warmed query index returns the remaining entries and never hits dropped ones.
        let qi = index.heap().query_index();
        assert_eq!(qi.entries(index.heap().names.find("keep.txt").unwrap()).len(), 1);
        let raw_keep_id = index.heap().names.find("raw_keep_alias").unwrap();
        assert_eq!(qi.entries(raw_keep_id).len(), 1);
        assert!(index.heap().ranked_index().ranked_names.contains(&raw_keep_id));
    }

    #[test]
    fn parent_csr_tracks_sorted_ids_and_all_mutations() {
        let make = |name: &str, path: &str, is_dir: bool| FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            size: 10,
            modified: 100,
            created_at: 10,
            extension: String::new(),
        };
        let mut index = CompactIndex::from_entries(vec![
            make("a.txt", "/Users/Beta/a.txt", false),
            make("b.txt", "/Users/alpha/b.txt", false),
            make("c.txt", "/Users/开发/c.txt", false),
            make("raw_alias", "/Users/alpha/real_target", false),
        ])
        .unwrap();

        let assert_csr_consistent = |idx: &CompactIndex| {
            let pcsr = idx.parent_csr();
            let active_pids: Vec<u32> = (0..idx.parent_slot_len() as u32)
                .filter(|&pid| idx.parent_ref_count(pid) > 0)
                .collect();

            let mut seen_ordinals: Vec<u32> = Vec::new();
            for &pid in &active_pids {
                let (base, overflow) = pcsr.parent_slices(pid);
                for &ord in base.iter().chain(overflow.iter()) {
                    let rec = &idx.records()[ord as usize];
                    assert!(!rec.raw_path);
                    assert_eq!(rec.path, pid);
                    seen_ordinals.push(ord);
                }
            }
            for &ord in &pcsr.raw_path_ordinals {
                assert!(idx.records()[ord as usize].raw_path);
                seen_ordinals.push(ord);
            }
            seen_ordinals.sort();
            let all_ordinals: Vec<u32> = (0..idx.len() as u32).collect();
            assert_eq!(seen_ordinals, all_ordinals);

            // 验证目录树 DFS 前序涵盖所有活跃父目录且严格子孙可见
            let dfs = idx.parents_tree().dfs_index();
            for &pid in &active_pids {
                assert_ne!(dfs.dfs_pos[pid as usize], u32::MAX);
            }
        };

        assert_csr_consistent(&index);

        // 1. Append into existing parent (hits overflow delta)
        index.push(make("b2.txt", "/Users/alpha/b2.txt", false)).unwrap();
        assert_csr_consistent(&index);

        // 2. Append into brand new parent (must invalidate & rebuild DirTree DFS)
        index.push(make("z.txt", "/Users/zeta/z.txt", false)).unwrap();
        assert_csr_consistent(&index);

        // 3. Rename prefix changing parent and converting raw_path <-> pooled
        index.rename_prefix("/Users/alpha/real_target", "/Users/zeta/real_target").unwrap();
        assert_csr_consistent(&index);

        // 4. Remove exact path
        let drop_set: HashSet<String> = ["/Users/alpha/b.txt".to_string()].into_iter().collect();
        index.remove_exact_paths(&drop_set);
        assert_csr_consistent(&index);

        // 5. Append again to exercise reused freed hole slot guard
        index.push(make("reused.txt", "/Users/BrandNew/reused.txt", false)).unwrap();
        assert_csr_consistent(&index);

        // 6. Rebase mount root
        index.rebase_mount_root("/Users", "/Volumes/Data/Users").unwrap();
        assert_csr_consistent(&index);
    }

    #[test]
    fn csr_presorted_bucket_and_replace_record_name_no_ghost() {
        let make = |name: &str, path: &str, is_dir: bool| FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            size: 10,
            modified: 100,
            created_at: 10,
            extension: String::new(),
        };
        let mut index = CompactIndex::from_entries(vec![
            make("dup.txt", "/a/b/c/dup.txt", false),         // depth 3, non-hidden
            make("dup.txt", "/.hidden/dup.txt", false),       // depth 1, hidden parent
            make("dup.txt", "/dup.txt", true),                // depth 0, dir (+600), non-hidden
            make("dup.txt", "/a/dup.txt", false),             // depth 1, non-hidden
            make("other.txt", "/a/other.txt", false),
        ])
        .unwrap();

        let dup_id = index.heap().names.find("dup.txt").unwrap();
        let bucket = index.bucket_for_name(dup_id);
        assert!(bucket.is_sorted_base);
        assert_eq!(bucket.non_hidden_len, 3);
        // 段内非隐藏序：ord 2 (dir depth 0, +600) -> ord 3 (depth 1, -320) -> ord 0 (depth 3, -960)；后段隐藏：ord 1
        assert_eq!(bucket.entries, &[2, 3, 0, 1]);

        // rename_prefix 使 ordinal 1 改名为 renamed.txt：依赖线性查找 swap_remove，不能留幽灵
        index.rename_prefix("/.hidden/dup.txt", "/.hidden/renamed.txt").unwrap();
        let dup_after = index.entries_for_name(dup_id);
        assert_eq!(dup_after.len(), 3);
        assert!(!dup_after.contains(&1));
        let renamed_id = index.heap().names.find("renamed.txt").unwrap();
        assert_eq!(index.entries_for_name(renamed_id), &[1]);

        // rename_prefix 仅改父目录（文件名保持 dup.txt）：必须将桶移至 overflow（is_sorted_base == false）
        index.rename_prefix("/a/b/c/dup.txt", "/dup_moved/dup.txt").unwrap();
        assert!(!index.bucket_for_name(dup_id).is_sorted_base);
        assert_eq!(index.entries_for_name(dup_id).len(), 3);
    }

    #[test]
    fn ranked_index_stays_consistent_across_all_write_operations() {
        let make = |name: &str, path: &str, is_dir: bool| FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            size: 10,
            modified: 100,
            created_at: 10,
            extension: name
                .rsplit_once('.')
                .map_or_else(String::new, |(_, e)| e.to_string()),
        };
        let mut index = CompactIndex::from_entries(vec![
            make("target.rs", "/deep/a/b/c/target.rs", false),
            make("alpha.rs", "/x/alpha.rs", false),
            make("beta.rs", "/y/beta.rs", false),
        ])
        .unwrap();
        index.warm_query_index();

        // 1. 向已有 name_id (target.rs) 追加更浅记录：必须失效 RankedIndex 并抬高其 static_exact_key
        index.add_entries(vec![make("target.rs", "/target.rs", false)]).unwrap();
        assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let r1 = index.heap().ranked_index();
        let tid = index.heap().names.find("target.rs").unwrap();
        assert!(r1.ranked_names.contains(&tid));
        let target_pos = r1.ranked_names.iter().position(|&id| id == tid).unwrap();
        let alpha_pos = r1
            .ranked_names
            .iter()
            .position(|&id| id == index.heap().names.find("alpha.rs").unwrap())
            .unwrap();
        assert!(target_pos < alpha_pos, "shallower target.rs must outrank /x/alpha.rs");

        // 2. push / remove_exact_paths / rename_prefix / apply_event_batch / retain_paths / rebase_mount_root
        index.push(make("added.txt", "/z/added.txt", false)).unwrap();
        assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.heap().ranked_index();

        let drop_set: HashSet<String> = ["/deep/a/b/c/target.rs".to_string()].into_iter().collect();
        index.remove_exact_paths(&drop_set);
        assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.heap().ranked_index();

        index.rename_prefix("/y/beta.rs", "/beta.rs").unwrap();
        assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.heap().ranked_index();

        index
            .apply_event_batch(&[], &[], &["/z/added.txt".into()], vec![make("new.md", "/new.md", false)])
            .unwrap();
        assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.heap().ranked_index();

        index.retain_paths(|p, _| p != "/x/alpha.rs");
        assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let r2 = index.heap().ranked_index();
        assert_eq!(index.heap().names.find("alpha.rs"), None);
        assert!(!r2.exact_bucket(crate::string_pool::hash_ascii_lower_64(b"alpha")).is_empty() == false);

        index.rebase_mount_root("/beta.rs", "/Volumes/Disk/beta.rs").unwrap();
        assert!(index.heap().query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let r3 = index.heap().ranked_index();
        assert!(r3.ranked_names.contains(&index.heap().names.find("beta.rs").unwrap()));
    }

    #[test]
    fn columnar_signatures_match_row_contains_and_empty_ext_bucket() {
        let make = |name: &str, path: &str, is_dir: bool| FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            size: 10,
            modified: 100,
            created_at: 10,
            extension: if is_dir {
                String::new()
            } else {
                std::path::Path::new(name)
                    .extension()
                    .map(|e| e.to_string_lossy().into_owned())
                    .unwrap_or_default()
            },
        };
        let mut entries = vec![
            make("Makefile", "/Makefile", false),
            make("noext", "/sub/noext", false),
            make(".gitignore", "/.gitignore", false),
            make("foo.", "/foo.", false),
            make("開發文档.md", "/開發文档.md", false),
            make("Cafe\u{0301}.txt", "/Cafe\u{0301}.txt", false),
            make("a_b_c+d(1)[2]{3}@#.rs", "/a_b_c+d(1)[2]{3}@#.rs", false),
        ];
        for i in 0..200 {
            entries.push(make(&format!("file_{i:04}.rs"), &format!("/d{i}/file_{i:04}.rs"), false));
        }
        let index = CompactIndex::from_entries(entries).unwrap();
        let qi = index.heap().query_index();
        let ranked = index.heap().ranked_index();

        // 验证空扩展名桶精确包含无点号/仅前置点/空扩展条目
        let empty_names: HashSet<&str> = ranked
            .empty_ext_names
            .iter()
            .filter_map(|&id| index.name_text(id))
            .collect();
        assert!(empty_names.contains("Makefile"));
        assert!(empty_names.contains("noext"));
        assert!(empty_names.contains(".gitignore"));
        assert!(empty_names.contains("foo."));
        assert!(!empty_names.contains("file_0001.rs"));

        let queries = [
            "", "file", "file_00", "rs", ".rs", "+", "@#", "()", "[]", "{}", "kaifa",
            "文档", "开发", "cafe", "foo", "z_missing", "ab", "0001", "git", "a_b",
        ];
        let words = ranked.col_sigs.words;
        for q in queries {
            let sub_req = crate::string_pool::NameSignature::from_substring_query(q);
            let fuzzy_req = crate::string_pool::NameSignature::from_fuzzy_query(q);
            for req in [sub_req, fuzzy_req] {
                let col_ref = ranked.col_sigs.as_ref();
                let plan = ColumnarQueryPlan::compile(col_ref, req);
                for w in 0..words {
                    let valid = if (w + 1) * 64 <= ranked.ranked_names.len() {
                        u64::MAX
                    } else {
                        let rem = ranked.ranked_names.len() - w * 64;
                        (1u64 << rem) - 1
                    };
                    let mask = plan.match_word(col_ref, w, valid);
                    for bit in 0..64 {
                        if (valid & (1u64 << bit)) == 0 {
                            continue;
                        }
                        let rank_pos = w * 64 + bit;
                        let name_id = ranked.ranked_names[rank_pos];
                        let expected = qi.signature_at(name_id).contains(req);
                        let actual = ((mask >> bit) & 1) != 0;
                        assert_eq!(
                            actual, expected,
                            "columnar mismatch q={q:?} name={:?} req={:?}",
                            index.name_text(name_id),
                            req
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn large_index_tombstones_and_overlay_preserve_ranked_arc_and_roundtrip() {
        let make = |name: &str, path: &str, size: u64, modified: u64, is_dir: bool| FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            size,
            modified,
            created_at: 10,
            extension: if is_dir {
                String::new()
            } else {
                std::path::Path::new(name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_lowercase)
                    .unwrap_or_default()
            },
        };

        let count = 10_000usize;
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let dir = format!("/vol/d{:03}", i / 20);
            let name = format!("item_{i:05}.rs");
            entries.push(make(&name, &format!("{dir}/{name}"), 100 + i as u64, 1_000 + i as u64, false));
        }

        let mut index = CompactIndex::from_entries(entries).unwrap();
        index.warm_query_index();
        let ranked_ptr = std::sync::Arc::as_ptr(&index.heap().ranked_index());

        // 1. Single-file create
        index
            .apply_event_batch(
                &[],
                &[],
                &[],
                vec![make("created_overlay.md", "/vol/d000/created_overlay.md", 777, 9_999, false)],
            )
            .unwrap();
        assert_eq!(index.len(), 10_001);
        assert_eq!(index.heap().tombstone_count, 0);
        assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);

        // 2. Single-file edit (upsert)
        index
            .apply_event_batch(
                &[],
                &[],
                &[],
                vec![make("item_00042.rs", "/vol/d002/item_00042.rs", 9_999, 88_888, false)],
            )
            .unwrap();
        assert_eq!(index.len(), 10_001);
        assert!(index.heap().tombstone_count >= 1);
        assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);

        // 3. Single-file rename
        index
            .apply_event_batch(
                &[("/vol/d000/item_00001.rs".into(), "/vol/d000/item_00001_renamed.rs".into())],
                &[],
                &[],
                vec![],
            )
            .unwrap();
        assert_eq!(index.len(), 10_001);
        assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);

        // 4. Single-file delete -> tombstone deferred, RankedIndex Arc preserved
        let (_, removed) = index
            .apply_event_batch(&[], &[], &["/vol/d000/item_00002.rs".into()], vec![])
            .unwrap();
        assert_eq!(removed, 1);
        assert_eq!(index.len(), 10_000);
        assert!(index.heap().tombstone_count >= 2);
        assert_eq!(std::sync::Arc::as_ptr(&index.heap().ranked_index()), ranked_ptr);
        index.validate().unwrap();
        assert!(index.heap().query_index().has_overlay());

        // Verify cache round-trip strips tombstones cleanly
        let encoded = index.encode_cache();
        let decoded: BorrowedCacheIndex<'_> = bitcode::decode(&encoded).unwrap();
        let roundtrip = CompactIndex::from_borrowed_cache(decoded).unwrap();
        roundtrip.validate().unwrap();
        assert_eq!(roundtrip.len(), index.len());
        assert_eq!(roundtrip.heap().tombstone_count, 0);

        // Verify explicit compaction drops tombstones to zero
        index.heap_mut().compact_tombstones();
        assert_eq!(index.heap().tombstone_count, 0);
        assert_eq!(index.len(), 10_000);
        assert_eq!(index.records().len(), 10_000);
        index.validate().unwrap();
    }

    #[test]
    fn direct_children_works_on_heap_and_mmap_v7_including_delta_mutations() {
        let make = |name: &str, path: &str, is_dir: bool, size: u64, modified: u64| FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            size,
            modified,
            created_at: 10,
            extension: String::new(),
        };

        let entries = vec![
            make("top.txt", "/top.txt", false, 5, 50),
            make("NAS", "/Volumes/NAS", true, 0, 100),
            make("a.txt", "/Volumes/NAS/a.txt", false, 111, 200),
            make("sub", "/Volumes/NAS/sub", true, 0, 300),
            make("deep.txt", "/Volumes/NAS/sub/deep.txt", false, 999, 400),
            make("nested", "/Volumes/NAS/sub/nested", true, 0, 500),
            make("leaf.txt", "/Volumes/NAS/sub/nested/leaf.txt", false, 7, 600),
        ];

        let sort_children = |mut v: Vec<DirectChildSnapshot>| {
            v.sort_by(|a, b| a.name.cmp(&b.name));
            v
        };

        let mut heap = CompactIndex::from_entries(entries).unwrap();
        let expected_nas = vec![
            DirectChildSnapshot {
                name: "a.txt".into(),
                is_dir: false,
                size: 111,
                modified: 200,
            },
            DirectChildSnapshot {
                name: "sub".into(),
                is_dir: true,
                size: 0,
                modified: 300,
            },
        ];
        assert_eq!(sort_children(heap.direct_children("/Volumes/NAS")), expected_nas);
        assert_eq!(sort_children(heap.direct_children("/Volumes/NAS/")), expected_nas);
        assert!(heap.direct_children("/Volumes/Missing").is_empty());
        assert!(heap.direct_children("").is_empty());
        assert_eq!(
            heap.direct_children("/"),
            vec![DirectChildSnapshot {
                name: "top.txt".into(),
                is_dir: false,
                size: 5,
                modified: 50,
            }]
        );

        let dir = tempfile::TempDir::new().unwrap();
        let cache_path = dir.path().join("direct_children.v7.cache");
        crate::cache::save_compact(&heap, None, &cache_path).unwrap();
        let (mut mmap, _) = crate::cache::load_compact(&cache_path).unwrap();
        assert!(mmap.is_mmap_v7());

        assert_eq!(sort_children(mmap.direct_children("/Volumes/NAS")), expected_nas);
        assert_eq!(sort_children(mmap.direct_children("/Volumes/NAS/")), expected_nas);
        assert_eq!(
            sort_children(mmap.direct_children("/Volumes/NAS/sub")),
            vec![
                DirectChildSnapshot {
                    name: "deep.txt".into(),
                    is_dir: false,
                    size: 999,
                    modified: 400,
                },
                DirectChildSnapshot {
                    name: "nested".into(),
                    is_dir: true,
                    size: 0,
                    modified: 500,
                },
            ]
        );
        assert_eq!(
            mmap.direct_children("/"),
            vec![DirectChildSnapshot {
                name: "top.txt".into(),
                is_dir: false,
                size: 5,
                modified: 50,
            }]
        );
        assert!(mmap.direct_children("/Volumes/Missing").is_empty());

        // Exercise delta additions, metadata overwrite, and tombstone on both Heap and MmapV7
        let delta_adds = vec![
            make("a.txt", "/Volumes/NAS/a.txt", false, 222, 250),
            make("b.txt", "/Volumes/NAS/b.txt", false, 333, 260),
            make("fresh_dir", "/Volumes/NAS/fresh_dir", true, 0, 270),
            make("in_fresh.txt", "/Volumes/NAS/fresh_dir/in_fresh.txt", false, 1, 271),
        ];
        heap.apply_event_batch(&[], &[], &["/Volumes/NAS/sub".into()], delta_adds.clone())
            .unwrap();
        mmap.apply_event_batch(&[], &[], &["/Volumes/NAS/sub".into()], delta_adds)
            .unwrap();

        let expected_after = vec![
            DirectChildSnapshot {
                name: "a.txt".into(),
                is_dir: false,
                size: 222,
                modified: 250,
            },
            DirectChildSnapshot {
                name: "b.txt".into(),
                is_dir: false,
                size: 333,
                modified: 260,
            },
            DirectChildSnapshot {
                name: "fresh_dir".into(),
                is_dir: true,
                size: 0,
                modified: 270,
            },
        ];
        assert_eq!(sort_children(heap.direct_children("/Volumes/NAS")), expected_after);
        assert_eq!(sort_children(mmap.direct_children("/Volumes/NAS")), expected_after);
        assert!(heap.direct_children("/Volumes/NAS/sub").is_empty());
        assert!(mmap.direct_children("/Volumes/NAS/sub").is_empty());
    }

    #[test]
    fn resolve_dir_path_ci_handles_exact_folded_delta_and_ambiguous_casings() {
        let make = |name: &str, path: &str, is_dir: bool| FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            size: if is_dir { 0 } else { 10 },
            modified: 100,
            created_at: 10,
            extension: String::new(),
        };

        let entries = vec![
            make("nas", "/Volumes/nas", true),
            make("Music", "/Volumes/nas/Music", true),
            make("track.flac", "/Volumes/nas/Music/track.flac", false),
            make("Sub", "/Volumes/nas/Sub", true),
            make("a.txt", "/Volumes/nas/Sub/a.txt", false),
            make("CaseA", "/Volumes/nas/Dup", true),
            make("x.txt", "/Volumes/nas/Dup/x.txt", false),
            make("CaseB", "/Volumes/nas/dup", true),
            make("y.txt", "/Volumes/nas/dup/y.txt", false),
        ];

        let mut heap = CompactIndex::from_entries(entries).unwrap();
        assert_eq!(
            heap.resolve_dir_path_ci("/Volumes/nas/Music"),
            Some("/Volumes/nas/Music".to_string())
        );
        assert_eq!(
            heap.resolve_dir_path_ci("/volumes/NAS/music/"),
            Some("/Volumes/nas/Music".to_string())
        );
        assert_eq!(
            heap.resolve_dir_path_ci("/volumes/nas/SUB"),
            Some("/Volumes/nas/Sub".to_string())
        );
        assert_eq!(heap.resolve_dir_path_ci("/volumes/nas/dup"), None);
        assert_eq!(heap.resolve_dir_path_ci("/volumes/nas/Missing"), None);

        let dir = tempfile::TempDir::new().unwrap();
        let cache_path = dir.path().join("resolve_ci.v7.cache");
        crate::cache::save_compact(&heap, None, &cache_path).unwrap();
        let (mut mmap, _) = crate::cache::load_compact(&cache_path).unwrap();

        let delta_entries = vec![
            make("b.txt", "/Volumes/nas/Sub/b.txt", false),
            make("Delta", "/Volumes/nas/DeltaDir", true),
            make("d.txt", "/Volumes/nas/DeltaDir/d.txt", false),
        ];
        heap.apply_event_batch(&[], &[], &[], delta_entries.clone()).unwrap();
        mmap.apply_event_batch(&[], &[], &[], delta_entries).unwrap();

        for idx in [&heap, &mmap] {
            assert_eq!(
                idx.resolve_dir_path_ci("/VOLUMES/NAS/sub"),
                Some("/Volumes/nas/Sub".to_string())
            );
            assert_eq!(
                idx.resolve_dir_path_ci("/volumes/nas/deltadir"),
                Some("/Volumes/nas/DeltaDir".to_string())
            );
            assert_eq!(idx.resolve_dir_path_ci("/volumes/nas/DUP"), None);
        }
    }

    #[test]
    fn materialize_to_heap_preserves_base_delta_and_raw_paths_with_dir_map() {
        let make = |name: &str, path: &str, is_dir: bool, size: u64| FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir,
            size,
            modified: 100 + size,
            created_at: 200 + size,
            extension: if is_dir {
                String::new()
            } else {
                name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase())
            },
        };
        let mut entries = vec![
            make("a.rs", "/proj/src/a.rs", false, 10),
            make("b.rs", "/proj/src/b.rs", false, 20),
            make("c.rs", "/proj/src/c.rs", false, 30),
            make("README.md", "/proj/README.md", false, 40),
            make("drop.rs", "/proj/src/drop.rs", false, 50),
        ];
        // 插入非规范原始路径记录，覆盖 materialize_filtered 的 raw_path 回退分支
        entries.push(FileEntry {
            name: "bad".into(),
            path: "relative/bad".into(),
            is_dir: false,
            size: 60,
            modified: 160,
            created_at: 260,
            extension: String::new(),
        });

        let heap = CompactIndex::from_entries(entries).unwrap();
        let dir = tempfile::TempDir::new().unwrap();
        let cache_path = dir.path().join("mat_dir_map.v7.cache");
        crate::cache::save_compact(&heap, None, &cache_path).unwrap();
        let (mut mmap, _) = crate::cache::load_compact(&cache_path).unwrap();

        // 在只读基线上叠加增量删除与新增，再验证物化结果完全等价且引用计数合法
        mmap.apply_event_batch(
            &[],
            &[],
            &["/proj/src/drop.rs".to_string()],
            vec![
                make("d.rs", "/proj/src/d.rs", false, 70),
                make("e.txt", "/proj/docs/e.txt", false, 80),
            ],
        )
        .unwrap();

        let materialized = match &mmap.backing {
            IndexBacking::MmapV7(state) => CompactIndex {
                backing: IndexBacking::Heap(Box::new(state.materialize_to_heap().unwrap())),
            },
            IndexBacking::Heap(_) => panic!("expected MmapV7 backing"),
        };
        materialized.validate().unwrap();
        let mut got: Vec<(String, u64)> = materialized
            .iter()
            .map(|(_, v)| {
                let m = v.materialize();
                (m.path, m.size)
            })
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("/proj/README.md".to_string(), 40),
                ("/proj/docs/e.txt".to_string(), 80),
                ("/proj/src/a.rs".to_string(), 10),
                ("/proj/src/b.rs".to_string(), 20),
                ("/proj/src/c.rs".to_string(), 30),
                ("/proj/src/d.rs".to_string(), 70),
                ("relative/bad".to_string(), 60),
            ]
        );
    }
}
