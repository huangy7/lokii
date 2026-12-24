use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_SWAP_COMMIT: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// 当前配置决定的监听范围。
pub(in crate::watcher) struct Scope {
    pub(in crate::watcher) snapshot: PrimaryScopeSnapshot,
    pub(in crate::watcher) fingerprint: u64,
    pub(in crate::watcher) filter: CompiledFilter,
    pub(in crate::watcher) has_fda: bool,
    pub(in crate::watcher) granted_protected_dirs: Vec<String>,
    pub(in crate::watcher) protected: Vec<PathBuf>,
    /// 挂流的根：保留未受权限阻塞的原始主根，避免拆根耗尽 WatchRoot 描述符或漏听新兄弟目录。
    pub(in crate::watcher) watch_paths: Vec<PathBuf>,
    /// 全量对账扫描的根。
    pub(in crate::watcher) scan_paths: Vec<PathBuf>,
    pub(in crate::watcher) include_hidden: bool,
}

fn watch_paths_for_roots(
    scan_paths: &[PathBuf],
    has_fda: bool,
    protected: &[PathBuf],
) -> Vec<PathBuf> {
    scan_paths
        .iter()
        .filter(|path| has_fda || !scanner::is_protected_or_descendant(path, protected))
        .cloned()
        .collect()
}

impl Scope {
    pub(in crate::watcher) fn new(config: &AppConfig) -> Self {
        let access = check_disk_access();
        Self::new_with_access(config, access.has_fda, &access.granted_protected_dirs())
    }

    #[allow(dead_code)]
    #[cfg(test)]
    pub(in crate::watcher) fn new_with_fda(config: &AppConfig, has_fda: bool) -> Self {
        Self::new_with_access(config, has_fda, &[])
    }

    pub(in crate::watcher) fn new_with_access(
        config: &AppConfig,
        has_fda: bool,
        granted_protected_dirs: &[String],
    ) -> Self {
        let normalized_granted = if has_fda {
            Vec::new()
        } else {
            granted_protected_dirs.to_vec()
        };
        let protected = scanner::active_protected_paths(has_fda, &normalized_granted);
        let scan_paths = config.resolve_paths_with_protected(&protected);
        let filter = CompiledFilter::from_config(config);
        let watch_paths = watch_paths_for_roots(&scan_paths, has_fda, &protected);
        let snapshot = PrimaryScopeSnapshot::from_inputs_with_granted(
            config,
            &scan_paths,
            &[],
            has_fda,
            &normalized_granted,
        );
        let fingerprint = snapshot.fingerprint_fnv1a();
        let granted_protected_dirs = snapshot.granted_protected_dirs.clone();
        Self {
            snapshot,
            fingerprint,
            filter,
            has_fda,
            granted_protected_dirs,
            protected,
            watch_paths,
            scan_paths,
            include_hidden: config.index.include_hidden,
        }
    }

    pub(in crate::watcher) fn new_primary(config: &AppConfig, volumes_dir: &Path) -> Self {
        let access = check_disk_access();
        let granted = access.granted_protected_dirs();
        let active_protected = scanner::active_protected_paths(access.has_fda, &granted);
        let (primary_paths, excluded_mount_roots) =
            primary_scope_inputs_with_protected(config, volumes_dir, &active_protected);
        Self::new_primary_with_access(
            config,
            primary_paths,
            excluded_mount_roots,
            access.has_fda,
            &granted,
        )
    }

    #[allow(dead_code)]
    #[cfg(test)]
    pub(in crate::watcher) fn new_primary_with_inputs(
        config: &AppConfig,
        primary_paths: Vec<PathBuf>,
        excluded_mount_roots: Vec<PathBuf>,
        has_fda: bool,
    ) -> Self {
        Self::new_primary_with_access(config, primary_paths, excluded_mount_roots, has_fda, &[])
    }

    pub(in crate::watcher) fn new_primary_with_access(
        config: &AppConfig,
        primary_paths: Vec<PathBuf>,
        excluded_mount_roots: Vec<PathBuf>,
        has_fda: bool,
        granted_protected_dirs: &[String],
    ) -> Self {
        let filter =
            CompiledFilter::from_primary_config(config, &primary_paths, &excluded_mount_roots);
        let snapshot = PrimaryScopeSnapshot::from_inputs_with_granted(
            config,
            &primary_paths,
            &excluded_mount_roots,
            has_fda,
            granted_protected_dirs,
        );
        let protected =
            scanner::active_protected_paths(snapshot.has_fda, &snapshot.granted_protected_dirs);
        let watch_paths = watch_paths_for_roots(&primary_paths, snapshot.has_fda, &protected);
        let fingerprint = snapshot.fingerprint_fnv1a();
        let granted_protected_dirs = snapshot.granted_protected_dirs.clone();
        let has_fda = snapshot.has_fda;
        Self {
            snapshot,
            fingerprint,
            filter,
            has_fda,
            granted_protected_dirs,
            protected,
            watch_paths,
            scan_paths: primary_paths,
            include_hidden: config.index.include_hidden,
        }
    }

    #[inline]
    pub(in crate::watcher) fn is_protected_blocked(&self, path: &Path) -> bool {
        !self.has_fda && scanner::is_protected_or_descendant(path, &self.protected)
    }

    /// 内存裁剪统一谓词：先做低成本前缀/规则过滤挡掉海量噪声（如 `~/Library`），
    /// 再校验有效受保护目录，避免无谓扫描几十条 TCC 规则。
    pub(in crate::watcher) fn retains_entry(&self, path: &Path, is_dir: bool) -> bool {
        self.filter
            .evaluate_with_hidden(path, is_dir, self.include_hidden)
            != ScopeDecision::HardDrop
            && !self.is_protected_blocked(path)
    }

    /// 事件是否该处理：先剔除受保护路径与策略硬丢弃项，免得逐条 stat（受保护路径还会触发 TCC 弹窗）。
    pub(in crate::watcher) fn admits(&self, path: &Path) -> bool {
        self.retains_entry(path, true)
    }
}

