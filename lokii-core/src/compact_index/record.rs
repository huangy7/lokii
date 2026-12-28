use crate::indexer::FileEntry;
use super::*;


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
                .is_none_or(CompactRecord::is_tombstone),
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


/// 每个块级记录摘要覆盖的槽位数。
pub(crate) const RECORD_ZONE_SIZE: usize = 1024;

/// 固定粒度的记录块属性摘要：在纯过滤枚举和按大小/时间排序前整块跳过不可能命中的槽位区间。
#[derive(Clone, Copy, Debug)]
pub(crate) struct RecordZone {
    pub(crate) min_size: u64,
    pub(crate) max_size: u64,
    pub(crate) min_modified: u64,
    pub(crate) max_modified: u64,
    pub(crate) min_created: u64,
    pub(crate) max_created: u64,
    pub(crate) has_live: bool,
    pub(crate) has_dir: bool,
    pub(crate) has_file: bool,
    pub(crate) has_nonzero_modified: bool,
}

impl RecordZone {
    #[inline]
    pub(crate) fn ordinal_range(zone_idx: usize, total: usize) -> std::ops::Range<usize> {
        let start = zone_idx * RECORD_ZONE_SIZE;
        start..(start + RECORD_ZONE_SIZE).min(total)
    }

    pub(crate) fn build_all(store: RecordStore<'_>) -> Vec<Self> {
        let total = store.len();
        if total == 0 {
            return Vec::new();
        }
        let num_zones = total.div_ceil(RECORD_ZONE_SIZE);
        let mut zones = Vec::with_capacity(num_zones);
        for z in 0..num_zones {
            let mut min_size = u64::MAX;
            let mut max_size = 0u64;
            let mut min_modified = u64::MAX;
            let mut max_modified = 0u64;
            let mut min_created = u64::MAX;
            let mut max_created = 0u64;
            let mut has_live = false;
            let mut has_dir = false;
            let mut has_file = false;
            let mut has_nonzero_modified = false;
            for ord in Self::ordinal_range(z, total) {
                let Some(hot) = store.get_hot(ord) else {
                    continue;
                };
                has_live = true;
                has_dir |= hot.is_dir;
                has_file |= !hot.is_dir;
                let size = store.size(ord);
                let modified = store.modified(ord);
                let created = store.created_at(ord);
                min_size = min_size.min(size);
                max_size = max_size.max(size);
                has_nonzero_modified |= modified != 0;
                min_modified = min_modified.min(modified);
                max_modified = max_modified.max(modified);
                min_created = min_created.min(created);
                max_created = max_created.max(created);
            }
            zones.push(Self {
                min_size: if has_live { min_size } else { 0 },
                max_size,
                min_modified: if has_live { min_modified } else { 0 },
                max_modified,
                min_created: if has_live { min_created } else { 0 },
                max_created,
                has_live,
                has_dir,
                has_file,
                has_nonzero_modified,
            });
        }
        zones
    }
}

#[derive(Clone, Copy)]
pub struct EntryView<'a> {
    pub name: &'a str,
    pub parent: ParentRef<'a>,
    pub extension: &'a str,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
    pub created_at: u64,
    pub(super) raw_path: Option<&'a str>,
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

pub(super) const FLAG_IS_NAME_HIDDEN: u8 = 1 << 0;
pub(super) const FLAG_HAS_DIR: u8 = 1 << 1;
pub(super) const FLAG_IS_APP_BUNDLE: u8 = 1 << 2;
pub(super) const FLAG_IS_ASCII: u8 = 1 << 3;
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

    pub(super) fn build(ranked_names: &[u32], qi: &QueryIndex) -> Self {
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
    pub(super) base_offs: [usize; 55],
    pub(super) base_len: u8,
    pub(super) extra_offs: [usize; 73],
    pub(super) extra_len: u8,
    pub(super) cjk_off: Option<usize>,
    pub(super) relax_cjk: bool,
    pub(super) impossible: bool,
    pub(super) force_cjk_only: bool,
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
    pub(super) source: OrderedNameIds<'a>,
    pub(super) pos: usize,
    pub(super) len: usize,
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
