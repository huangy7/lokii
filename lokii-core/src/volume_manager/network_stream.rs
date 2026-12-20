use super::*;
use crate::filter::ScopeDecision;
use crate::indexer::FileEntry;
use crate::scanner::{list_dir_shallow, scan_subtree_serial, ShallowDirEntry, ShallowDirResult};
use crate::watcher::Change;

/// 单目录直接子项超过该数量时进入自适应冷却，避免海量共享目录每次变更都高频全表重读。
pub(in crate::volume_manager) const HOT_DIR_ENTRY_THRESHOLD: usize = 2_000;
/// 单个目录浅层枚举耗时超过该阈值时进入自适应冷却，限制慢速 NAS 上的目录扫描占空比。
pub(in crate::volume_manager) const HOT_DIR_ELAPSED_THRESHOLD: Duration = Duration::from_millis(500);
pub(in crate::volume_manager) const HOT_DIR_COOLDOWN_MIN: Duration = Duration::from_secs(5);
pub(in crate::volume_manager) const HOT_DIR_COOLDOWN_MAX: Duration = Duration::from_secs(60);
/// 热点目录冷却表上限，防止长时间挂载且频繁访问海量目录时无界增长。
pub(in crate::volume_manager) const MAX_COOLDOWN_ENTRIES: usize = 256;
pub(in crate::volume_manager) const SHALLOW_DEBOUNCE: Duration = Duration::from_millis(500);
pub(in crate::volume_manager) const SHALLOW_MAX_WAIT: Duration = Duration::from_secs(2);
pub(in crate::volume_manager) const MAX_PENDING_SHALLOW_DIRS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::volume_manager) enum NetworkEventAction {
    Ignore,
    StreamGap,
    ShallowDir(PathBuf),
    FileChange {
        path: PathBuf,
        flags: u32,
        inode: Option<u64>,
    },
}

/// 将同一挂载域下大小写可能不一致的绝对路径前缀重写为 `active_root` 的规范大小写，避免后续与索引中存储路径错配。
pub(in crate::volume_manager) fn rebase_to_scope_root(path: &Path, active_root: &Path) -> PathBuf {
    let root_comps = active_root.components().count();
    let mut out = active_root.to_path_buf();
    for comp in path.components().skip(root_comps) {
        out.push(comp);
    }
    out
}

/// 判定单条网络卷 FSEvents 事件的分流动作。
///
/// 与本地外置卷不同：
/// 1. SMB 远端目录变更通知会携带 `MUST_SCAN_SUBDIRS` 且常叠加 `ITEM_CREATED` / 非空 `inode`
///    （如 `0x20401`、`0x20501`、`0x21001`、`0x21401`），必须优先分流至浅层目录对账，
///    不能当作日志失效或精确新建目录递归全扫；
/// 2. `IDS_WRAPPED / KERNEL_DROPPED / USER_DROPPED` 仅触发断流重开（`StreamGap`），绝不使现有索引失效。
pub(in crate::volume_manager) fn classify_network_event(
    ev: &fsevents::Event,
    scope: &VolumeStreamScope,
) -> NetworkEventAction {
    if ev.flags & fsevents::HISTORY_DONE != 0 {
        return NetworkEventAction::Ignore;
    }
    if ev.flags & (fsevents::IDS_WRAPPED | fsevents::KERNEL_DROPPED | fsevents::USER_DROPPED) != 0 {
        return NetworkEventAction::StreamGap;
    }
    if ev.flags & fsevents::MOUNT_CHANGED != 0 {
        return NetworkEventAction::Ignore;
    }
    if ev.flags & fsevents::MUST_SCAN_SUBDIRS != 0 {
        if path_starts_with_ci(&scope.active_root, &ev.path) {
            return NetworkEventAction::ShallowDir(scope.active_root.clone());
        }
        if scope.admits(&ev.path) {
            return NetworkEventAction::ShallowDir(rebase_to_scope_root(
                &ev.path,
                &scope.active_root,
            ));
        }
        return NetworkEventAction::Ignore;
    }
    if paths_equal_ci(&ev.path, &scope.active_root) {
        if !scope.is_subpath_root() {
            return NetworkEventAction::Ignore;
        }
        let removal = fsevents::ITEM_REMOVED | fsevents::ITEM_RENAMED | fsevents::ROOT_CHANGED;
        if ev.flags & removal != 0 {
            return NetworkEventAction::ShallowDir(scope.active_root.clone());
        }
        return NetworkEventAction::Ignore;
    }
    if !scope.admits(&ev.path) {
        return NetworkEventAction::Ignore;
    }
    NetworkEventAction::FileChange {
        path: rebase_to_scope_root(&ev.path, &scope.active_root),
        flags: ev.flags,
        inode: ev.inode,
    }
}

