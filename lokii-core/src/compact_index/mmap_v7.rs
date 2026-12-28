use super::*;
use std::collections::{HashMap, HashSet};

use crate::string_pool::StringPool;

pub(super) const MMAP_DELTA_SOFT_RECORDS: usize = 4_096;
pub(super) const MMAP_DELTA_SOFT_OVERLAY_NAMES: usize = 1_024;
pub(super) const MMAP_DELTA_MAX_RECORDS: usize = 16_384;
pub(super) const MMAP_DELTA_MAX_OVERLAY_NAMES: usize = 4_096;

/// 只读 mmap 基线之上的运行期增量变更层（墓碑位图、小批增删改写及叠加 CSR/签名表）。
pub(crate) struct MmapV7State {
    pub(crate) base: std::sync::Arc<crate::v7_format::MmapV7Base>,
    pub(super) tombstone_bits: Vec<u64>,
    pub(super) tombstone_count: usize,
    pub(super) delta_records: Vec<CompactRecord>,
    pub(super) delta_tombstone_count: usize,
    pub(super) delta_names: StringPool,
    pub(super) delta_parents: DirTree,
    pub(super) delta_extensions: StringPool,
    pub(super) delta_raw_paths: StringPool,
    pub(super) delta_dir_ref_adj: HashMap<u32, i32>,
    pub(super) tombstoned_base_exts: HashSet<u32>,
    pub(super) dead_base_exts: parking_lot::RwLock<HashSet<u32>>,
    pub(crate) overlay_names: Vec<u32>,
    pub(crate) overlay_name_set: HashSet<u32>,
    pub(super) overlay_entries: HashMap<u32, Vec<u32>>,
    pub(crate) delta_sigs: HashMap<u32, crate::string_pool::NameSignature>,
    pub(super) delta_folded: HashMap<u32, Box<str>>,
    pub(super) parent_csr: std::sync::OnceLock<ParentCsr>,
}

