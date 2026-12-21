use crate::config::{AppConfig, ConfigStore, IndexConfig};
use crate::filter::{CompiledFilter, ScopeDecision};
use crate::indexer::{FileEntry, IndexStore};
use crate::metrics::WatcherMetrics;
use crate::path_utils::{path_starts_with_ci, paths_equal_ci};
use crate::permissions::{check_disk_access, ProtectedFolderKind};
use crate::scanner;
use crate::scope_diff::{diff_primary_scope_runtime, PrimaryScopeAction, PrimaryScopeSnapshot};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};


pub(crate) use crate::event_session::DEFAULT_DEBOUNCE_MS;
use crate::event_session::{EventBatcher, GapDecision, GapReplay, GAP_QUIET};

mod batch;
mod service;

#[cfg(test)]
mod tests;

pub use batch::{file_entry_from_path, is_hidden, process_event_batch, EventBatch};
pub(crate) use batch::{apply_batch, resolve_changes, Change};
use batch::*;
pub(crate) use service::{
    primary_scope_inputs, primary_scope_inputs_with_and_protected,
    primary_scope_inputs_with_protected,
};
use service::*;

// ── Index Service ──────────────────────────────────────────────────────────

/// 启动历史回放达到该路径数时在 `HISTORY_DONE` 后立即重写缓存，避免下次启动重放过多事件；
/// 更小的增量直接留在 `MmapV7` 增量层，由定时落盘与退出存盘兜底。
pub(in crate::watcher) const HISTORY_PERSIST_PATHS: usize = 2_048;
/// 兜底：变更再少也最多隔这么久落一次盘，避免检查点比 FSEvents 历史还旧。
pub(crate) const PERSIST_EVERY: Duration = Duration::from_secs(12 * 3600);
/// 未落盘的索引事件达到这么多条就先落一次盘：与启动回放要处理的事件数一一对应；取 REPLAY_PATH_LIMIT 的 1/4 留余量。
pub(crate) const PERSIST_EVENTS: usize = 50_000;
/// 大索引因极端批量事件或范围裁剪暂时退化为堆索引后，等待事件流静默多久再自动流式重落盘切回 mmap。
pub(in crate::watcher) const HEAP_REMMAP_QUIET: Duration = Duration::from_secs(5);
/// 两次自动堆转 mmap 重落盘之间的最小冷却间隔，防止写入失败或持续高突发期频繁重写。
pub(in crate::watcher) const HEAP_REMMAP_COOLDOWN: Duration = Duration::from_secs(30);
/// 持续低频活动导致静默窗口不断被重置时的最大等待上限，确保退化后的堆索引必然在有限时间内切回 mmap。
pub(in crate::watcher) const HEAP_REMMAP_MAX_WAIT: Duration = Duration::from_secs(60);
/// 全量对账拿不到扫描锁（重建进行中）时的重试间隔，与扫描出错后的退避。
pub(in crate::watcher) const RECONCILE_RETRY: Duration = Duration::from_secs(2);
pub(in crate::watcher) const RECONCILE_BACKOFF: Duration = Duration::from_secs(60);
/// 15 秒周期自检中本地主根暂时消失的抗抖动宽限时长：超过该时长仍不存在则退出 scope 并清理，
/// 既防止构建脚本瞬时替换目录引发双扫，又避免真实删移后的根目录被永久钉在 scope 中。
pub(in crate::watcher) const MISSING_ROOT_GRACE: Duration = Duration::from_secs(60);

/// 索引服务从哪里接上。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resume {
    /// 从该事件 ID 起流：先执行可选启动期范围 Diff/补扫与历史回放，再转入实时监听。
    From {
        event_id: u64,
        saved_snapshot: Option<PrimaryScopeSnapshot>,
        upgrade_rescans: Vec<PathBuf>,
        needs_v6_persist: bool,
    },
    /// 没有可信检查点：先全量对账，再从扫描前的事件 ID 起流。
    Verify,
}

impl Resume {
    /// 从系统当前事件 ID 起，只看此后的变更。
    pub fn now() -> Self {
        Self::from_id(crate::fsevents::current_event_id())
    }

    pub fn from_id(event_id: u64) -> Self {
        Resume::From {
            event_id,
            saved_snapshot: None,
            upgrade_rescans: Vec::new(),
            needs_v6_persist: false,
        }
    }

    pub fn with_snapshot(
        event_id: u64,
        saved_snapshot: Option<PrimaryScopeSnapshot>,
        upgrade_rescans: Vec<PathBuf>,
        needs_v6_persist: bool,
    ) -> Self {
        Resume::From {
            event_id,
            saved_snapshot,
            upgrade_rescans,
            needs_v6_persist,
        }
    }
}

