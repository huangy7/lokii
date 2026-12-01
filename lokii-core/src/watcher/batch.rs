use super::*;

/// Check if a path's filename starts with '.' (hidden file).
pub fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .map(|n| n.to_string_lossy().starts_with('.'))
        .unwrap_or(false)
}

/// Create a FileEntry from a filesystem path by reading metadata.
/// Returns None if the path doesn't exist or metadata can't be read.
pub fn file_entry_from_path(path: &Path) -> Option<FileEntry> {
    let metadata = std::fs::metadata(path).ok()?;
    let name_str = path.file_name()?.to_string_lossy();
    let extension = if metadata.is_dir() {
        String::new()
    } else {
        std::path::Path::new(name_str.as_ref())
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    Some(FileEntry {
        name: name_str.into_owned(),
        path: path.to_string_lossy().into_owned(),
        is_dir: metadata.is_dir(),
        size: metadata.len(),
        modified: metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
        created_at: metadata
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
        extension,
    })
}

/// 按磁盘现状归类后的一批变更，每个路径至多出现一次。
#[derive(Debug, Default)]
pub struct EventBatch {
    pub creates: Vec<PathBuf>,
    pub removes: Vec<PathBuf>,
    /// 本批次中带显式创建语义的新目录，处理时需要回扫其内容。
    pub dir_creates: Vec<PathBuf>,
}

/// 直接应用一批已归类的变更（不做目录重命名推断）。
pub fn process_event_batch(
    batch: EventBatch,
    store: &IndexStore,
    filter: &CompiledFilter,
    include_hidden: bool,
) -> (usize, usize) {
    apply_batch(batch, Vec::new(), store, filter, include_hidden).unwrap_or_else(|error| {
        eprintln!("[Lokii] index update failed: {error}");
        (0, 0)
    })
}

pub(crate) fn apply_batch(
    mut batch: EventBatch,
    renames: Vec<(String, String)>,
    store: &IndexStore,
    filter: &CompiledFilter,
    include_hidden: bool,
) -> Result<(usize, usize), crate::compact_index::IndexError> {
    let mut excluded_renames = Vec::new();
    let mut shallow_rename_entries = Vec::new();
    let mut shallow_remove_roots = Vec::new();
    for (_, new) in &renames {
        let new_path = Path::new(new);
        let new_is_dir = std::fs::metadata(new_path).map(|m| m.is_dir()).unwrap_or(true);
        match filter.evaluate_with_hidden(new_path, new_is_dir, include_hidden) {
            ScopeDecision::HardDrop => excluded_renames.push(new.clone()),
            ScopeDecision::IndexShallowContainer => {
                // 改名落入浅层容器时保留容器目录自身并清退原目录下所有子孙条目
                if let Some(entry) = file_entry_from_path(new_path) {
                    shallow_remove_roots.push(new.clone());
                    shallow_rename_entries.push(entry);
                } else {
                    excluded_renames.push(new.clone());
                }
            }
            ScopeDecision::IndexNormally => {}
        }
    }
    for (old, new) in &renames {
        batch.removes.retain(|path| path.to_string_lossy() != *old);
        batch.creates.retain(|path| path.to_string_lossy() != *new);
        batch
            .dir_creates
            .retain(|path| path.to_string_lossy() != *new);
    }
    // DirtyQueue 会把新建目录的子项事件合并掉，普通目录需回扫补齐；
    // 浅层容器目录仅收录自身条目并清除残留子项，不触发子目录扫描。
    let mut dir_roots = Vec::new();
    let mut shallow_dir_paths = Vec::new();
    for path in &batch.dir_creates {
        match filter.evaluate_with_hidden(path, true, include_hidden) {
            ScopeDecision::HardDrop => {}
            ScopeDecision::IndexShallowContainer => shallow_dir_paths.push(path.clone()),
            ScopeDecision::IndexNormally => dir_roots.push(path.clone()),
        }
    }
    let mut creates: Vec<_> = batch
        .creates
        .iter()
        .filter(|path| !dir_roots.iter().any(|root| root == *path))
        .filter(|path| !shallow_dir_paths.iter().any(|root| root == *path))
        .filter_map(|path| {
            let entry = file_entry_from_path(path)?;
            match filter.evaluate_with_hidden(path, entry.is_dir, include_hidden) {
                ScopeDecision::HardDrop => None,
                ScopeDecision::IndexShallowContainer => {
                    shallow_remove_roots.push(path.to_string_lossy().into_owned());
                    Some(entry)
                }
                ScopeDecision::IndexNormally => Some(entry),
            }
        })
        .collect();
    creates.extend(shallow_rename_entries);
    for path in &shallow_dir_paths {
        if let Some(entry) = file_entry_from_path(path) {
            shallow_remove_roots.push(path.to_string_lossy().into_owned());
            creates.push(entry);
        }
    }
    if !dir_roots.is_empty() {
        creates.extend(scanner::scan_directories(
            &dir_roots,
            Arc::new(filter.clone()),
            include_hidden,
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        ));
    }
    // 回扫目录与浅层容器均先删旧子树再追加，避免改名重建或容器切入后遗留旧子项。
    let remove_roots: Vec<String> = batch
        .removes
        .iter()
        .chain(&dir_roots)
        .map(|path| path.to_string_lossy().into_owned())
        .chain(shallow_remove_roots)
        .collect();
    store
        .write()
        .apply_event_batch(&renames, &excluded_renames, &remove_roots, creates)
}

// ── Safe Watch Paths ───────────────────────────────────────────────────────

pub(in crate::watcher) fn collect_safe_watch_paths(
    path: &Path,
    filter: &CompiledFilter,
    protected: &[PathBuf],
    out: &mut Vec<PathBuf>,
) {
    // Evaluate pure in-memory exclusion and TCC checks before statting the path
    // so excluded mount subtrees or ungranted directories are never touched on disk.
    if filter.is_excluded(path) {
        return;
    }

    if scanner::is_protected_or_descendant(path, protected) {
        return;
    }

    if !path.exists() {
        return;
    }

    match filter.evaluate(path, path.is_dir()) {
        ScopeDecision::HardDrop | ScopeDecision::IndexShallowContainer => return,
        ScopeDecision::IndexNormally => {}
    }

    // Check if this directory contains any protected or excluded descendants
    let has_protected = scanner::contains_protected_descendant(path, protected);
    let has_excluded = filter.has_excluded_descendant(path);

    if has_protected || has_excluded {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                collect_safe_watch_paths(&entry.path(), filter, protected, out);
            }
        }
        return;
    }

    out.push(path.to_path_buf());
}