impl MmapV7State {
    pub(super) fn from_base(base: std::sync::Arc<crate::v7_format::MmapV7Base>) -> Self {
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
    pub(super) fn has_delta(&self) -> bool {
        self.tombstone_count > 0 || !self.delta_records.is_empty()
    }

    #[inline]
    pub(super) fn should_compact_delta(&self) -> bool {
        self.delta_records.len() + self.tombstone_count >= MMAP_DELTA_SOFT_RECORDS
            || self.overlay_names.len() >= MMAP_DELTA_SOFT_OVERLAY_NAMES
    }

    #[inline]
    pub(super) fn should_materialize_delta(&self) -> bool {
        self.delta_records.len() + self.tombstone_count >= MMAP_DELTA_MAX_RECORDS
            || self.overlay_names.len() > MMAP_DELTA_MAX_OVERLAY_NAMES
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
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
    pub(super) fn base_is_tombstoned(&self, ord: usize) -> bool {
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
                .is_none_or(CompactRecord::is_tombstone)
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
    pub(super) fn name_text(&self, name_id: u32) -> Option<&str> {
        let n0 = self.base.name_count() as u32;
        if name_id < n0 {
            self.base.name_text(name_id)
        } else {
            self.delta_names.get(name_id - n0)
        }
    }

    #[inline]
    pub(super) fn ext_text(&self, ext_id: u32) -> Option<&str> {
        let e0 = self.base.ext_count() as u32;
        if ext_id < e0 {
            self.base.ext_text(ext_id)
        } else {
            self.delta_extensions.get(ext_id - e0)
        }
    }

    #[inline]
    pub(super) fn raw_path_text(&self, raw_id: u32) -> Option<&str> {
        let w0 = self.base.raw_path_count() as u32;
        if raw_id < w0 {
            self.base.raw_path_text(raw_id)
        } else {
            self.delta_raw_paths.get(raw_id - w0)
        }
    }

    #[inline]
    pub(super) fn dir_ref_only(&self, path_id: u32) -> Option<ParentRef<'_>> {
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
    pub(super) fn format_parent_into(&self, path_id: u32, out: &mut String) -> bool {
        if let Some(parent) = self.dir_ref_only(path_id) {
            parent.format_into(out);
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn record_name_hot(&self, hot: HotRecord) -> &str {
        if hot.raw_path {
            self.raw_path_text(hot.path)
                .map_or("", |p| split_path(p).1)
        } else {
            self.name_text(hot.name).unwrap_or("")
        }
    }

    #[inline]
    pub(super) fn record_parent_cow_hot(&self, hot: HotRecord) -> std::borrow::Cow<'_, str> {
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
    pub(super) fn record_parent_meta_hot(&self, hot: HotRecord) -> (usize, bool) {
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

    pub(super) fn view(&self, ordinal: usize) -> Option<EntryView<'_>> {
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
    pub(super) fn name_entry(&self, name_id: u32) -> Option<(&str, Option<&str>)> {
        let name = self.name_text(name_id)?;
        let folded = if name.is_ascii() {
            None
        } else {
            self.folded_for_name(name_id)
        };
        Some((name, folded))
    }

    #[inline]
    pub(super) fn parent_slot_len(&self) -> usize {
        self.base.dir_count() + self.delta_parents.slot_len()
    }

    #[inline]
    pub(super) fn parent_ref_count(&self, pid: u32) -> usize {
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
    pub(super) fn parent_into(&self, pid: u32, out: &mut String) -> bool {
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

    pub(super) fn parent_csr(&self) -> &ParentCsr {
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

    pub(super) fn base_ext_has_live(&self, base_id: u32, ext_text: &str) -> bool {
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

    pub(super) fn extension_id(&self, ext: &str) -> Option<u32> {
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

    pub(super) fn evaluate_extensions(&self, mut predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        let e0 = self.base.ext_count();
        let e_delta = self.delta_extensions.slot_len();
        let mut out = vec![false; e0 + e_delta];
        for (id, slot) in out[..e0].iter_mut().enumerate() {
            if let Some(s) = self.base.ext_text(id as u32) {
                *slot = predicate(s);
            }
        }
        if e_delta > 0 {
            let delta_mask = self.delta_extensions.matching_ids(predicate);
            out[e0..].copy_from_slice(&delta_mask);
        }
        out
    }

    pub(super) fn evaluate_name_mask(&self, mut predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        let n0 = self.base.name_count();
        let n_delta = self.delta_names.slot_len();
        let mut out = vec![false; n0 + n_delta];
        for (id, slot) in out[..n0].iter_mut().enumerate() {
            if let Some(s) = self.base.name_text(id as u32) {
                *slot = predicate(s);
            }
        }
        if n_delta > 0 {
            let delta_mask = self.delta_names.matching_ids(predicate);
            out[n0..].copy_from_slice(&delta_mask);
        }
        out
    }

    pub(super) fn evaluate_raw_path_mask(&self, mut predicate: impl FnMut(&str) -> bool) -> Vec<bool> {
        let w0 = self.base.raw_path_count();
        let w_delta = self.delta_raw_paths.slot_len();
        let mut out = vec![false; w0 + w_delta];
        for (id, slot) in out[..w0].iter_mut().enumerate() {
            if let Some(s) = self.base.raw_path_text(id as u32) {
                *slot = predicate(s);
            }
        }
        if w_delta > 0 {
            let delta_mask = self.delta_raw_paths.matching_ids(predicate);
            out[w0..].copy_from_slice(&delta_mask);
        }
        out
    }

    pub(super) fn evaluate_parents_dfs<T: Copy>(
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

    pub(super) fn collect_subtree_parent_mask(&self, patterns: &[&str]) -> Vec<bool> {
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

    pub(super) fn for_each_subtree_parent_folded(&self, folded_pattern: &str, mut visit: impl FnMut(u32, bool)) {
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

    pub(super) fn dfs_subtree_chunks(&self, max_chunk: usize) -> Vec<(usize, usize)> {
        let mut chunks = self.base.dir_dfs_subtree_chunks(max_chunk);
        if self.delta_parents.slot_len() > 0 {
            let d0 = self.base.dir_count();
            for (s, e) in self.delta_parents.dfs_subtree_chunks(max_chunk) {
                chunks.push((d0 + s, d0 + e));
            }
        }
        chunks
    }

    pub(super) fn eval_dfs_collect_chunk<T: Copy>(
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

    pub(super) fn has_children(&self, dir: &str) -> bool {
        let clean = format!("{dir}/");
        if let Some(pid) = self.base.dir_find_live(&clean) {
            if self.parent_ref_count(pid) > 0 {
                return true;
            }
        }
        self.delta_parents.find(&clean).is_some()
    }

    pub(super) fn direct_children(&self, dir: &str) -> Vec<DirectChildSnapshot> {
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
        collect_direct_children(
            RecordStore::MmapV7(self),
            self.parent_csr(),
            &pids[..pid_len],
            has_raw,
            prefix_ref,
            |id| self.name_text(id),
            |id| self.raw_path_text(id),
        )
    }

    pub(super) fn resolve_dir_path_ci(&self, dir: &str) -> Option<String> {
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

        if (self.base.raw_path_count() > 0 || self.delta_raw_paths.len() > 0)
            && !resolve_ci_dir_in_raw_paths(
                RecordStore::MmapV7(self),
                self.parent_csr(),
                prefix_ref,
                &mut matched,
                |id| self.raw_path_text(id),
            )
        {
            return None;
        }

        matched.map(|m| strip_dir_trailing_slash(&m))
    }

    pub(super) fn pool_counts(&self) -> (usize, usize, usize, usize) {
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

    pub(super) fn memory_stats(&self) -> IndexMemoryStats {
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

    pub(super) fn validate(&self) -> Result<(), IndexError> {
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
}
