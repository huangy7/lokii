use std::collections::HashSet;
use std::fmt;

use crate::indexer::FileEntry;
use crate::string_pool::StringPool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryId(pub usize);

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

#[derive(Clone, Copy)]
pub struct EntryView<'a> {
    pub name: &'a str,
    pub parent: &'a str,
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
            parent,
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
    pub fn path_into(&self, output: &mut String) {
        output.clear();
        if let Some(path) = self.raw_path {
            output.push_str(path);
        } else {
            output.push_str(self.parent);
            output.push_str(self.name);
        }
    }

    pub fn path_equals(&self, path: &str) -> bool {
        match self.raw_path {
            Some(raw) => raw == path,
            None => path.strip_prefix(self.parent) == Some(self.name),
        }
    }

    pub fn path_starts_with(&self, prefix: &str) -> bool {
        match self.raw_path {
            Some(raw) => raw.starts_with(prefix),
            None if prefix.len() <= self.parent.len() => self.parent.starts_with(prefix),
            None => prefix
                .strip_prefix(self.parent)
                .is_some_and(|suffix| self.name.starts_with(suffix)),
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

pub(crate) struct CsrBucket<'a> {
    pub(crate) entries: &'a [u32],
    pub(crate) non_hidden_len: usize,
    pub(crate) is_sorted_base: bool,
}

const FLAG_IS_NAME_HIDDEN: u8 = 1 << 0;
const FLAG_HAS_DIR: u8 = 1 << 1;
const FLAG_IS_APP_BUNDLE: u8 = 1 << 2;
const FLAG_IS_ASCII: u8 = 1 << 3;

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

impl ColumnarSignatures {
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
    base_bits: [u8; 55],
    base_len: u8,
    extra_bits: [u8; 73],
    extra_len: u8,
    relax_cjk: bool,
}

impl ColumnarQueryPlan {
    pub(crate) fn compile(
        col: &ColumnarSignatures,
        req: crate::string_pool::NameSignature,
    ) -> Self {
        const CHARS_MASK: u64 = (1u64 << 55) - 1;
        const LETTERS_MASK: u64 = 0x3FF_FFFFu64;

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

        Self {
            base_bits,
            base_len: base_len as u8,
            extra_bits,
            extra_len: extra_len as u8,
            relax_cjk: (lo & LETTERS_MASK) != 0 && extra_len > 0,
        }
    }

    #[inline]
    pub(crate) fn is_unconstrained(&self) -> bool {
        self.base_len == 0 && self.extra_len == 0
    }

    #[inline]
    pub(crate) fn match_word(&self, col: &ColumnarSignatures, word_idx: usize, valid_mask: u64) -> u64 {
        let words = col.words;
        let mut base = valid_mask;
        for &b in &self.base_bits[..self.base_len as usize] {
            base &= col.planes[(b as usize) * words + word_idx];
            if base == 0 {
                return 0;
            }
        }
        if self.extra_len == 0 {
            return base;
        }
        if !self.relax_cjk {
            for &b in &self.extra_bits[..self.extra_len as usize] {
                base &= col.planes[(b as usize) * words + word_idx];
                if base == 0 {
                    return 0;
                }
            }
            return base;
        }
        let cjk = base & col.planes[52 * words + word_idx];
        let mut non_cjk = base & !cjk;
        if non_cjk != 0 {
            for &b in &self.extra_bits[..self.extra_len as usize] {
                non_cjk &= col.planes[(b as usize) * words + word_idx];
                if non_cjk == 0 {
                    break;
                }
            }
        }
        cjk | non_cjk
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

    fn build(index: &CompactIndex, qi: &QueryIndex) -> Self {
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
                        let (depth, _) = record_parent_meta_fast(
                            rec,
                            &index.parents,
                            &index.raw_paths,
                            &qi.parent_meta,
                        );
                        let adj = compute_record_adj(depth, rec.is_dir, is_app_bundle) as i16;
                        max_non_hidden = adj;
                        max_any = adj;
                    }
                }
                if bucket.non_hidden_len < bucket.entries.len() {
                    if let Some(rec) = records.get(bucket.entries[bucket.non_hidden_len] as usize) {
                        let (depth, _) = record_parent_meta_fast(
                            rec,
                            &index.parents,
                            &index.raw_paths,
                            &qi.parent_meta,
                        );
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
                    let (depth, parent_hidden) = record_parent_meta_fast(
                        rec,
                        &index.parents,
                        &index.raw_paths,
                        &qi.parent_meta,
                    );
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
        let mut ext_pairs: Vec<(u64, u32)> = Vec::with_capacity(ranked_names.len());
        let mut exact_pairs: Vec<(u64, u32)> = Vec::with_capacity(ranked_names.len() * 2);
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
                        ext_pairs.push((eh, rank_pos as u32));
                    }
                }
                exact_pairs.push((
                    crate::string_pool::hash_ascii_lower_64(orig.as_bytes()),
                    name_id,
                ));
                if let Some(stem) = crate::search::ranking::valid_stem(orig) {
                    exact_pairs.push((
                        crate::string_pool::hash_ascii_lower_64(stem.as_bytes()),
                        name_id,
                    ));
                }
            } else {
                let folded = qi.folded(name_id).unwrap_or(orig);
                if let Some((_stem, ext)) = folded.rsplit_once('.') {
                    if !ext.is_empty() {
                        let eh = crate::string_pool::hash_str_64(ext);
                        ext_pairs.push((eh, rank_pos as u32));
                    }
                }
                exact_pairs.push((crate::string_pool::hash_str_64(folded), name_id));
                if let Some(stem) = crate::search::ranking::valid_stem(folded) {
                    exact_pairs.push((crate::string_pool::hash_str_64(stem), name_id));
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
        for (idx, &(hash, rank_pos)) in ext_pairs.iter().enumerate() {
            if idx == 0 || ext_keys.last().copied() != Some(hash) {
                if idx > 0 {
                    ext_off.push(ext_ids.len() as u32);
                }
                ext_keys.push(hash);
            }
            ext_ids.push(ranked_names[rank_pos as usize]);
        }
        if !ext_keys.is_empty() {
            ext_off.push(ext_ids.len() as u32);
        }

        exact_pairs.sort_unstable();
        exact_pairs.dedup();
        let mut exact_hashes = Vec::with_capacity(exact_pairs.len());
        let mut exact_name_ids = Vec::with_capacity(exact_pairs.len());
        for (h, id) in exact_pairs {
            exact_hashes.push(h);
            exact_name_ids.push(id);
        }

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
    parents: &StringPool,
    raw_paths: &StringPool,
    parent_meta: &[u8],
) -> (usize, bool) {
    if !record.raw_path {
        if let Some(&meta) = parent_meta.get(record.path as usize) {
            if (meta & PARENT_META_VALID) != 0 {
                return (
                    (meta & PARENT_META_DEPTH_MASK) as usize,
                    (meta & PARENT_META_HIDDEN) != 0,
                );
            }
        }
        let parent = parents.get(record.path).unwrap_or("");
        (parent_depth(parent), is_parent_hidden(parent.as_bytes()))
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
        parents: &StringPool,
        extensions: &StringPool,
        raw_paths: &StringPool,
        parent_meta: &[u8],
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
                let (_, parent_hidden) =
                    record_parent_meta_fast(rec, parents, raw_paths, parent_meta);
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
                let (depth, parent_hidden) =
                    record_parent_meta_fast(rec, parents, raw_paths, parent_meta);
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

/// `QueryIndex::parent_meta` 单字节位布局：
/// - bits 0..=5 (`0x3F`): 父目录路径深度（截断至 32，与排序深度上限 `ranking::MAX_DEPTH` 保持一致）
/// - bit  6     (`0x40`): 槽位有效位（`0` 表示尚未计算或槽位已被释放）
/// - bit  7     (`0x80`): 父目录是否存在任意以 `.` 开头的隐藏段
const PARENT_META_DEPTH_MASK: u8 = 0x3F;
const PARENT_META_MAX_DEPTH: usize = 32;
const PARENT_META_VALID: u8 = 0x40;
const PARENT_META_HIDDEN: u8 = 0x80;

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

#[inline]
fn encode_parent_meta(parent: &str) -> u8 {
    let depth = parent_depth(parent).min(PARENT_META_MAX_DEPTH) as u8;
    let hidden = if is_parent_hidden(parent.as_bytes()) {
        PARENT_META_HIDDEN
    } else {
        0
    };
    PARENT_META_VALID | hidden | (depth & PARENT_META_DEPTH_MASK)
}

#[inline]
pub(crate) fn cmp_folded_str(left: &str, right: &str) -> std::cmp::Ordering {
    if left.is_ascii() && right.is_ascii() {
        return left
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(right.bytes().map(|b| b.to_ascii_lowercase()));
    }
    let l = crate::cjk::fold_cow(left);
    let r = crate::cjk::fold_cow(right);
    l.as_ref().cmp(r.as_ref())
}

#[derive(Default)]
pub(crate) struct ParentCsr {
    pub(crate) parent_entries_off: Vec<u32>,
    pub(crate) parent_entries: Vec<u32>,
    pub(crate) overflow_entries: std::collections::HashMap<u32, Vec<u32>>,
    pub(crate) raw_path_ordinals: Vec<u32>,
    pub(crate) sorted_parent_ids: Vec<u32>,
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

    fn rebuild(&mut self, records: &[CompactRecord], parents: &StringPool) {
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

        self.sorted_parent_ids.clear();
        self.sorted_parent_ids.extend(
            (0..parent_slots as u32).filter(|&pid| parents.ref_count(pid) > 0),
        );
        self.sorted_parent_ids.sort_unstable_by(|&left, &right| {
            let left_str = parents.get(left).unwrap_or("");
            let right_str = parents.get(right).unwrap_or("");
            cmp_folded_str(left_str, right_str).then_with(|| left.cmp(&right))
        });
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
            + self.sorted_parent_ids.capacity() * 4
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
    /// 按父目录池槽位缓存的单字节元数据（深度 + 隐藏标记 + 有效位），
    /// 让重名桶展开时的 `score_record` 退化为 O(1) 字节查表，免除父路径字符串解引用与双遍扫描。
    parent_meta: Vec<u8>,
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
            parent_meta: Vec::new(),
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
        parents: &crate::string_pool::StringPool,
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

        let parent_slots = parents.slot_len();
        index.parent_meta.resize(parent_slots, 0);
        for parent_id in 0..parent_slots as u32 {
            if let Some(parent) = parents.get(parent_id) {
                index.parent_meta[parent_id as usize] = encode_parent_meta(parent);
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
            &index.parent_meta,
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
        parents: &StringPool,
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
                &self.parent_meta,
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
    fn ensure_parent_csr(&self, records: &[CompactRecord], parents: &StringPool) -> &ParentCsr {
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

    #[inline]
    pub(crate) fn parent_meta(&self, parent_id: u32) -> Option<(usize, bool)> {
        let meta = *self.parent_meta.get(parent_id as usize)?;
        if (meta & PARENT_META_VALID) == 0 {
            return None;
        }
        Some((
            (meta & PARENT_META_DEPTH_MASK) as usize,
            (meta & PARENT_META_HIDDEN) != 0,
        ))
    }

    fn set_parent(&mut self, parent_id: u32, parent: &str) {
        let slot = parent_id as usize;
        if slot >= self.parent_meta.len() {
            self.parent_meta.resize(slot + 1, 0);
        }
        self.parent_meta[slot] = encode_parent_meta(parent);
    }

    fn clear_parent(&mut self, parent_id: u32) {
        if let Some(meta) = self.parent_meta.get_mut(parent_id as usize) {
            *meta = 0;
        }
    }

    fn register_parent(&mut self, parent_id: u32, parents: &crate::string_pool::StringPool) {
        let slot = parent_id as usize;
        if self
            .parent_meta
            .get(slot)
            .is_some_and(|&meta| (meta & PARENT_META_VALID) != 0)
        {
            return;
        }
        if let Some(parent) = parents.get(parent_id) {
            self.set_parent(parent_id, parent);
        }
    }

    /// 挂载点前缀原地重映射后按父目录池重算 `parent_meta`，保留签名、CSR 与折叠表免全量重建。
    fn refresh_all_parents(&mut self, parents: &crate::string_pool::StringPool) {
        let parent_slots = parents.slot_len();
        self.parent_meta.clear();
        self.parent_meta.resize(parent_slots, 0);
        for parent_id in 0..parent_slots as u32 {
            if let Some(parent) = parents.get(parent_id) {
                self.parent_meta[parent_id as usize] = encode_parent_meta(parent);
            }
        }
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

    /// 仅为本批次新注册的记录补算签名与父目录元数据；`RankedIndex` 随变更按需惰性失效，避免独占写锁耗时。
    fn register_records(
        &mut self,
        records: &[CompactRecord],
        names: &crate::string_pool::StringPool,
        parents: &crate::string_pool::StringPool,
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
        let parent_slots = parents.slot_len();
        if self.parent_meta.len() < parent_slots {
            self.parent_meta.resize(parent_slots, 0);
        }

        for record in records {
            let name_id = record.name;
            if !self.is_ready(name_id) {
                if let Some(name) = names.get(name_id) {
                    self.set_name(name_id, name);
                }
            }
            if !record.raw_path {
                self.register_parent(record.path, parents);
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
            + self.parent_meta.capacity()
            + self.overlay_names.capacity() * 4
            + self.overlay_bitset.capacity() * 8
            + folded_bytes
            + ranked_bytes
    }
}

pub struct CompactIndex {
    records: Vec<CompactRecord>,
    tombstone_count: usize,
    names: StringPool,
    parents: StringPool,
    extensions: StringPool,
    raw_paths: StringPool,
    query_index: std::sync::OnceLock<QueryIndex>,
}

impl Default for CompactIndex {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            tombstone_count: 0,
            names: StringPool::default(),
            parents: StringPool::default(),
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

/// 紧凑池无空洞时的四表借用视图：配合 `bitcode::encode(&self.records)` 拼接，
/// 与 [`CacheIndex`] 保持逐字节相同的线格式，同时避免克隆整个 `Vec<CompactRecord>`。
#[derive(bitcode::Encode)]
struct CacheStringsRef<'a> {
    names: Vec<&'a str>,
    parents: Vec<&'a str>,
    extensions: Vec<&'a str>,
    raw_paths: Vec<&'a str>,
}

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

impl CompactIndex {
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
                    index.clear_parent(record.path);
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
        self.records.retain(|record| !record.is_tombstone());
        self.tombstone_count = 0;
        if let Some(qi) = self.query_index.get_mut() {
            qi.invalidate_csr();
            qi.invalidate_parent_csr();
            qi.invalidate_ranked();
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
            parents,
            ..
        } = self;
        if let Some(index) = query_index.get_mut() {
            index.register_records(added, names, parents);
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

    #[cfg(test)]
    #[inline]
    pub(crate) fn entries_for_name(&self, name_id: u32) -> &[u32] {
        self.ensure_query_index().entries(name_id)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn bucket_for_name(&self, name_id: u32) -> CsrBucket<'_> {
        self.ensure_query_index().bucket(name_id)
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
    pub(crate) fn parent_text(&self, parent_id: u32) -> Option<&str> {
        self.parents.get(parent_id)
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
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn record_view(&self, record: &CompactRecord) -> Option<EntryView<'_>> {
        if record.is_tombstone() {
            return None;
        }
        let path = if record.raw_path {
            self.raw_paths.get(record.path)?
        } else {
            self.parents.get(record.path)?
        };
        Some(EntryView {
            name: self.names.get(record.name)?,
            parent: if record.raw_path { "" } else { path },
            raw_path: record.raw_path.then_some(path),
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

    pub fn names(&self) -> impl Iterator<Item = (EntryId, &str)> {
        self.records
            .iter()
            .enumerate()
            .filter_map(|(ordinal, record)| {
                if record.is_tombstone() {
                    return None;
                }
                self.names
                    .get(record.name)
                    .map(|name| (EntryId(ordinal), name))
            })
    }

    pub fn records(&self) -> &[CompactRecord] {
        &self.records
    }

    /// 解析记录的父目录与文件名：原始路径记录现场按 '/' 切分，池化记录直接取池内字符串。
    /// 与 `EntryView::path_key` 同规则，但按记录惰性求值，避免流式扫描时构建整条视图。
    pub(crate) fn split_record(&self, record: &CompactRecord) -> (&str, &str) {
        if record.raw_path {
            self.raw_paths.get(record.path).map_or(("", ""), split_path)
        } else {
            (
                self.parents.get(record.path).unwrap_or(""),
                self.names.get(record.name).unwrap_or(""),
            )
        }
    }

    /// 仅解析文件名，省去不需要时的父目录池查表。
    pub fn record_name(&self, record: &CompactRecord) -> &str {
        if record.raw_path {
            self.raw_paths
                .get(record.path)
                .map_or("", |p| split_path(p).1)
        } else {
            self.names.get(record.name).unwrap_or("")
        }
    }

    /// 仅解析父目录字符串，池化记录直接查父目录池，避免冗余路径拼接或二次文件名查找。
    #[inline]
    pub fn record_parent(&self, record: &CompactRecord) -> &str {
        if record.raw_path {
            self.raw_paths
                .get(record.path)
                .map_or("", |p| split_path(p).0)
        } else {
            self.parents.get(record.path).unwrap_or("")
        }
    }

    /// O(1) 获取记录父目录的 `(depth, is_hidden)` 排序元数据：
    /// 池化记录直接读取 `QueryIndex::parent_meta` 单字节表，原始路径或未命中槽位安全回退现场计算。
    #[inline]
    pub(crate) fn record_parent_meta(
        &self,
        record: &CompactRecord,
        query_index: &QueryIndex,
    ) -> (usize, bool) {
        if !record.raw_path {
            if let Some(meta) = query_index.parent_meta(record.path) {
                return meta;
            }
        }
        let parent = self.record_parent(record);
        (parent_depth(parent), is_parent_hidden(parent.as_bytes()))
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

    pub(crate) fn evaluate_parents<T: Clone>(
        &self,
        default: T,
        mapper: impl FnMut(&str) -> T,
    ) -> Vec<T> {
        self.parents.evaluate_ids(default, mapper)
    }

    /// 评估名字池中的每个槽位是否满足谓词条件，产出与名字池等长的布尔位图。
    pub(crate) fn evaluate_name_mask(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        self.names.matching_ids(predicate)
    }

    /// 评估父目录池中的每个槽位是否满足谓词条件，产出与父目录池等长的布尔位图。
    pub(crate) fn evaluate_parent_mask(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        self.parents.matching_ids(predicate)
    }

    /// 评估原始路径池中的每个槽位是否满足谓词条件，产出与原始路径池等长的布尔位图。
    pub(crate) fn evaluate_raw_path_mask(&self, predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        self.raw_paths.matching_ids(predicate)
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
                let parent = self.parents.get(record.path).unwrap();
                if parent == old_parent && self.names.get(record.name) != Some(old_name) {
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
                    parents,
                    ..
                } = self;
                if let Some(index) = query_index.get_mut() {
                    if previous.name != record.name {
                        index.register_records(std::slice::from_ref(&record), names, parents);
                    } else if parent_changed {
                        index.register_parent(record.path, parents);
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

        // 保留已预热的 QueryIndex（签名/CSR/折叠表），仅按重映射后的父目录池刷新 parent_meta 单字节表
        if parents_remapped > 0 || raw_remapped > 0 {
            let Self {
                query_index,
                parents,
                ..
            } = self;
            if let Some(index) = query_index.get_mut() {
                if parents_remapped > 0 {
                    index.refresh_all_parents(parents);
                }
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
                    if self.parents.ref_count(prev_parent) == 0 {
                        if let Some(index) = self.query_index.get_mut() {
                            index.clear_parent(prev_parent);
                        }
                    }
                }
                if name_changed || parent_changed {
                    let Self {
                        query_index,
                        names,
                        parents,
                        ..
                    } = self;
                    if let Some(index) = query_index.get_mut() {
                        if name_changed {
                            index.register_records(std::slice::from_ref(&record), names, parents);
                        } else if parent_changed {
                            index.register_parent(record.path, parents);
                        }
                        if parent_changed {
                            index.invalidate_csr();
                            index.invalidate_parent_csr();
                        }
                        index.invalidate_ranked();
                    }
                }
                if self.parents.get(record.path) == Some(new_parent)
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
            && paths.iter().all(|p| p.is_ascii())
        {
            if let Some(pcsr) = self.query_index.get().and_then(|qi| qi.parent_csr.get()) {
                let mut pids = Vec::new();
                for prefix in &prefixes {
                    let prefix_lower = prefix.to_ascii_lowercase();
                    let start = pcsr.sorted_parent_ids.partition_point(|&pid| {
                        let p = self.parents.get(pid).unwrap_or("");
                        cmp_folded_str(p, &prefix_lower) == std::cmp::Ordering::Less
                    });
                    for &pid in &pcsr.sorted_parent_ids[start..] {
                        let Some(p) = self.parents.get(pid) else {
                            break;
                        };
                        let in_range = if p.is_ascii() {
                            p.len() >= prefix_lower.len()
                                && p.as_bytes()[..prefix_lower.len()]
                                    .eq_ignore_ascii_case(prefix_lower.as_bytes())
                        } else {
                            crate::cjk::fold_cow(p).starts_with(&prefix_lower)
                        };
                        if !in_range {
                            break;
                        }
                        if p.starts_with(prefix.as_str()) {
                            pids.push(pid);
                        }
                    }
                }
                if pids.len() > 1 {
                    pids.sort_unstable();
                    pids.dedup();
                }
                fast_subtree_pids = Some(pids);
            }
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
                && pcsr_ready
                && rename_prefixes.iter().all(|p| p.is_ascii())
                && renames.iter().all(|(o, _)| !o.ends_with('/'))
            {
                let has_any_subtree = {
                    let pcsr = self
                        .query_index
                        .get()
                        .and_then(|qi| qi.parent_csr.get())
                        .expect("checked pcsr_ready");
                    rename_prefixes.iter().any(|prefix| {
                        let prefix_lower = prefix.to_ascii_lowercase();
                        let start = pcsr.sorted_parent_ids.partition_point(|&pid| {
                            let p = self.parents.get(pid).unwrap_or("");
                            cmp_folded_str(p, &prefix_lower) == std::cmp::Ordering::Less
                        });
                        pcsr.sorted_parent_ids[start..]
                            .iter()
                            .map_while(|&pid| {
                                let p = self.parents.get(pid)?;
                                let in_range = if p.is_ascii() {
                                    p.len() >= prefix_lower.len()
                                        && p.as_bytes()[..prefix_lower.len()]
                                            .eq_ignore_ascii_case(prefix_lower.as_bytes())
                                } else {
                                    crate::cjk::fold_cow(p).starts_with(&prefix_lower)
                                };
                                in_range.then_some(p)
                            })
                            .any(|p| p.starts_with(prefix.as_str()))
                    })
                };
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
                    parents,
                    ..
                } = self;
                if let Some(index) = query_index.get_mut() {
                    if previous.name != replacement.name {
                        index.register_records(std::slice::from_ref(&replacement), names, parents);
                    } else if parent_changed {
                        index.register_parent(replacement.path, parents);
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
            let mut addition_keys: HashSet<(&str, &str)> = HashSet::with_capacity(additions.len());
            for record in &additions {
                if record.raw_path {
                    raw_exact.insert(record.path);
                    if let Some(raw) = self.raw_paths.get(record.path) {
                        addition_keys.insert(split_path(raw));
                    }
                } else if let (Some(parent), Some(name)) =
                    (self.parents.get(record.path), self.names.get(record.name))
                {
                    addition_keys.insert((parent, name));
                }
            }
            let mask: Vec<bool> = (0..self.raw_paths.slot_len())
                .map(|slot| {
                    let id = slot as u32;
                    raw_exact.contains(&id)
                        || self
                            .raw_paths
                            .get(id)
                            .is_some_and(|raw| addition_keys.contains(&split_path(raw)))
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
                let parent = self.parents.get(record.path).unwrap_or("");
                let name = self.names.get(record.name).unwrap_or("");
                path_buf.clear();
                path_buf.reserve(parent.len() + name.len());
                path_buf.push_str(parent);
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

    pub fn pool_counts(&self) -> (usize, usize, usize, usize) {
        (
            self.names.len(),
            self.parents.len(),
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
        let mut parents = self.parents.reference_counts();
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
    ///
    /// 当四个字符串池均无空洞且无墓碑记录时直接借用 `&self.records` 序列化，免去 36MB 级记录数组克隆与 ID 重映射表分配。
    pub(crate) fn encode_cache(&self) -> Vec<u8> {
        if self.tombstone_count == 0
            && self.names.is_dense()
            && self.parents.is_dense()
            && self.extensions.is_dense()
            && self.raw_paths.is_dense()
        {
            let mut encoded = bitcode::encode(&CacheStringsRef {
                names: self.names.cache_strings_dense(),
                parents: self.parents.cache_strings_dense(),
                extensions: self.extensions.cache_strings_dense(),
                raw_paths: self.raw_paths.cache_strings_dense(),
            });
            encoded.extend_from_slice(&bitcode::encode(&self.records));
            return encoded;
        }
        let (names, name_ids) = self.names.cache_strings();
        let (parents, parent_ids) = self.parents.cache_strings();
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
        records: Vec<CompactRecord>,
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
        let mut parents = vec![0u32; cache_parents.len()];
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
                &mut parents
            };
            let p = paths
                .get_mut(record.path as usize)
                .ok_or(IndexError::InvalidReference)?;
            *p = p.checked_add(1).ok_or(IndexError::ReferenceOverflow)?;
        }
        Ok(Self {
            records,
            tombstone_count: 0,
            names: StringPool::from_cache(cache_names, names)?,
            parents: StringPool::from_cache(cache_parents, parents)?,
            extensions: StringPool::from_cache(cache_extensions, extensions)?,
            raw_paths: StringPool::from_cache(cache_raw_paths, raw_paths)?,
            query_index: std::sync::OnceLock::new(),
        })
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
        assert!(!index.names.is_dense());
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
        assert!(index.query_index.get().is_some());

        // 从隐藏 3 层路径重映射到非隐藏 4 层路径，同时改变深度、隐藏标记与挂载根名称
        let count = index
            .rebase_mount_root("/Volumes/.HiddenShare", "/Volumes/Share-1/Nested")
            .unwrap();
        assert_eq!(count, 2);
        assert!(
            index.query_index.get().is_some(),
            "in-place rebase must preserve warmed QueryIndex instead of resetting OnceLock"
        );
        index.validate().unwrap();

        let qi = index.query_index();
        let report_record = index.records()[1];
        let (depth, is_hidden) = index.record_parent_meta(&report_record, qi);
        assert_eq!(depth, 4, "parent /Volumes/Share-1/Nested/docs/ has depth 4");
        assert!(!is_hidden, "rebased parent is no longer hidden");

        // 挂载根记录的新名称应可经 CSR 与签名命中，旧名称已被清理
        let new_root_id = index.names.find("Nested").expect("new root name interned");
        assert_eq!(qi.entries(new_root_id), &[0]);
        assert_eq!(index.names.find(".HiddenShare"), None);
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
            let qi = index.query_index.get().unwrap();
            assert!(
                qi.ranked.lock().unwrap().is_none(),
                "new unique name should lazily invalidate RankedIndex under write lock"
            );
        }
        let rebuilt = index.ranked_index();
        let new_id = index.names.find("brand_new.rs").unwrap();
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

        assert_eq!(index.names.find("drop.txt"), None);
        assert_eq!(index.names.find("raw_drop_alias"), None);
        let kept_paths: Vec<String> = index.iter().map(|(_, v)| v.materialize().path).collect();
        assert!(kept_paths.contains(&"/vol/docs/keep.txt".to_string()));
        assert!(kept_paths.contains(&"/vol/docs/raw_keep_target".to_string()));

        // Verify warmed query index returns the remaining entries and never hits dropped ones.
        let qi = index.query_index();
        assert_eq!(qi.entries(index.names.find("keep.txt").unwrap()).len(), 1);
        let raw_keep_id = index.names.find("raw_keep_alias").unwrap();
        assert_eq!(qi.entries(raw_keep_id).len(), 1);
        assert!(index.ranked_index().ranked_names.contains(&raw_keep_id));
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
            let sorted_strings: Vec<String> = pcsr
                .sorted_parent_ids
                .iter()
                .map(|&pid| crate::cjk::fold_str(idx.parent_text(pid).unwrap()))
                .collect();
            let mut expected_sorted = sorted_strings.clone();
            expected_sorted.sort();
            assert_eq!(sorted_strings, expected_sorted);

            let mut seen_ordinals: Vec<u32> = Vec::new();
            for &pid in &pcsr.sorted_parent_ids {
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
        };

        assert_csr_consistent(&index);

        // 1. Append into existing parent (hits overflow delta)
        index.push(make("b2.txt", "/Users/alpha/b2.txt", false)).unwrap();
        assert_csr_consistent(&index);

        // 2. Append into brand new parent (must invalidate & rebuild sorted_parent_ids)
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

        let dup_id = index.names.find("dup.txt").unwrap();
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
        let renamed_id = index.names.find("renamed.txt").unwrap();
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
        assert!(index.query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let r1 = index.ranked_index();
        let tid = index.names.find("target.rs").unwrap();
        assert!(r1.ranked_names.contains(&tid));
        let target_pos = r1.ranked_names.iter().position(|&id| id == tid).unwrap();
        let alpha_pos = r1
            .ranked_names
            .iter()
            .position(|&id| id == index.names.find("alpha.rs").unwrap())
            .unwrap();
        assert!(target_pos < alpha_pos, "shallower target.rs must outrank /x/alpha.rs");

        // 2. push / remove_exact_paths / rename_prefix / apply_event_batch / retain_paths / rebase_mount_root
        index.push(make("added.txt", "/z/added.txt", false)).unwrap();
        assert!(index.query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.ranked_index();

        let drop_set: HashSet<String> = ["/deep/a/b/c/target.rs".to_string()].into_iter().collect();
        index.remove_exact_paths(&drop_set);
        assert!(index.query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.ranked_index();

        index.rename_prefix("/y/beta.rs", "/beta.rs").unwrap();
        assert!(index.query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.ranked_index();

        index
            .apply_event_batch(&[], &[], &["/z/added.txt".into()], vec![make("new.md", "/new.md", false)])
            .unwrap();
        assert!(index.query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let _ = index.ranked_index();

        index.retain_paths(|p, _| p != "/x/alpha.rs");
        assert!(index.query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let r2 = index.ranked_index();
        assert_eq!(index.names.find("alpha.rs"), None);
        assert!(!r2.exact_bucket(crate::string_pool::hash_ascii_lower_64(b"alpha")).is_empty() == false);

        index.rebase_mount_root("/beta.rs", "/Volumes/Disk/beta.rs").unwrap();
        assert!(index.query_index.get().unwrap().ranked.lock().unwrap().is_none());
        let r3 = index.ranked_index();
        assert!(r3.ranked_names.contains(&index.names.find("beta.rs").unwrap()));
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
        let qi = index.query_index();
        let ranked = index.ranked_index();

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
                let plan = ColumnarQueryPlan::compile(&ranked.col_sigs, req);
                for w in 0..words {
                    let valid = if (w + 1) * 64 <= ranked.ranked_names.len() {
                        u64::MAX
                    } else {
                        let rem = ranked.ranked_names.len() - w * 64;
                        (1u64 << rem) - 1
                    };
                    let mask = plan.match_word(&ranked.col_sigs, w, valid);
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
        let ranked_ptr = std::sync::Arc::as_ptr(&index.ranked_index());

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
        assert_eq!(index.tombstone_count, 0);
        assert_eq!(std::sync::Arc::as_ptr(&index.ranked_index()), ranked_ptr);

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
        assert!(index.tombstone_count >= 1);
        assert_eq!(std::sync::Arc::as_ptr(&index.ranked_index()), ranked_ptr);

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
        assert_eq!(std::sync::Arc::as_ptr(&index.ranked_index()), ranked_ptr);

        // 4. Single-file delete -> tombstone deferred, RankedIndex Arc preserved
        let (_, removed) = index
            .apply_event_batch(&[], &[], &["/vol/d000/item_00002.rs".into()], vec![])
            .unwrap();
        assert_eq!(removed, 1);
        assert_eq!(index.len(), 10_000);
        assert!(index.tombstone_count >= 2);
        assert_eq!(std::sync::Arc::as_ptr(&index.ranked_index()), ranked_ptr);
        index.validate().unwrap();
        assert!(index.query_index().has_overlay());

        // Verify cache round-trip strips tombstones cleanly
        let encoded = index.encode_cache();
        let decoded: BorrowedCacheIndex<'_> = bitcode::decode(&encoded).unwrap();
        let roundtrip = CompactIndex::from_borrowed_cache(decoded).unwrap();
        roundtrip.validate().unwrap();
        assert_eq!(roundtrip.len(), index.len());
        assert_eq!(roundtrip.tombstone_count, 0);

        // Verify explicit compaction drops tombstones to zero
        index.compact_tombstones();
        assert_eq!(index.tombstone_count, 0);
        assert_eq!(index.len(), 10_000);
        assert_eq!(index.records().len(), 10_000);
        index.validate().unwrap();
    }
}
