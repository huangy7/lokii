use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bitcode::{Decode, Encode};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

/// A single file or directory entry in the index.
///
/// All fields use bitcode-compatible types:
/// - `path` is `String` (not `PathBuf`) for bitcode native Encode/Decode
/// - `modified` is `u64` unix timestamp (not `SystemTime`) for bitcode compatibility
#[derive(Debug, Clone, PartialEq, Encode, Decode, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
    /// File creation time as Unix timestamp (seconds). 0 if unavailable.
    pub created_at: u64,
    /// File extension, lowercased (e.g., "rs", "pdf"). Empty for directories and extensionless files.
    pub extension: String,
}

/// Match quality tier for search result ranking.
///
/// Higher value = better match. Used to sort results so that
/// exact name matches appear before prefix matches, which appear
/// before substring matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MatchScore {
    Substring = 0,
    Prefix = 1,
    Exact = 2,
}

/// A search result pairing a file entry with its match score.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub entry: FileEntry,
    pub score: MatchScore,
}

/// Score a filename against a set of keywords using AND logic.
///
/// All keywords must be present in `name_lower` (case-insensitive matching
/// is the caller's responsibility -- `name_lower` should already be lowercased).
/// The score is determined by the first keyword's match quality:
/// - Exact: the entire name equals the first keyword
/// - Prefix: the name starts with the first keyword
/// - Substring: the name contains the first keyword elsewhere
///
/// Returns `None` if any keyword is not found in the name.
pub fn score_match(name_lower: &str, keywords: &[String]) -> Option<MatchScore> {
    if keywords.is_empty() {
        return None;
    }
    for kw in keywords {
        if !name_lower.contains(kw.as_str()) {
            return None;
        }
    }

    let first = &keywords[0];
    let score = if name_lower == first.as_str() {
        MatchScore::Exact
    } else if name_lower.starts_with(first.as_str()) {
        MatchScore::Prefix
    } else {
        MatchScore::Substring
    };

    Some(score)
}

/// 零分配打分：若开启大小写敏感（case_sensitive），直接按原名进行子串匹配；
/// 若关闭大小写敏感，纯 ASCII 按字节做大小写无关比较，非 ASCII 则使用池中已预折叠的 `folded_non_ascii`。
/// 拼音分层仲裁：显式锁定 Sensitive 时彻底跳过拼音；Auto 敏感激活态下保留拼音降权兜底。
#[inline]
pub fn score_match_zero_alloc(
    name: &str,
    folded_non_ascii: Option<&str>,
    keywords: &[String],
    all_keywords_ascii: bool,
    case_sensitive: bool,
    explicit_sensitive_lock: bool,
) -> Option<MatchScore> {
    if keywords.is_empty() {
        return None;
    }

    if case_sensitive {
        let matched = if name.is_ascii() {
            score_match(name, keywords)
        } else {
            let normalized = crate::cjk::normalize_and_simplify_cow(name);
            score_match(normalized.as_ref(), keywords)
        };
        if let Some(score) = matched {
            return Some(score);
        }

        // 拼音分层仲裁：显式锁定 Sensitive 时彻底跳过拼音
        if explicit_sensitive_lock {
            return None;
        }

        // Auto 敏感模式下，若名字含非 ASCII 字符且查询包含 ASCII 字母，允许拼音（含汉字+拼音混合）匹配但降权为 Substring
        if !name.is_ascii()
            && keywords
                .iter()
                .any(|k| k.bytes().any(|b| b.is_ascii_alphabetic()))
            && crate::pinyin::score_pinyin_match(name, keywords).is_some()
        {
            return Some(MatchScore::Substring);
        }
        return None;
    }

    if let Some(folded) = folded_non_ascii {
        if let Some(score) = score_match(folded, keywords) {
            return Some(score);
        }
        if keywords
            .iter()
            .any(|k| k.bytes().any(|b| b.is_ascii_alphabetic()))
        {
            if let Some(pinyin_score) = crate::pinyin::score_pinyin_match(name, keywords) {
                return Some(pinyin_score);
            }
        }
        return None;
    }
    if !all_keywords_ascii {
        // `folded_non_ascii` 只在“折叠后与原名不同”时存在；这里为 None
        // 意味着名字已经是小写等价形式（CJK、小写重音字母等），直接按原名比较。
        if name.is_ascii() {
            return None;
        }
        if let Some(score) = score_match(name, keywords) {
            return Some(score);
        }
        if keywords
            .iter()
            .any(|k| k.bytes().any(|b| b.is_ascii_alphabetic()))
        {
            return crate::pinyin::score_pinyin_match(name, keywords);
        }
        return None;
    }
    let name_bytes = name.as_bytes();
    let mut all_match = true;
    for kw in keywords {
        if !crate::string_pool::ascii_contains_ignore_case(name_bytes, kw.as_bytes()) {
            all_match = false;
            break;
        }
    }
    if all_match {
        let first = keywords[0].as_bytes();
        let score = if name.eq_ignore_ascii_case(&keywords[0]) {
            MatchScore::Exact
        } else if name_bytes.len() >= first.len()
            && name_bytes[..first.len()].eq_ignore_ascii_case(first)
        {
            MatchScore::Prefix
        } else {
            MatchScore::Substring
        };
        return Some(score);
    }

    // 若直接 ASCII 匹配失败且名字中含有非 ASCII 字符，尝试拼音全拼与首字母匹配
    if name_bytes.iter().any(|&b| b >= 0x80) {
        if let Some(pinyin_score) = crate::pinyin::score_pinyin_match(name, keywords) {
            return Some(pinyin_score);
        }
    }

    None
}