/// 纯周期自检抗抖动：既有本地主根从 `current_roots` 消失但不在 `excluded_mount_roots` 中时，
/// 仅在 `grace` 宽限期内保留以防外部构建瞬时替换目录引发双扫；超过宽限期仍缺失则允许其退出 scope。
pub(in crate::watcher) fn apply_missing_root_grace(
    prev_roots: &[PathBuf],
    current_roots: &mut Vec<PathBuf>,
    excluded_mount_roots: &[PathBuf],
    missing_since: &mut Vec<(PathBuf, Instant)>,
    now: Instant,
    grace: Duration,
) {
    // 清理已恢复出现、已迁移为挂载排除根或已不再属于旧根集合的计时项
    missing_since.retain(|(path, _)| {
        prev_roots.iter().any(|prev| paths_equal_ci(prev, path))
            && !current_roots.iter().any(|cur| paths_equal_ci(cur, path))
            && !excluded_mount_roots.iter().any(|m| paths_equal_ci(m, path))
    });

    for prev_root in prev_roots {
        if current_roots.iter().any(|p| paths_equal_ci(p, prev_root))
            || excluded_mount_roots
                .iter()
                .any(|m| paths_equal_ci(m, prev_root))
        {
            continue;
        }
        if let Some(pos) = missing_since
            .iter()
            .position(|(p, _)| paths_equal_ci(p, prev_root))
        {
            let first_missing = missing_since[pos].1;
            if now.saturating_duration_since(first_missing) < grace {
                current_roots.push(prev_root.clone());
            } else {
                missing_since.remove(pos);
            }
        } else {
            missing_since.push((prev_root.clone(), now));
            current_roots.push(prev_root.clone());
        }
    }
}

pub(crate) fn primary_scope_inputs(
    config: &AppConfig,
    volumes_dir: &Path,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    primary_scope_inputs_with_protected(config, volumes_dir, &[])
}

pub(crate) fn primary_scope_inputs_with_protected(
    config: &AppConfig,
    volumes_dir: &Path,
    active_protected: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let manifest = crate::volumes::VolumeManifest::load_from_dir(volumes_dir);
    // 仅需挂载点路径做域划分，采用免 getattrlist 的轻量内核快照，绝不唤醒休眠外置机械硬盘。
    let mounts = crate::volumes::list_mounted_volumes_fast();
    primary_scope_inputs_with_and_protected(config, &manifest, &mounts, active_protected)
}

#[allow(dead_code)]
#[cfg(test)]
pub(crate) fn primary_scope_inputs_with(
    config: &AppConfig,
    manifest: &crate::volumes::VolumeManifest,
    mounts: &[crate::volumes::MountedFsInfo],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    primary_scope_inputs_with_and_protected(config, manifest, mounts, &[])
}

pub(crate) fn primary_scope_inputs_with_and_protected(
    config: &AppConfig,
    manifest: &crate::volumes::VolumeManifest,
    mounts: &[crate::volumes::MountedFsInfo],
    active_protected: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let partition = crate::volumes::partition_index_paths_with_protected(
        config,
        manifest,
        mounts,
        active_protected,
    );
    // Excluded mount roots track stable configured mount targets; active mount points are added
    // only when nested under a primary root so unmounts or -1 mount drift do not churn the primary
    // domain fingerprint.
    let mut excluded_mount_roots: Vec<PathBuf> = Vec::new();
    for target in &partition.mounted_targets {
        if !excluded_mount_roots
            .iter()
            .any(|p| paths_equal_ci(p, &target.configured_path))
        {
            excluded_mount_roots.push(target.configured_path.clone());
        }
        if let Some(ref resolved) = target.mounted {
            if partition
                .primary_paths
                .iter()
                .any(|root| crate::path_utils::path_starts_with_ci(&resolved.mount_root, root))
                && !excluded_mount_roots
                    .iter()
                    .any(|p| paths_equal_ci(p, &resolved.mount_root))
            {
                excluded_mount_roots.push(resolved.mount_root.clone());
            }
        }
    }
    excluded_mount_roots.sort();
    excluded_mount_roots.dedup();
    (partition.primary_paths, excluded_mount_roots)
}

/// 刚获得完全磁盘访问时，原先受保护、现在可读且在索引范围内的目录。
#[cfg(test)]
pub(in crate::watcher) fn newly_readable(protected: &[PathBuf], scope: &Scope) -> Vec<PathBuf> {
    protected
        .iter()
        .filter(|path| scope.scan_paths.iter().any(|root| path.starts_with(root)))
        .filter(|path| path.exists() && scope.admits(path))
        .cloned()
        .collect()
}

/// 全量对账扫描期间每 50ms 推送一次实时扫描计数的 RAII 轮询器。
pub(in crate::watcher) struct ReconcileProgressPoller {
    pub(in crate::watcher) done: Arc<AtomicBool>,
    pub(in crate::watcher) handle: Option<std::thread::JoinHandle<()>>,
}

