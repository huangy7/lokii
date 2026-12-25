use super::*;
use std::collections::HashSet;

use crate::indexer::FileEntry;

impl MmapV7State {
    pub(super) fn ensure_overlay_for_base_name(&mut self, name_id: u32) {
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

    pub(super) fn tombstone_ordinal(&mut self, ordinal: usize) {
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

    pub(super) fn release_staged_delta_record(&mut self, rec: CompactRecord) {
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

    pub(super) fn acquire_delta_borrowed(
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

    pub(super) fn append_delta_records(&mut self, staged: Vec<CompactRecord>) {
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

    pub(super) fn push(&mut self, entry: FileEntry) -> Result<(), IndexError> {
        let mut hints = InternHints::default();
        let rec = self.acquire_delta_borrowed(&BorrowedFileEntry::from(&entry), &mut hints)?;
        self.append_delta_records(vec![rec]);
        Ok(())
    }

    pub(super) fn add_entries(&mut self, entries: Vec<FileEntry>) -> Result<(), IndexError> {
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

    pub(super) fn find_exact_name_id(&self, name: &str) -> Option<u32> {
        if let Some(id) = self.base.lookup_name_exact(name) {
            return Some(id);
        }
        self.delta_names
            .find(name)
            .map(|local| self.base.name_count() as u32 + local)
    }

    pub(super) fn find_exact_parent_id(&self, parent: &str) -> Option<u32> {
        if let Some(id) = self.base.dir_find_live(parent) {
            if self.parent_ref_count(id) > 0 {
                return Some(id);
            }
        }
        self.delta_parents
            .find(parent)
            .map(|local| self.base.dir_count() as u32 + local)
    }

    pub(super) fn remove_exact_paths(&mut self, paths: &HashSet<String>) -> usize {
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

    pub(super) fn rename_prefix(&mut self, old: &str, new: &str) -> Result<Option<usize>, IndexError> {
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

    pub(super) fn collect_exact_subtree_pids(&self, prefix: &str, out: &mut Vec<u32>) {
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
    pub(super) fn any_raw_path_touched(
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

    pub(super) fn apply_event_batch(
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
        if creates
            .iter()
            .any(|e| e.name.is_empty() || e.path.ends_with('/') || split_path(&e.path).1 != e.name)
            || renames.iter().any(|(old, _)| !is_canonical_event_path(old))
            || excluded.iter().any(|p| !is_canonical_event_path(p))
            || removes.iter().any(|p| !is_canonical_event_path(p))
        {
            return Ok(None);
        }

        let rename_prefixes = build_rename_prefixes(renames);
        let excluded_prefixes = build_dir_prefixes(excluded);
        let remove_prefixes = build_dir_prefixes(removes);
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
            if let Some(entry) = apply_renames_to_entry(view, renames, &rename_prefixes) {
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
    pub(super) fn materialize_filtered(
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

    pub(super) fn materialize_to_heap(&self) -> Result<HeapIndex, IndexError> {
        self.materialize_filtered(None, self.len())
    }

    /// 两阶段只读裁剪规划：先在紧凑位图中标记存活条目（不提前物化堆索引）。
    /// 当待剔除条目数与新增叠加名字桶均在增量层预算内时，返回 `Tombstones` 直接原地打墓碑；
    /// 超出预算时回退为按保留位图物化新的 `HeapIndex`。
    pub(super) fn plan_prune(
        &self,
        keep: &mut impl FnMut(&str, bool) -> bool,
    ) -> Result<MmapV7PrunePlan, IndexError> {
        let total = self.total_record_slots();
        let r0 = self.base.record_count();
        let max_tombstones =
            MMAP_DELTA_MAX_RECORDS.saturating_sub(self.delta_records.len() + self.tombstone_count);
        let max_new_overlays =
            super::mmap_v7::MMAP_DELTA_MAX_OVERLAY_NAMES.saturating_sub(self.overlay_names.len());
        let mut can_tombstone = max_tombstones > 1;
        let mut removed_ordinals = Vec::new();
        let mut new_base_overlay_names: HashSet<u32> = HashSet::new();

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
                if can_tombstone {
                    if removed >= max_tombstones {
                        can_tombstone = false;
                        removed_ordinals.clear();
                        new_base_overlay_names.clear();
                    } else if ord < r0 && !self.overlay_name_set.contains(&hot.name) {
                        new_base_overlay_names.insert(hot.name);
                        if new_base_overlay_names.len() > max_new_overlays {
                            can_tombstone = false;
                            removed_ordinals.clear();
                            new_base_overlay_names.clear();
                        }
                    }
                }
                if can_tombstone {
                    removed_ordinals.push(ord);
                }
            }
        }
        if removed == 0 {
            return Ok(MmapV7PrunePlan::NoChange);
        }
        if can_tombstone {
            return Ok(MmapV7PrunePlan::Tombstones(removed_ordinals));
        }
        let heap = self.materialize_filtered(Some(&kept_bits), retained)?;
        Ok(MmapV7PrunePlan::MaterializedHeap(Box::new(heap), removed))
    }

    /// 批量写入墓碑位图并按受影响名字桶单遍过滤 `overlay_entries`，
    /// 将写锁内耗时从高频同名场景的 `O(M * K)` 降至 `O(M + K)`。
    pub(super) fn apply_tombstones(&mut self, ordinals: &[usize]) -> usize {
        if ordinals.is_empty() {
            return 0;
        }
        let r0 = self.base.record_count();
        let n0 = self.base.name_count() as u32;
        let e0 = self.base.ext_count() as u32;
        let w0 = self.base.raw_path_count() as u32;
        let d0 = self.base.dir_count() as u32;
        let _ = self.parent_csr.take();

        let before = self.tombstone_count + self.delta_tombstone_count;
        let mut affected_base_names: HashSet<u32> = HashSet::new();
        let mut affected_delta_names: HashSet<u32> = HashSet::new();
        let mut delta_ordinals: Vec<usize> = Vec::new();

        for &ordinal in ordinals {
            if ordinal < r0 {
                if self.tombstone_bits.is_empty() {
                    self.tombstone_bits.resize(r0.div_ceil(64), 0);
                }
                let word = ordinal >> 6;
                let bit = 1u64 << (ordinal & 63);
                if (self.tombstone_bits[word] & bit) != 0 {
                    continue;
                }
                self.tombstone_bits[word] |= bit;
                self.tombstone_count += 1;
                if let Some(hot) = self.base.hot_record(ordinal) {
                    if !hot.raw_path {
                        *self.delta_dir_ref_adj.entry(hot.path).or_insert(0) -= 1;
                    }
                    self.tombstoned_base_exts.insert(hot.extension);
                    affected_base_names.insert(hot.name);
                }
            } else {
                delta_ordinals.push(ordinal);
            }
        }

        for name_id in affected_base_names {
            if self.overlay_name_set.contains(&name_id) {
                if let Some(list) = self.overlay_entries.get_mut(&name_id) {
                    let bits = &self.tombstone_bits;
                    list.retain(|&o| {
                        let idx = o as usize;
                        idx >= r0 || (bits[idx >> 6] & (1u64 << (idx & 63))) == 0
                    });
                }
            } else {
                self.ensure_overlay_for_base_name(name_id);
            }
        }

        for ordinal in delta_ordinals {
            let d_idx = ordinal - r0;
            let Some(&old) = self.delta_records.get(d_idx) else {
                continue;
            };
            if old.is_tombstone() {
                continue;
            }
            self.delta_records[d_idx].name = TOMBSTONE_NAME_ID;
            self.delta_tombstone_count += 1;
            affected_delta_names.insert(old.name);
            if old.name >= n0 {
                self.delta_names.release(old.name - n0);
                if self.delta_names.ref_count(old.name - n0) == 0 {
                    self.delta_sigs.remove(&old.name);
                    self.delta_folded.remove(&old.name);
                }
            }
            if old.extension >= e0 {
                self.delta_extensions.release(old.extension - e0);
            }
            if old.raw_path {
                if old.path >= w0 {
                    self.delta_raw_paths.release(old.path - w0);
                }
            } else if old.path < d0 {
                *self.delta_dir_ref_adj.entry(old.path).or_insert(0) -= 1;
            } else {
                self.delta_parents.release(old.path - d0);
            }
        }

        for name_id in affected_delta_names {
            if let Some(list) = self.overlay_entries.get_mut(&name_id) {
                let delta_records = &self.delta_records;
                list.retain(|&o| {
                    let idx = o as usize;
                    idx < r0
                        || delta_records
                            .get(idx - r0)
                            .is_some_and(|rec| !rec.is_tombstone())
                });
            }
        }

        (self.tombstone_count + self.delta_tombstone_count).saturating_sub(before)
    }

    pub(super) fn encode_cache(&self) -> Vec<u8> {
        let heap = self
            .materialize_to_heap()
            .expect("materialize mmap v7 index for legacy cache encoding");
        heap.encode_cache()
    }
}