fn dir_key(path: &Path) -> String {
    let trimmed = path.to_string_lossy();
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// 热点与慢速目录的自适应冷却表（有界 LRU 式容量淘汰）。
#[derive(Default)]
pub(in crate::volume_manager) struct HotDirCooldowns {
    until: HashMap<String, Instant>,
}

impl HotDirCooldowns {
    pub(in crate::volume_manager) fn is_active(&self, dir: &Path, now: Instant) -> bool {
        let key = dir_key(dir);
        self.until.get(&key).is_some_and(|&deadline| now < deadline)
    }

    pub(in crate::volume_manager) fn cooldown_for_key(&self, key: &str, now: Instant) -> Option<Instant> {
        self.until.get(key).copied().filter(|&deadline| deadline > now)
    }

    pub(in crate::volume_manager) fn record_observation(
        &mut self,
        dir: &Path,
        entry_count: usize,
        elapsed: Duration,
        now: Instant,
    ) -> Option<Duration> {
        if entry_count <= HOT_DIR_ENTRY_THRESHOLD && elapsed < HOT_DIR_ELAPSED_THRESHOLD {
            return None;
        }
        let cooldown = elapsed
            .saturating_mul(10)
            .clamp(HOT_DIR_COOLDOWN_MIN, HOT_DIR_COOLDOWN_MAX);
        self.insert_deadline(dir, now + cooldown, now);
        Some(cooldown)
    }

    pub(in crate::volume_manager) fn insert_deadline(&mut self, dir: &Path, deadline: Instant, now: Instant) {
        let key = dir_key(dir);
        if self.until.len() >= MAX_COOLDOWN_ENTRIES && !self.until.contains_key(&key) {
            self.until.retain(|_, &mut u| u > now);
            if self.until.len() >= MAX_COOLDOWN_ENTRIES {
                if let Some(earliest_key) = self
                    .until
                    .iter()
                    .min_by_key(|(_, &u)| u)
                    .map(|(k, _)| k.clone())
                {
                    self.until.remove(&earliest_key);
                }
            }
        }
        self.until.insert(key, deadline);
    }

    pub(in crate::volume_manager) fn prune_expired(&mut self, now: Instant) {
        self.until.retain(|_, &mut u| u > now);
    }
}

/// 待浅层刷新目录队列：按路径精确去重（绝不把子目录折叠合并到父目录，因刷新是浅层的），
/// 同时按独立计数跟踪冷却期内的目录，避免先刷出就绪目录时清零仍在冷却中的目录事件计数。
#[derive(Default)]
pub(in crate::volume_manager) struct ShallowDirQueue {
    ready_order: VecDeque<PathBuf>,
    ready_keys: HashSet<String>,
    cooled: HashMap<String, (PathBuf, usize)>,
    first_ready: Option<Instant>,
    last_ready: Option<Instant>,
    ready_events: usize,
    overflowed: bool,
}

impl ShallowDirQueue {
    pub(in crate::volume_manager) fn push(
        &mut self,
        dir: PathBuf,
        cooldowns: &HotDirCooldowns,
        now: Instant,
    ) {
        let key = dir_key(&dir);
        if self.ready_keys.contains(&key) {
            self.ready_events = self.ready_events.saturating_add(1);
            self.last_ready = Some(now);
            return;
        }
        if let Some((_, count)) = self.cooled.get_mut(&key) {
            *count = count.saturating_add(1);
            return;
        }
        if self.ready_keys.len() + self.cooled.len() >= MAX_PENDING_SHALLOW_DIRS {
            self.overflowed = true;
            self.clear();
            return;
        }
        if cooldowns.is_active(&dir, now) {
            self.cooled.insert(key, (dir, 1));
        } else {
            self.ready_keys.insert(key);
            self.ready_order.push_back(dir);
            self.ready_events = self.ready_events.saturating_add(1);
            self.first_ready.get_or_insert(now);
            self.last_ready = Some(now);
        }
    }

    pub(in crate::volume_manager) fn take_overflow(&mut self) -> bool {
        std::mem::take(&mut self.overflowed)
    }

    pub(in crate::volume_manager) fn promote_expired(&mut self, cooldowns: &mut HotDirCooldowns, now: Instant) {
        cooldowns.prune_expired(now);
        if self.cooled.is_empty() {
            return;
        }
        let expired: Vec<String> = self
            .cooled
            .keys()
            .filter(|k| cooldowns.cooldown_for_key(k, now).is_none())
            .cloned()
            .collect();
        for k in expired {
            if let Some((path, count)) = self.cooled.remove(&k) {
                if self.ready_keys.insert(k) {
                    self.ready_order.push_back(path);
                }
                self.ready_events = self.ready_events.saturating_add(count);
                self.first_ready.get_or_insert(now);
                self.last_ready = Some(now);
            }
        }
    }

    pub(in crate::volume_manager) fn is_due(&self, now: Instant) -> bool {
        if self.ready_order.is_empty() {
            return false;
        }
        self.last_ready
            .is_some_and(|t| now.saturating_duration_since(t) >= SHALLOW_DEBOUNCE)
            || self
                .first_ready
                .is_some_and(|t| now.saturating_duration_since(t) >= SHALLOW_MAX_WAIT)
    }

    pub(in crate::volume_manager) fn next_timeout(&self, cooldowns: &HotDirCooldowns, now: Instant) -> Option<Duration> {
        let mut best: Option<Duration> = None;
        if !self.ready_order.is_empty() {
            let rem_quiet = self
                .last_ready
                .map_or(SHALLOW_DEBOUNCE, |t| SHALLOW_DEBOUNCE.saturating_sub(now.saturating_duration_since(t)));
            let rem_max = self
                .first_ready
                .map_or(SHALLOW_MAX_WAIT, |t| SHALLOW_MAX_WAIT.saturating_sub(now.saturating_duration_since(t)));
            best = Some(rem_quiet.min(rem_max));
        }
        if !self.cooled.is_empty() {
            for k in self.cooled.keys() {
                if let Some(deadline) = cooldowns.cooldown_for_key(k, now) {
                    let rem = deadline.saturating_duration_since(now);
                    best = Some(best.map_or(rem, |prev| prev.min(rem)));
                } else {
                    best = Some(Duration::ZERO);
                    break;
                }
            }
        }
        best
    }

    pub(in crate::volume_manager) fn take_due(&mut self, now: Instant) -> (Vec<PathBuf>, usize) {
        if !self.is_due(now) {
            return (Vec::new(), 0);
        }
        self.first_ready = None;
        self.last_ready = None;
        self.ready_keys.clear();
        let dirs: Vec<PathBuf> = self.ready_order.drain(..).collect();
        let events = std::mem::take(&mut self.ready_events);
        (dirs, events)
    }

    pub(in crate::volume_manager) fn clear(&mut self) {
        self.ready_order.clear();
        self.ready_keys.clear();
        self.cooled.clear();
        self.first_ready = None;
        self.last_ready = None;
        self.ready_events = 0;
    }
}

fn dir_prefix_string(dir: &Path) -> String {
    let raw = dir.to_string_lossy();
    if raw == "/" {
        "/".to_string()
    } else {
        format!("{}/", raw.trim_end_matches('/'))
    }
}

fn lowercase_ext_for_file(name: &str, is_dir: bool) -> String {
    if is_dir {
        return String::new();
    }
    Path::new(name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn system_time_secs(res: std::io::Result<std::time::SystemTime>) -> u64 {
    res.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn file_entry_from_shallow(parent_prefix: &str, entry: &ShallowDirEntry) -> FileEntry {
    FileEntry {
        name: entry.name.clone(),
        path: format!("{parent_prefix}{}", entry.name),
        is_dir: entry.is_dir,
        size: if entry.is_dir { 0 } else { entry.size },
        modified: entry.modified,
        created_at: entry.created_at,
        extension: lowercase_ext_for_file(&entry.name, entry.is_dir),
    }
}

enum NetworkMetaError {
    NotFound,
    Transient,
}

fn file_entry_from_meta(path: &Path, meta: &std::fs::Metadata) -> Option<FileEntry> {
    let name_str = path.file_name()?.to_string_lossy().into_owned();
    let is_dir = meta.is_dir();
    Some(FileEntry {
        extension: lowercase_ext_for_file(&name_str, is_dir),
        name: name_str,
        path: path.to_string_lossy().into_owned(),
        is_dir,
        size: if is_dir { 0 } else { meta.len() },
        modified: system_time_secs(meta.modified()),
        created_at: system_time_secs(meta.created()),
    })
}

fn read_network_entry(
    path: &Path,
    is_mounted: &dyn Fn() -> bool,
) -> Result<FileEntry, NetworkMetaError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => file_entry_from_meta(path, &meta).ok_or(NetworkMetaError::Transient),
        Err(err) => {
            if err.kind() == std::io::ErrorKind::NotFound
                && !scanner::is_disconnect_error(&err, is_mounted)
                && is_mounted()
            {
                Err(NetworkMetaError::NotFound)
            } else {
                Err(NetworkMetaError::Transient)
            }
        }
    }
}

/// 对单个目录执行网络卷浅层差量对账：
/// 1. 仅比对当前目录下直接子项（磁盘 `list_dir_shallow` vs 索引 `direct_children`），不递归已有子目录；
/// 2. 仅发现全新普通子目录（或文件变为目录）时执行单线程串行子树扫描；
/// 3. 目录本身确认被删除且非卷挂载根时清除其子树，并向上回溯至多 1 层父目录以捕获远端目录改名。
#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn reconcile_shallow_dir_with_now(
    dir: &Path,
    allow_parent_hop: bool,
    scope: &VolumeStreamScope,
    store: &IndexStore,
    stop: &AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    cooldowns: &mut HotDirCooldowns,
    now: Instant,
) -> Result<(usize, usize, Option<PathBuf>), crate::compact_index::IndexError> {
    if stop.load(Ordering::Acquire) || !is_mounted() {
        return Ok((0, 0, None));
    }

    if !paths_equal_ci(dir, &scope.active_root) {
        if !scope.admits(dir) {
            return Ok((0, 0, None));
        }
        if scope
            .filter
            .evaluate_with_hidden(dir, true, scope.include_hidden)
            == ScopeDecision::IndexShallowContainer
        {
            return reconcile_shallow_container_dir(dir, allow_parent_hop, scope, store, is_mounted);
        }
    }

    let started = Instant::now();
    let disk_entries = match list_dir_shallow(dir, &scope.filter, stop, is_mounted) {
        ShallowDirResult::Entries(entries) => entries,
        ShallowDirResult::TransientError => return Ok((0, 0, None)),
        ShallowDirResult::NotFound => {
            if paths_equal_ci(dir, &scope.mount_root) || !is_mounted() {
                return Ok((0, 0, None));
            }
            let raw_dir_str = dir.to_string_lossy().into_owned();
            let dir_str = store
                .read()
                .resolve_dir_path_ci(&raw_dir_str)
                .unwrap_or(raw_dir_str);
            let (added, removed) = store
                .write()
                .apply_event_batch(&[], &[], &[dir_str], Vec::new())?;
            let parent_hop = if allow_parent_hop && !paths_equal_ci(dir, &scope.active_root) {
                dir.parent()
                    .filter(|p| path_starts_with_ci(p, &scope.active_root))
                    .map(Path::to_path_buf)
            } else {
                None
            };
            return Ok((added, removed, parent_hop));
        }
        ShallowDirResult::NotADir => {
            if paths_equal_ci(dir, &scope.mount_root) || !is_mounted() {
                return Ok((0, 0, None));
            }
            return reconcile_replaced_with_non_dir(dir, allow_parent_hop, scope, store, is_mounted);
        }
    };
    let elapsed = started.elapsed();
    cooldowns.record_observation(dir, disk_entries.len(), elapsed, now);

    let raw_dir_str = dir.to_string_lossy().into_owned();
    let (canonical_dir_str, indexed_children) = {
        let index = store.read();
        let canonical = index.resolve_dir_path_ci(&raw_dir_str).unwrap_or(raw_dir_str);
        let children = index.direct_children(&canonical);
        (canonical, children)
    };
    let indexed_map: HashMap<String, crate::compact_index::DirectChildSnapshot> = indexed_children
        .into_iter()
        .map(|c| (c.name.clone(), c))
        .collect();

    let canonical_dir_path = Path::new(&canonical_dir_str);
    let scan_dir_base = if canonical_dir_path != dir
        && std::fs::symlink_metadata(canonical_dir_path).is_ok()
    {
        canonical_dir_path
    } else {
        dir
    };
    let parent_prefix = dir_prefix_string(canonical_dir_path);
    let mut disk_names: HashSet<String> = HashSet::with_capacity(disk_entries.len());
    let mut creates: Vec<FileEntry> = Vec::new();
    let mut remove_roots: Vec<String> = Vec::new();

    for disk in &disk_entries {
        if stop.load(Ordering::Acquire) {
            return Ok((0, 0, None));
        }
        disk_names.insert(disk.name.clone());
        let child_path = format!("{parent_prefix}{}", disk.name);

        match indexed_map.get(&disk.name) {
            None => {
                if disk.is_dir && !disk.is_shallow_container && !disk.is_dataless {
                    match scan_subtree_serial(
                        &scan_dir_base.join(&disk.raw_name),
                        &scope.filter,
                        stop,
                        is_mounted,
                    ) {
                        Ok(subtree) => creates.extend(subtree),
                        Err(VolumeScanError::Disconnected(_)) | Err(VolumeScanError::Cancelled) => {
                            return Ok((0, 0, None));
                        }
                        Err(VolumeScanError::RootUnavailable(_))
                        | Err(VolumeScanError::IndexLimit(_)) => {}
                    }
                } else {
                    creates.push(file_entry_from_shallow(&parent_prefix, disk));
                }
            }
            Some(old) if old.is_dir != disk.is_dir => {
                remove_roots.push(child_path);
                if disk.is_dir && !disk.is_shallow_container && !disk.is_dataless {
                    match scan_subtree_serial(
                        &scan_dir_base.join(&disk.raw_name),
                        &scope.filter,
                        stop,
                        is_mounted,
                    ) {
                        Ok(subtree) => creates.extend(subtree),
                        Err(VolumeScanError::Disconnected(_)) | Err(VolumeScanError::Cancelled) => {
                            return Ok((0, 0, None));
                        }
                        Err(VolumeScanError::RootUnavailable(_))
                        | Err(VolumeScanError::IndexLimit(_)) => {}
                    }
                } else {
                    creates.push(file_entry_from_shallow(&parent_prefix, disk));
                }
            }
            Some(old) if !disk.is_dir => {
                if old.size != disk.size || old.modified != disk.modified {
                    creates.push(file_entry_from_shallow(&parent_prefix, disk));
                }
            }
            Some(old) => {
                // 已有子目录：仅当自身 mtime 变化时原地更新目录自身记录，绝不加入 remove_roots 也不递归子项。
                if old.modified != disk.modified {
                    creates.push(file_entry_from_shallow(&parent_prefix, disk));
                }
            }
        }
    }

    for name in indexed_map.keys() {
        if !disk_names.contains(name) {
            remove_roots.push(format!("{parent_prefix}{name}"));
        }
    }

    if creates.is_empty() && remove_roots.is_empty() {
        return Ok((0, 0, None));
    }
    if stop.load(Ordering::Acquire) || !is_mounted() {
        return Ok((0, 0, None));
    }

    let (added, removed) = store
        .write()
        .apply_event_batch(&[], &[], &remove_roots, creates)?;
    Ok((added, removed, None))
}

fn reconcile_shallow_container_dir(
    dir: &Path,
    allow_parent_hop: bool,
    scope: &VolumeStreamScope,
    store: &IndexStore,
    is_mounted: &dyn Fn() -> bool,
) -> Result<(usize, usize, Option<PathBuf>), crate::compact_index::IndexError> {
    let raw_dir_str = dir.to_string_lossy().into_owned();
    let remove_str = store
        .read()
        .resolve_dir_path_ci(&raw_dir_str)
        .unwrap_or(raw_dir_str);
    match read_network_entry(dir, is_mounted) {
        Ok(entry) => {
            let (added, removed) =
                store
                    .write()
                    .apply_event_batch(&[], &[], &[remove_str], vec![entry])?;
            Ok((added, removed, None))
        }
        Err(NetworkMetaError::NotFound) if !paths_equal_ci(dir, &scope.mount_root) => {
            let (added, removed) =
                store
                    .write()
                    .apply_event_batch(&[], &[], &[remove_str], Vec::new())?;
            let parent_hop = if allow_parent_hop && !paths_equal_ci(dir, &scope.active_root) {
                dir.parent()
                    .filter(|p| path_starts_with_ci(p, &scope.active_root))
                    .map(Path::to_path_buf)
            } else {
                None
            };
            Ok((added, removed, parent_hop))
        }
        _ => Ok((0, 0, None)),
    }
}

fn reconcile_replaced_with_non_dir(
    dir: &Path,
    allow_parent_hop: bool,
    scope: &VolumeStreamScope,
    store: &IndexStore,
    is_mounted: &dyn Fn() -> bool,
) -> Result<(usize, usize, Option<PathBuf>), crate::compact_index::IndexError> {
    let raw_dir_str = dir.to_string_lossy().into_owned();
    let remove_str = store
        .read()
        .resolve_dir_path_ci(&raw_dir_str)
        .unwrap_or(raw_dir_str);
    match read_network_entry(dir, is_mounted) {
        Ok(entry) => {
            let creates = match scope.filter.evaluate_with_hidden(
                dir,
                entry.is_dir,
                scope.include_hidden,
            ) {
                ScopeDecision::HardDrop => Vec::new(),
                ScopeDecision::IndexShallowContainer | ScopeDecision::IndexNormally => vec![entry],
            };
            let (added, removed) = store
                .write()
                .apply_event_batch(&[], &[], &[remove_str], creates)?;
            Ok((added, removed, None))
        }
        Err(NetworkMetaError::NotFound) => {
            let (added, removed) = store
                .write()
                .apply_event_batch(&[], &[], &[remove_str], Vec::new())?;
            let parent_hop = if allow_parent_hop && !paths_equal_ci(dir, &scope.active_root) {
                dir.parent()
                    .filter(|p| path_starts_with_ci(p, &scope.active_root))
                    .map(Path::to_path_buf)
            } else {
                None
            };
            Ok((added, removed, parent_hop))
        }
        Err(NetworkMetaError::Transient) => Ok((0, 0, None)),
    }
}

/// 返回 `(added, removed, deferred_parent)`：
/// 若向上回溯 1 层的父目录正处于冷却期，不直接丢弃，而是交回流队列进入 `cooled` 并在冷却结束时补刷。
#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn reconcile_shallow_dir_with_hop(
    dir: &Path,
    scope: &VolumeStreamScope,
    store: &IndexStore,
    stop: &AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    cooldowns: &mut HotDirCooldowns,
    now: Instant,
) -> Result<(usize, usize, Option<PathBuf>), crate::compact_index::IndexError> {
    let (mut added, mut removed, parent_hop) =
        reconcile_shallow_dir_with_now(dir, true, scope, store, stop, is_mounted, cooldowns, now)?;
    let mut deferred_parent = None;
    if let Some(parent) = parent_hop {
        if cooldowns.is_active(&parent, now) {
            deferred_parent = Some(parent);
        } else {
            let (p_added, p_removed, _) = reconcile_shallow_dir_with_now(
                &parent,
                false,
                scope,
                store,
                stop,
                is_mounted,
                cooldowns,
                now,
            )?;
            added += p_added;
            removed += p_removed;
        }
    }
    Ok((added, removed, deferred_parent))
}