impl ReconcileProgressPoller {
    pub(in crate::watcher) fn start(
        progress: Arc<AtomicUsize>,
        callback: ReconcileProgressCallback,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let poll_done = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            while !poll_done.load(Ordering::Relaxed) {
                let count = progress.load(Ordering::Relaxed);
                callback("rebuilding", count as u64);
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        Self {
            done,
            handle: Some(handle),
        }
    }

    pub(in crate::watcher) fn finish(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

impl Drop for ReconcileProgressPoller {
    fn drop(&mut self) {
        self.finish();
    }
}

/// 主索引事件流对单个事件的处置。
///
/// 与外置卷不同：主索引随时可以全量对账，因此事件日志层面的异常（ID 回绕、内核丢事件）
/// 都可以通过对账或子树回扫自行恢复，而不必请用户确认。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::watcher) enum PrimaryEventAction {
    /// 事件 ID 回绕：此前的检查点全部失效，全量对账
    ReconcileAll,
    /// 仅用户态丢事件：fseventsd 仍记着未送达的事件，冻结后从已应用位置重放即可补齐
    UserDropped,
    /// 子树需整体回扫（覆盖监听根时升级为全量对账）
    RescanSubtree,
    /// 监听根已被删除或移走：仅清掉该根的子树
    RootRemoved,
    /// 监听根被原位替换：仅回扫该根并重开流绑定新目录
    RootReplaced,
    Enqueue,
    /// 监听根自身的普通事件：绝不送入批次触发同步全扫
    Ignore,
    Excluded,
}

/// `root_present` 仅在监听根收到删移类事件时才会被调用。
pub(in crate::watcher) fn classify_primary_event(
    event: &crate::fsevents::Event,
    scope: &Scope,
    root_present: impl FnOnce(&Path) -> bool,
) -> PrimaryEventAction {
    use crate::fsevents::{
        IDS_WRAPPED, ITEM_REMOVED, ITEM_RENAMED, KERNEL_DROPPED, MUST_SCAN_SUBDIRS, ROOT_CHANGED,
        USER_DROPPED,
    };
    if event.flags & IDS_WRAPPED != 0 {
        return PrimaryEventAction::ReconcileAll;
    }
    if event.flags & MUST_SCAN_SUBDIRS != 0 {
        return if event.flags & (USER_DROPPED | KERNEL_DROPPED) == USER_DROPPED {
            PrimaryEventAction::UserDropped
        } else {
            PrimaryEventAction::RescanSubtree
        };
    }
    if scope.is_protected_blocked(&event.path) {
        return PrimaryEventAction::Excluded;
    }
    if scope.scan_paths.iter().any(|root| paths_equal_ci(&event.path, root)) {
        // 非系统根 `/` 的删除、移走或原位目录替换必须精准收敛：
        // 路径已消失时仅投递删除批次清掉该子树，原位替换时仅回扫该根，绝不连坐其它根。
        if event.path == Path::new("/")
            || event.flags & (ITEM_REMOVED | ITEM_RENAMED | ROOT_CHANGED) == 0
        {
            return PrimaryEventAction::Ignore;
        }
        return if !root_present(&event.path) {
            PrimaryEventAction::RootRemoved
        } else if event.flags & ROOT_CHANGED != 0 {
            PrimaryEventAction::RootReplaced
        } else {
            PrimaryEventAction::Ignore
        };
    }
    if scope.admits(&event.path) {
        PrimaryEventAction::Enqueue
    } else {
        PrimaryEventAction::Excluded
    }
}

pub(in crate::watcher) struct Service<F, P> {
    pub(in crate::watcher) store: IndexStore,
    pub(in crate::watcher) config_store: ConfigStore,
    pub(in crate::watcher) metrics: Arc<WatcherMetrics>,
    pub(in crate::watcher) scan_lock: Arc<std::sync::Mutex<()>>,
    pub(in crate::watcher) on_batch: F,
    pub(in crate::watcher) persist: P,
    pub(in crate::watcher) scope: Scope,
    pub(in crate::watcher) scope_checked: Instant,
    /// 上次低频复核本地根目录存在性与嵌套挂载点排除集合的时刻
    pub(in crate::watcher) scope_refreshed: Instant,
    /// 上次探测完全磁盘访问权限的时刻，避免每 500ms 高频打开系统 TCC.db
    pub(in crate::watcher) fda_checked: Instant,
    pub(in crate::watcher) stream: Option<crate::fsevents::Stream>,
    pub(in crate::watcher) events: mpsc::Receiver<Vec<crate::fsevents::Event>>,
    pub(in crate::watcher) wake_tx: Arc<std::sync::Mutex<Option<mpsc::Sender<Vec<crate::fsevents::Event>>>>>,
    pub(in crate::watcher) control: mpsc::Receiver<Control>,
    pub(in crate::watcher) applied: Arc<AtomicU64>,
    /// 索引内容对应的范围指纹；与 `scope.fingerprint` 不同即索引落后于配置，需全量对账。
    pub(in crate::watcher) fingerprint: Arc<AtomicU64>,
    /// 索引当前已完整对齐的结构化快照。
    pub(in crate::watcher) applied_snapshot: Arc<RwLock<PrimaryScopeSnapshot>>,
    /// 补扫完成后才生效的新快照（新增根、移除嵌套卷、获得 FDA 等增量补扫期间）。
    pub(in crate::watcher) pending_snapshot: Option<PrimaryScopeSnapshot>,
    /// 延后至 `flush()` 执行的增量前裁剪标记：未 flush 前保持 `store` 与 `applied_snapshot` 严格一致，
    /// 防止补扫未完成时配置来回切换（如 `[A,B]→[A,C]→[A,B]` 或 `[A,B,D]`）造成提前裁掉的条目永久丢失。
    pub(in crate::watcher) pending_prune: bool,
    pub(in crate::watcher) pending_snapshot_active: Arc<AtomicBool>,
    pub(in crate::watcher) scope_dirty_seq: Arc<AtomicU64>,
    pub(in crate::watcher) applied_scope_seq: Arc<AtomicU64>,
    pub(in crate::watcher) pending_scope_seq: Option<u64>,
    /// 纯 15 秒周期自检中本地主根首次缺失的时刻表，超 `MISSING_ROOT_GRACE` 后停止补回。
    pub(in crate::watcher) missing_root_since: Vec<(PathBuf, Instant)>,
    /// 按路径合并的待刷入事件与合并窗口计时（与外置卷事件流共用同一套时序规则）。
    pub(in crate::watcher) batch: EventBatcher,
    /// 已收下（含已应用）事件的最大 ID；一批应用完后 `applied` 推进到这里。
    pub(in crate::watcher) seen: u64,
    /// 与范围 diff 无关的回扫队列（v5->v6 `.app` 升级补扫、MUST_SCAN_SUBDIRS、ROOT_CHANGED 原位替换），
    /// 配置热切换走 NoOp/PruneOnly/IncrementalUpdate 时必须保留，直至 flush 扫完。
    pub(in crate::watcher) rescans: Vec<PathBuf>,
    /// 仅由 `diff_primary_scope` 产出的范围增量补扫根，随下一次范围 diff 覆盖或清空。
    pub(in crate::watcher) scope_rescans: Vec<PathBuf>,
    /// 监听根收到 `ROOT_CHANGED` 原位替换后，在本次 flush 补扫完重开流以绑定新目录 inode。
    pub(in crate::watcher) root_changed_restart: bool,
    /// 事件要求的全量对账（丢事件、ID 回绕、应用失败等）。
    pub(in crate::watcher) full_reconcile: bool,
    /// 要求全量对账的最新事件 ID；只有扫描开始于其后的换入才能清掉该要求。
    pub(in crate::watcher) reconcile_after: u64,
    /// 全量对账失败（重建占着扫描锁、扫描出错）后，下次重试的最早时刻。
    pub(in crate::watcher) reconcile_retry: Option<Instant>,
    /// 用户态丢事件后的静默重放计数；冻结期间 `applied` 不推进，连续重放失败后改为全量对账。
    pub(in crate::watcher) gap: GapReplay,
    pub(in crate::watcher) catching_up: bool,
    /// 启动历史回放完成后是否必须强制落盘（例如缓存格式升级或已完成启动期范围裁剪）。
    pub(in crate::watcher) persist_after_catchup: bool,
    pub(in crate::watcher) history_done: bool,
    pub(in crate::watcher) history_paths: usize,
    /// 上次落盘后是否写入过变更。
    pub(in crate::watcher) dirty: bool,
    pub(in crate::watcher) last_persist: Instant,
    /// 最近一次发生索引变更的时刻，用于大索引退化到堆态后在静默窗口自动重落盘切回 mmap。
    pub(in crate::watcher) last_mutation_at: Instant,
    /// 上次落盘后收下的索引事件数，对应下次启动要回放的量。
    pub(in crate::watcher) unpersisted_events: usize,
    pub(in crate::watcher) primary_volumes_dir: Option<PathBuf>,
    pub(in crate::watcher) persist_v7_path: Option<PathBuf>,
    pub(in crate::watcher) last_index_config: IndexConfig,
    pub(in crate::watcher) on_config_updated: Option<ConfigUpdatedCallback>,
    pub(in crate::watcher) on_reconcile_progress: Option<ReconcileProgressCallback>,
    pub(in crate::watcher) on_reconcile_ready: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(in crate::watcher) on_reconcile_error: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub(in crate::watcher) on_scope_applied: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<F, P> Service<F, P>
where
    F: Fn(usize),
    P: Fn(&[u8], crate::cache::Checkpoint, &PrimaryScopeSnapshot),
{
    pub(in crate::watcher) fn can_persist(&self) -> bool {
        self.pending_snapshot.is_none()
            && self.scope_dirty_seq.load(Ordering::Acquire)
                == self.applied_scope_seq.load(Ordering::Acquire)
    }

    pub(in crate::watcher) fn set_pending_snapshot(&mut self, snapshot: Option<PrimaryScopeSnapshot>, seq: Option<u64>) {
        self.pending_snapshot_active
            .store(snapshot.is_some(), Ordering::Release);
        self.pending_snapshot = snapshot;
        self.pending_scope_seq = seq;
    }

    pub(in crate::watcher) fn run(mut self, resume: Resume) {
        match resume {
            Resume::From {
                event_id,
                saved_snapshot,
                upgrade_rescans,
                needs_v6_persist,
            } if event_id <= crate::fsevents::current_event_id() => {
                if let Some(saved) = saved_snapshot {
                    let saved_fp = saved.fingerprint_fnv1a();
                    *self.applied_snapshot.write() = saved.clone();
                    self.fingerprint.store(saved_fp, Ordering::Release);
                    match diff_primary_scope_runtime(&saved, &self.scope.snapshot) {
                        PrimaryScopeAction::NoOp => {
                            self.catching_up = true;
                            self.restart(event_id);
                            if !upgrade_rescans.is_empty() {
                                self.rescans.extend(upgrade_rescans);
                                self.set_pending_snapshot(Some(self.scope.snapshot.clone()), None);
                                self.batch.restart_window();
                            } else {
                                *self.applied_snapshot.write() = self.scope.snapshot.clone();
                                self.fingerprint
                                    .store(self.scope.fingerprint, Ordering::Release);
                                if needs_v6_persist {
                                    self.dirty = true;
                                    self.persist_after_catchup = true;
                                }
                            }
                        }
                        PrimaryScopeAction::PruneOnly => {
                            // 裁剪前先置位 pending_snapshot_active，阻断并发退出 persist_index 写出“已裁索引 + 旧快照”
                            self.pending_snapshot_active.store(true, Ordering::Release);
                            self.store.retain_paths(|path, is_dir| {
                                self.scope.retains_entry(Path::new(path), is_dir)
                            });
                            (self.on_batch)(self.store.len());
                            self.catching_up = true;
                            self.restart(event_id);
                            if !upgrade_rescans.is_empty() {
                                self.rescans.extend(upgrade_rescans);
                                self.set_pending_snapshot(Some(self.scope.snapshot.clone()), None);
                                self.batch.restart_window();
                            } else {
                                *self.applied_snapshot.write() = self.scope.snapshot.clone();
                                self.fingerprint
                                    .store(self.scope.fingerprint, Ordering::Release);
                                self.pending_snapshot_active.store(false, Ordering::Release);
                                self.dirty = true;
                                self.persist_after_catchup = true;
                            }
                        }
                        PrimaryScopeAction::IncrementalUpdate {
                            prune_first,
                            scan_roots,
                        } => {
                            self.catching_up = true;
                            self.restart(event_id);
                            self.scope_rescans = scan_roots;
                            for dir in upgrade_rescans {
                                if !self.scope_rescans.iter().any(|r| paths_equal_ci(r, &dir)) {
                                    self.rescans.push(dir);
                                }
                            }
                            self.pending_prune = prune_first;
                            self.set_pending_snapshot(Some(self.scope.snapshot.clone()), None);
                            self.batch.restart_window();
                        }
                        PrimaryScopeAction::FullRebuild => {
                            self.applied.store(0, Ordering::Release);
                            self.reconcile_all();
                        }
                    }
                } else {
                    self.catching_up = true;
                    self.restart(event_id);
                    if !upgrade_rescans.is_empty() {
                        self.rescans.extend(upgrade_rescans);
                        self.set_pending_snapshot(Some(self.scope.snapshot.clone()), None);
                        self.batch.restart_window();
                    } else if needs_v6_persist {
                        self.dirty = true;
                        self.persist_after_catchup = true;
                    }
                }
            }
            // 事件 ID 比系统当前还新或无检查点：先全量对账。
            _ => {
                self.applied.store(0, Ordering::Release);
                self.reconcile_all();
            }
        }
        loop {
            self.poll_control();
            self.poll_scope(false);
            self.poll_gap();
            let timeout = self.batch.debounce_timeout();
            let quiet = match self.events.recv_timeout(timeout) {
                Ok(batch) => {
                    self.intake(batch);
                    false
                }
                Err(mpsc::RecvTimeoutError::Timeout) => true,
                // 没有流（无可监听的根）：等配置变化。
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(timeout);
                    true
                }
            };
            if self.batch.is_due(quiet) || (quiet && self.reconcile_pending()) {
                self.flush_inner(quiet, false);
            }
            self.persist_if_due();
        }
    }

    pub(in crate::watcher) fn persist_if_due(&mut self) {
        self.persist_if_due_with_min(crate::indexer::REMMAP_MIN_ENTRIES);
    }

    pub(in crate::watcher) fn persist_if_due_with_min(&mut self, remmap_min_entries: usize) {
        if !self.can_persist() {
            return;
        }
        let periodic_due = self.dirty
            && (self.unpersisted_events >= PERSIST_EVENTS
                || self.last_persist.elapsed() >= PERSIST_EVERY);
        let quiet_or_max_wait = self.last_mutation_at.elapsed() >= HEAP_REMMAP_QUIET
            || self.last_persist.elapsed() >= HEAP_REMMAP_MAX_WAIT;
        let heap_remmap_due = self.persist_v7_path.is_some()
            && self.batch.is_empty()
            && quiet_or_max_wait
            && self.last_persist.elapsed() >= HEAP_REMMAP_COOLDOWN
            && self.store.needs_heap_remmap(remmap_min_entries);
        if periodic_due || heap_remmap_due {
            self.persist_now_with_min(remmap_min_entries);
        }
    }

    pub(in crate::watcher) fn persist_now(&mut self) {
        self.persist_now_with_min(crate::indexer::REMMAP_MIN_ENTRIES);
    }

    pub(in crate::watcher) fn persist_now_with_min(&mut self, remmap_min_entries: usize) {
        // 处于先删后补中间态或外部预裁尚未对账时跳过存盘，绝不写出“已裁索引 + 旧快照”
        if !self.can_persist() {
            return;
        }
        if let Some(path) = self.persist_v7_path.clone() {
            let event_id = self.applied.load(Ordering::Acquire);
            let payload = (event_id != 0).then(|| {
                let snapshot = self.applied_snapshot.read().clone();
                let checkpoint = crate::cache::Checkpoint {
                    event_id,
                    fingerprint: self.fingerprint.load(Ordering::Acquire),
                };
                (checkpoint, snapshot)
            });
            if !self.can_persist() {
                self.dirty = true;
                return;
            }
            self.dirty = false;
            self.unpersisted_events = 0;
            self.last_persist = Instant::now();
            if let Some((checkpoint, snapshot)) = payload {
                let pending_none = self.pending_snapshot.is_none();
                let scope_dirty_seq = &self.scope_dirty_seq;
                let applied_scope_seq = &self.applied_scope_seq;
                if let Err(error) = self.store.persist_v7_and_maybe_remmap_with_guard(
                    Some(checkpoint),
                    Some(&snapshot),
                    &path,
                    remmap_min_entries,
                    || {
                        pending_none
                            && scope_dirty_seq.load(Ordering::Acquire)
                                == applied_scope_seq.load(Ordering::Acquire)
                    },
                ) {
                    eprintln!("[Lokii] index cache save failed: {error}");
                }
                if !self.can_persist() {
                    self.dirty = true;
                }
            }
            return;
        }
        // 未配置 v7 路径的测试入口：保留内存编码回调供测试断言存盘次数与快照字段
        // 仅在短读锁内提取检查点并完成内存编码，立即释放读锁后再把字节流交给回调落盘与 sync_data()，
        // 防止在 parking_lot::RwLock 写优先策略下因慢磁盘 fsync 引发写锁与 UI 搜索读锁的级联阻塞。
        let payload = {
            let index = self.store.read();
            let event_id = self.applied.load(Ordering::Acquire);
            (event_id != 0).then(|| {
                let snapshot = self.applied_snapshot.read().clone();
                let checkpoint = crate::cache::Checkpoint {
                    event_id,
                    fingerprint: self.fingerprint.load(Ordering::Acquire),
                };
                (crate::cache::encode_compact(&index), checkpoint, snapshot)
            })
        };
        // 编码后再次校验脏序号，防止编码瞬间并发配置预裁混入已裁剪内存索引
        if !self.can_persist() {
            self.dirty = true;
            return;
        }
        self.dirty = false;
        self.unpersisted_events = 0;
        self.last_persist = Instant::now();
        if let Some((encoded, checkpoint, snapshot)) = payload {
            (self.persist)(&encoded, checkpoint, &snapshot);
        }
    }

    /// 是否在等全量对账（期间的事件都会被对账扫描与其后的重放覆盖，不必再攒）。
    pub(in crate::watcher) fn reconcile_pending(&self) -> bool {
        let pending_matches_scope = self
            .pending_snapshot
            .as_ref()
            .is_some_and(|snap| snap.fingerprint_fnv1a() == self.scope.fingerprint);
        let stale_scope = self.fingerprint.load(Ordering::Acquire) != self.scope.fingerprint
            && !pending_matches_scope;
        self.full_reconcile
            || stale_scope
            || (self.catching_up && self.history_paths > REPLAY_PATH_LIMIT)
    }

    pub(in crate::watcher) fn demand_reconcile(&mut self, after: u64) {
        self.full_reconcile = true;
        self.reconcile_after = self.reconcile_after.max(after);
    }

    pub(in crate::watcher) fn intake(&mut self, batch: Vec<crate::fsevents::Event>) {
        for event in batch {
            self.metrics.events_received.fetch_add(1, Ordering::Relaxed);
            if event.flags & crate::fsevents::HISTORY_DONE != 0 {
                self.history_done = true;
                continue;
            }
            self.seen = self.seen.max(event.id);
            if self.reconcile_pending() {
                continue;
            }
            let action = classify_primary_event(&event, &self.scope, |path| {
                std::fs::symlink_metadata(path).is_ok()
            });
            match action {
                PrimaryEventAction::ReconcileAll => self.demand_reconcile(event.id),
                PrimaryEventAction::UserDropped => self.gap.freeze(),
                PrimaryEventAction::RescanSubtree => self.request_rescan(event.path, event.id),
                PrimaryEventAction::RootRemoved => {
                    self.metrics.events_enqueued.fetch_add(1, Ordering::Relaxed);
                    self.unpersisted_events += 1;
                    self.batch.enqueue(event.path, crate::fsevents::ITEM_REMOVED, None);
                    self.history_paths += usize::from(self.catching_up);
                }
                PrimaryEventAction::RootReplaced => {
                    self.rescans.push(event.path);
                    self.root_changed_restart = true;
                    self.batch.touch();
                }
                PrimaryEventAction::Enqueue => {
                    self.metrics.events_enqueued.fetch_add(1, Ordering::Relaxed);
                    self.unpersisted_events += 1;
                    self.batch.enqueue(event.path, event.flags, event.inode);
                    self.history_paths += usize::from(self.catching_up);
                }
                PrimaryEventAction::Ignore => {}
                PrimaryEventAction::Excluded => {
                    self.metrics
                        .events_dropped_excluded
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    /// 子树需整体对账；若覆盖了某个监听根，等同全量对账。
    pub(in crate::watcher) fn request_rescan(&mut self, path: PathBuf, id: u64) {
        if self.scope.is_protected_blocked(&path) {
            return;
        }
        if self
            .scope
            .scan_paths
            .iter()
            .any(|root| path_starts_with_ci(root, &path))
        {
            self.demand_reconcile(id);
        } else if self.scope.admits(&path) {
            self.rescans.push(path);
        }
        self.batch.touch();
    }

    pub(in crate::watcher) fn flush(&mut self) {
        self.flush_inner(true, true);
    }

    fn flush_inner(&mut self, quiet: bool, force_all: bool) {
        if self.reconcile_pending() {
            self.batch.clear();
            self.rescans.clear();
            self.scope_rescans.clear();
            self.pending_prune = false;
            self.root_changed_restart = false;
            if self.reconcile_retry.is_none_or(|at| Instant::now() >= at) {
                self.reconcile_all();
            }
            return;
        }
        let drain_all = force_all
            || self.history_done
            || self.pending_snapshot.is_some()
            || self.pending_prune
            || self.root_changed_restart
            || !self.scope_rescans.is_empty()
            || !self.rescans.is_empty();
        let (mut changes, _) = if drain_all {
            self.batch.take()
        } else {
            self.batch.take_due(quiet)
        };
        // 子树对账即"把该目录当作新建目录回扫"，并入同一批以便与其下的事件去重。
        for dir in self.scope_rescans.drain(..) {
            changes.entry(dir).or_default().flags |= crate::fsevents::ITEM_CREATED;
        }
        for dir in self.rescans.drain(..) {
            if !self.scope.is_protected_blocked(&dir)
                && (self.scope.admits(&dir)
                    || self.scope.scan_paths.iter().any(|r| paths_equal_ci(r, &dir)))
            {
                changes.entry(dir).or_default().flags |= crate::fsevents::ITEM_CREATED;
            }
        }
        let changed = !changes.is_empty();
        if changed {
            let (batch, renames) = resolve_changes(changes, &self.store);
            if let Err(error) = apply_batch_with_skip_paths(
                batch,
                renames,
                &self.store,
                &self.scope.filter,
                self.scope.include_hidden,
                &self.scope.protected,
            ) {
                eprintln!("[Lokii] index event batch failed: {error}");
                self.demand_reconcile(self.seen);
                return;
            }
            self.metrics.batches_processed.fetch_add(1, Ordering::Relaxed);
            self.dirty = true;
        }
        // 在增量补扫批次应用成功后再执行延后裁剪并原子推进 applied_snapshot，
        // 保证任意未 flush 期间的配置反复切换都不会破坏 store 与 applied_snapshot 的一致基线。
        let pruned = if std::mem::take(&mut self.pending_prune) {
            self.store
                .retain_paths(|path, is_dir| self.scope.retains_entry(Path::new(path), is_dir))
                > 0
        } else {
            false
        };
        if pruned {
            self.dirty = true;
        }
        let mut completed_incremental_snapshot = false;
        if let Some(snapshot) = self.pending_snapshot.take() {
            let fp = snapshot.fingerprint_fnv1a();
            *self.applied_snapshot.write() = snapshot;
            self.fingerprint.store(fp, Ordering::Release);
            self.pending_snapshot_active.store(false, Ordering::Release);
            if let Some(seq) = self.pending_scope_seq.take() {
                self.applied_scope_seq.fetch_max(seq, Ordering::Release);
            }
            self.dirty = true;
            completed_incremental_snapshot = true;
        }
        if !self.gap.is_frozen() && self.batch.is_empty() {
            self.applied.fetch_max(self.seen, Ordering::Release);
        }
        if std::mem::take(&mut self.root_changed_restart) {
            // 原位替换监听根后重开流，确保 FSEventStream 绑定到新目录 inode 持续接后续实时事件
            self.restart(self.applied.load(Ordering::Acquire));
        }
        if changed || pruned || completed_incremental_snapshot {
            self.last_mutation_at = Instant::now();
            (self.on_batch)(self.store.len());
        }
        if completed_incremental_snapshot {
            if let Some(ref scope_cb) = self.on_scope_applied {
                scope_cb();
            }
        }
        let history_finished = std::mem::take(&mut self.history_done);
        let mut should_persist = completed_incremental_snapshot;
        if history_finished {
            self.gap.history_caught_up();
            if std::mem::take(&mut self.catching_up) {
                let replayed_paths = std::mem::take(&mut self.history_paths);
                let must_persist_catchup = std::mem::take(&mut self.persist_after_catchup);
                // 小规模启动回放直接留在 MmapV7 增量层，避免每次热启动都全量物化堆索引并重写大缓存；
                // 仅当存在强制落盘标志（升级/裁剪）、回放量达到阈值或已退化为堆态时立即写盘。
                if must_persist_catchup
                    || replayed_paths >= HISTORY_PERSIST_PATHS
                    || !self.store.is_mmap_v7()
                {
                    should_persist = true;
                }
            }
        }
        if should_persist {
            self.persist_now();
        }
    }

    /// 全量扫描替换索引，再从扫描前的事件 ID 起流，补上扫描期间的变更。
    pub(in crate::watcher) fn reconcile_all(&mut self) {
        // 重建正在进行：它完成后会 resync，这里不必重复扫描。
        let scan_lock = Arc::clone(&self.scan_lock);
        let Ok(_guard) = scan_lock.try_lock() else {
            if !self.reconcile_pending() {
                self.demand_reconcile(0);
            }
            self.reconcile_retry = Some(Instant::now() + RECONCILE_RETRY);
            return;
        };
        let target_seq = self.scope_dirty_seq.load(Ordering::Acquire);
        let progress = Arc::new(AtomicUsize::new(0));
        let poller = self
            .on_reconcile_progress
            .as_ref()
            .map(|cb| ReconcileProgressPoller::start(Arc::clone(&progress), Arc::clone(cb)));
        let scan_res = crate::primary_index::scan(
            self.scope.snapshot.clone(),
            &self.scope.scan_paths,
            Arc::new(self.scope.filter.clone()),
            self.scope.include_hidden,
            progress,
        );
        drop(poller);
        match scan_res {
            Ok(fresh) => {
                self.swap_in(fresh.index, fresh.checkpoint, fresh.snapshot);
                self.applied_scope_seq
                    .fetch_max(target_seq, Ordering::Release);
            }
            Err(error) => {
                let message = format!("full reconciliation failed: {error}");
                eprintln!("[Lokii] {message}");
                if let Some(ref error_cb) = self.on_reconcile_error {
                    error_cb(message);
                }
                self.demand_reconcile(0);
                self.reconcile_retry = Some(Instant::now() + RECONCILE_BACKOFF);
                return;
            }
        }
        self.store.warm_query_index();
        (self.on_batch)(self.store.len());
        if let Some(ref ready_cb) = self.on_reconcile_ready {
            ready_cb();
        }
        self.persist_now();
    }

    /// 换入一份扫描于 `checkpoint.event_id` 之后、按 `snapshot` 范围扫描的完整索引。
    /// 索引内容与检查点在同一写锁下提交，避免退出保存时读取到不同代的数据。
    pub(in crate::watcher) fn swap_in(
        &mut self,
        index: crate::compact_index::CompactIndex,
        checkpoint: crate::cache::Checkpoint,
        snapshot: PrimaryScopeSnapshot,
    ) {
        let from = checkpoint.event_id;
        self.store.replace_compact_and_commit(index, || {
            #[cfg(test)]
            BEFORE_SWAP_COMMIT.with(|slot| {
                if let Some(hook) = slot.take() {
                    hook();
                }
            });
            self.applied.store(from, Ordering::Release);
            *self.applied_snapshot.write() = snapshot;
            self.fingerprint
                .store(checkpoint.fingerprint, Ordering::Release);
            self.pending_prune = false;
            self.pending_snapshot = None;
            self.pending_scope_seq = None;
            self.pending_snapshot_active.store(false, Ordering::Release);
        });
        self.last_mutation_at = Instant::now();
        self.resync(from);
    }

    /// 索引已对齐到 `from` 之前的全部事件：从这里重开流。
    pub(in crate::watcher) fn resync(&mut self, from: u64) {
        // 扫描开始之后才发生的丢事件，这次扫描覆盖不到。
        self.full_reconcile &= from < self.reconcile_after;
        self.reconcile_retry = None;
        self.gap.reset();
        self.catching_up = false;
        self.persist_after_catchup = false;
        self.history_paths = 0;
        self.rescans.clear();
        self.scope_rescans.clear();
        self.root_changed_restart = false;
        self.applied.store(from, Ordering::Release);
        self.restart(from);
    }

    /// 从 `from` 重开流；未应用的事件丢弃，新流会重新送达（应用按磁盘现状收敛，可重复）。
    pub(in crate::watcher) fn restart(&mut self, from: u64) {
        self.stream = None;
        let (tx, rx) = mpsc::channel();
        *self.wake_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());
        self.events = rx;
        self.batch.clear();
        self.history_done = false;
        self.seen = from;
        self.stream = crate::fsevents::watch(&self.scope.watch_paths, from, tx);
    }

    pub(in crate::watcher) fn poll_control(&mut self) {
        let mut refresh_requested = false;
        let mut permissions_requested = false;
        while let Ok(control) = self.control.try_recv() {
            match control {
                Control::Replace(cmd) => {
                    let ReplaceCommand {
                        index,
                        checkpoint,
                        snapshot,
                        done,
                    } = *cmd;
                    let target_seq = self.scope_dirty_seq.load(Ordering::Acquire);
                    self.swap_in(index, checkpoint, snapshot);
                    if self.applied_snapshot.read().fingerprint_fnv1a() == self.scope.fingerprint {
                        self.applied_scope_seq
                            .fetch_max(target_seq, Ordering::Release);
                    }
                    // 先应答再预热：重建线程（及其后等着存盘退出的主线程）不必等预热。
                    let _ = done.send(self.store.mutation_epoch());
                    self.store.warm_query_index();
                }
                Control::RefreshScope => {
                    refresh_requested = true;
                }
                Control::RefreshPermissions => {
                    permissions_requested = true;
                }
            }
        }
        if refresh_requested {
            self.poll_scope_inner(true, true);
        } else if permissions_requested {
            self.poll_scope_inner(false, true);
        }
    }

    /// 索引根、排除规则、隐藏文件或权限状态变化后，执行结构化三分法增量更新并按新范围重开流。
    pub(in crate::watcher) fn poll_scope(&mut self, force: bool) {
        self.poll_scope_inner(force, force);
    }

    fn poll_scope_inner(&mut self, force: bool, force_permissions: bool) {
        if !force
            && !force_permissions
            && self.scope_checked.elapsed() < Duration::from_millis(DEFAULT_DEBOUNCE_MS)
        {
            return;
        }
        self.scope_checked = Instant::now();

        let target_seq = self.scope_dirty_seq.load(Ordering::Acquire);
        let dirty_seq_pending = target_seq != self.applied_scope_seq.load(Ordering::Acquire);

        let changed_config = {
            let guard = self.config_store.read();
            if guard.index != self.last_index_config {
                Some(guard.clone())
            } else {
                None
            }
        };
        let index_changed = changed_config.is_some();
        if let Some(ref config) = changed_config {
            self.last_index_config = config.index.clone();
            if let Some(ref callback) = self.on_config_updated {
                callback(config);
            }
        }

        // 已获 FDA 或 3 个用户受保护目录均已单独授权时放宽至 30s 探测一次；否则每 10s 后台轮询，
        // 主动请求授权或切回前台时通过 RefreshPermissions 立即绕过节流复检。
        let all_user_granted = self.scope.has_fda
            || self.scope.granted_protected_dirs.len() >= ProtectedFolderKind::ALL.len();
        let fda_poll_interval = if all_user_granted {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(10)
        };
        let (current_has_fda, current_granted) =
            if force_permissions || self.fda_checked.elapsed() >= fda_poll_interval {
                self.fda_checked = Instant::now();
                let access = check_disk_access();
                (access.has_fda, access.granted_protected_dirs())
            } else {
                (self.scope.has_fda, self.scope.granted_protected_dirs.clone())
            };
        let perm_changed = current_has_fda != self.scope.has_fda
            || current_granted != self.scope.granted_protected_dirs;

        // 每 15 秒低频复核一次本地目录存在性与嵌套挂载排除集合，兼顾新建索引根/后挂载嵌套卷的自动感知与低空转开销
        let periodic_scope_refresh = self.scope_refreshed.elapsed() >= Duration::from_secs(15);
        if periodic_scope_refresh {
            self.scope_refreshed = Instant::now();
        }

        let next_scope = if !(force
            || dirty_seq_pending
            || index_changed
            || perm_changed
            || periodic_scope_refresh)
        {
            None
        } else {
            let config = changed_config
                .as_ref()
                .cloned()
                .unwrap_or_else(|| self.config_store.read().clone());
            let pure_periodic = periodic_scope_refresh
                && !force
                && !dirty_seq_pending
                && !index_changed
                && !perm_changed;
            if !pure_periodic {
                self.missing_root_since.clear();
            }
            let active_protected =
                scanner::active_protected_paths(current_has_fda, &current_granted);
            match &self.primary_volumes_dir {
                Some(volumes_dir) => {
                    let (mut primary_paths, excluded_mount_roots) =
                        primary_scope_inputs_with_protected(
                            &config,
                            volumes_dir,
                            &active_protected,
                        );
                    // 抗抖动：纯 15 秒轮询且配置未变时，若既有本地主根暂时不可达，
                    // 仅在 MISSING_ROOT_GRACE 宽限期内保留，超时仍不存在则退出 scope 并清理。
                    if pure_periodic {
                        apply_missing_root_grace(
                            &self.scope.scan_paths,
                            &mut primary_paths,
                            &excluded_mount_roots,
                            &mut self.missing_root_since,
                            Instant::now(),
                            MISSING_ROOT_GRACE,
                        );
                    }
                    let next_snap = PrimaryScopeSnapshot::from_inputs_with_granted(
                        &config,
                        &primary_paths,
                        &excluded_mount_roots,
                        current_has_fda,
                        &current_granted,
                    );
                    if next_snap != self.scope.snapshot {
                        Some(Scope::new_primary_with_access(
                            &config,
                            primary_paths,
                            excluded_mount_roots,
                            current_has_fda,
                            &current_granted,
                        ))
                    } else {
                        None
                    }
                }
                None => {
                    let mut paths = config.resolve_paths_with_protected(&active_protected);
                    if pure_periodic {
                        apply_missing_root_grace(
                            &self.scope.scan_paths,
                            &mut paths,
                            &[],
                            &mut self.missing_root_since,
                            Instant::now(),
                            MISSING_ROOT_GRACE,
                        );
                    }
                    let next_snap = PrimaryScopeSnapshot::from_inputs_with_granted(
                        &config,
                        &paths,
                        &[],
                        current_has_fda,
                        &current_granted,
                    );
                    if next_snap != self.scope.snapshot {
                        let filter = CompiledFilter::from_primary_config(&config, &paths, &[]);
                        let watch_paths =
                            watch_paths_for_roots(&paths, next_snap.has_fda, &active_protected);
                        let fingerprint = next_snap.fingerprint_fnv1a();
                        Some(Scope {
                            snapshot: next_snap.clone(),
                            fingerprint,
                            filter,
                            has_fda: next_snap.has_fda,
                            granted_protected_dirs: next_snap.granted_protected_dirs,
                            protected: active_protected,
                            watch_paths,
                            scan_paths: paths,
                            include_hidden: config.index.include_hidden,
                        })
                    } else {
                        None
                    }
                }
            }
        };

        if let Some(next_scope) = next_scope {
            let previous = std::mem::replace(&mut self.scope, next_scope);
            let old_applied = self.applied_snapshot.read().clone();
            let index_matched_previous = old_applied.fingerprint_fnv1a() == previous.fingerprint
                || self.pending_snapshot.is_some();

            if !index_matched_previous {
                // 索引原本就落后于旧范围，直接交由全量对账收敛
                self.scope_rescans.clear();
                self.pending_prune = false;
                self.set_pending_snapshot(None, None);
                self.restart(self.applied.load(Ordering::Acquire));
                if force {
                    self.flush();
                }
                return;
            }

            match diff_primary_scope_runtime(&old_applied, &self.scope.snapshot) {
                PrimaryScopeAction::NoOp => {
                    self.scope_rescans.clear();
                    self.pending_prune = false;
                    self.rescans.retain(|dir| {
                        !self.scope.is_protected_blocked(dir)
                            && (self.scope.admits(dir)
                                || self.scope.scan_paths.iter().any(|r| paths_equal_ci(r, dir)))
                    });
                    if !self.rescans.is_empty() {
                        // 仍有未 flush 的升级补扫或事件回扫：保留 pending_snapshot 直到 flush 完成，绝不丢弃回扫
                        self.restart(self.applied.load(Ordering::Acquire));
                        self.set_pending_snapshot(Some(self.scope.snapshot.clone()), Some(target_seq));
                        self.batch.restart_window();
                        if force {
                            self.flush();
                        }
                    } else {
                        self.set_pending_snapshot(None, None);
                        *self.applied_snapshot.write() = self.scope.snapshot.clone();
                        self.fingerprint
                            .store(self.scope.fingerprint, Ordering::Release);
                        self.applied_scope_seq
                            .fetch_max(target_seq, Ordering::Release);
                        self.restart(self.applied.load(Ordering::Acquire));
                        if force || dirty_seq_pending {
                            if let Some(ref scope_cb) = self.on_scope_applied {
                                scope_cb();
                            }
                        }
                    }
                }
                PrimaryScopeAction::PruneOnly => {
                    self.scope_rescans.clear();
                    self.pending_prune = false;
                    // 裁剪前置位 pending_snapshot_active，确保周期自检/FDA 撤销/宽限到期路径下
                    // 并发退出 persist_index() 绝不会写出“已裁索引 + 旧快照”
                    self.pending_snapshot_active.store(true, Ordering::Release);
                    self.store.retain_paths(|path, is_dir| {
                        self.scope.retains_entry(Path::new(path), is_dir)
                    });
                    self.rescans.retain(|dir| {
                        !self.scope.is_protected_blocked(dir)
                            && (self.scope.admits(dir)
                                || self.scope.scan_paths.iter().any(|r| paths_equal_ci(r, dir)))
                    });
                    self.dirty = true;
                    self.restart(self.applied.load(Ordering::Acquire));
                    if !self.rescans.is_empty() {
                        self.set_pending_snapshot(Some(self.scope.snapshot.clone()), Some(target_seq));
                        self.batch.restart_window();
                        (self.on_batch)(self.store.len());
                        if force {
                            self.flush();
                        }
                    } else {
                        *self.applied_snapshot.write() = self.scope.snapshot.clone();
                        self.fingerprint
                            .store(self.scope.fingerprint, Ordering::Release);
                        self.applied_scope_seq
                            .fetch_max(target_seq, Ordering::Release);
                        self.set_pending_snapshot(None, None);
                        (self.on_batch)(self.store.len());
                        if let Some(ref scope_cb) = self.on_scope_applied {
                            scope_cb();
                        }
                        if force {
                            self.persist_now();
                        }
                    }
                }
                PrimaryScopeAction::IncrementalUpdate {
                    prune_first,
                    scan_roots,
                } => {
                    self.restart(self.applied.load(Ordering::Acquire));
                    self.scope_rescans = scan_roots;
                    self.pending_prune = prune_first;
                    self.set_pending_snapshot(Some(self.scope.snapshot.clone()), Some(target_seq));
                    self.batch.restart_window();
                    if force {
                        self.flush();
                    }
                }
                PrimaryScopeAction::FullRebuild => {
                    self.rescans.clear();
                    self.scope_rescans.clear();
                    self.pending_prune = false;
                    self.root_changed_restart = false;
                    self.set_pending_snapshot(None, None);
                    self.restart(self.applied.load(Ordering::Acquire));
                    if force {
                        self.flush();
                    }
                }
            }
        } else if dirty_seq_pending && self.pending_snapshot.is_none() && !self.reconcile_pending() {
            // 配置改动不影响主索引范围（如仅改外置卷或 network_rescan_minutes），立即放行存盘序号
            self.applied_scope_seq
                .fetch_max(target_seq, Ordering::Release);
        }
    }

    pub(in crate::watcher) fn poll_gap(&mut self) {
        match self.gap.take_due() {
            None => {}
            Some(GapDecision::GiveUp) => {
                self.demand_reconcile(self.seen);
                self.flush();
            }
            Some(GapDecision::Replay) => self.restart(self.applied.load(Ordering::Acquire)),
        }
    }
}