pub(crate) const REMMAP_MIN_ENTRIES: usize = 16_384;

#[derive(Clone)]
pub struct IndexStore {
    entries: Arc<RwLock<crate::compact_index::CompactIndex>>,
    mutation_epoch: Arc<AtomicU64>,
}

impl IndexStore {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(RwLock::new(crate::compact_index::CompactIndex::new())),
            mutation_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn is_mmap_v7(&self) -> bool {
        self.entries.read().is_mmap_v7()
    }

    pub(crate) fn needs_heap_remmap(&self, min_entries: usize) -> bool {
        let guard = self.entries.read();
        !guard.is_mmap_v7() && guard.len() >= min_entries
    }

    pub fn replace(&self, entries: Vec<FileEntry>) {
        match crate::compact_index::CompactIndex::from_entries(entries) {
            Ok(index) => self.replace_compact(index),
            Err(error) => eprintln!("[Lokii] index replacement failed: {error}"),
        }
    }

    pub fn replace_compact(&self, entries: crate::compact_index::CompactIndex) {
        let mut write = self.entries.write();
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        *write = entries;
    }

    pub(crate) fn replace_compact_and_commit(
        &self,
        entries: crate::compact_index::CompactIndex,
        commit: impl FnOnce(),
    ) {
        let mut write = self.write();
        *write = entries;
        commit();
    }

    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    /// 后台预热查询索引；调用方应放在独立线程，避免阻塞 UI。
    pub fn warm_query_index(&self) {
        self.entries.read().warm_query_index();
    }
    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }

    pub fn read(&self) -> parking_lot::RwLockReadGuard<'_, crate::compact_index::CompactIndex> {
        self.entries.read()
    }

    #[cfg(test)]
    pub(crate) fn try_read(
        &self,
    ) -> Option<parking_lot::RwLockReadGuard<'_, crate::compact_index::CompactIndex>> {
        self.entries.try_read()
    }

    pub(crate) fn write(
        &self,
    ) -> parking_lot::RwLockWriteGuard<'_, crate::compact_index::CompactIndex> {
        let guard = self.entries.write();
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        guard
    }

    #[cfg(test)]
    pub(crate) fn try_write(
        &self,
    ) -> Option<parking_lot::RwLockWriteGuard<'_, crate::compact_index::CompactIndex>> {
        let guard = self.entries.try_write()?;
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        Some(guard)
    }

    #[cfg(test)]
    pub fn entries(&self) -> Vec<FileEntry> {
        self.read()
            .iter()
            .map(|(_, view)| view.materialize())
            .collect()
    }

    pub fn add_entries(&self, entries: Vec<FileEntry>) {
        let mut write = self.entries.write();
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        if let Err(error) = write.add_entries(entries) {
            eprintln!("[Lokii] index additions failed: {error}");
        }
    }

    pub fn remove_paths(&self, paths: &HashSet<String>) {
        let mut write = self.entries.write();
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        write.remove_exact_paths(paths);
    }

    /// 批量从紧凑倒排索引中立即剔除指定排除目录树（含自身及所有子条目），并就地重整查询索引
    pub fn exclude_paths(&self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let mut write = self.entries.write();
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        let _ = write.apply_event_batch(&[], paths, &[], Vec::new());
    }

    /// Retains only entries matching `keep(path, is_dir)` and compacts query indexes.
    ///
    /// 对 `MmapV7` 基线先在读锁内完成两阶段预裁剪（无剔除时直接跳过写锁并维持 mmap 状态，
    /// 有剔除时仅在短写锁内原子替换并把旧索引释放放到锁外），避免裁剪期间长时间阻塞并发搜索读锁。
    pub fn retain_paths(&self, mut keep: impl FnMut(&str, bool) -> bool) -> usize {
        let prebuilt = {
            let read = self.entries.read();
            let epoch = self.mutation_epoch.load(Ordering::Acquire);
            read.try_build_pruned_mmap_v7(&mut keep)
                .map(|result| (epoch, result))
        };
        if let Some((epoch, (pruned_opt, removed))) = prebuilt {
            if removed == 0 && self.mutation_epoch.load(Ordering::Acquire) == epoch {
                return 0;
            }
            if removed > 0 {
                if let Some(pruned) = pruned_opt {
                    let mut pruned = Some(pruned);
                    let swapped = {
                        let mut write = self.entries.write();
                        if self.mutation_epoch.load(Ordering::Acquire) == epoch {
                            self.mutation_epoch.fetch_add(1, Ordering::Release);
                            Some(std::mem::replace(
                                &mut *write,
                                pruned.take().expect("pruned index present"),
                            ))
                        } else {
                            None
                        }
                    };
                    if let Some(old_index) = swapped {
                        drop(old_index);
                        return removed;
                    }
                    // 若并发写入推进了 epoch，则已先释放写锁再析构未使用的 pruned，避免在写锁内释放大对象。
                    drop(pruned);
                }
            }
        }
        let mut write = self.entries.write();
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        write.retain_paths(keep)
    }

    pub(crate) fn try_remmap_if_epoch_matches(
        &self,
        expected_epoch: u64,
        base: Arc<crate::v7_format::MmapV7Base>,
    ) -> bool {
        let old_index = {
            let mut write = self.entries.write();
            if self.mutation_epoch.load(Ordering::Acquire) != expected_epoch {
                return false;
            }
            self.mutation_epoch.fetch_add(1, Ordering::Release);
            std::mem::replace(
                &mut *write,
                crate::compact_index::CompactIndex::from_v7(base),
            )
        };
        drop(old_index);
        crate::memory::release_allocator_memory();
        true
    }

    pub(crate) fn persist_v7_stage_and_commit_unlocked(
        &self,
        checkpoint: Option<crate::cache::Checkpoint>,
        snapshot: Option<&crate::scope_diff::PrimaryScopeSnapshot>,
        path: &std::path::Path,
        remmap_min_entries: usize,
        can_commit: impl Fn() -> bool,
        seq_guard: &mut u64,
    ) -> Result<Option<(u64, Arc<crate::v7_format::MmapV7Base>)>, crate::cache::CacheError> {
        let (epoch, should_remmap, staged, file) = {
            let guard = self.entries.read();
            let epoch = self.mutation_epoch.load(Ordering::Acquire);
            let should_remmap =
                guard.should_remmap_after_persist() && guard.len() >= remmap_min_entries;
            let (staged, file) =
                crate::cache::write_v7_temp_unsynced(&guard, checkpoint, snapshot, path)?;
            (epoch, should_remmap, staged, file)
        };
        if !can_commit() {
            return Ok(None);
        }
        file.sync_data()?;
        drop(file);
        if !can_commit() {
            return Ok(None);
        }
        let base_opt = staged.commit_and_open_v7_unlocked(should_remmap)?;
        // Bump sequence unconditionally after atomic rename, even when remmap is skipped,
        // so stale rebuilds cannot pass the path_commit_seq check afterwards.
        *seq_guard = seq_guard.wrapping_add(1);
        Ok(base_opt.map(|base| (epoch, base)))
    }

    pub(crate) fn persist_v7_and_maybe_remmap_with_guard(
        &self,
        checkpoint: Option<crate::cache::Checkpoint>,
        snapshot: Option<&crate::scope_diff::PrimaryScopeSnapshot>,
        path: &std::path::Path,
        remmap_min_entries: usize,
        can_commit: impl Fn() -> bool,
    ) -> Result<(), crate::cache::CacheError> {
        let remmap_info = {
            let lock = crate::cache::path_write_lock(path);
            let mut path_guard = lock.lock();
            self.persist_v7_stage_and_commit_unlocked(
                checkpoint,
                snapshot,
                path,
                remmap_min_entries,
                can_commit,
                &mut path_guard,
            )?
        };
        if let Some((epoch, base)) = remmap_info {
            self.try_remmap_if_epoch_matches(epoch, base);
        }
        Ok(())
    }

    /// 在持有 `path_write_lock` 与 `store.read()` 期间原子采集检查点快照并写出 v7 临时文件，
    /// 保证落盘的索引内容与 `checkpoint` 严格同代；释放索引读锁后再执行 `sync_data()` 与提交前校验。
    pub(crate) fn persist_v7_with_locked_snapshot(
        &self,
        path: &std::path::Path,
        remmap_min_entries: usize,
        capture: impl FnOnce() -> Option<(
            crate::cache::Checkpoint,
            crate::scope_diff::PrimaryScopeSnapshot,
        )>,
        can_commit: impl Fn(&crate::cache::Checkpoint) -> bool,
    ) -> Result<bool, crate::cache::CacheError> {
        let remmap_info = {
            let lock = crate::cache::path_write_lock(path);
            let mut path_guard = lock.lock();
            let (checkpoint, epoch, should_remmap, staged, file) = {
                let guard = self.entries.read();
                let Some((checkpoint, snapshot)) = capture() else {
                    return Ok(false);
                };
                let epoch = self.mutation_epoch.load(Ordering::Acquire);
                let should_remmap =
                    guard.should_remmap_after_persist() && guard.len() >= remmap_min_entries;
                let (staged, file) = crate::cache::write_v7_temp_unsynced(
                    &guard,
                    Some(checkpoint),
                    Some(&snapshot),
                    path,
                )?;
                (checkpoint, epoch, should_remmap, staged, file)
            };
            if !can_commit(&checkpoint) {
                return Ok(false);
            }
            file.sync_data()?;
            drop(file);
            if !can_commit(&checkpoint) {
                return Ok(false);
            }
            let base_opt = staged.commit_and_open_v7_unlocked(should_remmap)?;
            *path_guard = path_guard.wrapping_add(1);
            base_opt.map(|base| (epoch, base))
        };
        if let Some((epoch, base)) = remmap_info {
            self.try_remmap_if_epoch_matches(epoch, base);
        }
        Ok(true)
    }

    pub(crate) fn persist_v7_and_maybe_remmap(
        &self,
        checkpoint: Option<crate::cache::Checkpoint>,
        snapshot: Option<&crate::scope_diff::PrimaryScopeSnapshot>,
        path: &std::path::Path,
    ) -> Result<(), crate::cache::CacheError> {
        self.persist_v7_and_maybe_remmap_with_guard(
            checkpoint,
            snapshot,
            path,
            REMMAP_MIN_ENTRIES,
            || true,
        )
    }

    pub fn search(&self, query: &str, max_results: usize) -> Vec<SearchResult> {
        let query = query.trim();
        if query.is_empty() || max_results == 0 {
            return Vec::new();
        }
        let read = self.read();
        let extension = (!crate::search::filter::is_dotfile_query(query)
            && query.starts_with('.')
            && !query.contains(' '))
        .then(|| crate::cjk::fold_str(&query[1..]));
        let keywords: Vec<String> = query.split_whitespace().map(crate::cjk::fold_str).collect();
        let raw_keywords: Vec<String> = query
            .split_whitespace()
            .map(|s| crate::cjk::normalize_nfc_cow(s).into_owned())
            .collect();
        let rank_ctx = crate::search::ranking::RecordRankContext::default();
        let matches = match &extension {
            Some(extension) => {
                let req = if extension.is_empty() {
                    crate::string_pool::NameSignature::default()
                } else {
                    crate::string_pool::NameSignature::from_substring_query(".")
                        .union(crate::string_pool::NameSignature::from_substring_query(
                            extension,
                        ))
                };
                let ext_ascii = extension.is_ascii();
                let ranked = read.ranked_handle();
                let target_ids = if !extension.is_empty() && !extension.contains('.') {
                    crate::compact_index::OrderedNameIds::Slice(
                        ranked.ext_bucket(crate::string_pool::hash_str_64(extension)),
                    )
                } else {
                    ranked.ordered_all()
                };
                let dyn_bonus = rank_ctx.max_dynamic_bonus();
                let mut top = crate::search::top_k::TopK::new(max_results);
                let match_ext = |name: &str, folded: Option<&str>| {
                    let matched = if let Some(f) = folded {
                        f.rsplit('.').next() == Some(extension.as_str())
                    } else if ext_ascii {
                        name.rsplit('.')
                            .next()
                            .is_some_and(|v| v.eq_ignore_ascii_case(extension))
                    } else {
                        name.rsplit('.').next() == Some(extension.as_str())
                    };
                    matched.then(|| crate::search::ranking::BaseNameScore::for_exact_fast_path(name))
                };
                crate::search::eval_overlay_relevance(
                    &read,
                    &mut top,
                    req,
                    true,
                    false,
                    &rank_ctx,
                    |_name_id, name, folded| match_ext(name, folded),
                    |_ordinal, _hot, _name| true,
                );
                crate::search::rank_ordered_slice_relevance(
                    &read,
                    &ranked,
                    target_ids,
                    Some(top),
                    max_results,
                    req,
                    true,
                    false,
                    true,
                    &rank_ctx,
                    |meta| {
                        let (hidden_demoted, adj) = meta.static_exact_key();
                        crate::search::ranking::RankScore::assemble(
                            crate::search::ranking::MatchTier::FullExact,
                            0,
                            adj + dyn_bonus,
                            hidden_demoted,
                        )
                    },
                    |_name_id, name, folded| match_ext(name, folded),
                    |_ordinal, _hot, _name| true,
                )
                .finish()
            }
            None => {
                let mut req = crate::string_pool::NameSignature::default();
                for kw in &keywords {
                    req = req.union(crate::string_pool::NameSignature::from_substring_query(kw));
                }
                let all_ascii = keywords.iter().all(|k| k.is_ascii());
                let targets_hidden =
                    crate::search::ranking::keywords_target_hidden(false, &keywords);
                let filter = crate::search::CompiledRecordFilter::default();
                crate::search::rank_unique_names(
                    &read,
                    &filter,
                    max_results,
                    req,
                    targets_hidden,
                    &rank_ctx,
                    |name, folded| {
                        crate::search::ranking::score_name_rank(
                            name,
                            folded,
                            &keywords,
                            &raw_keywords,
                            all_ascii,
                            false,
                            false,
                        )
                    },
                )
            }
        };
        matches
            .into_iter()
            .map(|candidate| SearchResult {
                entry: read
                    .materialize(crate::compact_index::EntryId(candidate.ordinal))
                    .unwrap(),
                score: candidate.score.to_match_score(),
            })
            .collect()
    }
}
impl Default for IndexStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn make_entry(name: &str, path: &str, is_dir: bool) -> FileEntry {
        let extension = if is_dir {
            String::new()
        } else {
            std::path::Path::new(name)
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension,
        }
    }

    #[test]
    fn test_new_empty() {
        let store = IndexStore::new();
        assert_eq!(store.len(), 0);
        assert!(store.is_empty());
    }

    #[test]
    fn test_replace_and_len() {
        let store = IndexStore::new();
        let entries = vec![
            make_entry("file1.rs", "/tmp/file1.rs", false),
            make_entry("file2.rs", "/tmp/file2.rs", false),
            make_entry("src", "/tmp/src", true),
        ];
        store.replace(entries);
        assert_eq!(store.len(), 3);
        assert!(!store.is_empty());

        // Replace again with fewer entries
        store.replace(vec![make_entry("only.txt", "/tmp/only.txt", false)]);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn test_file_entry_fields() {
        let entry = FileEntry {
            name: "main.rs".to_string(),
            path: "/Users/test/project/main.rs".to_string(),
            is_dir: false,
            size: 2048,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        };
        assert_eq!(entry.name, "main.rs");
        assert_eq!(entry.path, "/Users/test/project/main.rs");
        assert!(!entry.is_dir);
        assert_eq!(entry.size, 2048);
        assert_eq!(entry.modified, 1700000000);
        assert_eq!(entry.extension, "rs");
    }

    #[test]
    fn test_clone_shares_state() {
        let store1 = IndexStore::new();
        let store2 = store1.clone();

        store1.replace(vec![make_entry("a.txt", "/a.txt", false)]);
        assert_eq!(store2.len(), 1);
    }

    #[test]
    fn test_entries_read_guard() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("b.txt", "/b.txt", false),
            make_entry("a.txt", "/a.txt", false),
        ]);
        let guard = store.entries();
        assert_eq!(guard.len(), 2);
        assert_eq!(guard[0].name, "b.txt");
        assert_eq!(guard[1].name, "a.txt");
    }

    // --- score_match tests ---

    #[test]
    fn test_score_exact() {
        let keywords = vec!["main.rs".to_string()];
        assert_eq!(score_match("main.rs", &keywords), Some(MatchScore::Exact));
    }

    #[test]
    fn test_score_prefix() {
        let keywords = vec!["main".to_string()];
        assert_eq!(score_match("main.rs", &keywords), Some(MatchScore::Prefix));
    }

    #[test]
    fn test_score_substring() {
        let keywords = vec!["main".to_string()];
        assert_eq!(
            score_match("my_main.rs", &keywords),
            Some(MatchScore::Substring)
        );
    }

    #[test]
    fn test_score_no_match() {
        let keywords = vec!["main".to_string()];
        assert_eq!(score_match("readme.md", &keywords), None);
    }

    #[test]
    fn test_score_multi_keyword_and() {
        let keywords = vec!["main".to_string(), "rs".to_string()];
        assert_eq!(score_match("main.rs", &keywords), Some(MatchScore::Prefix));
    }

    #[test]
    fn test_score_multi_keyword_fail() {
        let keywords = vec!["main".to_string(), "rs".to_string()];
        assert_eq!(score_match("readme.md", &keywords), None);
    }

    // --- search tests ---

    #[test]
    fn test_search_basic() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/src/main.rs", false),
            make_entry("readme.md", "/readme.md", false),
        ]);
        let results = store.search("main", 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "main.rs");
    }

    #[test]
    fn test_search_case_insensitive() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs", "/src/main.rs", false)]);
        let results = store.search("MAIN", 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "main.rs");
    }

    #[test]
    fn test_search_multi_keyword() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/src/main.rs", false),
            make_entry("main.py", "/src/main.py", false),
        ]);
        let results = store.search("main rs", 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "main.rs");
    }

    #[test]
    fn test_search_ranking_order() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("my_main.rs", "/my_main.rs", false),
            make_entry("main_test.rs", "/main_test.rs", false),
            make_entry("main.rs", "/main.rs", false),
        ]);
        // "main.rs" lowercased matches "main" exactly? No -- "main.rs" != "main"
        // "main.rs" starts_with "main" -> Prefix
        // "main_test.rs" starts_with "main" -> Prefix
        // "my_main.rs" contains "main" -> Substring
        let results = store.search("main", 500);
        assert_eq!(results.len(), 3);
        // Prefix tier (alphabetical): main.rs, main_test.rs
        assert_eq!(results[0].entry.name, "main.rs");
        assert_eq!(results[0].score, MatchScore::Prefix);
        assert_eq!(results[1].entry.name, "main_test.rs");
        assert_eq!(results[1].score, MatchScore::Prefix);
        // Substring tier
        assert_eq!(results[2].entry.name, "my_main.rs");
        assert_eq!(results[2].score, MatchScore::Substring);
    }

    #[test]
    fn test_search_alphabetical_within_tier() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("c_main.rs", "/c_main.rs", false),
            make_entry("a_main.rs", "/a_main.rs", false),
            make_entry("b_main.rs", "/b_main.rs", false),
        ]);
        let results = store.search("main", 500);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].entry.name, "a_main.rs");
        assert_eq!(results[1].entry.name, "b_main.rs");
        assert_eq!(results[2].entry.name, "c_main.rs");
    }

    #[test]
    fn test_search_extension_filter() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("report.pdf", "/report.pdf", false),
            make_entry("notes.pdf.bak", "/notes.pdf.bak", false),
            make_entry("data.csv", "/data.csv", false),
        ]);
        let results = store.search(".pdf", 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "report.pdf");
    }

    #[test]
    fn test_search_extension_filter_case() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("report.pdf", "/report.pdf", false)]);
        let results = store.search(".PDF", 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "report.pdf");
    }

    #[test]
    fn test_search_max_results() {
        let store = IndexStore::new();
        let entries: Vec<FileEntry> = (0..10)
            .map(|i| make_entry(&format!("test_{i}.rs"), &format!("/test_{i}.rs"), false))
            .collect();
        store.replace(entries);
        let results = store.search("test", 3);
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn test_search_empty_query() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("file.txt", "/file.txt", false)]);
        let results = store.search("", 500);
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_no_matches() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("file.txt", "/file.txt", false)]);
        let results = store.search("zzzzz", 500);
        assert!(results.is_empty());
    }

    #[test]
    fn test_file_entry_bitcode_roundtrip() {
        let entry = FileEntry {
            name: "test.txt".to_string(),
            path: "/tmp/test.txt".to_string(),
            is_dir: false,
            size: 512,
            modified: 1700000000,
            created_at: 0,
            extension: "txt".to_string(),
        };
        let encoded = bitcode::encode(&entry);
        let decoded: FileEntry = bitcode::decode(&encoded).expect("decode failed");
        assert_eq!(entry, decoded);
    }

    // --- add_entries tests ---

    #[test]
    fn test_add_entries_empty_vec() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("a.txt", "/a.txt", false)]);
        store.add_entries(vec![]);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn test_add_entries_increases_length() {
        let store = IndexStore::new();
        store.add_entries(vec![
            make_entry("a.txt", "/a.txt", false),
            make_entry("b.txt", "/b.txt", false),
            make_entry("c.txt", "/c.txt", false),
        ]);
        assert_eq!(store.len(), 3);
    }

    // --- remove_paths tests ---

    #[test]
    fn test_remove_paths_matching() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("a.txt", "/a.txt", false),
            make_entry("b.txt", "/b.txt", false),
            make_entry("c.txt", "/c.txt", false),
        ]);
        let paths: HashSet<String> = ["/a.txt".to_string(), "/c.txt".to_string()]
            .into_iter()
            .collect();
        store.remove_paths(&paths);
        assert_eq!(store.len(), 1);
        let entries = store.entries();
        assert_eq!(entries[0].name, "b.txt");
    }

    #[test]
    fn test_remove_paths_empty_set() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("a.txt", "/a.txt", false)]);
        store.remove_paths(&HashSet::new());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn test_remove_paths_nonexistent() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("a.txt", "/a.txt", false)]);
        let paths: HashSet<String> = ["/z.txt".to_string()].into_iter().collect();
        store.remove_paths(&paths);
        assert_eq!(store.len(), 1);
    }

    // --- entries_mut tests ---

    #[test]
    fn test_entries_mut_write_guard() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("a.txt", "/a.txt", false)]);
        {
            let mut guard = store.write();
            guard.push(make_entry("b.txt", "/b.txt", false)).unwrap();
        }
        assert_eq!(store.len(), 2);
    }

    // --- combined operations ---

    #[test]
    fn test_add_then_remove_sequence() {
        let store = IndexStore::new();
        store.add_entries(vec![
            make_entry("a.txt", "/a.txt", false),
            make_entry("b.txt", "/b.txt", false),
        ]);
        assert_eq!(store.len(), 2);

        let paths: HashSet<String> = ["/a.txt".to_string()].into_iter().collect();
        store.remove_paths(&paths);
        assert_eq!(store.len(), 1);

        let entries = store.entries();
        assert_eq!(entries[0].name, "b.txt");
    }

    #[test]
    fn test_exclude_paths_immediately_drops_records() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("keep.rs", "/Projects/keep.rs", false),
            make_entry("drop1.rs", "/Downloads/sub/drop1.rs", false),
            make_entry("drop2.rs", "/Downloads/drop2.rs", false),
        ]);
        assert_eq!(store.len(), 3);
        store.exclude_paths(&["/Downloads".to_string()]);
        assert_eq!(store.len(), 1);
        let entries = store.entries();
        assert_eq!(entries[0].name, "keep.rs");
    }

    #[test]
    fn persist_v7_remmaps_when_epoch_unchanged_and_skips_on_concurrent_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remmap.cache");
        let store = IndexStore::new();
        let items: Vec<FileEntry> = (0..32)
            .map(|i| make_entry(&format!("f_{i:02}.rs"), &format!("/src/f_{i:02}.rs"), false))
            .collect();
        store.replace(items);
        assert!(!store.read().is_mmap_v7());

        // 1. Threshold met + epoch unchanged -> swaps to MmapV7 cleanly.
        store
            .persist_v7_and_maybe_remmap_with_guard(None, None, &path, 10, || true)
            .unwrap();
        assert!(store.read().is_mmap_v7());
        assert_eq!(store.len(), 32);

        // 2. Concurrent mutation advances epoch before try_remmap -> swap is skipped and mutation kept.
        let mut_epoch_before = store.mutation_epoch();
        store.add_entries(vec![make_entry("added.rs", "/src/added.rs", false)]);
        let (staged, file) =
            crate::cache::write_v7_temp_unsynced(&store.read(), None, None, &path).unwrap();
        file.sync_data().unwrap();
        drop(file);
        let base = staged.commit_and_open_v7_unlocked(true).unwrap().unwrap();
        assert!(!store.try_remmap_if_epoch_matches(mut_epoch_before, base));
        assert_eq!(store.len(), 33);
    }

    #[test]
    fn retain_paths_on_mmap_v7_skips_degradation_when_zero_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retain_noop.cache");
        let store = IndexStore::new();
        let items: Vec<FileEntry> = (0..32)
            .map(|i| make_entry(&format!("k_{i:02}.rs"), &format!("/src/k_{i:02}.rs"), false))
            .collect();
        store.replace(items);
        store
            .persist_v7_and_maybe_remmap_with_guard(None, None, &path, 10, || true)
            .unwrap();
        assert!(store.is_mmap_v7());

        let removed = store.retain_paths(|_, _| true);
        assert_eq!(removed, 0);
        assert!(store.is_mmap_v7(), "zero-removal prune must keep MmapV7 backing");
        assert_eq!(store.len(), 32);
    }

    #[test]
    fn retain_paths_on_mmap_v7_prunes_in_single_pass_without_blocking_readers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retain_prune.cache");
        let store = IndexStore::new();
        let items: Vec<FileEntry> = (0..40)
            .map(|i| {
                let dir_name = if i % 2 == 0 { "keep" } else { "secret" };
                make_entry(
                    &format!("f_{i:02}.rs"),
                    &format!("/{dir_name}/f_{i:02}.rs"),
                    false,
                )
            })
            .collect();
        store.replace(items);
        store
            .persist_v7_and_maybe_remmap_with_guard(None, None, &path, 10, || true)
            .unwrap();
        assert!(store.is_mmap_v7());

        let mut seen = std::collections::HashSet::new();
        let mut reader_saw_live = false;
        let removed = store.retain_paths(|p, _| {
            assert!(
                seen.insert(p.to_string()),
                "predicate should evaluate each entry exactly once: {p}"
            );
            if !reader_saw_live {
                // 裁剪谓词运行在读锁期间，并发读锁必须能够立即获取而不被阻塞
                if let Some(guard) = store.entries.try_read() {
                    reader_saw_live = guard.len() == 40;
                }
            }
            !p.starts_with("/secret/")
        });
        assert_eq!(removed, 20);
        assert!(reader_saw_live);
        assert_eq!(store.len(), 20);
        let hits = store.search("f_00.rs", 5);
        assert_eq!(hits.len(), 1);
        assert!(store.search("f_01.rs", 5).is_empty());
    }
}
