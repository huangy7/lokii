mod heap;
mod heap_codec;
mod heap_mutations;
mod mmap_v7;
mod mmap_v7_mutations;
mod query_index;
mod record;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fmt;

pub use crate::dir_tree::{DirTree, ParentRef};
use crate::indexer::FileEntry;

pub use heap::IndexMemoryStats;
pub(crate) use heap::{BorrowedCacheIndex, BorrowedFileEntry, CacheIndex, HeapIndex, InternHints};
use heap::{CacheIndexRef, CompiledPathMatcher};
pub(crate) use mmap_v7::MmapV7State;
use mmap_v7::MMAP_DELTA_MAX_RECORDS;
pub(crate) use query_index::{is_parent_hidden, parent_depth, ParentCsr, QueryIndex, RankedIndex};
#[cfg(test)]
use query_index::record_parent_meta_fast;
pub use record::{CompactRecord, EntryView};
pub(crate) use record::{
    ColumnarQueryPlan, ColumnarRef, ColumnarSignatures, CsrBucket, HotRecord, NameStaticMeta,
    OrderedNameIds, QueryView, RankedHandle, RecordStore, RecordZone,
    FLAG_CSR_MIXED_HIDDEN, RECORD_ZONE_SIZE,
};
use record::{FLAG_HAS_DIR, FLAG_IS_APP_BUNDLE, FLAG_IS_ASCII, FLAG_IS_NAME_HIDDEN};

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

pub(super) fn normalize_parent_prefix(dir: &str) -> Option<std::borrow::Cow<'_, str>> {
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

pub(super) fn strip_dir_trailing_slash(prefix: &str) -> String {
    if prefix == "/" {
        "/".to_string()
    } else {
        prefix.trim_end_matches('/').to_owned()
    }
}