/// 配置热更新后的回调类型。
pub type ConfigUpdatedCallback = Arc<dyn Fn(&AppConfig) + Send + Sync>;
/// 全量对账进度回调类型（阶段标识、已扫描条目数）。
pub type ReconcileProgressCallback = Arc<dyn Fn(&str, u64) + Send + Sync>;

pub(in crate::watcher) struct ReplaceCommand {
    pub index: crate::compact_index::CompactIndex,
    pub checkpoint: crate::cache::Checkpoint,
    pub snapshot: PrimaryScopeSnapshot,
    pub done: mpsc::Sender<u64>,
}

pub(in crate::watcher) enum Control {
    Replace(Box<ReplaceCommand>),
    /// 非阻塞配置刷新唤醒：消除 500ms 轮询延迟。
    RefreshScope,
    /// 非阻塞权限复检唤醒：授权或切换回应用后立即重检 FDA 与目录权限。
    RefreshPermissions,
}

/// 运行中的索引服务。
#[derive(Clone)]
pub struct WatcherHandle {
    control: mpsc::Sender<Control>,
    /// 指向当前活跃事件通道的唤醒发送端：投递空批次可立刻打断 `recv_timeout(500ms)` 轮询等待。
    wake_tx: Arc<std::sync::Mutex<Option<mpsc::Sender<Vec<crate::fsevents::Event>>>>>,
    /// 已完整写入索引的最大事件 ID（0 表示尚无可信检查点）。
    pub applied: Arc<AtomicU64>,
    /// 索引内容所对应的索引范围指纹（不一定是当前配置的）。
    fingerprint: Arc<AtomicU64>,
    /// 索引当前已完整对齐的结构化范围快照。
    applied_snapshot: Arc<RwLock<PrimaryScopeSnapshot>>,
    /// 存在待补扫快照（未 flush 的增量更新）时置 true，禁止半途存盘写出过期快照。
    pending_snapshot_active: Arc<AtomicBool>,
    /// 外部配置更新前递增的脏序号；与 `applied_scope_seq` 不等期间禁止存盘写出过期快照。
    scope_dirty_seq: Arc<AtomicU64>,
    applied_scope_seq: Arc<AtomicU64>,
}

impl WatcherHandle {
    /// 当前是否允许安全落盘（无未完成补扫且无未对账的配置更新）。
    pub fn is_persist_safe(&self) -> bool {
        !self.pending_snapshot_active.load(Ordering::Acquire)
            && self.scope_dirty_seq.load(Ordering::Acquire)
                == self.applied_scope_seq.load(Ordering::Acquire)
    }

    /// 在配置写入前递增脏序号，防止并发 `persist_now()` 或退出 `persist_index()` 写出旧快照。
    pub fn mark_scope_dirty(&self) -> u64 {
        self.scope_dirty_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 非阻塞唤醒 watcher 立即执行范围 Diff 对账（同步发送空批次打断 500ms 等待，亚毫秒级生效）。
    pub fn request_scope_refresh(&self) {
        let _ = self.control.send(Control::RefreshScope);
        if let Some(tx) = self.wake_tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(Vec::new());
        }
    }

