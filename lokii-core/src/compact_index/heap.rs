use super::*;
use std::collections::HashSet;

use crate::indexer::FileEntry;
use crate::string_pool::StringPool;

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
    pub(crate) names: Vec<String>,
    pub(crate) parents: Vec<String>,
    pub(crate) extensions: Vec<String>,
    pub(crate) raw_paths: Vec<String>,
    pub(crate) records: Vec<CompactRecord>,
}

/// 与 [`CacheIndex`] 字段顺序一致、线格式相同；直接借用池内文本，存盘时不再为每个串单独分配一份。
#[derive(bitcode::Encode)]
pub(super) struct CacheIndexRef<'a> {
    pub(super) names: Vec<&'a str>,
    pub(super) parents: Vec<&'a str>,
    pub(super) extensions: Vec<&'a str>,
    pub(super) raw_paths: Vec<&'a str>,
    pub(super) records: Vec<CompactRecord>,
}

/// 紧凑池无空洞时的四表借用视图：保留 `CacheIndexRef` 复用。

/// 与 [`CacheIndex`] 线格式完全一致的零拷贝解码视图：直接借用原始文件缓冲中的字符串切片，
/// 交由 [`StringPool::from_cache`] 一步转入 `Box<str>`，消除热启动期数十万次临时 `String` 堆分配。
#[derive(bitcode::Decode)]
pub(crate) struct BorrowedCacheIndex<'a> {
    pub(super) names: Vec<&'a str>,
    pub(super) parents: Vec<&'a str>,
    pub(super) extensions: Vec<&'a str>,
    pub(super) raw_paths: Vec<&'a str>,
    pub(super) records: Vec<CompactRecord>,
}

#[derive(bitcode::Decode)]
pub(crate) struct BorrowedFileEntry<'a> {
    pub(crate) name: &'a str,
    pub(crate) path: &'a str,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: u64,
    pub(crate) created_at: u64,
    pub(crate) extension: &'a str,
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
pub(super) struct CompiledPathMatcher {
    pub(super) subtree_parents: Vec<bool>,
    pub(super) fast_subtree_pids: Option<Vec<u32>>,
    pub(super) exact_parents: Vec<bool>,
    pub(super) exact_ids: HashSet<(u32, u32)>,
    pub(super) raw_matches: Vec<bool>,
}

impl CompiledPathMatcher {
    pub(super) fn new_empty() -> Self {
        Self {
            subtree_parents: Vec::new(),
            fast_subtree_pids: None,
            exact_parents: Vec::new(),
            exact_ids: HashSet::new(),
            raw_matches: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn has_subtree(&self) -> bool {
        !self.subtree_parents.is_empty()
            || self
                .fast_subtree_pids
                .as_ref()
                .is_some_and(|pids| !pids.is_empty())
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        !self.has_subtree()
            && self.exact_ids.is_empty()
            && self.raw_matches.is_empty()
    }

    #[inline]
    pub(super) fn matches(&self, record: &CompactRecord) -> bool {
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
    pub(super) name: Option<u32>,
    pub(super) extension: Option<u32>,
    pub(super) parent: Option<u32>,
    pub(super) raw_path: Option<u32>,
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

    pub(super) fn acquire(&mut self, entry: &FileEntry) -> Result<CompactRecord, IndexError> {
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

    pub(super) fn acquire_borrowed(
        &mut self,
        entry: &BorrowedFileEntry<'_>,
    ) -> Result<CompactRecord, IndexError> {
        self.acquire_borrowed_with_hints(entry, &mut InternHints::default())
    }

    pub(super) fn acquire_borrowed_with_hints(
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

    pub(super) fn release(&mut self, record: CompactRecord) {
        self.release_with_policy(record, false);
    }

    pub(super) fn release_with_policy(&mut self, record: CompactRecord, defer_ranked: bool) {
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
    pub(super) fn release_all(&mut self, records: impl IntoIterator<Item = CompactRecord>) {
        for record in records {
            self.release(record);
        }
    }

    pub(super) fn tombstone_ordinal(&mut self, ordinal: usize) {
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
    pub(super) fn should_compact_tombstones(&self) -> bool {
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
    pub(super) fn maybe_compact_tombstones(&mut self) {
        if self.should_compact_tombstones() {
            self.compact_tombstones();
        }
    }

    pub(super) fn on_records_appended(&mut self, base_ordinal: usize, added: &[CompactRecord]) {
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

    pub(super) fn on_records_removed(&mut self, first_removed: usize) {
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

    pub(super) fn ensure_query_index(&self) -> &QueryIndex {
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

    pub(super) fn record_view(&self, record: &CompactRecord) -> Option<EntryView<'_>> {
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
        let prefix_ref = prefix.as_ref();
        let pid = self.parents.find(prefix_ref);
        let has_raw = self.raw_paths.len() > 0;
        if pid.is_none() && !has_raw {
            return Vec::new();
        }
        let mut pids = [0u32; 1];
        let pid_slice = if let Some(pid) = pid {
            pids[0] = pid;
            &pids[..1]
        } else {
            &[]
        };
        collect_direct_children(
            RecordStore::Heap(&self.records),
            self.parent_csr(),
            pid_slice,
            has_raw,
            prefix_ref,
            |id| self.names.get(id),
            |id| self.raw_paths.get(id),
        )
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

        if self.raw_paths.len() > 0
            && !resolve_ci_dir_in_raw_paths(
                RecordStore::Heap(&self.records),
                self.parent_csr(),
                prefix_ref,
                &mut matched,
                |id| self.raw_paths.get(id),
            )
        {
            return None;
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

}
