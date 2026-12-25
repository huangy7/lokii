use super::*;
use std::collections::HashSet;

use crate::indexer::FileEntry;

impl HeapIndex {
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

    pub(super) fn remove_without_refresh(
        &mut self,
        mut predicate: impl FnMut(EntryView<'_>) -> bool,
    ) -> (usize, Option<usize>) {
        self.remove_records_matching(|index, record| {
            index.record_view(record).is_some_and(&mut predicate)
        })
    }

    pub(super) fn remove_records_matching(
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

    pub(super) fn rebase_in_place(&mut self, old_clean: &str, new_clean: &str) -> Result<usize, IndexError> {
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

    pub(super) fn rebase_fallback(&mut self, old_clean: &str, new_clean: &str) -> Result<usize, IndexError> {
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
    pub(super) fn affected_masks(&self, paths: &[&str]) -> (Vec<bool>, Vec<bool>) {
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
    pub(super) fn compile_path_matcher(&self, paths: &[String]) -> CompiledPathMatcher {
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
        let rename_prefixes = build_rename_prefixes(renames);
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
                    if let Some(entry) = apply_renames_to_entry(view, renames, &rename_prefixes) {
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
                    if let Some(entry) = apply_renames_to_entry(view, renames, &rename_prefixes) {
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

}