    /// 非阻塞唤醒 watcher 立即复检系统权限（绕过周期轮询节流）。
    pub fn request_permission_refresh(&self) {
        let _ = self.control.send(Control::RefreshPermissions);
        if let Some(tx) = self.wake_tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(Vec::new());
        }
    }

    /// 读取当前索引已完整对齐的结构化范围快照，供 `preview_primary_scope_action` 比对。
    pub fn current_applied_snapshot(&self) -> PrimaryScopeSnapshot {
        self.applied_snapshot.read().clone()
    }

    /// 当前索引的回放检查点。存在半途补扫或未对账预裁时返回 `None`，阻止退出存盘破坏一致性。
    pub fn checkpoint(&self) -> Option<crate::cache::Checkpoint> {
        if !self.is_persist_safe() {
            return None;
        }
        let event_id = self.applied.load(Ordering::Acquire);
        (event_id != 0).then(|| crate::cache::Checkpoint {
            event_id,
            fingerprint: self.fingerprint.load(Ordering::Acquire),
        })
    }

    /// 连同结构化快照一起读取当前可安全落盘的 v6 检查点。
    pub fn checkpoint_with_snapshot(&self) -> Option<(crate::cache::Checkpoint, PrimaryScopeSnapshot)> {
        if !self.is_persist_safe() {
            return None;
        }
        let event_id = self.applied.load(Ordering::Acquire);
        if event_id == 0 {
            return None;
        }
        let snapshot = self.applied_snapshot.read().clone();
        let checkpoint = crate::cache::Checkpoint {
            event_id,
            fingerprint: self.fingerprint.load(Ordering::Acquire),
        };
        if !self.is_persist_safe() {
            return None;
        }
        Some((checkpoint, snapshot))
    }

    /// 在索引读锁内取检查点与快照并完成内存编码，编码后二次校验无并发预裁或半途补扫。
    /// 返回 `None` 表示当前不可安全落盘；调用方随后可在完全无锁状态下写盘。
    pub fn encode_persistable(
        &self,
        store: &IndexStore,
    ) -> Option<(Vec<u8>, crate::cache::Checkpoint, PrimaryScopeSnapshot)> {
        let payload = {
            let index = store.read();
            self.checkpoint_with_snapshot()
                .map(|(checkpoint, snapshot)| (crate::cache::encode_compact(&index), checkpoint, snapshot))
        }?;
        self.is_persist_safe().then_some(payload)
    }

    /// 仅在退出存盘时调用：在 `path_write_lock` 与 `store.read()` 下原子抓取检查点与索引内容，
    /// 跳过退出前的冗余重映射（`usize::MAX`），并容忍 `sync_data()` 期间前向推进的 `applied`。
    pub fn persist_v7(&self, store: &IndexStore, path: &std::path::Path) {
        if let Err(error) = store.persist_v7_with_locked_snapshot(
            path,
            usize::MAX,
            || self.checkpoint_with_snapshot(),
            |cp| {
                self.is_persist_safe()
                    && self.applied.load(Ordering::Acquire) >= cp.event_id
                    && self.fingerprint.load(Ordering::Acquire) == cp.fingerprint
            },
        ) {
            eprintln!("[Lokii] index cache save failed: {error}");
        }
    }

    /// 由服务线程换入整体重建的索引；`checkpoint` 是重建扫描开始前取的，服务会从其事件 ID 起重放补齐。
    /// 服务已退出时原样交还索引，由调用方自行替换。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn replace(
        &self,
        index: crate::compact_index::CompactIndex,
        checkpoint: crate::cache::Checkpoint,
        snapshot: PrimaryScopeSnapshot,
    ) -> Result<(), Box<crate::compact_index::CompactIndex>> {
        self.replace_with_epoch(index, checkpoint, snapshot)
            .map(|_| ())
    }

    /// 与 `replace` 相同，但额外返回换入后 `IndexStore` 的 `mutation_epoch`，供重建线程无竞态地核验延迟 remmap。
    pub fn replace_with_epoch(
        &self,
        index: crate::compact_index::CompactIndex,
        checkpoint: crate::cache::Checkpoint,
        snapshot: PrimaryScopeSnapshot,
    ) -> Result<u64, Box<crate::compact_index::CompactIndex>> {
        let (done, replaced) = mpsc::channel();
        let cmd = Box::new(ReplaceCommand {
            index,
            checkpoint,
            snapshot,
            done,
        });
        match self.control.send(Control::Replace(cmd)) {
            Ok(()) => Ok(replaced.recv().unwrap_or(0)),
            Err(mpsc::SendError(Control::Replace(cmd))) => Err(Box::new(cmd.index)),
            Err(_) => unreachable!(),
        }
    }
}


/// 启动索引服务线程（无卷隔离的旧全量入口，仅保留给单元测试）。
#[cfg(test)]
pub(in crate::watcher) fn start_watcher<F, P>(
    store: IndexStore,
    config_store: ConfigStore,
    metrics: Arc<WatcherMetrics>,
    resume: Resume,
    scan_lock: Arc<std::sync::Mutex<()>>,
    on_batch: F,
    persist: P,
) -> WatcherHandle
where
    F: Fn(usize) + Send + 'static,
    P: Fn(&[u8], crate::cache::Checkpoint, &PrimaryScopeSnapshot) + Send + 'static,
{
    start_watcher_with_options(
        store,
        config_store,
        metrics,
        resume,
        scan_lock,
        None,
        on_batch,
        persist,
    )
}