fn pair_network_dir_renames(changes: &HashMap<PathBuf, Change>) -> Vec<(PathBuf, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let mut groups: HashMap<u64, Vec<&PathBuf>> = HashMap::new();
    for (path, change) in changes {
        if let (true, Some(inode)) = (change.flags & fsevents::ITEM_RENAMED != 0, change.inode) {
            groups.entry(inode).or_default().push(path);
        }
    }
    let mut pairs = Vec::new();
    for (inode, paths) in groups {
        let (new, old): (Vec<&PathBuf>, Vec<&PathBuf>) = paths.into_iter().partition(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && meta.ino() == inode)
        });
        if let ([new], [old]) = (new.as_slice(), old.as_slice()) {
            pairs.push(((*old).clone(), (*new).clone()));
        }
    }
    pairs
}

/// 网络卷精确文件级事件批次应用：
/// - 仅在挂载正常且明确确认 `NotFound` 时删除条目，任何断连/超时等瞬态错误绝不误删；
/// - 仅发现新建/移入目录时使用单线程串行 `scan_subtree_serial` 补全内容，不拉起多线程并发遍历。
pub(in crate::volume_manager) fn apply_network_file_changes(
    mut changes: HashMap<PathBuf, Change>,
    scope: &VolumeStreamScope,
    store: &IndexStore,
    stop: &AtomicBool,
    is_mounted: &dyn Fn() -> bool,
) -> Result<(usize, usize), crate::compact_index::IndexError> {
    if changes.is_empty() || stop.load(Ordering::Acquire) || !is_mounted() {
        return Ok((0, 0));
    }

    // 先在无锁状态下执行 `symlink_metadata` 识别重命名配对，避免慢速 NAS I/O 持着索引读锁阻塞写入/查询
    let candidate_pairs = pair_network_dir_renames(&changes);
    let pairs: Vec<(PathBuf, PathBuf)> = if candidate_pairs.is_empty() {
        Vec::new()
    } else {
        let index = store.read();
        candidate_pairs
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

    let renames: Vec<(String, String)> = pairs
        .into_iter()
        .map(|(old, new)| {
            (
                old.to_string_lossy().into_owned(),
                new.to_string_lossy().into_owned(),
            )
        })
        .collect();

    let mut excluded_renames = Vec::new();
    let mut remove_roots = Vec::new();
    let mut creates = Vec::new();

    for (_, new) in &renames {
        let new_path = Path::new(new);
        let new_is_dir = std::fs::symlink_metadata(new_path)
            .map(|m| m.is_dir())
            .unwrap_or(true);
        match scope
            .filter
            .evaluate_with_hidden(new_path, new_is_dir, scope.include_hidden)
        {
            ScopeDecision::HardDrop => excluded_renames.push(new.clone()),
            ScopeDecision::IndexShallowContainer => {
                if let Ok(entry) = read_network_entry(new_path, is_mounted) {
                    remove_roots.push(new.clone());
                    creates.push(entry);
                } else {
                    excluded_renames.push(new.clone());
                }
            }
            ScopeDecision::IndexNormally => {}
        }
    }

    let mut dir_scans: HashSet<PathBuf> = HashSet::new();
    let mut existing_candidates: Vec<(PathBuf, std::fs::Metadata, u32)> = Vec::new();

    for (path, change) in changes {
        if stop.load(Ordering::Acquire) || !is_mounted() {
            return Ok((0, 0));
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.is_dir()
                    && (change.flags & (fsevents::ITEM_CREATED | fsevents::ITEM_RENAMED)) != 0
                {
                    dir_scans.insert(path);
                } else {
                    existing_candidates.push((path, meta, change.flags));
                }
            }
            Err(err) => {
                if err.kind() == std::io::ErrorKind::NotFound
                    && !scanner::is_disconnect_error(&err, is_mounted)
                    && is_mounted()
                {
                    remove_roots.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }

    let covered_by_dir_scan = |p: &Path| p.ancestors().skip(1).any(|a| dir_scans.contains(a));

    for dir in &dir_scans {
        if covered_by_dir_scan(dir) {
            continue;
        }
        if stop.load(Ordering::Acquire) || !is_mounted() {
            return Ok((0, 0));
        }
        match scope
            .filter
            .evaluate_with_hidden(dir, true, scope.include_hidden)
        {
            ScopeDecision::HardDrop => {}
            ScopeDecision::IndexShallowContainer => {
                if let Ok(entry) = read_network_entry(dir, is_mounted) {
                    remove_roots.push(dir.to_string_lossy().into_owned());
                    creates.push(entry);
                }
            }
            ScopeDecision::IndexNormally => {
                match scan_subtree_serial(dir, &scope.filter, stop, is_mounted) {
                    Ok(subtree) => {
                        remove_roots.push(dir.to_string_lossy().into_owned());
                        creates.extend(subtree);
                    }
                    Err(VolumeScanError::Disconnected(_)) | Err(VolumeScanError::Cancelled) => {
                        return Ok((0, 0));
                    }
                    Err(VolumeScanError::RootUnavailable(_))
                    | Err(VolumeScanError::IndexLimit(_)) => {}
                }
            }
        }
    }

    for (path, meta, _) in existing_candidates {
        if covered_by_dir_scan(&path) {
            continue;
        }
        let is_dir = meta.is_dir();
        match scope
            .filter
            .evaluate_with_hidden(&path, is_dir, scope.include_hidden)
        {
            ScopeDecision::HardDrop => {}
            ScopeDecision::IndexShallowContainer => {
                if let Some(entry) = file_entry_from_meta(&path, &meta) {
                    remove_roots.push(path.to_string_lossy().into_owned());
                    creates.push(entry);
                }
            }
            ScopeDecision::IndexNormally => {
                if let Some(entry) = file_entry_from_meta(&path, &meta) {
                    creates.push(entry);
                }
            }
        }
    }

    if renames.is_empty()
        && excluded_renames.is_empty()
        && remove_roots.is_empty()
        && creates.is_empty()
    {
        return Ok((0, 0));
    }
    if stop.load(Ordering::Acquire) || !is_mounted() {
        return Ok((0, 0));
    }

    store
        .write()
        .apply_event_batch(&renames, &excluded_renames, &remove_roots, creates)
}

pub(in crate::volume_manager) struct NetworkStreamTask {
    pub(in crate::volume_manager) target: VolumeStreamTarget,
    pub(in crate::volume_manager) scope: VolumeStreamScope,
    pub(in crate::volume_manager) store: IndexStore,
    pub(in crate::volume_manager) initial_dirty_dirs: Vec<PathBuf>,
    pub(in crate::volume_manager) initial_overflowed: bool,
    pub(in crate::volume_manager) gap_quiet: Duration,
}

fn release_stream_and_mark_unavailable(
    stream_slot: &Arc<Mutex<Option<fsevents::Stream>>>,
    stop: &AtomicBool,
    target: &VolumeStreamTarget,
) {
    let dangling = stream_slot.lock().take();
    drop(dangling);
    if !stop.load(Ordering::Acquire) {
        target.stream_unavailable();
    }
}

pub(in crate::volume_manager) fn run_network_stream_loop<R, M>(
    mut rx: mpsc::Receiver<Vec<fsevents::Event>>,
    stream_slot: Arc<Mutex<Option<fsevents::Stream>>>,
    stop: Arc<AtomicBool>,
    task: NetworkStreamTask,
    is_mounted: M,
    mut reopen_stream: R,
) where
    R: FnMut() -> Option<(fsevents::Stream, mpsc::Receiver<Vec<fsevents::Event>>)>,
    M: Fn() -> bool,
{
    let NetworkStreamTask {
        target,
        scope,
        store,
        initial_dirty_dirs,
        initial_overflowed,
        gap_quiet,
    } = task;
    let mut batch = EventBatcher::for_network();
    let mut shallow = ShallowDirQueue::default();
    let mut cooldowns = HotDirCooldowns::default();
    let mut gap_reopen_at: Option<Instant> = None;

    if !initial_dirty_dirs.is_empty() && !stop.load(Ordering::Acquire) {
        let mut init_added = 0usize;
        let mut init_removed = 0usize;
        for dir in initial_dirty_dirs {
            if stop.load(Ordering::Acquire) || !is_mounted() {
                break;
            }
            match reconcile_shallow_dir_with_hop(
                &dir,
                &scope,
                &store,
                &stop,
                &is_mounted,
                &mut cooldowns,
                Instant::now(),
            ) {
                Ok((a, r, deferred_parent)) => {
                    init_added += a;
                    init_removed += r;
                    if let Some(parent) = deferred_parent {
                        shallow.push(parent, &cooldowns, Instant::now());
                    }
                }
                Err(_) => {
                    release_stream_and_mark_unavailable(&stream_slot, &stop, &target);
                    return;
                }
            }
        }
        if init_added + init_removed > 0 && !stop.load(Ordering::Acquire) && is_mounted() {
            target.record_network_applied(0, true, false);
        }
    }
    if initial_overflowed && !stop.load(Ordering::Acquire) {
        target.network_stream_gap();
    }

    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if gap_reopen_at.is_some_and(|at| now >= at) {
            gap_reopen_at = None;
            let Some((new_stream, new_rx)) = reopen_stream() else {
                release_stream_and_mark_unavailable(&stream_slot, &stop, &target);
                break;
            };
            let old_stream = {
                let mut slot_guard = stream_slot.lock();
                if stop.load(Ordering::Acquire) {
                    drop(new_stream);
                    break;
                }
                slot_guard.replace(new_stream)
            };
            drop(old_stream);
            rx = new_rx;
            batch.clear();
            shallow.clear();
            target.network_stream_gap();
            continue;
        }

        if gap_reopen_at.is_none() {
            shallow.promote_expired(&mut cooldowns, now);
        }

        let timeout = if let Some(at) = gap_reopen_at {
            at.saturating_duration_since(now).max(Duration::from_millis(5))
        } else {
            let batch_t = batch.remaining_debounce_timeout();
            match shallow.next_timeout(&cooldowns, now) {
                Some(t) => batch_t.min(t),
                None => batch_t,
            }
        };

        let quiet = match rx.recv_timeout(timeout) {
            Ok(events) => {
                let recv_now = Instant::now();
                for ev in events {
                    let action = classify_network_event(&ev, &scope);
                    match action {
                        NetworkEventAction::Ignore => {}
                        NetworkEventAction::StreamGap => {
                            if gap_reopen_at.is_none() {
                                gap_reopen_at = Some(recv_now + gap_quiet);
                                batch.clear();
                                shallow.clear();
                            }
                        }
                        NetworkEventAction::ShallowDir(dir) if gap_reopen_at.is_none() => {
                            shallow.push(dir, &cooldowns, recv_now);
                            if shallow.take_overflow() {
                                gap_reopen_at = Some(recv_now + gap_quiet);
                                batch.clear();
                            }
                        }
                        NetworkEventAction::FileChange { path, flags, inode }
                            if gap_reopen_at.is_none() =>
                        {
                            batch.enqueue(path, flags, inode);
                        }
                        _ => {}
                    }
                }
                false
            }
            Err(mpsc::RecvTimeoutError::Timeout) => true,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if stop.load(Ordering::Acquire) || gap_reopen_at.is_some() {
            continue;
        }

        let flush_now = Instant::now();
        shallow.promote_expired(&mut cooldowns, flush_now);

        let mut total_events = 0usize;
        let mut total_added = 0usize;
        let mut total_removed = 0usize;
        let batch_quiet = quiet && batch.is_quiet_elapsed();

        if !batch.is_empty() && batch.is_due(batch_quiet) {
            let (drained, file_events) = batch.take_due(batch_quiet);
            if !drained.is_empty() {
                total_events += file_events;
                match apply_network_file_changes(drained, &scope, &store, &stop, &is_mounted) {
                    Ok((added, removed)) => {
                        total_added += added;
                        total_removed += removed;
                    }
                    Err(_) => {
                        release_stream_and_mark_unavailable(&stream_slot, &stop, &target);
                        break;
                    }
                }
            }
        }

        if shallow.is_due(flush_now) && !stop.load(Ordering::Acquire) && is_mounted() {
            let (dirs, shallow_events) = shallow.take_due(flush_now);
            total_events += shallow_events;
            for dir in dirs {
                if stop.load(Ordering::Acquire) || !is_mounted() {
                    break;
                }
                match reconcile_shallow_dir_with_hop(
                    &dir,
                    &scope,
                    &store,
                    &stop,
                    &is_mounted,
                    &mut cooldowns,
                    Instant::now(),
                ) {
                    Ok((added, removed, deferred_parent)) => {
                        total_added += added;
                        total_removed += removed;
                        if let Some(parent) = deferred_parent {
                            shallow.push(parent, &cooldowns, Instant::now());
                        }
                    }
                    Err(_) => {
                        release_stream_and_mark_unavailable(&stream_slot, &stop, &target);
                        return;
                    }
                }
            }
        }

        if (total_events > 0 || total_added + total_removed > 0)
            && !stop.load(Ordering::Acquire)
            && is_mounted()
        {
            target.record_network_applied(
                total_events,
                total_added + total_removed > 0,
                total_events > 0,
            );
        }
    }
}

pub(in crate::volume_manager) fn attach_network_stream_for_job(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Arc<Mutex<()>>,
    queue: &Arc<WorkerQueue>,
    fast_mount_lister: &Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    volumes_dir: &Path,
    mut job: AttachStreamJob,
) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }

    let is_subpath = !job.subpath.is_empty();
    let (stream, rx, initial_dirty_dirs, initial_overflowed) = match job.network_capture.take() {
        Some(capture) => (
            capture.stream,
            capture.rx,
            capture.dirty_dirs,
            capture.overflowed,
        ),
        None => {
            let (tx, rx) = mpsc::channel();
            let Some(stream) = fsevents::watch_network(&job.active_path, is_subpath, tx) else {
                complete(
                    inner,
                    manifest_save_lock,
                    volumes_dir,
                    queue,
                    WorkerEvent::StreamUnavailable {
                        volume_id: job.volume_id.clone(),
                        generation: job.generation,
                        journal_uuid: None,
                        persist_manifest: false,
                    },
                );
                return;
            };
            (stream, rx, Vec::new(), false)
        }
    };

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let stream_slot = Arc::new(Mutex::new(Some(stream)));
    let stream_slot_loop = Arc::clone(&stream_slot);
    let weak_inner = Arc::downgrade(inner);
    let weak_queue = Arc::downgrade(queue);
    let manifest_lock_loop = Arc::clone(manifest_save_lock);
    let volumes_dir_loop = volumes_dir.to_path_buf();
    let volume_id = job.volume_id.clone();
    let generation = job.generation;
    let active_root = job.active_path.clone();
    let mount_root = job.mount_root.clone();
    let reopen_active_path = job.active_path.clone();
    let mounted_check_root = job.active_path.clone();
    let lister = Arc::clone(fast_mount_lister);
    let filter = CompiledFilter::for_volume_snapshot(&job.target_snapshot, &job.active_path);
    let include_hidden = job.target_snapshot.include_hidden;
    let store = job.store.clone();

    let thread = std::thread::Builder::new()
        .name(format!("vol-netfs-{}", &volume_id[..volume_id.len().min(8)]))
        .spawn(move || {
            let is_mounted = move || {
                let mounts = (lister)();
                mounts.iter().any(|m| {
                    !crate::volumes::is_system_mount_point(&m.mount_point)
                        && path_starts_with_ci(&mounted_check_root, Path::new(&m.mount_point))
                })
            };
            run_network_stream_loop(
                rx,
                stream_slot_loop,
                stop_flag,
                NetworkStreamTask {
                    target: VolumeStreamTarget {
                        inner: weak_inner,
                        queue: weak_queue,
                        manifest_save_lock: manifest_lock_loop,
                        volumes_dir: volumes_dir_loop,
                        volume_id,
                        generation,
                    },
                    scope: VolumeStreamScope {
                        mount_root,
                        active_root,
                        filter,
                        include_hidden,
                    },
                    store,
                    initial_dirty_dirs,
                    initial_overflowed,
                    gap_quiet: VOLUME_GAP_QUIET,
                },
                is_mounted,
                move || {
                    let (new_tx, new_rx) = mpsc::channel();
                    let new_stream =
                        fsevents::watch_network(&reopen_active_path, is_subpath, new_tx)?;
                    Some((new_stream, new_rx))
                },
            );
        })
        .ok();

    let handle = VolumeStreamHandle {
        stream: stream_slot,
        stop,
        thread,
    };
    let attached = StreamAttached {
        volume_id: job.volume_id,
        generation: job.generation,
        journal_uuid: None,
        persist_manifest: false,
        target_snapshot: job.target_snapshot,
        handle,
    };
    complete(
        inner,
        manifest_save_lock,
        volumes_dir,
        queue,
        WorkerEvent::StreamAttached(Box::new(attached)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compact_index::DirectChildSnapshot;

    fn test_scope(mount_root: &Path, active_root: &Path) -> VolumeStreamScope {
        let mut cfg = AppConfig::default();
        cfg.index.include_hidden = false;
        VolumeStreamScope {
            mount_root: mount_root.to_path_buf(),
            active_root: active_root.to_path_buf(),
            filter: CompiledFilter::for_volume(&cfg, active_root),
            include_hidden: false,
        }
    }

    fn make_entry(path: &Path, is_dir: bool, size: u64, modified: u64) -> FileEntry {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        FileEntry {
            extension: lowercase_ext_for_file(&name, is_dir),
            name,
            path: path.to_string_lossy().into_owned(),
            is_dir,
            size,
            modified,
            created_at: 10,
        }
    }

    #[test]
    fn classify_network_event_handles_smb_remote_flags_and_signals() {
        let mount = Path::new("/Volumes/Home1");
        let active = Path::new("/Volumes/Home1/Music");
        let scope = test_scope(mount, active);
        let mk = |path: &str, flags: u32, inode: Option<u64>| fsevents::Event {
            path: PathBuf::from(path),
            flags,
            id: 1,
            inode,
        };

        assert_eq!(
            classify_network_event(&mk("/Volumes/Home1/Music", fsevents::HISTORY_DONE, None), &scope),
            NetworkEventAction::Ignore
        );
        assert_eq!(
            classify_network_event(&mk("/Volumes/Home1/Music", fsevents::MOUNT_CHANGED, None), &scope),
            NetworkEventAction::Ignore
        );
        for sig in [fsevents::IDS_WRAPPED, fsevents::KERNEL_DROPPED, fsevents::USER_DROPPED] {
            assert_eq!(
                classify_network_event(&mk("/Volumes/Home1/Music/A", sig, None), &scope),
                NetworkEventAction::StreamGap
            );
        }

        // Empirical SMB remote dir notify masks: 0x20401, 0x20501 (+ItemCreated), 0x21001 (+ItemModified), 0x21401
        let smb_masks = [
            fsevents::MUST_SCAN_SUBDIRS | fsevents::ITEM_INODE_META_MOD | fsevents::ITEM_IS_DIR,
            fsevents::MUST_SCAN_SUBDIRS
                | fsevents::ITEM_INODE_META_MOD
                | fsevents::ITEM_CREATED
                | fsevents::ITEM_IS_DIR,
            fsevents::MUST_SCAN_SUBDIRS | fsevents::ITEM_MODIFIED | fsevents::ITEM_IS_DIR,
            fsevents::MUST_SCAN_SUBDIRS
                | fsevents::ITEM_MODIFIED
                | fsevents::ITEM_INODE_META_MOD
                | fsevents::ITEM_IS_DIR,
        ];
        for mask in smb_masks {
            assert_eq!(
                classify_network_event(&mk("/Volumes/Home1/Music/Albums", mask, Some(42)), &scope),
                NetworkEventAction::ShallowDir(PathBuf::from("/Volumes/Home1/Music/Albums")),
                "mask {mask:#x} must route to ShallowDir even with ItemCreated/inode"
            );
        }

        // Ancestor MUST_SCAN_SUBDIRS folds down to active_root
        assert_eq!(
            classify_network_event(
                &mk("/Volumes/Home1", fsevents::MUST_SCAN_SUBDIRS | fsevents::ITEM_IS_DIR, None),
                &scope
            ),
            NetworkEventAction::ShallowDir(active.to_path_buf())
        );

        // Precise file change
        assert_eq!(
            classify_network_event(
                &mk("/Volumes/Home1/Music/song.flac", fsevents::ITEM_CREATED, Some(77)),
                &scope
            ),
            NetworkEventAction::FileChange {
                path: PathBuf::from("/Volumes/Home1/Music/song.flac"),
                flags: fsevents::ITEM_CREATED,
                inode: Some(77),
            }
        );

        // Excluded hidden/noise paths ignored
        assert_eq!(
            classify_network_event(
                &mk("/Volumes/Home1/Music/.DS_Store", fsevents::ITEM_CREATED, None),
                &scope
            ),
            NetworkEventAction::Ignore
        );
        assert_eq!(
            classify_network_event(
                &mk("/Volumes/Home1/Music/node_modules", fsevents::MUST_SCAN_SUBDIRS, None),
                &scope
            ),
            NetworkEventAction::Ignore
        );

        // Subpath active_root removal routes to ShallowDir; whole-mount root non-MustScan ignores
        assert_eq!(
            classify_network_event(
                &mk("/Volumes/Home1/Music", fsevents::ITEM_REMOVED, None),
                &scope
            ),
            NetworkEventAction::ShallowDir(active.to_path_buf())
        );
        let full_scope = test_scope(mount, mount);
        assert_eq!(
            classify_network_event(&mk("/Volumes/Home1", fsevents::ITEM_REMOVED, None), &full_scope),
            NetworkEventAction::Ignore
        );
    }

    #[test]
    fn shallow_diff_reconciles_adds_mods_subdirs_flips_deletes_and_renames_safely() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mount = tmp.path().canonicalize().unwrap();
        let target = mount.join("DirA");
        let existing_sub = target.join("ExistingSub");
        std::fs::create_dir_all(&existing_sub).unwrap();
        std::fs::write(target.join("unchanged.txt"), "same").unwrap();
        std::fs::write(target.join("mod.txt"), "v1").unwrap();
        std::fs::write(target.join("deleted.txt"), "gone").unwrap();
        std::fs::write(target.join("flipped"), "was_file").unwrap();
        std::fs::write(existing_sub.join("preserve_me.txt"), "keep").unwrap();

        let scope = test_scope(&mount, &mount);
        let cancel = AtomicBool::new(false);
        let initial_compact = scanner::scan_volume_compact_atomic(
            &mount,
            &scope.filter,
            &Arc::new(AtomicBool::new(false)),
            &|| true,
            &mut |_| {},
        )
        .unwrap();
        let store = IndexStore::new();
        store.replace_compact(initial_compact);

        let unchg_snap = store
            .read()
            .direct_children(&target.to_string_lossy())
            .into_iter()
            .find(|c| c.name == "unchanged.txt")
            .unwrap();
        let sub_before_mod = store
            .read()
            .direct_children(&target.to_string_lossy())
            .into_iter()
            .find(|c| c.name == "ExistingSub")
            .unwrap()
            .modified;

        // Apply on-disk changes:
        // 1. new file, 2. modified file, 3. deleted file, 4. file -> dir with child,
        // 5. new nested dir, 6. existing_sub mtime bumps (added untracked file OR just touch mtime; wait — touch only existing_sub's mtime!)
        std::fs::write(target.join("added.txt"), "brandnew").unwrap();
        std::fs::write(target.join("mod.txt"), "v2-longer").unwrap();
        // Force mod.txt modified timestamp to differ even if written within same second
        let mod_new_time = std::time::SystemTime::now() + Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(target.join("mod.txt"))
            .unwrap()
            .set_modified(mod_new_time)
            .unwrap();
        std::fs::remove_file(target.join("deleted.txt")).unwrap();
        std::fs::remove_file(target.join("flipped")).unwrap();
        std::fs::create_dir_all(target.join("flipped")).unwrap();
        std::fs::write(target.join("flipped/inside_flipped.txt"), "flipped_child").unwrap();
        std::fs::create_dir_all(target.join("NewSub/Deep")).unwrap();
        std::fs::write(target.join("NewSub/Deep/leaf.txt"), "leaf").unwrap();
        // Bump ExistingSub mtime without touching preserve_me.txt, then verify shallow diff updates ExistingSub metadata ONLY without wiping preserve_me.txt or recursing
        let existing_sub_file = std::fs::File::open(&existing_sub).unwrap();
        let _ = existing_sub_file.set_modified(mod_new_time);

        // First test transient error safety when is_mounted() == false: ZERO deletions
        let mut cooldowns = HotDirCooldowns::default();
        let (a0, r0, def0) = reconcile_shallow_dir_with_hop(
            &target,
            &scope,
            &store,
            &cancel,
            &|| false,
            &mut cooldowns,
            Instant::now(),
        )
        .unwrap();
        assert_eq!((a0, r0, def0), (0, 0, None));
        assert!(store
            .read()
            .direct_children(&target.to_string_lossy())
            .iter()
            .any(|c| c.name == "deleted.txt"));

        // Now run live shallow reconcile
        let (added, removed, def1) = reconcile_shallow_dir_with_hop(
            &target,
            &scope,
            &store,
            &cancel,
            &|| true,
            &mut cooldowns,
            Instant::now(),
        )
        .unwrap();
        assert!(def1.is_none());
        assert!(added > 0 && removed >= 2, "added={added} removed={removed}");

        let target_children = store.read().direct_children(&target.to_string_lossy());
        let names: HashSet<&str> = target_children.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains("added.txt"));
        assert!(names.contains("mod.txt"));
        assert!(names.contains("unchanged.txt"));
        assert!(names.contains("flipped"));
        assert!(names.contains("NewSub"));
        assert!(names.contains("ExistingSub"));
        assert!(!names.contains("deleted.txt"));

        let mod_entry = target_children.iter().find(|c| c.name == "mod.txt").unwrap();
        assert_eq!(mod_entry.size, 9);
        assert_eq!(
            target_children.iter().find(|c| c.name == "unchanged.txt").unwrap(),
            &unchg_snap
        );
        let flipped_entry = target_children.iter().find(|c| c.name == "flipped").unwrap();
        assert!(flipped_entry.is_dir);
        assert_eq!(
            store.read().direct_children(&target.join("flipped").to_string_lossy()),
            vec![DirectChildSnapshot {
                name: "inside_flipped.txt".into(),
                is_dir: false,
                size: 13,
                modified: store.read().direct_children(&target.join("flipped").to_string_lossy())[0].modified,
            }]
        );
        assert_eq!(
            store.read().direct_children(&target.join("NewSub/Deep").to_string_lossy()).len(),
            1
        );
        // ExistingSub children MUST remain untouched!
        assert_eq!(
            store
                .read()
                .direct_children(&existing_sub.to_string_lossy())
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>(),
            vec!["preserve_me.txt".to_string()]
        );
        let sub_after_mod = store
            .read()
            .direct_children(&target.to_string_lossy())
            .into_iter()
            .find(|c| c.name == "ExistingSub")
            .unwrap()
            .modified;
        assert!(sub_after_mod >= sub_before_mod);

        // Remote dir rename via NotFound + 1-hop parent refresh:
        // Rename target DirA -> DirB on disk, notify DirA -> removes DirA subtree & discovers DirB!
        let renamed_target = mount.join("DirB");
        std::fs::rename(&target, &renamed_target).unwrap();
        let (_a2, r2, _) = reconcile_shallow_dir_with_hop(
            &target,
            &scope,
            &store,
            &cancel,
            &|| true,
            &mut cooldowns,
            Instant::now(),
        )
        .unwrap();
        assert!(r2 > 0);
        assert!(store.read().direct_children(&target.to_string_lossy()).is_empty());
        let mount_children: HashSet<String> = store
            .read()
            .direct_children(&mount.to_string_lossy())
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert!(!mount_children.contains("DirA"));
        assert!(mount_children.contains("DirB"));
        assert!(store
            .read()
            .direct_children(&renamed_target.join("NewSub/Deep").to_string_lossy())
            .iter()
            .any(|c| c.name == "leaf.txt"));

        // Mount root NotFound safety: never wipe whole mount root even if mount point vanishes briefly
        let missing_mount_scope = test_scope(Path::new("/nonexistent_mount_root_xyz"), Path::new("/nonexistent_mount_root_xyz"));
        let store_guard_count = store.len();
        let (am, rm, _) = reconcile_shallow_dir_with_hop(
            Path::new("/nonexistent_mount_root_xyz"),
            &missing_mount_scope,
            &store,
            &cancel,
            &|| true,
            &mut cooldowns,
            Instant::now(),
        )
        .unwrap();
        assert_eq!((am, rm), (0, 0));
        assert_eq!(store.len(), store_guard_count);
    }

    #[test]
    fn hot_dir_cooldown_defers_and_coalesces_events_until_expired() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let big = root.join("Big");
        std::fs::create_dir_all(&big).unwrap();
        for i in 0..=HOT_DIR_ENTRY_THRESHOLD {
            std::fs::File::create(big.join(format!("f_{i:04}.txt"))).unwrap();
        }

        let scope = test_scope(&root, &root);
        let cancel = AtomicBool::new(false);
        let store = IndexStore::new();
        let mut cooldowns = HotDirCooldowns::default();
        let t0 = Instant::now();

        let (added, _, _) = reconcile_shallow_dir_with_hop(
            &big,
            &scope,
            &store,
            &cancel,
            &|| true,
            &mut cooldowns,
            t0,
        )
        .unwrap();
        assert_eq!(added, HOT_DIR_ENTRY_THRESHOLD + 1);
        assert!(cooldowns.is_active(&big, t0 + Duration::from_secs(1)));

        let mut queue = ShallowDirQueue::default();
        queue.push(big.clone(), &cooldowns, t0 + Duration::from_secs(1));
        queue.push(big.clone(), &cooldowns, t0 + Duration::from_secs(2));
        assert!(!queue.is_due(t0 + Duration::from_secs(3)));

        let t_expired = t0 + HOT_DIR_COOLDOWN_MAX + Duration::from_secs(1);
        queue.promote_expired(&mut cooldowns, t_expired);
        assert!(queue.is_due(t_expired + SHALLOW_DEBOUNCE));
        let (due_dirs, due_events) = queue.take_due(t_expired + SHALLOW_DEBOUNCE);
        assert_eq!(due_dirs, vec![big]);
        assert_eq!(due_events, 2);
    }

    #[test]
    fn apply_network_file_changes_skips_unmounted_deletes_and_scans_new_dirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let keep = root.join("keep.txt");
        let new_dir = root.join("FreshDir");
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(&keep, "hello").unwrap();
        std::fs::write(new_dir.join("inside.txt"), "world").unwrap();

        let store = IndexStore::new();
        store.replace_compact(
            CompactIndex::from_entries(vec![make_entry(&keep, false, 5, 100)]).unwrap(),
        );
        let scope = test_scope(&root, &root);
        let stop = AtomicBool::new(false);

        let missing = root.join("keep.txt");
        std::fs::remove_file(&missing).unwrap();

        // When unmounted, missing path does not remove cached entry
        let mut unmounted_changes = HashMap::new();
        unmounted_changes.insert(
            missing.clone(),
            Change {
                flags: fsevents::ITEM_REMOVED,
                inode: None,
            },
        );
        let (a0, r0) =
            apply_network_file_changes(unmounted_changes, &scope, &store, &stop, &|| false)
                .unwrap();
        assert_eq!((a0, r0), (0, 0));
        assert_eq!(store.len(), 1);

        // When mounted: missing file removed, new dir serially scanned
        let mut live_changes = HashMap::new();
        live_changes.insert(
            missing,
            Change {
                flags: fsevents::ITEM_REMOVED,
                inode: None,
            },
        );
        live_changes.insert(
            new_dir.clone(),
            Change {
                flags: fsevents::ITEM_CREATED,
                inode: None,
            },
        );
        let (a1, r1) =
            apply_network_file_changes(live_changes, &scope, &store, &stop, &|| true).unwrap();
        assert_eq!(a1, 2);
        assert_eq!(r1, 1);
        let dir_children = store.read().direct_children(&new_dir.to_string_lossy());
        assert_eq!(dir_children.len(), 1);
        assert_eq!(dir_children[0].name, "inside.txt");
    }

    #[test]
    fn shallow_dir_queue_preserves_cooled_event_counts_when_draining_ready_dirs() {
        let mut cooldowns = HotDirCooldowns::default();
        let t0 = Instant::now();
        let hot = PathBuf::from("/Volumes/NAS/Hot");
        let warm = PathBuf::from("/Volumes/NAS/Warm");
        cooldowns.insert_deadline(&hot, t0 + Duration::from_secs(10), t0);

        let mut queue = ShallowDirQueue::default();
        queue.push(hot.clone(), &cooldowns, t0);
        queue.push(hot.clone(), &cooldowns, t0 + Duration::from_millis(50));
        queue.push(warm.clone(), &cooldowns, t0 + Duration::from_millis(100));

        let (ready_dirs, ready_events) =
            queue.take_due(t0 + Duration::from_millis(100) + SHALLOW_DEBOUNCE);
        assert_eq!(ready_dirs, vec![warm]);
        assert_eq!(ready_events, 1);

        // Cooled directory must retain its accumulated event count after promoting.
        let t_exp = t0 + Duration::from_secs(11);
        queue.promote_expired(&mut cooldowns, t_exp);
        let (promoted_dirs, promoted_events) = queue.take_due(t_exp + SHALLOW_DEBOUNCE);
        assert_eq!(promoted_dirs, vec![hot]);
        assert_eq!(promoted_events, 2);
    }

    #[test]
    fn shallow_diff_updates_existing_subdir_metadata_and_preserves_children_on_mmap_v7() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cache_dir = tempfile::TempDir::new().unwrap();
        let mount = tmp.path().canonicalize().unwrap();
        let target = mount.join("Share");
        let sub = target.join("ExistingSub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("preserve.txt"), "keep").unwrap();

        let scope = test_scope(&mount, &mount);
        let compact = scanner::scan_volume_compact_atomic(
            &mount,
            &scope.filter,
            &Arc::new(AtomicBool::new(false)),
            &|| true,
            &mut |_| {},
        )
        .unwrap();
        let cache_path = cache_dir.path().join("mmap_net.v7.cache");
        crate::cache::save_compact(&compact, None, &cache_path).unwrap();
        let (mmap, _) = crate::cache::load_compact(&cache_path).unwrap();
        assert!(mmap.is_mmap_v7());

        let store = IndexStore::new();
        store.replace_compact(mmap);

        let future_time = std::time::SystemTime::now() + Duration::from_secs(30);
        let sub_file = std::fs::File::open(&sub).unwrap();
        sub_file.set_modified(future_time).unwrap();
        let expected_mtime = future_time.duration_since(UNIX_EPOCH).unwrap().as_secs();

        let mut cooldowns = HotDirCooldowns::default();
        let stop = AtomicBool::new(false);
        let (added, removed, _) = reconcile_shallow_dir_with_hop(
            &target,
            &scope,
            &store,
            &stop,
            &|| true,
            &mut cooldowns,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(added, 1);
        assert_eq!(removed, 1);

        let updated_sub = store
            .read()
            .direct_children(&target.to_string_lossy())
            .into_iter()
            .find(|c| c.name == "ExistingSub")
            .expect("ExistingSub must remain indexed");
        assert!(updated_sub.is_dir);
        assert_eq!(updated_sub.modified, expected_mtime);
        assert_eq!(
            store
                .read()
                .direct_children(&sub.to_string_lossy())
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>(),
            vec!["preserve.txt".to_string()]
        );
    }

    #[test]
    fn parent_hop_is_deferred_when_parent_in_cooldown_and_reconciles_ci_dir_in_place() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mount = tmp.path().canonicalize().unwrap();
        let parent = mount.join("Albums");
        let old_dir = parent.join("OldName");
        let preserved = parent.join("OtherSub");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&preserved).unwrap();
        std::fs::write(old_dir.join("a.txt"), "1").unwrap();
        std::fs::write(preserved.join("keep.txt"), "keep").unwrap();

        let scope = test_scope(&mount, &mount);
        let compact = scanner::scan_volume_compact_atomic(
            &mount,
            &scope.filter,
            &Arc::new(AtomicBool::new(false)),
            &|| true,
            &mut |_| {},
        )
        .unwrap();
        let store = IndexStore::new();
        store.replace_compact(compact);

        // Case-mismatched shallow reconcile on case-insensitive parent dir must preserve OtherSub children and not duplicate entries.
        let variant_parent = mount.join("ALBUMS");
        if std::fs::symlink_metadata(&variant_parent).is_ok() {
            std::fs::write(parent.join("fresh.txt"), "new").unwrap();
            let stop = AtomicBool::new(false);
            let mut cooldowns = HotDirCooldowns::default();
            let (added, removed, _) = reconcile_shallow_dir_with_hop(
                &variant_parent,
                &scope,
                &store,
                &stop,
                &|| true,
                &mut cooldowns,
                Instant::now(),
            )
            .unwrap();
            assert_eq!((added, removed), (1, 0));
            let album_children: HashSet<String> = store
                .read()
                .direct_children(&parent.to_string_lossy())
                .into_iter()
                .map(|c| c.name)
                .collect();
            assert!(album_children.contains("fresh.txt"));
            assert!(album_children.contains("OtherSub"));
            assert_eq!(
                store
                    .read()
                    .direct_children(&preserved.to_string_lossy())
                    .into_iter()
                    .map(|c| c.name)
                    .collect::<Vec<_>>(),
                vec!["keep.txt".to_string()]
            );
        }

        // Put `parent` in cooldown, rename `old_dir` -> `NewName`, then verify 1-hop returns `deferred_parent`.
        let new_dir = parent.join("NewName");
        std::fs::rename(&old_dir, &new_dir).unwrap();
        let mut cooldowns = HotDirCooldowns::default();
        let t0 = Instant::now();
        cooldowns.insert_deadline(&parent, t0 + Duration::from_secs(15), t0);
        let stop = AtomicBool::new(false);
        let (_a, r, deferred) = reconcile_shallow_dir_with_hop(
            &old_dir,
            &scope,
            &store,
            &stop,
            &|| true,
            &mut cooldowns,
            t0 + Duration::from_secs(1),
        )
        .unwrap();
        assert!(r >= 2);
        assert_eq!(deferred, Some(parent.clone()));

        let mut queue = ShallowDirQueue::default();
        if let Some(p) = deferred {
            queue.push(p, &cooldowns, t0 + Duration::from_secs(1));
        }
        let t_exp = t0 + Duration::from_secs(16);
        queue.promote_expired(&mut cooldowns, t_exp);
        let (due_dirs, _) = queue.take_due(t_exp + SHALLOW_DEBOUNCE);
        assert_eq!(due_dirs, vec![parent.clone()]);
        let (a_late, _, deferred_late) = reconcile_shallow_dir_with_hop(
            &due_dirs[0],
            &scope,
            &store,
            &stop,
            &|| true,
            &mut cooldowns,
            t_exp + SHALLOW_DEBOUNCE,
        )
        .unwrap();
        assert!(a_late >= 2);
        assert!(deferred_late.is_none());
        let final_children: HashSet<String> = store
            .read()
            .direct_children(&parent.to_string_lossy())
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert!(final_children.contains("NewName"));
        assert!(!final_children.contains("OldName"));
    }
}