pub(super) fn dir_prefix_eq_case_insensitive(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

pub(super) fn record_ci_dir_candidate(matched: &mut Option<String>, candidate: String) -> bool {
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
pub(super) fn rewrite_rename(entry: &mut FileEntry, old: &str, new: &str, prefix: &str) {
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
pub(super) fn touches_path(path: &str, names: &HashSet<&str>) -> bool {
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
pub(super) fn marked(mask: &[bool], ordinal: u32) -> bool {
    mask.get(ordinal as usize).copied().unwrap_or(false)
}

#[inline]
pub(super) fn is_canonical_event_path(p: &str) -> bool {
    !p.is_empty() && p.starts_with('/') && !p.ends_with('/') && !p.contains("//")
}

pub(super) fn build_rename_prefixes(renames: &[(String, String)]) -> Vec<String> {
    renames.iter().map(|(old, _)| format!("{old}/")).collect()
}

pub(super) fn build_dir_prefixes(paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| format!("{p}/")).collect()
}

/// 按序将事件批中命中的全部重命名规则应用到条目视图；未命中任何规则时返回 `None`。
pub(super) fn apply_renames_to_entry(
    view: EntryView<'_>,
    renames: &[(String, String)],
    rename_prefixes: &[String],
) -> Option<FileEntry> {
    let mut changed: Option<FileEntry> = None;
    for ((old, new), prefix) in renames.iter().zip(rename_prefixes) {
        let mut entry = match changed.take() {
            Some(entry) => entry,
            None if view.path_equals(old) || view.path_starts_with(prefix) => view.materialize(),
            None => continue,
        };
        rewrite_rename(&mut entry, old, new, prefix);
        changed = Some(entry);
    }
    changed
}

/// 跨 `HeapIndex` 与 `MmapV7State` 复用的直接子项收集原语，避免双后端各自维护过滤与原始路径拆分逻辑。
pub(super) fn collect_direct_children<'a>(
    store: RecordStore<'a>,
    pcsr: &ParentCsr,
    pids: &[u32],
    has_raw: bool,
    prefix_ref: &str,
    name_text: impl Fn(u32) -> Option<&'a str>,
    raw_path_text: impl Fn(u32) -> Option<&'a str>,
) -> Vec<DirectChildSnapshot> {
    let mut out = Vec::new();
    for &pid in pids {
        let (base_s, ov_s) = pcsr.parent_slices(pid);
        out.reserve(base_s.len() + ov_s.len());
        for &ord in base_s.iter().chain(ov_s.iter()) {
            let ord_usize = ord as usize;
            let Some(hot) = store.get_hot(ord_usize) else {
                continue;
            };
            if hot.raw_path || hot.path != pid {
                continue;
            }
            let Some(name) = name_text(hot.name) else {
                continue;
            };
            out.push(DirectChildSnapshot {
                name: name.to_owned(),
                is_dir: hot.is_dir,
                size: store.size(ord_usize),
                modified: store.modified(ord_usize),
            });
        }
    }
    if has_raw {
        for &ord in &pcsr.raw_path_ordinals {
            let ord_usize = ord as usize;
            let Some(hot) = store.get_hot(ord_usize) else {
                continue;
            };
            if !hot.raw_path {
                continue;
            }
            let Some(raw) = raw_path_text(hot.path) else {
                continue;
            };
            let (p, n) = split_path(raw);
            if p == prefix_ref && !n.is_empty() {
                out.push(DirectChildSnapshot {
                    name: n.to_owned(),
                    is_dir: hot.is_dir,
                    size: store.size(ord_usize),
                    modified: store.modified(ord_usize),
                });
            }
        }
    }
    out
}

/// 在原始路径池记录中按大小写无关规则补全候选目录；若命中歧义返回 `false`。
pub(super) fn resolve_ci_dir_in_raw_paths<'a>(
    store: RecordStore<'a>,
    pcsr: &ParentCsr,
    prefix_ref: &str,
    matched: &mut Option<String>,
    raw_path_text: impl Fn(u32) -> Option<&'a str>,
) -> bool {
    for &ord in &pcsr.raw_path_ordinals {
        let Some(hot) = store.get_hot(ord as usize) else {
            continue;
        };
        if !hot.raw_path {
            continue;
        }
        let Some(raw) = raw_path_text(hot.path) else {
            continue;
        };
        let (p, n) = split_path(raw);
        if !n.is_empty()
            && dir_prefix_eq_case_insensitive(p, prefix_ref)
            && !record_ci_dir_candidate(matched, p.to_owned())
        {
            return false;
        }
    }
    true
}

pub(crate) const TOMBSTONE_NAME_ID: u32 = u32::MAX;
pub(super) const TOMBSTONE_DEFER_MIN_RECORDS: usize = 4_096;
pub(super) const TOMBSTONE_COMPACT_ABS: usize = 16_384;
pub(super) const OVERLAY_COMPACT_LIMIT: usize = 2_048;


enum IndexBacking {
    Heap(Box<HeapIndex>),
    MmapV7(Box<MmapV7State>),
}

/// 挂载于 [`CompactIndex`] 上的检索派生缓存接缝，隔离上层检索/系统依赖并由索引写路径自动失效。
pub(crate) trait DerivedAliasCache: Send + Sync + std::any::Any {
    fn path_may_affect(&self, path: &str) -> bool;
    fn as_any(&self) -> &dyn std::any::Any;
}

pub struct CompactIndex {
    backing: IndexBacking,
    derived_cache: std::sync::OnceLock<Box<dyn DerivedAliasCache>>,
    zone_cache: std::sync::OnceLock<Vec<RecordZone>>,
}

impl Default for CompactIndex {
    fn default() -> Self {
        Self::with_backing(IndexBacking::Heap(Box::default()))
    }
}

pub(crate) enum MmapV7PrunePlan {
    NoChange,
    Tombstones(Vec<usize>),
    MaterializedHeap(Box<HeapIndex>, usize),
}

impl CompactIndex {
    fn with_backing(backing: IndexBacking) -> Self {
        Self {
            backing,
            derived_cache: std::sync::OnceLock::new(),
            zone_cache: std::sync::OnceLock::new(),
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn from_v7(base: std::sync::Arc<crate::v7_format::MmapV7Base>) -> Self {
        Self::with_backing(IndexBacking::MmapV7(Box::new(MmapV7State::from_base(base))))
    }

    #[inline]
    pub(crate) fn derived_cache_or_init<T: DerivedAliasCache + 'static>(
        &self,
        init: impl FnOnce() -> T,
    ) -> &T {
        let boxed = self.derived_cache.get_or_init(|| Box::new(init()));
        boxed
            .as_any()
            .downcast_ref::<T>()
            .expect("derived alias cache type mismatch")
    }

    #[inline]
    pub(crate) fn has_derived_cache(&self) -> bool {
        self.derived_cache.get().is_some()
    }

    #[inline]
    pub(crate) fn record_zones(&self) -> &[RecordZone] {
        self.zone_cache
            .get_or_init(|| RecordZone::build_all(self.record_store()))
    }

    #[inline]
    pub(crate) fn needs_mmap_compaction(&self, min_entries: usize) -> bool {
        if self.len() < min_entries {
            return false;
        }
        match &self.backing {
            IndexBacking::Heap(_) => true,
            IndexBacking::MmapV7(s) => s.should_compact_delta(),
        }
    }

    #[inline]
    fn invalidate_caches(&mut self, derived_stale: bool, zones_stale: bool) {
        if derived_stale {
            self.derived_cache.take();
        }
        if zones_stale {
            self.zone_cache.take();
        }
    }

    #[inline]
    fn path_affects_derived(&self, path: &str) -> bool {
        self.derived_cache
            .get()
            .is_some_and(|cache| cache.path_may_affect(path))
    }

    #[inline]
    pub fn is_mmap_v7(&self) -> bool {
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
        HeapIndex::from_entries(entries).map(|heap| Self::with_backing(IndexBacking::Heap(Box::new(heap))))
    }

    pub(crate) fn from_borrowed_entries<'a>(
        entries: impl IntoIterator<Item = BorrowedFileEntry<'a>>,
    ) -> Result<Self, IndexError> {
        HeapIndex::from_borrowed_entries(entries)
            .map(|heap| Self::with_backing(IndexBacking::Heap(Box::new(heap))))
    }

    fn as_heap_mut(&mut self) -> &mut HeapIndex {
        if let IndexBacking::MmapV7(state) = &self.backing {
            let heap = state
                .materialize_to_heap()
                .expect("valid v7 index materialization");
            self.backing = IndexBacking::Heap(Box::new(heap));
            self.invalidate_caches(true, true);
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
        let affects = entry.is_dir && self.path_affects_derived(&entry.path);
        match &mut self.backing {
            IndexBacking::Heap(h) => h.push(entry)?,
            IndexBacking::MmapV7(s) => {
                s.push(entry)?;
                self.maybe_materialize_delta();
            }
        }
        self.invalidate_caches(affects, true);
        Ok(())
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
        let affects = is_dir && self.path_affects_derived(path);
        let res = self.as_heap_mut().push_borrowed_with_hints(
            name, path, is_dir, size, modified, created_at, extension, hints,
        );
        self.invalidate_caches(res.is_ok() && affects, res.is_ok());
        res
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
        let removed = self.as_heap_mut().remove_matching(predicate);
        self.invalidate_caches(removed > 0, removed > 0);
        removed
    }

    pub fn remove_exact_paths(&mut self, paths: &HashSet<String>) -> usize {
        let removed = match &mut self.backing {
            IndexBacking::Heap(h) => h.remove_exact_paths(paths),
            IndexBacking::MmapV7(s) => {
                let removed = s.remove_exact_paths(paths);
                self.maybe_materialize_delta();
                removed
            }
        };
        self.invalidate_caches(removed > 0, removed > 0);
        removed
    }

    pub fn add_entries(&mut self, entries: Vec<FileEntry>) -> Result<(), IndexError> {
        let affects = self.has_derived_cache()
            && entries
                .iter()
                .any(|e| e.is_dir && self.path_affects_derived(&e.path));
        match &mut self.backing {
            IndexBacking::Heap(h) => h.add_entries(entries)?,
            IndexBacking::MmapV7(s) => {
                if entries.len() + s.delta_records.len() + s.tombstone_count >= MMAP_DELTA_MAX_RECORDS {
                    self.as_heap_mut().add_entries(entries)?;
                    self.invalidate_caches(true, true);
                    return Ok(());
                }
                s.add_entries(entries)?;
                self.maybe_materialize_delta();
            }
        }
        self.invalidate_caches(affects, true);
        Ok(())
    }

    pub fn upsert_batch(
        &mut self,
        entries: Vec<FileEntry>,
        predicate: impl FnMut(EntryView<'_>) -> bool,
    ) -> Result<usize, IndexError> {
        let res = self.as_heap_mut().upsert_batch(entries, predicate);
        self.invalidate_caches(true, true);
        res
    }

    pub fn rename_prefix(&mut self, old: &str, new: &str) -> Result<usize, IndexError> {
        let count = match &mut self.backing {
            IndexBacking::Heap(h) => h.rename_prefix(old, new)?,
            IndexBacking::MmapV7(s) => {
                if let Some(count) = s.rename_prefix(old, new)? {
                    self.maybe_materialize_delta();
                    count
                } else {
                    self.as_heap_mut().rename_prefix(old, new)?
                }
            }
        };
        self.invalidate_caches(count > 0, count > 0);
        Ok(count)
    }

    pub fn rebase_mount_root(&mut self, old_root: &str, new_root: &str) -> Result<usize, IndexError> {
        let count = self.as_heap_mut().rebase_mount_root(old_root, new_root)?;
        self.invalidate_caches(count > 0, count > 0);
        Ok(count)
    }

    pub fn apply_event_batch(
        &mut self,
        renames: &[(String, String)],
        excluded: &[String],
        removes: &[String],
        creates: Vec<FileEntry>,
    ) -> Result<(usize, usize), IndexError> {
        let before_slots = self.record_store().len();
        let before_is_mmap = self.is_mmap_v7();
        let alias_touched = self.has_derived_cache()
            && (renames
                .iter()
                .any(|(o, n)| self.path_affects_derived(o) || self.path_affects_derived(n))
                || excluded.iter().any(|p| self.path_affects_derived(p))
                || removes.iter().any(|p| self.path_affects_derived(p))
                || creates
                    .iter()
                    .any(|e| e.is_dir && self.path_affects_derived(&e.path)));

        let counts = match &mut self.backing {
            IndexBacking::Heap(h) => h.apply_event_batch(renames, excluded, removes, creates)?,
            IndexBacking::MmapV7(s) => {
                match s.apply_event_batch(renames, excluded, removes, creates.clone())? {
                    Some(counts) => {
                        self.maybe_materialize_delta();
                        counts
                    }
                    None => self
                        .as_heap_mut()
                        .apply_event_batch(renames, excluded, removes, creates)?,
                }
            }
        };

        let stale = self.has_derived_cache()
            && (alias_touched
                || before_is_mmap != self.is_mmap_v7()
                || self.record_store().len() < before_slots);
        self.invalidate_caches(stale, true);
        Ok(counts)
    }

    pub fn retain_paths(&mut self, mut keep: impl FnMut(&str, bool) -> bool) -> usize {
        let removed = match &mut self.backing {
            IndexBacking::Heap(h) => h.retain_paths(keep),
            IndexBacking::MmapV7(s) => match s.plan_prune(&mut keep).expect("valid v7 index prune") {
                MmapV7PrunePlan::NoChange => 0,
                MmapV7PrunePlan::Tombstones(ordinals) => s.apply_tombstones(&ordinals),
                MmapV7PrunePlan::MaterializedHeap(heap, removed) => {
                    self.backing = IndexBacking::Heap(heap);
                    removed
                }
            },
        };
        self.invalidate_caches(removed > 0, removed > 0);
        removed
    }

    pub(crate) fn from_heap(heap: Box<HeapIndex>) -> Self {
        Self::with_backing(IndexBacking::Heap(heap))
    }

    /// 供调用方在持有读锁期间规划 `MmapV7` 索引裁剪：
    /// 无剔除保持零写锁；小规模剔除走原地墓碑位图；超出增量层预算才物化新堆索引。
    /// 返回 `None` 表示当前已是堆态索引。
    pub(crate) fn plan_mmap_v7_prune(
        &self,
        keep: &mut impl FnMut(&str, bool) -> bool,
    ) -> Option<MmapV7PrunePlan> {
        let IndexBacking::MmapV7(s) = &self.backing else {
            return None;
        };
        Some(s.plan_prune(keep).expect("valid v7 index prune"))
    }

    pub(crate) fn apply_mmap_v7_tombstones(&mut self, ordinals: &[usize]) -> Option<usize> {
        let IndexBacking::MmapV7(s) = &mut self.backing else {
            return None;
        };
        let removed = s.apply_tombstones(ordinals);
        self.invalidate_caches(removed > 0, removed > 0);
        Some(removed)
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
        HeapIndex::from_cache(cache)
            .map(|heap| Self::with_backing(IndexBacking::Heap(Box::new(heap))))
    }

    pub(crate) fn from_borrowed_cache(cache: BorrowedCacheIndex<'_>) -> Result<Self, IndexError> {
        HeapIndex::from_borrowed_cache(cache)
            .map(|heap| Self::with_backing(IndexBacking::Heap(Box::new(heap))))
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
        Ok(Self::with_backing(IndexBacking::Heap(Box::new(h))))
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