/// 主卷监听的隔离与回调选项。
pub struct WatcherOptions {
    pub cache_dir: PathBuf,
    pub persist_v7_path: Option<PathBuf>,
    pub on_config_updated: Option<ConfigUpdatedCallback>,
    pub on_reconcile_progress: Option<ReconcileProgressCallback>,
    pub on_reconcile_ready: Option<Arc<dyn Fn() + Send + Sync>>,
    pub on_reconcile_error: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub on_scope_applied: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// 仅监听并维护本地主索引根；挂载卷目录被隔离交由卷协调器接管，并在配置变更时触发回调。
#[allow(clippy::too_many_arguments)]
pub fn start_primary_watcher<F, P>(
    store: IndexStore,
    config_store: ConfigStore,
    metrics: Arc<WatcherMetrics>,
    resume: Resume,
    scan_lock: Arc<std::sync::Mutex<()>>,
    options: WatcherOptions,
    on_batch: F,
    persist: P,
) -> WatcherHandle
where
    F: Fn(usize) + Send + 'static,
    P: Fn(&[u8], crate::cache::Checkpoint, &PrimaryScopeSnapshot) + Send + 'static,
{
    start_watcher_with_options(
        store,
        config_store,
        metrics,
        resume,
        scan_lock,
        Some(options),
        on_batch,
        persist,
    )
}

#[allow(clippy::too_many_arguments)]
pub(in crate::watcher) fn start_watcher_with_options<F, P>(
    store: IndexStore,
    config_store: ConfigStore,
    metrics: Arc<WatcherMetrics>,
    resume: Resume,
    scan_lock: Arc<std::sync::Mutex<()>>,
    options: Option<WatcherOptions>,
    on_batch: F,
    persist: P,
) -> WatcherHandle
where
    F: Fn(usize) + Send + 'static,
    P: Fn(&[u8], crate::cache::Checkpoint, &PrimaryScopeSnapshot) + Send + 'static,
{
    let (control_tx, control) = mpsc::channel();
    let applied = Arc::new(AtomicU64::new(match &resume {
        Resume::From { event_id, .. } => *event_id,
        Resume::Verify => 0,
    }));
    let initial_config = config_store.read().clone();
    let (
        primary_volumes_dir,
        persist_v7_path,
        on_config_updated,
        on_reconcile_progress,
        on_reconcile_ready,
        on_reconcile_error,
        on_scope_applied,
    ) = match options {
        Some(opts) => (
            Some(opts.cache_dir.join("volumes")),
            opts.persist_v7_path,
            opts.on_config_updated,
            opts.on_reconcile_progress,
            opts.on_reconcile_ready,
            opts.on_reconcile_error,
            opts.on_scope_applied,
        ),
        None => (None, None, None, None, None, None, None),
    };
    let scope = match &primary_volumes_dir {
        Some(volumes_dir) => Scope::new_primary(&initial_config, volumes_dir),
        None => Scope::new(&initial_config),
    };
    let initial_applied_snapshot = match &resume {
        Resume::From {
            saved_snapshot: Some(saved),
            ..
        } => saved.clone(),
        _ => scope.snapshot.clone(),
    };
    let fingerprint = Arc::new(AtomicU64::new(initial_applied_snapshot.fingerprint_fnv1a()));
    let applied_snapshot = Arc::new(RwLock::new(initial_applied_snapshot));
    let pending_snapshot_active = Arc::new(AtomicBool::new(false));
    let scope_dirty_seq = Arc::new(AtomicU64::new(0));
    let applied_scope_seq = Arc::new(AtomicU64::new(0));
    let (init_event_tx, init_event_rx) = mpsc::channel();
    let wake_tx = Arc::new(std::sync::Mutex::new(Some(init_event_tx)));
    let handle = WatcherHandle {
        control: control_tx,
        wake_tx: Arc::clone(&wake_tx),
        applied: Arc::clone(&applied),
        fingerprint: Arc::clone(&fingerprint),
        applied_snapshot: Arc::clone(&applied_snapshot),
        pending_snapshot_active: Arc::clone(&pending_snapshot_active),
        scope_dirty_seq: Arc::clone(&scope_dirty_seq),
        applied_scope_seq: Arc::clone(&applied_scope_seq),
    };
    std::thread::spawn(move || {
        let service = Service {
            store,
            config_store,
            metrics,
            scan_lock,
            on_batch,
            persist,
            scope,
            scope_checked: Instant::now(),
            scope_refreshed: Instant::now(),
            fda_checked: Instant::now(),
            stream: None,
            events: init_event_rx,
            wake_tx,
            control,
            applied,
            fingerprint,
            applied_snapshot,
            pending_snapshot: None,
            pending_prune: false,
            pending_snapshot_active,
            scope_dirty_seq,
            applied_scope_seq,
            pending_scope_seq: None,
            missing_root_since: Vec::new(),
            batch: EventBatcher::default(),
            seen: 0,
            rescans: Vec::new(),
            scope_rescans: Vec::new(),
            root_changed_restart: false,
            full_reconcile: false,
            reconcile_after: 0,
            reconcile_retry: None,
            gap: GapReplay::new(GAP_QUIET),
            catching_up: false,
            persist_after_catchup: false,
            history_done: false,
            history_paths: 0,
            dirty: false,
            last_persist: Instant::now(),
            last_mutation_at: Instant::now(),
            unpersisted_events: 0,
            primary_volumes_dir,
            persist_v7_path,
            last_index_config: initial_config.index,
            on_config_updated,
            on_reconcile_progress,
            on_reconcile_ready,
            on_reconcile_error,
            on_scope_applied,
        };
        service.run(resume);
    });
    handle
}
