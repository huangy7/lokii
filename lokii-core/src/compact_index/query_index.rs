use crate::string_pool::StringPool;
use super::*;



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

    pub(super) fn build(index: &HeapIndex, qi: &QueryIndex) -> Self {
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
pub(super) fn compute_record_adj(depth: usize, is_dir: bool, is_app_bundle: bool) -> i64 {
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
pub(super) fn record_parent_meta_fast(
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

pub(super) const CSR_BUCKET_HAS_DIR: u8 = 1 << 0;
pub(super) const CSR_BUCKET_HAS_EMPTY_EXT: u8 = 1 << 1;

#[derive(Default)]
pub(super) struct CsrTable {
    /// Base CSR 构建时覆盖的 `records` 前缀长度（`0..base_records_len`）。
    pub(super) base_records_len: usize,
    /// 是否存在发生在 `0..base_records_len` 范围内的改名、改父路径或属性修改。
    pub(super) has_base_mutations: bool,
    /// 每个名字池槽位对应的记录下标列表（CSR 扁平存储，桶内按 `(parent_hidden ASC, record_adj DESC, ordinal ASC)` 预排）。
    pub(super) name_entries_off: Vec<u32>,
    pub(super) name_entries: Vec<u32>,
    /// 每个 Base CSR 桶中 `parent_hidden == false` 前导段长度。
    pub(super) non_hidden_len: Vec<u32>,
    /// 每个 Base CSR 桶标志位（`CSR_BUCKET_HAS_DIR | CSR_BUCKET_HAS_EMPTY_EXT`）。
    pub(super) bucket_flags: Vec<u8>,
    /// 增量追加或原地改名/脏桶迁移后的 `name_id -> ordinals` 列表；
    /// 命中此表的 `name_id` 不走预排桶早停。
    pub(super) overflow_entries: std::collections::HashMap<u32, Vec<u32>>,
}

impl CsrTable {
    #[inline]
    pub(super) fn base_slice(&self, name_id: u32) -> &[u32] {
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
    pub(super) fn entries(&self, name_id: u32) -> &[u32] {
        if !self.overflow_entries.is_empty() {
            if let Some(list) = self.overflow_entries.get(&name_id) {
                return list.as_slice();
            }
        }
        self.base_slice(name_id)
    }

    #[inline]
    pub(super) fn bucket(&self, name_id: u32) -> CsrBucket<'_> {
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
    pub(super) fn bucket_has_empty_ext(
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
    pub(super) fn rebuild(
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

    pub(super) fn append_record(&mut self, name_id: u32, ordinal: u32) {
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

    pub(super) fn mark_bucket_unsorted(&mut self, name_id: u32, ordinal: u32) {
        if (ordinal as usize) < self.base_records_len {
            self.has_base_mutations = true;
        }
        if !self.overflow_entries.contains_key(&name_id) {
            let base = self.base_slice(name_id).to_vec();
            self.overflow_entries.insert(name_id, base);
        }
    }

    pub(super) fn replace_record_name(&mut self, ordinal: u32, old_name: u32, new_name: u32) {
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

    pub(super) fn remove_record(&mut self, name_id: u32, ordinal: u32) {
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

    pub(super) fn rebuild_overflow(&mut self, records: &[CompactRecord]) {
        self.overflow_entries.clear();
        for (offset, record) in records[self.base_records_len..].iter().enumerate() {
            if record.is_tombstone() {
                continue;
            }
            let ordinal = (self.base_records_len + offset) as u32;
            self.append_record(record.name, ordinal);
        }
    }

    pub(super) fn clear_name(&mut self, name_id: u32) {
        if self.base_slice(name_id).is_empty() {
            self.overflow_entries.remove(&name_id);
        } else {
            self.overflow_entries.insert(name_id, Vec::new());
        }
    }

    pub(super) fn estimated_bytes(&self) -> usize {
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

    pub(super) fn rebuild(&mut self, records: &[CompactRecord], parents: &DirTree) {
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

    pub(super) fn remove_record(&mut self, parent_id: u32, ordinal: u32, raw_path: bool) {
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

    pub(super) fn estimated_bytes(&self) -> usize {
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
    pub(super) csr: std::sync::OnceLock<CsrTable>,
    /// 当发生中间记录删除使 CSR 失效时，回收 `CsrTable` 以在下一次查询时零分配复用容量。
    pub(super) csr_scratch: std::sync::Mutex<Option<CsrTable>>,
    /// 查询期按需惰性构建的父目录 CSR 与折叠字典序父目录索引。
    pub(super) parent_csr: std::sync::OnceLock<ParentCsr>,
    /// 父目录 CSR 失效时回收缓冲以便下次零分配重建。
    pub(super) parent_csr_scratch: std::sync::Mutex<Option<ParentCsr>>,
    /// 按名字池槽位索引的签名；槽位复用时会清空，下次新增按需重算。
    pub(super) signatures: Vec<crate::string_pool::NameSignature>,
    /// `signatures` 的有效位；签名本身可能全零，不能拿零值当“未计算”。
    pub(super) signature_ready: Vec<u64>,
    /// 静态上界有序多级索引表（按 `static_exact_key` 排序 + 首字节/扩展名/精确名加速结构）。
    pub(super) ranked: std::sync::Mutex<Option<std::sync::Arc<RankedIndex>>>,
    /// 增量变更名字覆盖集：延迟失效期间仅在此记录增删改涉及的 `name_id`，与基线 `RankedIndex` 隔离求值。
    pub(super) overlay_names: Vec<u32>,
    /// `overlay_names` 的 O(1) 位图索引；基线扫描凭此跳过已被覆盖集接管的槽位。
    pub(super) overlay_bitset: Vec<u64>,
    /// 仅缓存“小写折叠后与原串不同”的非 ASCII 名字；CJK 小写恒等，不再复制一份。
    pub(super) folded_non_ascii: std::collections::HashMap<u32, Box<str>>,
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
    pub(super) fn build(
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
    pub(super) fn ensure_csr(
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

    pub(super) fn invalidate_csr(&mut self) {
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
    pub(super) fn ensure_parent_csr(&self, records: &[CompactRecord], parents: &DirTree) -> &ParentCsr {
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

    pub(super) fn invalidate_parent_csr(&mut self) {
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

    pub(super) fn set_ready(&mut self, name_id: u32) {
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

    pub(super) fn set_name(&mut self, name_id: u32, name: &str) {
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

    pub(super) fn clear_name(&mut self, name_id: u32) {
        self.clear_name_with_policy(name_id, false);
    }

    pub(super) fn clear_name_with_policy(&mut self, name_id: u32, defer_ranked: bool) {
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
    pub(super) fn has_ranked(&mut self) -> bool {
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

    pub(super) fn mark_overlay_name(&mut self, name_id: u32) {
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

    pub(super) fn invalidate_ranked(&mut self) {
        let ranked = self
            .ranked
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *ranked = None;
        self.overlay_names.clear();
        self.overlay_bitset.clear();
    }

    /// 仅为本批次新注册的记录补算文件名签名与非 ASCII 折叠缓存；`RankedIndex` 随变更按需惰性失效，避免独占写锁耗时。
    pub(super) fn register_records(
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

    pub(super) fn estimated_bytes(&self) -> usize {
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