pub(in crate::watcher) fn safe_watch_paths(
    paths: &[PathBuf],
    filter: &CompiledFilter,
    protected: &[PathBuf],
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        collect_safe_watch_paths(path, filter, protected, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

pub(in crate::watcher) fn watch_scope_for_paths_with_fda(
    paths: Vec<PathBuf>,
    filter: &CompiledFilter,
    has_fda: bool,
) -> (bool, Vec<PathBuf>, Vec<PathBuf>) {
    let protected = if has_fda {
        vec![]
    } else {
        scanner::protected_paths()
    };
    let watch_paths = if has_fda {
        paths
    } else {
        safe_watch_paths(&paths, filter, &protected)
    };
    (has_fda, protected, watch_paths)
}

// ── Resolving Changes ──────────────────────────────────────────────────────

/// shortcut: 追赶期间变更路径超过此数直接全量对账，逐条 stat 已不比扫描便宜；按实测再调。
pub(in crate::watcher) const REPLAY_PATH_LIMIT: usize = 200_000;

/// 把变更路径按当前磁盘状态归类：仍存在的更新，不存在的删除；
/// 新建或移入的目录整棵回扫，其下的路径不再单独处理。
pub(in crate::watcher) fn replay_batch(changed: HashMap<PathBuf, u32>) -> EventBatch {
    let mut batch = EventBatch::default();
    let mut rescans = HashSet::new();
    let mut existing = Vec::new();
    for (path, flags) in changed {
        match std::fs::metadata(&path) {
            Ok(meta)
                if meta.is_dir()
                    && flags & (crate::fsevents::ITEM_CREATED | crate::fsevents::ITEM_RENAMED)
                        != 0 =>
            {
                rescans.insert(path);
            }
            Ok(_) => existing.push(path),
            Err(_) => batch.removes.push(path),
        }
    }
    let covered = |path: &Path| path.ancestors().skip(1).any(|a| rescans.contains(a));
    batch
        .creates
        .extend(existing.into_iter().filter(|path| !covered(path)));
    for dir in rescans.iter().filter(|dir| !covered(dir)) {
        batch.dir_creates.push(dir.clone());
        batch.creates.push(dir.clone());
    }
    batch
}

/// 一个路径在本批内累积的事件标志，以及最近一次事件带来的 inode。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Change {
    pub flags: u32,
    pub inode: Option<u64>,
}

/// 按 inode 精确配对目录重命名：同一 inode 的 Renamed 事件中，当前仍是该 inode 的目录为新侧，
/// 已不存在或已换了 inode 的路径为旧侧；只有一新一旧时才配对，其余交给回扫。
pub(in crate::watcher) fn pair_dir_renames(changes: &HashMap<PathBuf, Change>) -> Vec<(PathBuf, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let mut groups: HashMap<u64, Vec<&PathBuf>> = HashMap::new();
    for (path, change) in changes {
        if let (true, Some(inode)) = (change.flags & crate::fsevents::ITEM_RENAMED != 0, change.inode) {
            groups.entry(inode).or_default().push(path);
        }
    }
    let mut pairs = Vec::new();
    for (inode, paths) in groups {
        let (new, old): (Vec<&PathBuf>, Vec<&PathBuf>) = paths.into_iter().partition(|path| {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_dir() && meta.ino() == inode)
        });
        if let ([new], [old]) = (new.as_slice(), old.as_slice()) {
            pairs.push(((*old).clone(), (*new).clone()));
        }
    }
    pairs
}

/// 把一批变更解析成按磁盘现状收敛的批次与精确配对的目录重命名。
///
/// 原地改写只搬得动索引里已有的子项：旧目录在索引中没有子项（如未被索引的隐藏临时目录），
/// 或本批里旧目录下还有别的变更（改名前刚写入、已无法按旧路径 stat）时，改为回扫新目录。
pub(crate) fn resolve_changes(
    mut changes: HashMap<PathBuf, Change>,
    store: &IndexStore,
) -> (EventBatch, Vec<(String, String)>) {
    let pairs: Vec<_> = {
        let index = store.read();
        pair_dir_renames(&changes)
            .into_iter()
            .filter(|(old, _)| {
                index.has_children(&old.to_string_lossy())
                    && !changes.keys().any(|path| path != old && path.starts_with(old))
            })
            .collect()
    };
    for (old, new) in &pairs {
        changes.remove(old);
        changes.remove(new);
    }
    let batch = replay_batch(changes.into_iter().map(|(path, change)| (path, change.flags)).collect());
    let renames = pairs
        .into_iter()
        .map(|(old, new)| {
            (
                old.to_string_lossy().into_owned(),
                new.to_string_lossy().into_owned(),
            )
        })
        .collect();
    (batch, renames)
}
