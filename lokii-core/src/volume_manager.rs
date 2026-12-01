use crate::cache;
use crate::compact_index::CompactIndex;
use crate::config::{AppConfig, ConfigStore, IndexConfig};
use crate::filter::CompiledFilter;
use crate::fsevents;
use crate::indexer::IndexStore;
use crate::path_utils::{path_starts_with_ci, paths_equal_ci};
use crate::scanner::{self, VolumeScanError};
use crate::scope_diff::{diff_volume_scope, VolumeScopeAction, VolumeScopeSnapshot};
pub use crate::scope_diff::VolumeConfirmReason;
use crate::search::{
    self, MultiSearchResult, SearchShard,
};
use crate::volumes::{
    fstype_supports_persistent_fsevents_journal, is_rotational_device,
    legacy_volume_filter_fingerprint, list_mounted_volumes, list_mounted_volumes_fast,
    normalize_network_source, partition_index_paths, strip_mount_drift_suffix, MountedFsInfo,
    MountedPathTarget, ResolvedMountMatch, VolumeIdentity, VolumeKind, VolumeManifest,
    VolumeRecord,
};
use crate::event_session::{EventBatcher, GapReplay};
use crate::watcher::{
    self, apply_batch, resolve_changes,
    PERSIST_EVENTS, PERSIST_EVERY,
};
use parking_lot::{Condvar, Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 生产环境已有 NSWorkspace 实时挂载/卸载通知，监控线程仅作兜底与网络卷周期重扫触发；
/// 单测保持 3 秒周期避免拉长异步等待测试耗时。
#[cfg(not(test))]
const MONITOR_POLL_INTERVAL: Duration = Duration::from_secs(10);
#[cfg(test)]
const MONITOR_POLL_INTERVAL: Duration = Duration::from_secs(3);
const UNMOUNT_GRACE_PERIOD: Duration = Duration::from_secs(15);
/// shortcut: 固定 4 个卷任务 worker；每个卡死的卷各占住一个，其余卷继续，卷更多且多个同时卡死时仍会排队，按实测再调。
const WORKER_THREADS: usize = 4;
const VOLUME_GAP_QUIET: Duration = Duration::from_secs(2);
const SCAN_PROGRESS_NOTIFY_INTERVAL: Duration = Duration::from_millis(150);

type JournalUuidProvider = Arc<dyn Fn(&Path) -> Option<String> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeState {
    Online,
    Syncing,
    NeedsConfirmation,
    Offline,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeStatusInfo {
    pub volume_id: String,
    pub configured_path: String,
    pub active_path: Option<String>,
    pub display_name: String,
    pub kind: VolumeKind,
    pub state: VolumeState,
    pub entry_count: u64,
    pub last_sync_at: Option<u64>,
    pub is_remounted: bool,
    pub has_cache: bool,
    pub confirm_reason: Option<VolumeConfirmReason>,
    pub scanned_count: u64,
    pub supports_persistent_journal: bool,
    pub update_mode: VolumeUpdateMode,
}

/// 卷内容如何保持最新。`explicit` 表示用户已为该卷单独设置过重扫方式（而非跟随全局默认）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeUpdateMode {
    /// 实时事件流：改动在几秒内进入索引
    Live,
    /// 无实时事件流，按间隔定时重扫
    Periodic { minutes: u64, explicit: bool },
    /// 无实时事件流也不定时重扫：改动只有手动重扫后才能搜到
    Manual {
        reason: ManualUpdateReason,
        explicit: bool,
    },
}

/// 卷无法实时更新的原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualUpdateReason {
    /// 网络共享：其他机器在服务器上的改动不会产生本机文件系统事件
    NetworkShare,
    /// 本地卷没有文件系统事件日志（如以不浏览方式挂载的磁盘映像），无法挂接实时事件流
    NoEventJournal,
}

struct VolumeStreamHandle {
    stream: Arc<Mutex<Option<fsevents::Stream>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for VolumeStreamHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Stop and release the FSEventStream first so the sender channel closes
        // and unblocks the consumer thread before joining.
        drop(self.stream.lock().take());
        if let Some(handle) = self.thread.take() {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

fn str_paths_equal_ci(a: &str, b: &str) -> bool {
    paths_equal_ci(Path::new(a), Path::new(b))
}

#[derive(Clone)]
struct CachePersistence {
    applied_events: usize,
    saved_events: usize,
    last_save: Instant,
}

impl Default for CachePersistence {
    fn default() -> Self {
        Self {
            applied_events: 0,
            saved_events: 0,
            last_save: Instant::now(),
        }
    }
}

impl CachePersistence {
    fn is_due(&self, now: Instant) -> bool {
        self.applied_events.saturating_sub(self.saved_events) >= PERSIST_EVENTS
            || now.duration_since(self.last_save) >= PERSIST_EVERY
    }
}

/// 可克隆：纯状态转移测试可以在转移前后各留一份快照比较
#[derive(Clone)]
struct VolumeSlot {
    volume_id: String,
    configured_path: String,
    /// Prefix reflected in `store`; retained across offline periods so alias searches
    /// and reverse mount rebases know the previous path prefix.
    active_configured_path: String,
    active_mount_root: Option<String>,
    subpath: String,
    display_name: String,
    kind: VolumeKind,
    fstype: String,
    from_name: String,
    identity: VolumeIdentity,
    state: VolumeState,
    entry_count: u64,
    last_sync_at: Option<u64>,
    last_event_id: Option<u64>,
    journal_uuid: Option<String>,
    scope_snapshot: Option<VolumeScopeSnapshot>,
    dirty_upper_bound: bool,
    pending_confirm_reason: Option<VolumeConfirmReason>,
    in_flight_scan_snapshot: Option<VolumeScopeSnapshot>,
    in_flight_prune_snapshot: Option<VolumeScopeSnapshot>,
    stream_snapshot: Option<VolumeScopeSnapshot>,
    scanned_count: Arc<AtomicU64>,
    is_remounted: bool,
    has_cache: bool,
    dirty_cache: bool,
    cache_seq: u64,
    saved_cache_seq: u64,
    cache_persistence: CachePersistence,
    generation: u64,
    cancel_token: Arc<AtomicBool>,
    store: IndexStore,
    /// 实时事件流挂接时所在的代际；句柄本身存放在协调器的事件流表中，槽位因此可以克隆与比较
    attached_stream: Option<u64>,
    /// 本地卷最近一次挂接事件流因缺少事件日志而失败：只能靠定时或手动重扫更新
    stream_unavailable: bool,
    last_rescan_triggered: Option<Instant>,
    /// 最近一次扫描耗时，用于对慢速网络卷做周期重扫自适应冷却，防止扫完立刻再扫
    last_scan_duration: Option<Duration>,
    /// 扫描中遇到临时断连转离线后的下次自动重连探测时刻，防止假离线永久卡死又避免死卷高频重试
    next_reconnect_retry: Option<Instant>,
    unmounting_until: Option<Instant>,
    skip_missing_rescan: bool,
}

impl VolumeSlot {
    /// 新认领的槽位一律从离线开始：尚未核实挂载、无在途工作、无事件流，由本轮对账决定后续状态。
    /// 分片条目数随传入的分片取得（预加载缓存后即为缓存条目数）。
    fn offline(
        volume_id: String,
        configured_path: String,
        active_configured_path: String,
        display_name: String,
        kind: VolumeKind,
        identity: VolumeIdentity,
        store: IndexStore,
    ) -> Self {
        Self {
            volume_id,
            configured_path,
            active_configured_path,
            active_mount_root: None,
            subpath: String::new(),
            display_name,
            kind,
            fstype: String::new(),
            from_name: String::new(),
            identity,
            state: VolumeState::Offline,
            entry_count: store.len() as u64,
            last_sync_at: None,
            last_event_id: None,
            journal_uuid: None,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            in_flight_scan_snapshot: None,
            in_flight_prune_snapshot: None,
            stream_snapshot: None,
            scanned_count: Arc::new(AtomicU64::new(0)),
            is_remounted: false,
            has_cache: false,
            dirty_cache: false,
            cache_seq: 0,
            saved_cache_seq: 0,
            cache_persistence: CachePersistence::default(),
            generation: 0,
            cancel_token: Arc::new(AtomicBool::new(false)),
            store,
            attached_stream: None,
            stream_unavailable: false,
            last_rescan_triggered: None,
            last_scan_duration: None,
            next_reconnect_retry: None,
            unmounting_until: None,
            skip_missing_rescan: false,
        }
    }
}

#[cfg(test)]
impl VolumeSlot {
    /// 测试用槽位：只需给出身份与分片，其余字段取「已挂载在线、无缓存、无在途工作」的默认值，
    /// 测试以结构体更新语法覆盖关心的字段，槽位增删字段时无需逐个改写测试。
    fn for_test(
        volume_id: impl Into<String>,
        configured_path: impl Into<String>,
        kind: VolumeKind,
        identity: VolumeIdentity,
        store: IndexStore,
    ) -> Self {
        let configured_path = configured_path.into();
        let display_name = Path::new(&configured_path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            state: VolumeState::Online,
            active_mount_root: Some(configured_path.clone()),
            entry_count: 0,
            generation: 1,
            ..Self::offline(
                volume_id.into(),
                configured_path.clone(),
                configured_path,
                display_name,
                kind,
                identity,
                store,
            )
        }
    }
}

impl VolumeSlot {
    fn to_record(&self) -> VolumeRecord {
        VolumeRecord {
            volume_id: self.volume_id.clone(),
            configured_path: self.configured_path.clone(),
            active_configured_path: self.active_configured_path.clone(),
            active_mount_root: self.active_mount_root.clone(),
            subpath: self.subpath.clone(),
            display_name: self.display_name.clone(),
            kind: self.kind,
            fstype: self.fstype.clone(),
            identity: self.identity.clone(),
            last_sync_at: self.last_sync_at,
            last_event_id: self.last_event_id,
            journal_uuid: self.journal_uuid.clone(),
            entry_count: self.entry_count,
            scope_snapshot: self.scope_snapshot.clone(),
            dirty_upper_bound: self.dirty_upper_bound,
            pending_confirm_reason: self.pending_confirm_reason,
            dirty_filter: false,
            filter_fingerprint: None,
        }
    }

    /// 卷是否只能靠重扫保持最新（网络共享，或挂不上事件流的本地卷）
    fn needs_rescan_for_updates(&self) -> bool {
        self.kind == VolumeKind::Network || self.stream_unavailable
    }

    fn update_mode(&self, index: &crate::config::IndexConfig) -> VolumeUpdateMode {
        if !self.needs_rescan_for_updates() {
            return VolumeUpdateMode::Live;
        }
        let explicit = index.volume_rescan_setting(&self.configured_path)
            != crate::config::VolumeRescanSetting::Inherit;
        match index.effective_volume_rescan_minutes(&self.configured_path) {
            Some(minutes) => VolumeUpdateMode::Periodic { minutes, explicit },
            None => VolumeUpdateMode::Manual {
                reason: if self.kind == VolumeKind::Network {
                    ManualUpdateReason::NetworkShare
                } else {
                    ManualUpdateReason::NoEventJournal
                },
                explicit,
            },
        }
    }

    fn status_info(&self, index: &crate::config::IndexConfig) -> VolumeStatusInfo {
        let active_path = match self.state {
            VolumeState::Online
            | VolumeState::Syncing
            | VolumeState::NeedsConfirmation
            | VolumeState::Missing => Some(self.active_configured_path.clone()),
            VolumeState::Offline => None,
        };
        VolumeStatusInfo {
            volume_id: self.volume_id.clone(),
            configured_path: self.configured_path.clone(),
            active_path,
            display_name: self.display_name.clone(),
            kind: self.kind,
            state: self.state,
            entry_count: self.entry_count,
            last_sync_at: self.last_sync_at,
            is_remounted: self.is_remounted,
            has_cache: self.has_cache,
            confirm_reason: (self.state == VolumeState::NeedsConfirmation)
                .then_some(self.pending_confirm_reason)
                .flatten(),
            scanned_count: if self.state == VolumeState::Syncing {
                self.scanned_count.load(Ordering::Relaxed)
            } else {
                0
            },
            supports_persistent_journal: self.kind == VolumeKind::LocalExternal
                && fstype_supports_persistent_fsevents_journal(&self.fstype),
            update_mode: self.update_mode(index),
        }
    }

    fn checkpoint(&self) -> Option<cache::Checkpoint> {
        self.last_event_id.map(|event_id| cache::Checkpoint {
            event_id,
            fingerprint: self
                .scope_snapshot
                .as_ref()
                .map_or(0, VolumeScopeSnapshot::fingerprint_fnv1a),
        })
    }

    fn cache_save(&self, volumes_dir: &Path) -> CacheSave {
        CacheSave {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
            cache_seq: self.cache_seq,
            applied_events: self.cache_persistence.applied_events,
            cache_path: volumes_dir.join(format!("{}.cache", self.volume_id)),
            store: self.store.clone(),
            checkpoint: self.checkpoint(),
            then: AfterSave::MarkSaved,
        }
    }

    fn matches_path_or_id(&self, path_or_id: &str) -> bool {
        self.volume_id == path_or_id
            || str_paths_equal_ci(&self.configured_path, path_or_id)
            || str_paths_equal_ci(&self.active_configured_path, path_or_id)
    }

    fn matches_mount_path(&self, mount_path: &Path) -> bool {
        if let Some(mr) = self.active_mount_root.as_deref() {
            path_starts_with_ci(Path::new(mr), mount_path)
                || path_starts_with_ci(Path::new(&self.active_configured_path), mount_path)
        } else {
            path_starts_with_ci(Path::new(&self.active_configured_path), mount_path)
                || path_starts_with_ci(Path::new(&self.configured_path), mount_path)
        }
    }

    fn live_stream_allowed(&self) -> bool {
        self.state == VolumeState::Online
            || (self.state == VolumeState::NeedsConfirmation
                && self
                    .pending_confirm_reason
                    .is_some_and(VolumeConfirmReason::allows_live_stream))
    }
}

struct CoordinatorInner {
    config: AppConfig,
    manifest: VolumeManifest,
    slots: Vec<VolumeSlot>,
    /// 各卷实时事件流句柄（按卷 ID）。句柄析构会 join 线程，必须在锁外释放，故与槽位决策数据分开存放
    streams: HashMap<String, AttachedStream>,
    on_status_change: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 测试观测：执行器统计实际派发的扫描与推进了范围快照的裁剪，决策代码本身不记账
    #[cfg(test)]
    activity: TestActivity,
}

#[cfg(test)]
#[derive(Default)]
struct TestActivity {
    scans_dispatched: usize,
    prunes_committed: usize,
}

struct ScanJob {
    volume_id: String,
    generation: u64,
    kind: VolumeKind,
    fstype: String,
    mount_root: PathBuf,
    subpath: String,
    root: PathBuf,
    target_snapshot: VolumeScopeSnapshot,
    /// 网络卷或用户指定串行扫描的路径：无论设备类型都按单线程扫描
    serial_scan_required: bool,
    /// 设备节点名；是否机械硬盘需查询 IOKit，留到 worker 线程中判定，不在协调器锁内阻塞
    device_name: String,
    scanned_count: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
}

impl ScanJob {
    /// 机械硬盘并发随机读会严重寻道抖动，与网络卷一样改为串行扫描
    fn uses_serial_scan(&self) -> bool {
        self.serial_scan_required || is_rotational_device(&self.device_name)
    }
}

struct AttachStreamJob {
    volume_id: String,
    generation: u64,
    mount_root: PathBuf,
    subpath: String,
    fstype: String,
    active_path: PathBuf,
    since_event_id: Option<u64>,
    stored_journal_uuid: Option<String>,
    require_journal_verify: bool,
    target_snapshot: VolumeScopeSnapshot,
    cancel: Arc<AtomicBool>,
    store: IndexStore,
}

enum WorkerTask {
    Scan(ScanJob),
    AttachStream(AttachStreamJob),
    Prune(PruneJob),
}

impl WorkerTask {
    fn volume_id(&self) -> &str {
        match self {
            WorkerTask::Scan(job) => &job.volume_id,
            WorkerTask::AttachStream(job) => &job.volume_id,
            WorkerTask::Prune(job) => &job.volume_id,
        }
    }

    fn generation(&self) -> u64 {
        match self {
            WorkerTask::Scan(job) => job.generation,
            WorkerTask::AttachStream(job) => job.generation,
            WorkerTask::Prune(job) => job.generation,
        }
    }

    fn is_cancelled(&self) -> bool {
        match self {
            WorkerTask::Scan(job) => job.cancel.load(Ordering::SeqCst),
            WorkerTask::AttachStream(job) => job.cancel.load(Ordering::SeqCst),
            WorkerTask::Prune(job) => job.cancel.load(Ordering::SeqCst),
        }
    }
}

struct WorkerQueueState {
    shutdown: bool,
    queue: VecDeque<WorkerTask>,
    /// 正在执行的卷：同一卷的扫描/挂流串行，不同卷之间并行。
    running: HashSet<String>,
}

struct WorkerQueue {
    state: Mutex<WorkerQueueState>,
    cvar: Condvar,
}

impl WorkerQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(WorkerQueueState {
                shutdown: false,
                queue: VecDeque::new(),
                running: HashSet::new(),
            }),
            cvar: Condvar::new(),
        }
    }

    fn enqueue(&self, task: WorkerTask) {
        if task.is_cancelled() {
            return;
        }
        let mut guard = self.state.lock();
        if guard.shutdown {
            return;
        }
        let vid = task.volume_id();
        let incoming_gen = task.generation();
        let incoming_is_attach = matches!(task, WorkerTask::AttachStream(_));
        if guard.queue.iter().any(|existing| {
            existing.volume_id() == vid
                && !existing.is_cancelled()
                && (existing.generation() > incoming_gen
                    // 挂接事件流不得顶掉同代际的扫描或裁剪：被顶掉的裁剪不会再被排入（在途快照仍在），
                    // 而扫描与裁剪完成后都会按需重新挂接事件流
                    || (incoming_is_attach
                        && existing.generation() == incoming_gen
                        && !matches!(existing, WorkerTask::AttachStream(_))))
        }) {
            return;
        }
        guard.queue.retain(|existing| existing.volume_id() != vid);
        guard.queue.push_back(task);
        self.cvar.notify_all();
    }

    fn remove_volume(&self, volume_id: &str) {
        let mut guard = self.state.lock();
        guard.queue.retain(|existing| existing.volume_id() != volume_id);
    }

    /// 取出首个所属卷当前不在执行的任务，并把它标记为执行中。
    /// 返回的 guard 在 drop 时释放标记，调用方无法忘记释放。
    fn pop_blocking(&self) -> Option<(WorkerTask, RunningTaskGuard<'_>)> {
        let mut guard = self.state.lock();
        loop {
            if let Some(idx) = guard
                .queue
                .iter()
                .position(|task| !guard.running.contains(task.volume_id()))
            {
                let task = guard.queue.remove(idx)?;
                let volume_id = task.volume_id().to_string();
                guard.running.insert(volume_id.clone());
                return Some((
                    task,
                    RunningTaskGuard {
                        queue: self,
                        volume_id,
                    },
                ));
            }
            if guard.shutdown {
                return None;
            }
            self.cvar.wait(&mut guard);
        }
    }

    fn finish(&self, volume_id: &str) {
        let mut guard = self.state.lock();
        guard.running.remove(volume_id);
        self.cvar.notify_all();
    }

    fn shutdown(&self) {
        let mut guard = self.state.lock();
        guard.shutdown = true;
        guard.queue.clear();
        self.cvar.notify_all();
    }

    #[cfg(test)]
    fn wait_for_idle(&self, timeout: Duration) -> bool {
        let mut guard = self.state.lock();
        let deadline = Instant::now() + timeout;
        while !guard.shutdown && (!guard.queue.is_empty() || !guard.running.is_empty()) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || self.cvar.wait_for(&mut guard, remaining).timed_out() {
                return guard.shutdown || (guard.queue.is_empty() && guard.running.is_empty());
            }
        }
        true
    }
}

struct CacheSave {
    volume_id: String,
    generation: u64,
    cache_seq: u64,
    applied_events: usize,
    cache_path: PathBuf,
    store: IndexStore,
    checkpoint: Option<cache::Checkpoint>,
    then: AfterSave,
}

struct ShardSnapshot {
    store: IndexStore,
    configured_path: String,
    active_configured_path: String,
    display_name: String,
    is_offline: bool,
}

struct PruneJob {
    volume_id: String,
    generation: u64,
    configured_path: String,
    active_configured_path: String,
    target_snapshot: VolumeScopeSnapshot,
    clear_filter_widened: bool,
    reattach_stream_after: bool,
    cancel: Arc<AtomicBool>,
    store: IndexStore,
}

struct AttachedStream {
    generation: u64,
    handle: VolumeStreamHandle,
}

/// 停止某卷在指定代际挂接的事件流；若期间已换上更新代际的流则不受影响
struct StreamStop {
    volume_id: String,
    generation: u64,
}

impl CoordinatorInner {
    /// 摘下与停止请求代际一致的事件流句柄，交由调用方在锁外释放
    fn detach_streams(&mut self, stops: Vec<StreamStop>) -> Vec<VolumeStreamHandle> {
        stops
            .into_iter()
            .filter_map(|stop| {
                let matches = self
                    .streams
                    .get(&stop.volume_id)
                    .is_some_and(|attached| attached.generation == stop.generation);
                matches
                    .then(|| self.streams.remove(&stop.volume_id))
                    .flatten()
                    .map(|attached| attached.handle)
            })
            .collect()
    }

    fn drain_streams(&mut self) -> Vec<VolumeStreamHandle> {
        self.streams.drain().map(|(_, attached)| attached.handle).collect()
    }
}

/// 决策中停止槽位的实时事件流：只记录停止请求，句柄在执行副作用时于锁外释放
fn stop_attached_stream(slot: &mut VolumeSlot, effects: &mut TransitionEffects) {
    if let Some(generation) = slot.attached_stream.take() {
        effects.streams_to_stop.push(StreamStop {
            volume_id: slot.volume_id.clone(),
            generation,
        });
    }
}

/// 被取消的在途工作：旧取消令牌在锁外统一置位。
/// 延后置位是安全的：所有提交点都在锁内复核代际，代际已推进的旧 worker 结果一律丢弃。
struct CancelledWork {
    volume_id: String,
    token: Arc<AtomicBool>,
}

#[derive(Default)]
struct TransitionEffects {
    handles_to_drop: Vec<VolumeStreamHandle>,
    streams_to_stop: Vec<StreamStop>,
    cancelled: Vec<CancelledWork>,
    files_to_delete: Vec<(String, PathBuf)>,
    cache_saves: Vec<CacheSave>,
    tasks: Vec<WorkerTask>,
    save_manifest: bool,
    notify: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 推进了范围快照的裁剪提交数，仅供测试观测
    #[cfg(test)]
    prunes_committed: usize,
}

impl TransitionEffects {
    fn push_cache_delete(&mut self, volume_id: String, cache_path: PathBuf) {
        if !self.files_to_delete.iter().any(|(vid, _)| vid == &volume_id) {
            self.files_to_delete.push((volume_id, cache_path));
        }
    }
}

/// 在路径锁内写缓存文件，返回每次保存的结果交回转移处理；写盘与编码都不持有协调器写锁
fn save_caches(inner: &Arc<RwLock<CoordinatorInner>>, saves: Vec<CacheSave>) -> Vec<CacheSaveFinished> {
    saves
        .into_iter()
        .map(|save| {
            let path_lock = cache::path_write_lock(&save.cache_path);
            let _path_guard = path_lock.lock();
            let snapshot_meta = {
                let guard = inner.read();
                guard
                    .slots
                    .iter()
                    .find(|s| s.volume_id == save.volume_id && s.generation == save.generation)
                    .map(|s| (s.cache_seq, s.saved_cache_seq, s.dirty_cache, s.checkpoint()))
            };
            let outcome = match snapshot_meta {
                None => SaveOutcome::Skipped,
                Some((current_seq, saved_seq, dirty_cache, _))
                    if !dirty_cache && saved_seq >= save.cache_seq && saved_seq >= current_seq =>
                {
                    SaveOutcome::AlreadySaved
                }
                Some((current_seq, _, _, current_cp)) => {
                    let target_seq = current_seq.max(save.cache_seq);
                    // 仅在短读锁内完成内存字节编码，立即释放读锁后再落盘与 sync_data()，避免阻塞增量写入与并发搜索
                    let encoded = {
                        let guard = save.store.read();
                        cache::encode_compact(&guard)
                    };
                    match cache::save_encoded_compact_unlocked(
                        &encoded,
                        current_cp.or(save.checkpoint),
                        &save.cache_path,
                    ) {
                        Ok(()) => SaveOutcome::Saved { cache_seq: target_seq },
                        Err(_) => SaveOutcome::Failed,
                    }
                }
            };
            CacheSaveFinished {
                volume_id: save.volume_id,
                generation: save.generation,
                applied_events: save.applied_events,
                cache_path: save.cache_path,
                outcome,
                then: save.then,
            }
        })
        .collect()
}

/// Removes an orphan shard cache file under its per-path lock only after re-verifying
/// that no active slot or manifest record has reclaimed `volume_id` in the meantime.
fn unlink_orphan_cache_if_still_absent(
    inner: &Arc<RwLock<CoordinatorInner>>,
    volume_id: &str,
    cache_path: &Path,
) {
    let path_lock = cache::path_write_lock(cache_path);
    let _path_guard = path_lock.lock();
    let still_orphan = {
        let guard = inner.read();
        !guard.slots.iter().any(|s| s.volume_id == volume_id)
            && !guard
                .manifest
                .records
                .iter()
                .any(|r| r.volume_id == volume_id)
    };
    if still_orphan {
        let _ = std::fs::remove_file(cache_path);
    }
}

fn save_latest_manifest_locked(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Mutex<()>,
    volumes_dir: &Path,
) {
    // 先取文件写入锁再读内存快照：并发写盘时后写的一方必然写出更新的快照，不会被旧快照覆盖
    let _guard = manifest_save_lock.lock();
    let latest_manifest = inner.read().manifest.clone();
    let _ = latest_manifest.save_atomic(volumes_dir);
}

impl TransitionEffects {
    /// 按固定顺序执行：通知在途 worker 停止 → 撤回排队任务 → 释放事件流 → 删除孤儿缓存
    /// → 保存分片缓存，并就地执行写盘后续动作产生的副作用（其中的 manifest 写入并入下一步，只写一次）
    /// → 保存 manifest（必须晚于缓存，manifest 不得领先于磁盘上的分片）→ 入队新任务 → 通知界面。
    fn execute(
        mut self,
        inner: &Arc<RwLock<CoordinatorInner>>,
        manifest_save_lock: &Mutex<()>,
        volumes_dir: &Path,
        queue: &WorkerQueue,
    ) {
        for work in std::mem::take(&mut self.cancelled) {
            work.token.store(true, Ordering::SeqCst);
            queue.remove_volume(&work.volume_id);
        }
        let stops = std::mem::take(&mut self.streams_to_stop);
        let stopped = if stops.is_empty() {
            Vec::new()
        } else {
            inner.write().detach_streams(stops)
        };
        drop(stopped);
        drop(std::mem::take(&mut self.handles_to_drop));
        for (volume_id, path) in std::mem::take(&mut self.files_to_delete) {
            unlink_orphan_cache_if_still_absent(inner, &volume_id, &path);
        }
        // 缓存写盘结果交回转移：需要等缓存落盘的决策（推进记录、扫描上线、裁剪提交）在这里完成
        for finished in save_caches(inner, std::mem::take(&mut self.cache_saves)) {
            let event = WorkerEvent::CacheSaveFinished(Box::new(finished));
            let mut follow_up = on_completion(&mut inner.write(), event, volumes_dir, Instant::now()).effects;
            self.save_manifest |= std::mem::take(&mut follow_up.save_manifest);
            follow_up.execute(inner, manifest_save_lock, volumes_dir, queue);
        }
        if self.save_manifest {
            save_latest_manifest_locked(inner, manifest_save_lock, volumes_dir);
        }
        #[cfg(test)]
        {
            let scans = self.tasks.iter().filter(|t| matches!(t, WorkerTask::Scan(_))).count();
            if scans > 0 || self.prunes_committed > 0 {
                let mut guard = inner.write();
                guard.activity.scans_dispatched += scans;
                guard.activity.prunes_committed += self.prunes_committed;
            }
        }
        for task in std::mem::take(&mut self.tasks) {
            queue.enqueue(task);
        }
        if let Some(cb) = self.notify.take() {
            cb();
        }
    }
}

impl Drop for TransitionEffects {
    /// 未经执行就被丢弃的副作用（如早退路径或测试只检查决策结果）仍须让旧 worker 停下，避免白白扫完整个卷
    fn drop(&mut self) {
        for work in &self.cancelled {
            work.token.store(true, Ordering::SeqCst);
        }
    }
}

/// Manages mounted external/network volume slots, offline caches, remount rebasing,
/// and non-blocking search aggregation across primary and volume shards.
pub struct VolumeCoordinator {
    cache_dir: PathBuf,
    inner: Arc<RwLock<CoordinatorInner>>,
    /// 只串行化 manifest 文件写入：多个线程同时写盘时，后写的一方总是写出最新的内存快照。
    /// 「缓存先于 manifest」由缓存保存的后续动作保证，不依赖这把锁
    manifest_save_lock: Arc<Mutex<()>>,
    mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    fast_mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    journal_uuid_provider: JournalUuidProvider,
    /// 挂载瞬间等待 `fseventsd` 加载卷 `.fseventsd/fseventsd-uuid` 的最大退避窗口（生产环境 3s，单测默认 0）。
    journal_ready_wait: Duration,
    worker_queue: Arc<WorkerQueue>,
    worker_threads: Mutex<Vec<JoinHandle<()>>>,
    monitor_stop: Arc<(Mutex<bool>, Condvar)>,
    monitor_thread: Mutex<Option<JoinHandle<()>>>,
}

const JOURNAL_READY_MAX_WAIT: Duration = Duration::from_secs(3);

impl VolumeCoordinator {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self::with_providers(
            cache_dir,
            Arc::new(list_mounted_volumes),
            Arc::new(list_mounted_volumes_fast),
            Arc::new(fsevents::journal_uuid_for_path),
            JOURNAL_READY_MAX_WAIT,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_mount_lister(
        cache_dir: PathBuf,
        mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    ) -> Self {
        let fast_mount_lister = Arc::clone(&mount_lister);
        Self::with_providers(
            cache_dir,
            mount_lister,
            fast_mount_lister,
            Arc::new(fsevents::journal_uuid_for_path),
            Duration::ZERO,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_mount_and_fda_lister(
        cache_dir: PathBuf,
        mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
        _fda_checker: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        let fast_mount_lister = Arc::clone(&mount_lister);
        Self::with_providers(
            cache_dir,
            mount_lister,
            fast_mount_lister,
            Arc::new(fsevents::journal_uuid_for_path),
            Duration::ZERO,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_mount_and_journal_provider(
        cache_dir: PathBuf,
        mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
        journal_uuid_provider: JournalUuidProvider,
    ) -> Self {
        let fast_mount_lister = Arc::clone(&mount_lister);
        Self::with_providers(
            cache_dir,
            mount_lister,
            fast_mount_lister,
            journal_uuid_provider,
            Duration::ZERO,
        )
    }

    fn with_providers(
        cache_dir: PathBuf,
        mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
        fast_mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
        journal_uuid_provider: JournalUuidProvider,
        journal_ready_wait: Duration,
    ) -> Self {
        let default_cfg = AppConfig::default();
        let inner = Arc::new(RwLock::new(CoordinatorInner {
            config: default_cfg,
            manifest: VolumeManifest::default(),
            slots: Vec::new(),
            streams: HashMap::new(),
            on_status_change: None,
            #[cfg(test)]
            activity: TestActivity::default(),
        }));
        let worker_queue = Arc::new(WorkerQueue::new());
        Self {
            cache_dir,
            inner,
            manifest_save_lock: Arc::new(Mutex::new(())),
            mount_lister,
            fast_mount_lister,
            journal_uuid_provider,
            journal_ready_wait,
            worker_queue,
            worker_threads: Mutex::new(Vec::new()),
            monitor_stop: Arc::new((Mutex::new(false), Condvar::new())),
            monitor_thread: Mutex::new(None),
        }
    }

    fn volumes_dir(&self) -> PathBuf {
        crate::primary_index::volumes_dir(&self.cache_dir)
    }

    fn ensure_worker_started(&self) {
        let mut guard = self.worker_threads.lock();
        if !guard.is_empty() {
            return;
        }
        for index in 0..WORKER_THREADS {
            let inner = Arc::clone(&self.inner);
            let manifest_save_lock = Arc::clone(&self.manifest_save_lock);
            let queue = Arc::clone(&self.worker_queue);
            let mount_lister = Arc::clone(&self.mount_lister);
            let journal_uuid_provider = Arc::clone(&self.journal_uuid_provider);
            let journal_ready_wait = self.journal_ready_wait;
            let volumes_dir = self.volumes_dir();
            let handle = std::thread::Builder::new()
                .name(format!("volume-worker-{index}"))
                .spawn(move || {
                    run_worker_loop(
                        inner,
                        manifest_save_lock,
                        queue,
                        mount_lister,
                        journal_uuid_provider,
                        journal_ready_wait,
                        volumes_dir,
                    )
                })
                .expect("spawn volume-worker");
            guard.push(handle);
        }
    }

    fn execute_effects(&self, effects: TransitionEffects) {
        if !effects.tasks.is_empty() {
            self.ensure_worker_started();
        }
        let volumes_dir = self.volumes_dir();
        effects.execute(
            &self.inner,
            &self.manifest_save_lock,
            &volumes_dir,
            &self.worker_queue,
        );
    }

    pub fn peek_has_any_cache(&self, config: &AppConfig) -> bool {
        if crate::primary_index::cache_file(&self.cache_dir).exists() {
            return true;
        }
        let volumes_dir = self.volumes_dir();
        let manifest = VolumeManifest::load_from_dir(&volumes_dir);
        let configured: Vec<PathBuf> = config
            .index
            .index_paths
            .iter()
            .map(|raw| crate::config::expand_tilde(raw))
            .collect();
        manifest.records.iter().any(|record| {
            let configured_match = configured
                .iter()
                .any(|p| paths_equal_ci(p, Path::new(&record.configured_path)));
            configured_match
                && volumes_dir
                    .join(format!("{}.cache", record.volume_id))
                    .exists()
        })
    }

    /// Return mounted filesystems via the coordinator's mount lister.
    pub fn mounted_volumes(&self) -> Vec<MountedFsInfo> {
        (self.mount_lister)()
    }

    /// 轻量挂载表查询（生产环境仅读取内核 `getfsstat(MNT_NOWAIT)`，跳过外置卷 UUID `getattrlist`），
    /// 供文件打开/定位可达性校验调用，避免唤醒休眠机械硬盘。
    pub fn mounted_volumes_fast(&self) -> Vec<MountedFsInfo> {
        (self.fast_mount_lister)()
    }

    /// 打开、显示于访达等动作前的可达性守卫：目标位于离线或未挂载的卷上时返回原因。
    /// 只读取槽位状态与免 getattrlist 的轻量挂载快照，绝不唤醒休眠外置机械硬盘或挂起的网络卷。
    pub fn ensure_path_accessible(&self, path: &str) -> Result<(), String> {
        let statuses = self.statuses();
        let live_mounts = self.mounted_volumes_fast();
        crate::path_access::ensure_path_accessible_with(path, &statuses, &live_mounts, &|top_entry| {
            crate::path_access::read_volumes_boot_symlink(top_entry, &live_mounts)
        })
    }

    /// 基于当前卷状态快照的离线路径判定器，供路径诊断在一次调用内反复使用
    pub fn offline_volume_probe(&self) -> impl Fn(&Path) -> bool {
        let statuses = self.statuses();
        let live_mounts = self.mounted_volumes_fast();
        move |candidate: &Path| {
            crate::path_access::is_offline_volume_path(candidate, &statuses, &live_mounts)
        }
    }

    pub fn initialize(
        &self,
        config: &AppConfig,
        on_status_change: Arc<dyn Fn() + Send + Sync>,
    ) -> u64 {
        let volumes_dir = self.volumes_dir();
        let manifest = VolumeManifest::load_from_dir(&volumes_dir);
        let mounts = (self.mount_lister)();

        let old_handles = {
            let mut inner = self.inner.write();
            for slot in inner.slots.drain(..) {
                slot.cancel_token.store(true, Ordering::SeqCst);
            }
            let handles = inner.drain_streams();
            inner.config = config.clone();
            inner.manifest = manifest;
            inner.on_status_change = Some(on_status_change);
            handles
        };
        let mut applied = apply_event(&self.inner, &mounts, &volumes_dir, SlotEvent::MountsRefreshed, Instant::now());
        applied.effects.handles_to_drop.extend(old_handles);
        self.execute_effects(applied.effects);
        applied.outcome.loaded_entries
    }

    pub fn start_monitor(
        &self,
        config_store: ConfigStore,
        on_status_change: Arc<dyn Fn() + Send + Sync>,
    ) {
        let mut guard = self.monitor_thread.lock();
        if guard.is_some() {
            return;
        }
        self.inner.write().on_status_change = Some(on_status_change);

        let inner = Arc::clone(&self.inner);
        let manifest_save_lock = Arc::clone(&self.manifest_save_lock);
        let mount_lister = Arc::clone(&self.mount_lister);
        let fast_mount_lister = Arc::clone(&self.fast_mount_lister);
        let worker_queue = Arc::clone(&self.worker_queue);
        let volumes_dir = self.volumes_dir();
        let stop = Arc::clone(&self.monitor_stop);
        // Start worker thread unconditionally when monitor is active so monitor-detected mounts can enqueue scans.
        self.ensure_worker_started();

        let handle = std::thread::Builder::new()
            .name("volume-monitor".to_string())
            .spawn(move || {
                let (lock, cvar) = &*stop;
                let mut last_fast_sig: Option<Vec<(String, String, String, bool)>> = None;
                let mut last_mounts: Option<Vec<MountedFsInfo>> = None;
                let mut last_index_cfg: Option<IndexConfig> = None;
                loop {
                    {
                        let mut stopped = lock.lock();
                        if *stopped {
                            break;
                        }
                        let _ = cvar.wait_for(&mut stopped, MONITOR_POLL_INTERVAL);
                        if *stopped {
                            break;
                        }
                    }

                    let (cfg_changed, cfg_opt) = {
                        let guard = config_store.read();
                        if last_index_cfg.as_ref() == Some(&guard.index) {
                            (false, None)
                        } else {
                            let inner_guard = inner.read();
                            if inner_guard.config.index == guard.index {
                                // 已由前序 on_config_updated 完成对账，仅同步本地游标避免重复全量对账
                                last_index_cfg = Some(guard.index.clone());
                                (false, None)
                            } else {
                                (true, Some(guard.clone()))
                            }
                        }
                    };

                    // 先通过零 getattrlist 的轻量挂载表探测是否发生挂载点/设备变化，避免定期唤醒休眠机械硬盘
                    let fast_mounts = (fast_mount_lister)();
                    let fast_sig: Vec<(String, String, String, bool)> = fast_mounts
                        .iter()
                        .map(|m| {
                            (
                                m.mount_point.clone(),
                                m.from_name.clone(),
                                m.fstype.clone(),
                                m.is_local,
                            )
                        })
                        .collect();
                    // 只比较本线程上次看到的挂载表不够：两次轮询之间经通知插回、又无通知拔掉的盘，
                    // 挂载表看起来没变，协调器却仍认为它在线
                    let slots_out_of_sync = slots_believe_vanished_mounts(&inner.read().slots, &fast_mounts);
                    let fast_changed = last_fast_sig.as_ref() != Some(&fast_sig) || slots_out_of_sync;

                    let now = Instant::now();
                    let has_pending_grace_or_retry = {
                        let guard = inner.read();
                        guard.slots.iter().any(|slot| {
                            slot.unmounting_until.is_some()
                                || (slot.state == VolumeState::Offline
                                    && slot.next_reconnect_retry.is_some_and(|until| now >= until))
                        })
                    };

                    if cfg_changed {
                        let mounts = (mount_lister)();
                        let cfg = cfg_opt.unwrap_or_else(|| config_store.read().clone());
                        last_index_cfg = Some(cfg.index.clone());
                        last_fast_sig = Some(fast_sig);
                        last_mounts = Some(mounts.clone());
                        apply_event(&inner, &mounts, &volumes_dir, SlotEvent::ConfigUpdated { config: &cfg }, now)
                            .effects
                            .execute(&inner, &manifest_save_lock, &volumes_dir, &worker_queue);
                    } else if fast_changed || has_pending_grace_or_retry {
                        let mounts = (mount_lister)();
                        let mounts_changed = last_mounts.as_ref() != Some(&mounts);
                        last_fast_sig = Some(fast_sig);
                        let needs_slot_reconcile = {
                            let guard = inner.read();
                            guard.slots.iter().any(|slot| {
                                slot.unmounting_until.is_some()
                                    || (slot.state == VolumeState::Offline
                                        && slot
                                            .next_reconnect_retry
                                            .is_none_or(|until| now >= until)
                                        && resolve_slot_mount(slot, &mounts).is_some())
                            })
                        };
                        if mounts_changed || needs_slot_reconcile || slots_out_of_sync {
                            last_mounts = Some(mounts.clone());
                            apply_event(&inner, &mounts, &volumes_dir, SlotEvent::MountsRefreshed, now)
                                .effects
                                .execute(
                                &inner,
                                &manifest_save_lock,
                                &volumes_dir,
                                &worker_queue,
                            );
                        }
                    }

                    // 无实时事件流的卷（网络共享、缺少事件日志的本地卷）按各自的重扫设置定时重扫
                    {
                        let now_unix = current_unix_secs();
                        let any_due = {
                            let guard = inner.read();
                            guard.slots.iter().any(|slot| {
                                slot_rescan_due(slot, &guard.config.index, now, now_unix)
                            })
                        };
                        if any_due {
                            apply_event(&inner, &[], &volumes_dir, SlotEvent::RescanTick { now_unix }, now)
                                .effects
                                .execute(
                                &inner,
                                &manifest_save_lock,
                                &volumes_dir,
                                &worker_queue,
                            );
                        }
                    }

                    persist_dirty_caches(&inner, &manifest_save_lock, &volumes_dir, &worker_queue);
                }
            })
            .expect("spawn volume-monitor");
        *guard = Some(handle);
    }

    /// 测试便捷入口：默认过滤与相关度排序，返回结果元组
    #[cfg(test)]
    pub fn search(
        &self,
        primary: &IndexStore,
        query: &str,
        mode: search::SearchMode,
        case_sensitivity: search::CaseSensitivity,
        max_results: usize,
        include_offline: bool,
    ) -> (Vec<MultiSearchResult>, bool, Option<String>, search::SearchMode) {
        let request = search::SearchRequest {
            mode,
            case_sensitivity,
            ..search::SearchRequest::new(query, max_results)
        };
        self.search_all(primary, &request, include_offline).into_parts()
    }

    /// 检索主索引与全部已配置卷分片（`include_offline` 控制是否包含已断开卷的离线缓存）
    pub fn search_all(
        &self,
        primary: &IndexStore,
        request: &search::SearchRequest<'_>,
        include_offline: bool,
    ) -> search::SearchOutcome<MultiSearchResult> {
        // Snapshot slot stores under a short read lock, then release coordinator lock before reading
        // indexes or invoking search::dispatch_multi_with_sort.
        let snapshots: Vec<ShardSnapshot> = {
            let inner = self.inner.read();
            inner
                .slots
                .iter()
                .map(|slot| ShardSnapshot {
                    store: slot.store.clone(),
                    configured_path: slot.configured_path.clone(),
                    active_configured_path: slot.active_configured_path.clone(),
                    display_name: slot.display_name.clone(),
                    // NeedsConfirmation 保持旧缓存在线可搜（is_offline = false）
                    is_offline: matches!(slot.state, VolumeState::Offline | VolumeState::Missing),
                })
                .collect()
        };

        let primary_guard = primary.read();
        let slot_guards: Vec<_> = snapshots.iter().map(|s| s.store.read()).collect();
        let mut shards: Vec<SearchShard<'_>> = Vec::with_capacity(slot_guards.len() + 1);

        shards.push(SearchShard {
            index: &primary_guard,
            configured_path: None,
            active_path: None,
            volume_name: None,
            is_offline: false,
        });

        for (snap, guard) in snapshots.iter().zip(slot_guards.iter()) {
            shards.push(SearchShard {
                index: guard,
                configured_path: Some(snap.configured_path.as_str()),
                active_path: Some(snap.active_configured_path.as_str()),
                volume_name: Some(snap.display_name.as_str()),
                is_offline: snap.is_offline,
            });
        }

        search::search_shards(&shards, request, include_offline)
    }

    /// 挂载表探测与执行副作用由适配层负责，决策统一交给 `transition`
    fn handle_event(&self, event: SlotEvent<'_>) -> EventOutcome {
        let mounts = if event.needs_mounts() { (self.mount_lister)() } else { Vec::new() };
        let applied = apply_event(&self.inner, &mounts, &self.volumes_dir(), event, Instant::now());
        self.execute_effects(applied.effects);
        applied.outcome
    }

    pub fn notify_volume_mounted(&self, mount_path: &Path) {
        self.handle_event(SlotEvent::Mounted { mount_path });
    }

    pub fn notify_volume_will_unmount(&self, mount_path: &Path) {
        self.handle_event(SlotEvent::WillUnmount { mount_path });
    }

    pub fn notify_volume_did_unmount(&self, mount_path: &Path) {
        self.handle_event(SlotEvent::DidUnmount { mount_path });
    }

    pub fn on_config_updated(&self, new_config: &AppConfig) {
        // 外置卷完全不受本地 FDA 权限影响，仅按 IndexConfig 变更对账；
        // 内部已与目标索引配置一致时连挂载表也不探测，转移内部还会在锁内再次复核
        if self.inner.read().config.index == new_config.index {
            return;
        }
        self.handle_event(SlotEvent::ConfigUpdated { config: new_config });
    }

    pub fn clear_volume_cache(&self, path_or_id: &str) -> Result<bool, String> {
        Ok(self.handle_event(SlotEvent::ClearCache { path_or_id }).accepted > 0)
    }

    pub fn rescan_volume(&self, path_or_id: &str) -> Result<bool, String> {
        Ok(self.handle_event(SlotEvent::Rescan { path_or_id }).accepted > 0)
    }

    /// 确认并启动单个处于 `NeedsConfirmation` 状态的卷扫描。
    pub fn confirm_volume_scan(&self, path_or_id: &str) -> Result<bool, String> {
        Ok(self.handle_event(SlotEvent::Confirm { path_or_id }).accepted > 0)
    }

    /// 一键确认所有当前在线且处于 `NeedsConfirmation` 状态的卷，返回实际启动的卷数量。
    pub fn confirm_all_pending_volume_scans(&self) -> u32 {
        self.handle_event(SlotEvent::ConfirmAll).accepted
    }

    /// 取消指定正在扫描的外置卷/网络卷，无损保留原有缓存与待确认原因。
    pub fn cancel_volume_scan(&self, path_or_id: &str) -> Result<bool, String> {
        Ok(self.handle_event(SlotEvent::Cancel { path_or_id }).accepted > 0)
    }

    /// 卷的展示信息（如更新方式）随配置变化而变化时，通知界面刷新卷状态
    pub fn notify_status_listeners(&self) {
        let notify = self.inner.read().on_status_change.clone();
        if let Some(cb) = notify {
            cb();
        }
    }

    pub fn statuses(&self) -> Vec<VolumeStatusInfo> {
        let inner = self.inner.read();
        inner
            .slots
            .iter()
            .map(|slot| slot.status_info(&inner.config.index))
            .collect()
    }

    pub(crate) fn manifest_snapshot(&self) -> VolumeManifest {
        self.inner.read().manifest.clone()
    }

    pub fn total_entry_count(&self, primary: &IndexStore) -> u64 {
        let vol_sum: u64 = self
            .inner
            .read()
            .slots
            .iter()
            .map(|s| s.store.len() as u64)
            .sum();
        primary.len() as u64 + vol_sum
    }

    /// 导出当前已加载缓存的非空卷分片存储句柄快照，供后台预热线程在无锁状态下独立预热，
    /// 不持有 `Arc<VolumeCoordinator>` 强引用以免干扰协调器析构生命周期。
    pub(crate) fn loaded_stores(&self) -> Vec<IndexStore> {
        self.inner
            .read()
            .slots
            .iter()
            .filter(|slot| slot.has_cache && !slot.store.is_empty())
            .map(|slot| slot.store.clone())
            .collect()
    }

    /// 为当前已加载缓存的所有卷分片预热查询侧索引（CSR/签名/排序表），消除外置与离线卷首次搜索冷启动毛刺。
    pub fn warm_query_indexes(&self) {
        for store in self.loaded_stores() {
            store.warm_query_index();
        }
    }

    /// 退出前落盘：先写全部脏分片缓存，记录只在对应缓存确实落盘后推进，manifest 最后写入
    pub fn persist_all(&self) {
        let volumes_dir = self.volumes_dir();
        let effects = plan_persist(&mut self.inner.write(), &volumes_dir, Instant::now(), false);
        self.execute_effects(effects);
    }

    #[cfg(test)]
    pub(crate) fn prunes_committed(&self) -> usize {
        self.inner.read().activity.prunes_committed
    }

    #[cfg(test)]
    pub(crate) fn scans_dispatched(&self) -> usize {
        self.inner.read().activity.scans_dispatched
    }

    #[cfg(test)]
    pub(crate) fn wait_for_workers_idle(&self, timeout: Duration) -> bool {
        self.worker_queue.wait_for_idle(timeout)
    }

    #[cfg(test)]
    pub(crate) fn slot_cancel_token(&self, volume_id: &str) -> Option<Arc<AtomicBool>> {
        self.inner
            .read()
            .slots
            .iter()
            .find(|s| s.volume_id == volume_id)
            .map(|s| Arc::clone(&s.cancel_token))
    }

    #[cfg(test)]
    pub(crate) fn slot_generation(&self, configured_path: &str) -> Option<u64> {
        self.inner
            .read()
            .slots
            .iter()
            .find(|s| str_paths_equal_ci(&s.configured_path, configured_path))
            .map(|s| s.generation)
    }
}

impl Drop for VolumeCoordinator {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.monitor_stop;
            *lock.lock() = true;
            cvar.notify_all();
        }
        self.worker_queue.shutdown();

        // Cancel in-flight scans and extract FSEventStream handles under the write lock,
        // then drop handles and join background threads outside any lock.
        let handles_to_drop: Vec<VolumeStreamHandle> = {
            let mut inner = self.inner.write();
            for slot in &mut inner.slots {
                slot.cancel_token.store(true, Ordering::SeqCst);
                slot.generation = slot.generation.wrapping_add(1);
                slot.attached_stream = None;
            }
            inner.drain_streams()
        };
        drop(handles_to_drop);

        let current_tid = std::thread::current().id();
        if let Some(handle) = self.monitor_thread.lock().take() {
            if handle.thread().id() != current_tid {
                let _ = handle.join();
            }
        }
        for handle in self.worker_threads.lock().drain(..) {
            if handle.thread().id() != current_tid {
                let _ = handle.join();
            }
        }
    }
}

struct PreloadedCache {
    compact: CompactIndex,
    checkpoint: Option<cache::Checkpoint>,
}

/// 对账所需、必须在锁外备好的输入：挂载路径划分（读取 /Volumes 入口符号链接，挂起的网络卷上可能阻塞）
/// 与按需预读的分片缓存（磁盘读取与解码）。记录备料时依据的配置与 manifest 路径集合，
/// 转移在写锁内据此复核输入是否仍然对应当前状态，过期则由调用方重新备料，决策本身不做任何 I/O。
#[derive(Default)]
struct ReconcileInputs {
    partition: Option<crate::volumes::PathPartition>,
    basis_index: Option<IndexConfig>,
    basis_manifest_paths: Vec<String>,
    preloaded: HashMap<String, PreloadedCache>,
    /// 已检查过磁盘缓存文件的卷 ID（无论文件是否存在），用于区分「没有缓存」与「没来得及预读」
    probed: HashSet<String>,
}

fn manifest_path_keys(manifest: &VolumeManifest) -> Vec<String> {
    let mut keys: Vec<String> = manifest
        .records
        .iter()
        .map(|r| r.configured_path.to_ascii_lowercase())
        .collect();
    keys.sort();
    keys
}

/// 对账可能需要从磁盘载入缓存的卷 ID：目标当前挂载身份，以及 manifest 记录的旧身份与其重挂后的身份
fn reconcile_cache_candidates(
    manifest: &VolumeManifest,
    targets: &[MountedPathTarget],
    mounts: &[MountedFsInfo],
) -> Vec<String> {
    let mut ids = Vec::new();
    for target in targets {
        if let Some(ref resolved) = target.mounted {
            ids.push(resolved.identity.volume_id());
        }
        if let Some(rec) = manifest.find_by_path(&target.configured_path.to_string_lossy()) {
            ids.push(rec.volume_id.clone());
            if let Some(m) = match_mount_for_identity(&rec.identity, mounts) {
                let (_, id) = build_identity_for_mount(m, &rec.subpath);
                ids.push(id.volume_id());
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// 锁外备料：只取读锁快照，划分路径与读取缓存文件都在锁外完成
fn gather_reconcile_inputs(
    inner: &Arc<RwLock<CoordinatorInner>>,
    config: Option<&AppConfig>,
    mounts: &[MountedFsInfo],
    volumes_dir: &Path,
) -> ReconcileInputs {
    let (config, manifest, loaded_ids) = {
        let guard = inner.read();
        let loaded: HashSet<String> = guard
            .slots
            .iter()
            .filter(|s| s.has_cache)
            .map(|s| s.volume_id.clone())
            .collect();
        (config.cloned().unwrap_or_else(|| guard.config.clone()), guard.manifest.clone(), loaded)
    };
    let partition = partition_index_paths(&config, &manifest, mounts);
    let mut preloaded = HashMap::new();
    let mut probed = HashSet::new();
    for vid in reconcile_cache_candidates(&manifest, &partition.mounted_targets, mounts) {
        if loaded_ids.contains(&vid) {
            continue;
        }
        let path = volumes_dir.join(format!("{vid}.cache"));
        if path.exists() {
            if let Ok((compact, checkpoint)) = cache::load_compact(&path) {
                preloaded.insert(vid.clone(), PreloadedCache { compact, checkpoint });
            }
        }
        probed.insert(vid);
    }
    ReconcileInputs {
        partition: Some(partition),
        basis_index: Some(config.index),
        basis_manifest_paths: manifest_path_keys(&manifest),
        preloaded,
        probed,
    }
}

impl ReconcileInputs {
    /// 备料之后若配置、manifest 记录集合变化，或有需要的缓存既未载入也未检查过，则输入已过期
    fn is_current_for(&self, inner: &CoordinatorInner, config: &AppConfig, mounts: &[MountedFsInfo]) -> bool {
        let Some(partition) = &self.partition else {
            return false;
        };
        if self.basis_index.as_ref() != Some(&config.index)
            || self.basis_manifest_paths != manifest_path_keys(&inner.manifest)
        {
            return false;
        }
        reconcile_cache_candidates(&inner.manifest, &partition.mounted_targets, mounts)
            .iter()
            .all(|vid| {
                self.probed.contains(vid)
                    || inner.slots.iter().any(|s| &s.volume_id == vid && s.has_cache)
            })
    }
}

fn join_mount_subpath(mount_root: &Path, subpath: &str) -> String {
    let trimmed_root = mount_root.to_string_lossy().trim_end_matches('/').to_string();
    let base = if trimmed_root.is_empty() {
        "/".to_string()
    } else {
        trimmed_root
    };
    let sub = subpath.trim_matches('/');
    if sub.is_empty() {
        base
    } else if base == "/" {
        format!("/{sub}")
    } else {
        format!("{base}/{sub}")
    }
}

fn build_identity_for_mount(m: &MountedFsInfo, subpath: &str) -> (VolumeKind, VolumeIdentity) {
    let kind = if m.is_local {
        VolumeKind::LocalExternal
    } else {
        VolumeKind::Network
    };
    let identity = match kind {
        VolumeKind::Network => VolumeIdentity::Network {
            fstype: m.fstype.clone(),
            normalized_source: normalize_network_source(&m.fstype, &m.from_name),
            subpath: subpath.to_string(),
        },
        VolumeKind::LocalExternal => match &m.uuid {
            Some(uuid) => VolumeIdentity::LocalUuid {
                uuid: uuid.clone(),
                subpath: subpath.to_string(),
            },
            None => VolumeIdentity::LocalFallback {
                fstype: m.fstype.clone(),
                source: m.from_name.clone(),
                total_bytes: m.total_bytes,
                volume_name: m.volume_name.clone(),
                subpath: subpath.to_string(),
                exact_name_key: false,
            },
        },
    };
    (kind, identity)
}

fn match_mount_for_identity<'a>(
    identity: &VolumeIdentity,
    mounts: &'a [MountedFsInfo],
) -> Option<&'a MountedFsInfo> {
    if let VolumeIdentity::LocalFallback {
        fstype,
        source,
        total_bytes,
        volume_name,
        exact_name_key,
        ..
    } = identity
    {
        // 两级匹配：仅匹配同样无有效 UUID 的本地外置盘（防止劫持带 UUID 的同规格盘）；
        // 先按精确卷名匹配（同规格双盘优先原设备节点），单盘模式（exact_name_key == false）未命中时再回退剥离 -1/-2 冲突后缀匹配。
        let candidates = mounts.iter().filter(|m| {
            !crate::volumes::is_system_mount_point(&m.mount_point)
                && m.is_local
                && m.uuid.is_none()
                && m.fstype.eq_ignore_ascii_case(fstype)
                && m.total_bytes == *total_bytes
        });

        let mut first_exact: Option<&MountedFsInfo> = None;
        let mut first_drifted: Option<&MountedFsInfo> = None;
        let target_base = strip_mount_drift_suffix(volume_name);

        for m in candidates {
            if m.volume_name.eq_ignore_ascii_case(volume_name) {
                if m.from_name == *source {
                    return Some(m);
                }
                if first_exact.is_none() {
                    first_exact = Some(m);
                }
            } else if !exact_name_key
                && first_drifted.is_none()
                && strip_mount_drift_suffix(&m.volume_name).eq_ignore_ascii_case(target_base)
            {
                first_drifted = Some(m);
            }
        }
        return first_exact.or(first_drifted);
    }

    mounts.iter().find(|m| {
        if crate::volumes::is_system_mount_point(&m.mount_point) {
            return false;
        }
        match identity {
            VolumeIdentity::LocalUuid { uuid, .. } => {
                m.is_local && m.uuid.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(uuid))
            }
            VolumeIdentity::LocalFallback { .. } => unreachable!(),
            VolumeIdentity::Network {
                fstype,
                normalized_source,
                ..
            } => {
                !m.is_local
                    && m.fstype.eq_ignore_ascii_case(fstype)
                    && normalize_network_source(&m.fstype, &m.from_name) == *normalized_source
            }
            VolumeIdentity::PendingPath { .. } => false,
        }
    })
}

fn resolve_mounted_for_target(
    target: &MountedPathTarget,
    existing_slot: Option<&VolumeSlot>,
    existing_record: Option<&VolumeRecord>,
    mounts: &[MountedFsInfo],
) -> Option<ResolvedMountMatch> {
    if let Some(ref resolved) = target.mounted {
        return Some(resolved.clone());
    }
    let (identity, subpath, stored_display_name) = if let Some(slot) = existing_slot {
        (&slot.identity, &slot.subpath, &slot.display_name)
    } else if let Some(rec) = existing_record {
        (&rec.identity, &rec.subpath, &rec.display_name)
    } else {
        return None;
    };

    let m = match_mount_for_identity(identity, mounts)?;
    let (kind, mut matched_identity) = build_identity_for_mount(m, subpath);
    if let (
        VolumeIdentity::LocalFallback {
            exact_name_key: orig_exact,
            ..
        },
        VolumeIdentity::LocalFallback {
            ref mut exact_name_key,
            ..
        },
    ) = (identity, &mut matched_identity)
    {
        *exact_name_key = *orig_exact;
    }
    let display_name = if subpath.is_empty() {
        if m.volume_name.is_empty() {
            stored_display_name.clone()
        } else {
            m.volume_name.clone()
        }
    } else if m.volume_name.is_empty() {
        subpath.clone()
    } else {
        format!("{}/{}", m.volume_name, subpath)
    };
    Some(ResolvedMountMatch {
        mount_root: PathBuf::from(&m.mount_point),
        subpath: subpath.clone(),
        display_name,
        kind,
        fstype: m.fstype.clone(),
        from_name: m.from_name.clone(),
        identity: matched_identity,
    })
}

fn cancel_slot_work(slot: &mut VolumeSlot, effects: &mut TransitionEffects) {
    slot.generation = slot.generation.wrapping_add(1);
    let old_token = std::mem::replace(&mut slot.cancel_token, Arc::new(AtomicBool::new(false)));
    slot.in_flight_scan_snapshot = None;
    slot.in_flight_prune_snapshot = None;
    slot.stream_snapshot = None;
    slot.scanned_count.store(0, Ordering::Relaxed);
    effects.cancelled.push(CancelledWork {
        volume_id: slot.volume_id.clone(),
        token: old_token,
    });
    stop_attached_stream(slot, effects);
}

fn config_matches_serial_scan_paths(
    config: &AppConfig,
    configured_path: &str,
    active_configured_path: &str,
) -> bool {
    let serial_paths = config.resolve_serial_scan_paths();
    if serial_paths.is_empty() {
        return false;
    }
    let configured = Path::new(configured_path);
    let active = Path::new(active_configured_path);
    serial_paths.iter().any(|sp| {
        paths_equal_ci(configured, sp)
            || path_starts_with_ci(configured, sp)
            || paths_equal_ci(active, sp)
            || path_starts_with_ci(active, sp)
    })
}

fn prepare_slot_for_scan(
    slot: &mut VolumeSlot,
    config: &AppConfig,
    target_snapshot: VolumeScopeSnapshot,
    now: Instant,
    effects: &mut TransitionEffects,
) {
    cancel_slot_work(slot, effects);
    slot.state = VolumeState::Syncing;
    slot.skip_missing_rescan = false;
    slot.last_rescan_triggered = Some(now);
    slot.scanned_count.store(0, Ordering::Relaxed);
    slot.in_flight_scan_snapshot = Some(target_snapshot.clone());

    let mount_root = slot
        .active_mount_root
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&slot.active_configured_path));
    let serial_scan_required = slot.kind == VolumeKind::Network
        || config_matches_serial_scan_paths(
            config,
            &slot.configured_path,
            &slot.active_configured_path,
        );

    effects.tasks.push(WorkerTask::Scan(ScanJob {
        volume_id: slot.volume_id.clone(),
        generation: slot.generation,
        kind: slot.kind,
        fstype: slot.fstype.clone(),
        mount_root,
        subpath: slot.subpath.clone(),
        root: PathBuf::from(&slot.active_configured_path),
        target_snapshot,
        serial_scan_required,
        device_name: slot.from_name.clone(),
        scanned_count: Arc::clone(&slot.scanned_count),
        cancel: Arc::clone(&slot.cancel_token),
    }));
}

fn enqueue_attach_stream_for_slot(
    slot: &mut VolumeSlot,
    target_snapshot: VolumeScopeSnapshot,
    require_journal_verify: bool,
    effects: &mut TransitionEffects,
) {
    // 本次挂载会话已确认该卷没有事件日志：重复挂接只会按跨会话规则误判日志失效并打断定时重扫，
    // 卷离线后标记清除，重新挂载时照常校验
    if slot.stream_unavailable {
        return;
    }
    if slot.kind != VolumeKind::LocalExternal {
        return;
    }
    let mount_root = slot
        .active_mount_root
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&slot.active_configured_path));
    stop_attached_stream(slot, effects);
    slot.stream_snapshot = Some(target_snapshot.clone());
    effects.tasks.push(WorkerTask::AttachStream(AttachStreamJob {
        volume_id: slot.volume_id.clone(),
        generation: slot.generation,
        mount_root,
        subpath: slot.subpath.clone(),
        fstype: slot.fstype.clone(),
        active_path: PathBuf::from(&slot.active_configured_path),
        since_event_id: slot.last_event_id,
        stored_journal_uuid: slot.journal_uuid.clone(),
        require_journal_verify,
        target_snapshot,
        cancel: Arc::clone(&slot.cancel_token),
        store: slot.store.clone(),
    }));
}

fn enqueue_prune_for_slot(
    slot: &mut VolumeSlot,
    target_snapshot: VolumeScopeSnapshot,
    clear_filter_widened: bool,
    reattach_stream_after: bool,
    effects: &mut TransitionEffects,
) {
    if !slot.has_cache || slot.store.is_empty() {
        return;
    }
    if slot
        .in_flight_prune_snapshot
        .as_ref()
        .is_some_and(|s| s.semantically_eq(&target_snapshot))
    {
        return;
    }
    stop_attached_stream(slot, effects);
    slot.stream_snapshot = None;
    slot.in_flight_prune_snapshot = Some(target_snapshot.clone());
    effects.tasks.push(WorkerTask::Prune(PruneJob {
        volume_id: slot.volume_id.clone(),
        generation: slot.generation,
        configured_path: slot.configured_path.clone(),
        active_configured_path: slot.active_configured_path.clone(),
        target_snapshot,
        clear_filter_widened,
        reattach_stream_after,
        cancel: Arc::clone(&slot.cancel_token),
        store: slot.store.clone(),
    }));
}

fn bind_resolved_mount_for_scan(
    slot: &mut VolumeSlot,
    resolved: &ResolvedMountMatch,
    manifest: &VolumeManifest,
    config: &AppConfig,
    effects: &mut TransitionEffects,
) {
    let new_vid = resolved.identity.volume_id();
    if slot.volume_id != new_vid {
        reset_slot_for_volume_swap(slot, resolved, manifest, None, config, effects);
    } else {
        slot.identity = resolved.identity.clone();
        slot.kind = resolved.kind;
        slot.fstype = resolved.fstype.clone();
        slot.from_name = resolved.from_name.clone();
        slot.subpath = resolved.subpath.clone();
        slot.display_name = resolved.display_name.clone();
    }

    let mount_root_str = resolved.mount_root.to_string_lossy().to_string();
    let active_path_str = join_mount_subpath(&resolved.mount_root, &slot.subpath);
    let is_remounted = !str_paths_equal_ci(&active_path_str, &slot.configured_path);

    slot.unmounting_until = None;
    slot.next_reconnect_retry = None;
    slot.active_mount_root = Some(mount_root_str);
    slot.active_configured_path = active_path_str;
    slot.is_remounted = is_remounted;
}

/// 兼容 `v0.2.0` / `main` 旧版 `manifest.json` 升级认领与新版快照恢复。
/// 返回 `(scope_snapshot, dirty_upper_bound, pending_confirm_reason, needs_manifest_upgrade)`。
fn resolve_record_scope_on_load(
    rec: &VolumeRecord,
    config: &AppConfig,
    active_configured_path: &str,
    has_cache: bool,
    loaded_cp_fp: Option<u64>,
) -> (
    Option<VolumeScopeSnapshot>,
    bool,
    Option<VolumeConfirmReason>,
    bool,
) {
    if rec.scope_snapshot.is_some() {
        return (
            rec.scope_snapshot.clone(),
            rec.dirty_upper_bound,
            rec.pending_confirm_reason,
            false,
        );
    }
    if !has_cache {
        return (None, false, rec.pending_confirm_reason, false);
    }
    if rec.pending_confirm_reason.is_some() {
        // 新版 manifest 显式落盘的 scope_snapshot=None 待确认记录（例如旧版未认领或损坏恢复），
        // 绝不按旧版无指纹记录认领为当前配置。
        return (None, rec.dirty_upper_bound, rec.pending_confirm_reason, false);
    }

    // 旧版 manifest 升级认领：同时匹配 has_fda=false/true 两个旧指纹，彻底免疫升级前后 FDA 变化误伤外置盘
    let legacy_fps = [
        legacy_volume_filter_fingerprint(config, false),
        legacy_volume_filter_fingerprint(config, true),
    ];
    let saved_legacy_fp = rec.filter_fingerprint.or(loaded_cp_fp);
    let legacy_claimable = !rec.dirty_filter
        && (saved_legacy_fp.is_none()
            || saved_legacy_fp.is_some_and(|fp| legacy_fps.contains(&fp)));

    if legacy_claimable {
        let claimed = VolumeScopeSnapshot::from_config(
            config,
            Path::new(&rec.configured_path),
            Path::new(active_configured_path),
        );
        (Some(claimed), false, rec.pending_confirm_reason, true)
    } else {
        // 旧 dirty_filter=true 或离线改配置导致旧指纹不匹配：保持 scope_snapshot=None，
        // 转入 NeedsConfirmation(FilterWidened)，不做 ABA 自动回退。
        let merged = VolumeConfirmReason::merge(
            rec.pending_confirm_reason,
            VolumeConfirmReason::FilterWidened,
        );
        (None, false, Some(merged), true)
    }
}

fn reset_slot_for_volume_swap(
    slot: &mut VolumeSlot,
    res: &ResolvedMountMatch,
    manifest: &VolumeManifest,
    preloaded: Option<PreloadedCache>,
    config: &AppConfig,
    effects: &mut TransitionEffects,
) -> u64 {
    cancel_slot_work(slot, effects);

    let new_vid = res.identity.volume_id();
    let active_str = join_mount_subpath(&res.mount_root, &res.subpath);
    slot.volume_id = new_vid.clone();
    slot.identity = res.identity.clone();
    slot.kind = res.kind;
    slot.fstype = res.fstype.clone();
    slot.from_name = res.from_name.clone();
    slot.subpath = res.subpath.clone();
    slot.display_name = res.display_name.clone();
    slot.active_configured_path = active_str.clone();
    slot.active_mount_root = None;
    slot.store = IndexStore::new();
    slot.entry_count = 0;
    slot.has_cache = false;
    slot.dirty_cache = false;
    slot.cache_seq = slot.cache_seq.wrapping_add(1);
    slot.saved_cache_seq = slot.cache_seq;
    slot.cache_persistence = CachePersistence::default();
    slot.scope_snapshot = None;
    slot.dirty_upper_bound = false;
    slot.pending_confirm_reason = None;
    slot.in_flight_scan_snapshot = None;
    slot.in_flight_prune_snapshot = None;
    slot.stream_snapshot = None;
    slot.scanned_count.store(0, Ordering::Relaxed);
    slot.is_remounted = false;
    slot.last_sync_at = None;
    slot.last_event_id = None;
    slot.journal_uuid = None;
    slot.stream_unavailable = false;
    slot.last_rescan_triggered = None;
    slot.last_scan_duration = None;
    slot.next_reconnect_retry = None;
    slot.unmounting_until = None;
    slot.skip_missing_rescan = false;

    if let Some(loaded) = preloaded {
        let count = loaded.compact.len() as u64;
        slot.store.replace_compact(loaded.compact);
        slot.has_cache = true;
        slot.entry_count = count;
        let cp_fp = loaded
            .checkpoint
            .and_then(|cp| (cp.fingerprint != 0).then_some(cp.fingerprint));
        slot.last_event_id = loaded.checkpoint.map(|cp| cp.event_id);
        let rec_opt = manifest.records.iter().find(|r| r.volume_id == new_vid);
        if let Some(rec) = rec_opt {
            slot.active_configured_path = rec.active_configured_path.clone();
            slot.last_sync_at = rec.last_sync_at;
            slot.journal_uuid = rec.journal_uuid.clone();
            let (snap, dirty_ub, reason, _) =
                resolve_record_scope_on_load(rec, config, &active_str, true, cp_fp);
            slot.scope_snapshot = snap;
            slot.dirty_upper_bound = dirty_ub;
            slot.pending_confirm_reason = reason;
        } else {
            // manifest 缺失/损坏但分片 .cache 存在：无快照且无日志证明 -> JournalInvalidated
            slot.scope_snapshot = None;
            slot.dirty_upper_bound = false;
            slot.pending_confirm_reason = Some(VolumeConfirmReason::JournalInvalidated);
        }
        return count;
    }
    0
}

fn resolve_slot_mount(slot: &VolumeSlot, mounts: &[MountedFsInfo]) -> Option<ResolvedMountMatch> {
    if let Some(m) = match_mount_for_identity(&slot.identity, mounts) {
        let (kind, mut identity) = build_identity_for_mount(m, &slot.subpath);
        if let (
            VolumeIdentity::LocalFallback {
                exact_name_key: orig_exact,
                ..
            },
            VolumeIdentity::LocalFallback {
                ref mut exact_name_key,
                ..
            },
        ) = (&slot.identity, &mut identity)
        {
            *exact_name_key = *orig_exact;
        }
        return Some(ResolvedMountMatch {
            mount_root: PathBuf::from(&m.mount_point),
            subpath: slot.subpath.clone(),
            display_name: slot.display_name.clone(),
            kind,
            fstype: m.fstype.clone(),
            from_name: m.from_name.clone(),
            identity,
        });
    }
    // Only unmounted PendingPath slots may fall back to matching a live mount prefix;
    // identified slots must never bind to a different disk sharing the mount point.
    if !matches!(slot.identity, VolumeIdentity::PendingPath { .. }) {
        return None;
    }
    let configured = PathBuf::from(&slot.configured_path);
    let best = mounts
        .iter()
        .filter(|m| {
            !crate::volumes::is_system_mount_point(&m.mount_point)
                && path_starts_with_ci(&configured, Path::new(&m.mount_point))
        })
        .max_by_key(|m| m.mount_point.len())?;
    let mount_root = PathBuf::from(&best.mount_point);
    let subpath = configured
        .strip_prefix(&mount_root)
        .map(|rel| rel.to_string_lossy().trim_matches('/').to_string())
        .unwrap_or_default();
    let (kind, identity) = build_identity_for_mount(best, &subpath);
    Some(ResolvedMountMatch {
        mount_root,
        subpath,
        display_name: slot.display_name.clone(),
        kind,
        fstype: best.fstype.clone(),
        from_name: best.from_name.clone(),
        identity,
    })
}

/// 对处于 `Offline` 状态的已缓存槽位按新配置执行三分法对账，返回是否需要更新 manifest。
fn reconcile_offline_slot_scope(
    slot: &mut VolumeSlot,
    config: &AppConfig,
    effects: &mut TransitionEffects,
) -> bool {
    if !slot.has_cache {
        return false;
    }
    let Some(old_snap) = slot.scope_snapshot.clone() else {
        // scope_snapshot == None（旧版未认领或损坏 manifest）不做 ABA 自动回退
        return false;
    };
    let target_snapshot = VolumeScopeSnapshot::from_config(
        config,
        Path::new(&slot.configured_path),
        Path::new(&slot.active_configured_path),
    );
    match diff_volume_scope(&old_snap, &target_snapshot, slot.dirty_upper_bound) {
        VolumeScopeAction::FullRebuild { reason } => {
            slot.in_flight_prune_snapshot = None;
            let merged = VolumeConfirmReason::merge(slot.pending_confirm_reason, reason);
            if slot.pending_confirm_reason != Some(merged) {
                slot.pending_confirm_reason = Some(merged);
                true
            } else {
                false
            }
        }
        VolumeScopeAction::PruneOnly => {
            let clear_widened = slot.pending_confirm_reason.is_none()
                || slot.pending_confirm_reason == Some(VolumeConfirmReason::FilterWidened);
            if slot.store.is_empty() {
                slot.scope_snapshot = Some(target_snapshot);
                slot.dirty_upper_bound = false;
                slot.in_flight_prune_snapshot = None;
                if clear_widened && slot.pending_confirm_reason == Some(VolumeConfirmReason::FilterWidened) {
                    slot.pending_confirm_reason = None;
                }
                true
            } else {
                enqueue_prune_for_slot(slot, target_snapshot, clear_widened, false, effects);
                false
            }
        }
        VolumeScopeAction::NoOp => {
            slot.in_flight_prune_snapshot = None;
            if slot.pending_confirm_reason == Some(VolumeConfirmReason::FilterWidened) {
                slot.pending_confirm_reason = None;
                true
            } else {
                false
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// 本轮对账中一个配置路径的结果汇总
#[derive(Default)]
struct SlotOutcome {
    loaded: u64,
    manifest_changed: bool,
    status_changed: bool,
}

/// 对账开始前槽位的可见状态，用于判定是否需要通知界面
struct PrevSlot {
    state: VolumeState,
    active: Option<String>,
    reason: Option<VolumeConfirmReason>,
}

/// 一轮对账共享的输入
struct ReconcileCtx<'a> {
    config: &'a AppConfig,
    volumes_dir: &'a Path,
    force_retry_missing: bool,
    newly_added_paths: &'a HashSet<String>,
    now: Instant,
}

/// 认领到的槽位：沿用现存槽位，或按 manifest 记录 / 当前挂载 / 待定路径新建（新建槽位一律从离线开始）
struct ClaimedSlot {
    slot: VolumeSlot,
    loaded: u64,
    /// 认领过程中升级了持久化记录（旧版范围快照认领、缓存尚存而 manifest 丢失）
    manifest_dirty: bool,
}

/// 槽位持久化记录与 manifest 中现存记录不同时才写入并要求落盘；
/// 卷状态等不持久化的字段变化不会触发写盘。待定路径槽位没有稳定身份，不进入 manifest。
fn upsert_slot_record(manifest: &mut VolumeManifest, slot: &VolumeSlot) -> bool {
    if matches!(slot.identity, VolumeIdentity::PendingPath { .. }) {
        return false;
    }
    let record = slot.to_record();
    if manifest.records.iter().any(|existing| *existing == record) {
        return false;
    }
    manifest.upsert(record);
    true
}

#[allow(clippy::too_many_arguments)]
fn claim_or_create_slot(
    inner: &mut CoordinatorInner,
    target: &MountedPathTarget,
    configured_str: &str,
    existing_idx: Option<usize>,
    manifest_record: Option<VolumeRecord>,
    resolved: Option<&ResolvedMountMatch>,
    preloaded: &mut HashMap<String, PreloadedCache>,
    cfg: &AppConfig,
) -> ClaimedSlot {
    let mut loaded_entries = 0u64;
    let mut manifest_dirty = false;
    let slot = if let Some(idx) = existing_idx {
        inner.slots.remove(idx)
    } else if let Some(rec) = manifest_record.clone() {
        let store = IndexStore::new();
        let mut has_cache = false;
        let mut loaded_event_id = None;
        let mut loaded_cp_fp = None;
        // Skip loading the old manifest record's cache if a different disk already
        // occupies this configured path and will immediately swap the slot.
        let keep_manifest_identity = resolved
            .as_ref()
            .is_none_or(|res| res.identity.volume_id() == rec.volume_id);
        if keep_manifest_identity {
            if let Some(loaded) = preloaded.remove(&rec.volume_id) {
                let count = loaded.compact.len() as u64;
                store.replace_compact(loaded.compact);
                loaded_entries += count;
                has_cache = true;
                loaded_event_id = loaded.checkpoint.map(|cp| cp.event_id);
                loaded_cp_fp = loaded
                    .checkpoint
                    .and_then(|cp| (cp.fingerprint != 0).then_some(cp.fingerprint));
            }
        }
        let active_for_claim = resolved
            .as_ref()
            .map(|r| join_mount_subpath(&r.mount_root, &r.subpath))
            .unwrap_or_else(|| rec.active_configured_path.clone());
        let (scope_snapshot, dirty_upper_bound, pending_confirm_reason, upgraded) =
            resolve_record_scope_on_load(
                &rec,
                cfg,
                &active_for_claim,
                has_cache,
                loaded_cp_fp,
            );
        if upgraded {
            manifest_dirty = true;
        }
        VolumeSlot {
            active_mount_root: rec.active_mount_root,
            subpath: rec.subpath,
            fstype: rec.fstype,
            from_name: resolved
                .as_ref()
                .map(|r| r.from_name.clone())
                .unwrap_or_default(),
            last_sync_at: rec.last_sync_at,
            // 以 .cache 内嵌检查点为准，防止 manifest 超前导致漏重放 FSEvents 事件
            last_event_id: if has_cache {
                loaded_event_id.or(rec.last_event_id)
            } else {
                rec.last_event_id
            },
            journal_uuid: rec.journal_uuid,
            scope_snapshot,
            dirty_upper_bound,
            pending_confirm_reason,
            has_cache,
            ..VolumeSlot::offline(
                rec.volume_id,
                configured_str.to_string(),
                rec.active_configured_path,
                rec.display_name,
                rec.kind,
                rec.identity,
                store,
            )
        }
    } else if let Some(ref res) = resolved {
        let vid = res.identity.volume_id();
        let active_str = join_mount_subpath(&res.mount_root, &res.subpath);
        let store = IndexStore::new();
        let mut has_cache = false;
        let mut last_event_id = None;
        let mut pending_confirm_reason = None;
        if let Some(loaded) = preloaded.remove(&vid) {
            let count = loaded.compact.len() as u64;
            store.replace_compact(loaded.compact);
            loaded_entries += count;
            has_cache = true;
            last_event_id = loaded.checkpoint.map(|cp| cp.event_id);
            // manifest.json 损坏或丢失但分片 .cache 尚存：缺失 scope_snapshot 与 journal_uuid，
            // 无论 APFS 还是 ExFAT 均直接进入 NeedsConfirmation(JournalInvalidated) 且不挂流
            pending_confirm_reason = Some(VolumeConfirmReason::JournalInvalidated);
            manifest_dirty = true;
        }
        VolumeSlot {
            active_mount_root: Some(res.mount_root.to_string_lossy().to_string()),
            subpath: res.subpath.clone(),
            fstype: res.fstype.clone(),
            from_name: res.from_name.clone(),
            last_event_id,
            pending_confirm_reason,
            has_cache,
            ..VolumeSlot::offline(
                vid,
                configured_str.to_string(),
                active_str,
                res.display_name.clone(),
                res.kind,
                res.identity.clone(),
                store,
            )
        }
    } else {
        let pending_id = VolumeIdentity::PendingPath {
            normalized_path: configured_str.trim_end_matches('/').to_ascii_lowercase(),
        };
        let display_name = target
            .configured_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| configured_str.to_string());
        VolumeSlot::offline(
            pending_id.volume_id(),
            configured_str.to_string(),
            configured_str.to_string(),
            display_name,
            VolumeKind::Network,
            pending_id,
            IndexStore::new(),
        )
    };

    ClaimedSlot {
        slot,
        loaded: loaded_entries,
        manifest_dirty,
    }
}

/// 卷已挂载：认领挂载身份（必要时换卷或重定位挂载根），再按缓存与范围差异决定在线、待确认、裁剪或扫描
fn decide_mounted(
    inner: &mut CoordinatorInner,
    slot: &mut VolumeSlot,
    res: ResolvedMountMatch,
    prev: &PrevSlot,
    preloaded: &mut HashMap<String, PreloadedCache>,
    ctx: &ReconcileCtx<'_>,
    effects: &mut TransitionEffects,
) -> SlotOutcome {
    let mut outcome = SlotOutcome::default();
    slot.unmounting_until = None;
    slot.next_reconnect_retry = None;
    let new_vid = res.identity.volume_id();
    let swapped = slot.volume_id != new_vid;
    if swapped {
        outcome.loaded += reset_slot_for_volume_swap(
            slot,
            &res,
            &inner.manifest,
            preloaded.remove(&new_vid),
            ctx.config,
            effects,
        );
        outcome.status_changed = true;
    } else {
        let meta_changed = slot.display_name != res.display_name
            || slot.fstype != res.fstype
            || slot.subpath != res.subpath;
        slot.identity = res.identity;
        slot.kind = res.kind;
        slot.fstype = res.fstype;
        slot.from_name = res.from_name;
        slot.subpath = res.subpath;
        slot.display_name = res.display_name;
        if meta_changed {
            outcome.status_changed = true;
        }
    }

    let mount_root_str = res.mount_root.to_string_lossy().to_string();
    let new_active_path = join_mount_subpath(&res.mount_root, &slot.subpath);
    let is_remounted = !str_paths_equal_ci(&new_active_path, &slot.configured_path);

    // Rebase in-memory paths when the OS shifted the mount root (for example -1 drift
    // or restoring the canonical mount point).
    // 重定位只改写内存分片中的路径前缀，不涉及磁盘 I/O，且后续状态决策依赖其成败，因此在决策内直接执行。
    let path_shifted = !str_paths_equal_ci(&slot.active_configured_path, &new_active_path);
    if path_shifted && slot.has_cache && !slot.store.is_empty() {
        if let Err(err) = slot
            .store
            .write()
            .rebase_mount_root(&slot.active_configured_path, &new_active_path)
        {
            eprintln!("[Lokii] failed to rebase volume {}: {err}", slot.display_name);
            slot.has_cache = false;
            slot.scope_snapshot = None;
            slot.dirty_upper_bound = false;
        } else {
            slot.active_configured_path = new_active_path.clone();
            slot.is_remounted = is_remounted;
            slot.dirty_cache = true;
            slot.cache_seq = slot.cache_seq.wrapping_add(1);
            effects.cache_saves.push(slot.cache_save(ctx.volumes_dir));
            outcome.manifest_changed = true;
        }
    } else {
        slot.active_configured_path = new_active_path.clone();
        slot.is_remounted = is_remounted;
    }

    if ctx.force_retry_missing {
        slot.skip_missing_rescan = false;
    }
    let same_missing_mount = !swapped
        && prev.state == VolumeState::Missing
        && prev.active.as_deref() == Some(mount_root_str.as_str())
        && slot.skip_missing_rescan
        && !ctx.force_retry_missing;

    slot.active_mount_root = Some(mount_root_str.clone());
    slot.entry_count = slot.store.len() as u64;

    let target_snapshot = VolumeScopeSnapshot::from_config(
        ctx.config,
        Path::new(&slot.configured_path),
        Path::new(&slot.active_configured_path),
    );
    let is_newly_added =
        ctx.newly_added_paths.contains(&slot.configured_path.to_ascii_lowercase());

    // 若槽位正在同一挂载根上扫描：配置未影响本卷过滤快照时保持 Syncing 不中断；
    // 若本卷过滤规则实际发生变化则取消旧扫并按新快照重新决策。
    let keep_syncing = if !swapped
        && prev.state == VolumeState::Syncing
        && prev.active.as_deref() == Some(mount_root_str.as_str())
    {
        if slot
            .in_flight_scan_snapshot
            .as_ref()
            .is_some_and(|s| s.semantically_eq(&target_snapshot))
        {
            true
        } else {
            cancel_slot_work(slot, effects);
            false
        }
    } else {
        false
    };

    if keep_syncing {
        slot.state = VolumeState::Syncing;
    } else if !slot.has_cache {
        outcome.manifest_changed |= decide_uncached(
            inner,
            slot,
            target_snapshot,
            same_missing_mount,
            is_newly_added,
            ctx,
            effects,
        );
    } else if let Some(old_snap) = slot.scope_snapshot.clone() {
        outcome.manifest_changed |= decide_cached_scope(
            inner,
            slot,
            &old_snap,
            target_snapshot,
            same_missing_mount,
            prev,
            ctx,
            effects,
        );
    } else {
        outcome.manifest_changed |= decide_unclaimed_cache(inner, slot, target_snapshot, ctx, effects);
    }
    outcome
}

/// 已挂载但没有分片缓存：首次见到的卷需用户确认首扫，设置页刚加入的路径直接开扫，
/// 上次扫描已判定根不可用的同一挂载保持缺失，避免反复无效重扫。
fn decide_uncached(
    inner: &mut CoordinatorInner,
    slot: &mut VolumeSlot,
    target_snapshot: VolumeScopeSnapshot,
    same_missing_mount: bool,
    is_newly_added: bool,
    ctx: &ReconcileCtx<'_>,
    effects: &mut TransitionEffects,
) -> bool {
    let mut manifest_changed = false;
    if same_missing_mount {
        slot.state = VolumeState::Missing;
    } else if is_newly_added {
        // 设置页主动新加且当前已挂载、无既有缓存 -> 直接进入 Syncing
        prepare_slot_for_scan(slot, ctx.config, target_snapshot, ctx.now, effects);
    } else {
        // 启动/热插拔/取消首扫等被动触发 -> NeedsConfirmation(InitialScan)
        stop_attached_stream(slot, effects);
        slot.stream_snapshot = None;
        slot.pending_confirm_reason = Some(VolumeConfirmReason::merge(
            slot.pending_confirm_reason,
            VolumeConfirmReason::InitialScan,
        ));
        slot.state = VolumeState::NeedsConfirmation;
        manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
    }

    manifest_changed
}

/// 已挂载且分片缓存带有范围快照：按新旧范围差异决定继续在线、裁剪、挂接事件流或等待用户确认重扫
#[allow(clippy::too_many_arguments)]
fn decide_cached_scope(
    inner: &mut CoordinatorInner,
    slot: &mut VolumeSlot,
    old_snap: &VolumeScopeSnapshot,
    target_snapshot: VolumeScopeSnapshot,
    same_missing_mount: bool,
    prev: &PrevSlot,
    ctx: &ReconcileCtx<'_>,
    effects: &mut TransitionEffects,
) -> bool {
    let mut manifest_changed = false;
    let diff = diff_volume_scope(&old_snap, &target_snapshot, slot.dirty_upper_bound);
    if same_missing_mount {
        match diff {
            VolumeScopeAction::NoOp => {
                slot.state = VolumeState::Missing;
            }
            VolumeScopeAction::PruneOnly => {
                slot.state = VolumeState::Missing;
                let clear_widened = slot.pending_confirm_reason.is_none()
                    || slot.pending_confirm_reason
                        == Some(VolumeConfirmReason::FilterWidened);
                if slot.store.is_empty() {
                    slot.scope_snapshot = Some(target_snapshot);
                    slot.dirty_upper_bound = false;
                    if clear_widened
                        && slot.pending_confirm_reason
                            == Some(VolumeConfirmReason::FilterWidened)
                    {
                        slot.pending_confirm_reason = None;
                    }
                    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
                } else {
                    enqueue_prune_for_slot(
                        slot,
                        target_snapshot,
                        clear_widened,
                        false,
                        effects,
                    );
                }
            }
            VolumeScopeAction::FullRebuild { reason } => {
                slot.skip_missing_rescan = false;
                slot.pending_confirm_reason = Some(VolumeConfirmReason::merge(
                    slot.pending_confirm_reason,
                    reason,
                ));
                slot.state = VolumeState::NeedsConfirmation;
                manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
            }
        }
    } else {
        match diff {
            VolumeScopeAction::FullRebuild { reason } => {
                let merged =
                    VolumeConfirmReason::merge(slot.pending_confirm_reason, reason);
                slot.pending_confirm_reason = Some(merged);
                slot.state = VolumeState::NeedsConfirmation;
                slot.in_flight_prune_snapshot = None;

                if merged.allows_live_stream() && slot.kind == VolumeKind::LocalExternal
                {
                    let stream_matches = slot.attached_stream.is_some()
                        && slot
                            .stream_snapshot
                            .as_ref()
                            .is_some_and(|s| s.semantically_eq(&target_snapshot));
                    if !stream_matches {
                        enqueue_attach_stream_for_slot(
                            slot,
                            target_snapshot,
                            true,
                            effects,
                        );
                    }
                } else {
                    stop_attached_stream(slot, effects);
                    slot.stream_snapshot = None;
                }

                manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
            }
            VolumeScopeAction::PruneOnly => {
                let blocked_by_higher = slot
                    .pending_confirm_reason
                    .is_some_and(|r| r != VolumeConfirmReason::FilterWidened);
                let clear_widened = !blocked_by_higher;
                let reattach_after =
                    !blocked_by_higher && slot.kind == VolumeKind::LocalExternal;

                if slot.store.is_empty() {
                    slot.scope_snapshot = Some(target_snapshot.clone());
                    slot.dirty_upper_bound = false;
                    slot.in_flight_prune_snapshot = None;
                    if clear_widened {
                        slot.pending_confirm_reason = None;
                        slot.state = VolumeState::Online;
                        if slot.kind == VolumeKind::LocalExternal
                            && slot.attached_stream.is_none()
                        {
                            enqueue_attach_stream_for_slot(
                                slot,
                                target_snapshot,
                                true,
                                effects,
                            );
                        }
                    } else {
                        slot.state = VolumeState::NeedsConfirmation;
                        stop_attached_stream(slot, effects);
                        slot.stream_snapshot = None;
                    }
                    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
                } else {
                    slot.state = if blocked_by_higher
                        || prev.state == VolumeState::NeedsConfirmation
                    {
                        VolumeState::NeedsConfirmation
                    } else {
                        VolumeState::Online
                    };
                    enqueue_prune_for_slot(
                        slot,
                        target_snapshot,
                        clear_widened,
                        reattach_after,
                        effects,
                    );
                }
            }
            VolumeScopeAction::NoOp => {
                if slot.pending_confirm_reason
                    == Some(VolumeConfirmReason::FilterWidened)
                {
                    // 离线或网络卷放宽后未产生 dirty_upper_bound，ABA 回退直接恢复干净状态
                    slot.pending_confirm_reason = None;
                }
                if slot.pending_confirm_reason.is_some() {
                    // 存在高优先级原因（JournalInvalidated / SchemaUpgrade / InitialScan）
                    slot.state = VolumeState::NeedsConfirmation;
                    stop_attached_stream(slot, effects);
                    slot.stream_snapshot = None;
                    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
                } else {
                    slot.state = VolumeState::Online;
                    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
                    if slot.kind == VolumeKind::LocalExternal
                        && slot.attached_stream.is_none()
                    {
                        enqueue_attach_stream_for_slot(
                            slot,
                            target_snapshot,
                            true,
                            effects,
                        );
                    }
                }
            }
        }
    }

    manifest_changed
}

/// 已挂载且有缓存但缺少范围快照（旧版未认领或 manifest 损坏）：不做自动回退，按有效原因决定能否挂接事件流
fn decide_unclaimed_cache(
    inner: &mut CoordinatorInner,
    slot: &mut VolumeSlot,
    target_snapshot: VolumeScopeSnapshot,
    ctx: &ReconcileCtx<'_>,
    effects: &mut TransitionEffects,
) -> bool {
    let mut manifest_changed = false;
    // has_cache == true 且 scope_snapshot == None（旧版未认领或损坏 manifest）：
    // 不做 ABA 自动回退；按有效原因决定是否允许挂实时流
    let reason = slot
        .pending_confirm_reason
        .unwrap_or(VolumeConfirmReason::FilterWidened);
    slot.pending_confirm_reason = Some(reason);
    slot.state = VolumeState::NeedsConfirmation;

    if reason.allows_live_stream() && slot.kind == VolumeKind::LocalExternal {
        let stream_matches = slot.attached_stream.is_some()
            && slot
                .stream_snapshot
                .as_ref()
                .is_some_and(|s| s.semantically_eq(&target_snapshot));
        if !stream_matches {
            enqueue_attach_stream_for_slot(slot, target_snapshot, true, effects);
        }
    } else {
        stop_attached_stream(slot, effects);
        slot.stream_snapshot = None;
    }

    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);

    manifest_changed
}

/// 卷未挂载（或处于卸载宽限期内）：停止在途工作转为离线，并按新配置调整离线分片范围
fn decide_unmounted(
    inner: &mut CoordinatorInner,
    slot: &mut VolumeSlot,
    prev: &PrevSlot,
    suppressed_by_unmount: bool,
    mut slot_manifest_dirty: bool,
    ctx: &ReconcileCtx<'_>,
    effects: &mut TransitionEffects,
) -> SlotOutcome {
    let mut outcome = SlotOutcome::default();
    if prev.state != VolumeState::Offline || slot.attached_stream.is_some() {
        cancel_slot_work(slot, effects);
    }
    if !suppressed_by_unmount
        && slot
            .unmounting_until
            .is_some_and(|until| ctx.now >= until)
    {
        slot.unmounting_until = None;
    }
    slot.state = VolumeState::Offline;
    slot.active_mount_root = None;
    slot.is_remounted = false;
    slot.skip_missing_rescan = false;
    slot.stream_unavailable = false;
    if reconcile_offline_slot_scope(slot, ctx.config, effects) {
        slot_manifest_dirty = true;
    }
    slot.entry_count = slot.store.len() as u64;
    if (prev.state != VolumeState::Offline || slot_manifest_dirty)
        && !matches!(slot.identity, VolumeIdentity::PendingPath { .. })
    {
        outcome.manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, true, effects);
    }
    outcome
}

fn reconcile_partition_locked(
    inner: &mut CoordinatorInner,
    targets: &[MountedPathTarget],
    mounts: &[MountedFsInfo],
    volumes_dir: &Path,
    preloaded: &mut HashMap<String, PreloadedCache>,
    force_retry_missing: bool,
    newly_added_paths: &HashSet<String>,
    now: Instant,
    effects: &mut TransitionEffects,
) -> u64 {
    let mut loaded_total = 0u64;
    let mut manifest_changed = false;
    let mut status_changed = false;
    // 将本轮对账产出的槽位先暂存至独立容器，循环结束后统一写回 inner.slots，
    // 防止同批次不同配置路径在循环中途互相抢占刚完成对账的槽位。
    let mut reconciled_slots = Vec::with_capacity(targets.len());
    let cfg_snap = inner.config.clone();
    let ctx = ReconcileCtx {
        config: &cfg_snap,
        volumes_dir,
        force_retry_missing,
        newly_added_paths,
        now,
    };

    for target in targets {
        let configured_str = target.configured_path.to_string_lossy().to_string();
        let manifest_record = inner.manifest.find_by_path(&configured_str).cloned();

        let existing_idx = inner.slots.iter().position(|s| {
            str_paths_equal_ci(&s.configured_path, &configured_str)
                || target
                    .mounted
                    .as_ref()
                    .is_some_and(|m| m.identity.volume_id() == s.volume_id)
                || manifest_record
                    .as_ref()
                    .is_some_and(|r| r.volume_id == s.volume_id)
        });

        let resolved = resolve_mounted_for_target(
            target,
            existing_idx.map(|i| &inner.slots[i]),
            manifest_record.as_ref(),
            mounts,
        );

        let ClaimedSlot {
            mut slot,
            loaded,
            manifest_dirty: slot_manifest_dirty,
        } = claim_or_create_slot(
            inner,
            target,
            &configured_str,
            existing_idx,
            manifest_record,
            resolved.as_ref(),
            preloaded,
            &cfg_snap,
        );
        loaded_total += loaded;

        let prev = PrevSlot {
            state: slot.state,
            active: slot.active_mount_root.clone(),
            reason: slot.pending_confirm_reason,
        };

        let suppressed_by_unmount = resolved.as_ref().is_some_and(|res| {
            slot.volume_id == res.identity.volume_id()
                && slot
                    .unmounting_until
                    .is_some_and(|until| now < until)
        });
        let effective_resolved = if suppressed_by_unmount {
            None
        } else {
            resolved
        };

        let outcome = match effective_resolved {
            Some(res) => decide_mounted(inner, &mut slot, res, &prev, preloaded, &ctx, effects),
            None => decide_unmounted(
                inner,
                &mut slot,
                &prev,
                suppressed_by_unmount,
                slot_manifest_dirty,
                &ctx,
                effects,
            ),
        };
        loaded_total += outcome.loaded;
        manifest_changed |= outcome.manifest_changed;
        status_changed |= outcome.status_changed;

        if slot.state != prev.state
            || slot.active_mount_root != prev.active
            || slot.pending_confirm_reason != prev.reason
        {
            status_changed = true;
        }
        reconciled_slots.push(slot);
    }
    inner.slots.extend(reconciled_slots);

    if manifest_changed {
        effects.save_manifest = true;
    }
    if status_changed {
        effects.notify = inner.on_status_change.clone();
    }
    loaded_total
}

/// 卷槽位的同步外部事件。调用方在锁外备好挂载表与对账输入，`transition` 在单次写锁内完成全部决策：
/// 挂载/卸载通知不再「先改标志、放锁、再对账」，两段之间的空窗里不会插入别的对账。
#[derive(Clone, Copy)]
enum SlotEvent<'a> {
    /// 系统报告卷已挂载：清除该卷的卸载宽限与重连退避，并强制重试缺失子路径
    Mounted { mount_path: &'a Path },
    /// 系统报告卷即将卸载：立即离线并进入卸载宽限，宽限期内的挂载表残影不会被当成重新上线
    WillUnmount { mount_path: &'a Path },
    /// 系统报告卷已卸载：结束卸载宽限并按最新挂载表对账
    DidUnmount { mount_path: &'a Path },
    /// 挂载表或宽限、重连到期需要重新对账（启动、监控线程兜底）
    MountsRefreshed,
    ConfigUpdated { config: &'a AppConfig },
    Rescan { path_or_id: &'a str },
    Confirm { path_or_id: &'a str },
    ConfirmAll,
    Cancel { path_or_id: &'a str },
    ClearCache { path_or_id: &'a str },
    RescanTick { now_unix: u64 },
}

impl SlotEvent<'_> {
    /// 需要先在锁外备好对账输入的事件
    fn reconciles(&self) -> bool {
        matches!(
            self,
            SlotEvent::Mounted { .. }
                | SlotEvent::DidUnmount { .. }
                | SlotEvent::MountsRefreshed
                | SlotEvent::ConfigUpdated { .. }
        )
    }

    /// 需要当前挂载表的事件；其余事件只依据槽位已有信息决策，不必探测挂载表
    fn needs_mounts(&self) -> bool {
        self.reconciles()
            || matches!(
                self,
                SlotEvent::Rescan { .. } | SlotEvent::Confirm { .. } | SlotEvent::ConfirmAll
            )
    }
}

struct TransitionCtx<'a> {
    mounts: &'a [MountedFsInfo],
    volumes_dir: &'a Path,
    now: Instant,
    inputs: ReconcileInputs,
    /// 为 false 时即使输入过期也照常决策：重试用尽后退回到与备料时刻一致的结果，保证事件不被丢弃
    require_current_inputs: bool,
}

/// 对账输入在备料到上锁之间已过期，调用方应重新备料后再试
#[derive(Debug)]
struct StaleInputs;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct EventOutcome {
    /// 事件实际作用到的卷数（启动扫描、取消、清除缓存等），供公开接口返回
    accepted: u32,
    /// 本次对账从磁盘缓存载入的条目数
    loaded_entries: u64,
}

struct Transition {
    effects: TransitionEffects,
    outcome: EventOutcome,
}

impl Transition {
    fn new(effects: TransitionEffects) -> Self {
        Self { effects, outcome: EventOutcome::default() }
    }

    fn accepted(effects: TransitionEffects, accepted: u32) -> Self {
        Self { effects, outcome: EventOutcome { accepted, loaded_entries: 0 } }
    }

    fn loaded(effects: TransitionEffects, loaded_entries: u64) -> Self {
        Self { effects, outcome: EventOutcome { accepted: 0, loaded_entries } }
    }
}

/// 纯同步状态转移：只读写协调器内存状态并产出副作用，不做文件、挂载表或 IOKit 访问，也不释放锁
fn transition(
    inner: &mut CoordinatorInner,
    event: SlotEvent<'_>,
    mut ctx: TransitionCtx<'_>,
) -> Result<Transition, StaleInputs> {
    if event.reconciles() {
        let config = match event {
            SlotEvent::ConfigUpdated { config } => {
                if inner.config.index == config.index {
                    return Ok(Transition::new(TransitionEffects::default()));
                }
                config.clone()
            }
            _ => inner.config.clone(),
        };
        if ctx.require_current_inputs && !ctx.inputs.is_current_for(inner, &config, ctx.mounts) {
            return Err(StaleInputs);
        }
        return Ok(match event {
            SlotEvent::Mounted { mount_path } => on_mounted(inner, mount_path, &mut ctx),
            SlotEvent::DidUnmount { mount_path } => on_did_unmount(inner, mount_path, &mut ctx),
            SlotEvent::ConfigUpdated { .. } => on_config_updated(inner, config, &mut ctx),
            _ => reconcile_current_targets(inner, &mut ctx, false, &HashSet::new()),
        });
    }
    Ok(match event {
        SlotEvent::WillUnmount { mount_path } => on_will_unmount(inner, mount_path, &ctx),
        SlotEvent::Rescan { path_or_id } => on_start_scan(inner, path_or_id, false, &ctx),
        SlotEvent::Confirm { path_or_id } => on_start_scan(inner, path_or_id, true, &ctx),
        SlotEvent::ConfirmAll => on_confirm_all(inner, &ctx),
        SlotEvent::Cancel { path_or_id } => on_cancel_scan(inner, path_or_id, &ctx),
        SlotEvent::ClearCache { path_or_id } => on_clear_cache(inner, path_or_id, &ctx),
        SlotEvent::RescanTick { now_unix } => Transition::new(network_rescan_tick(inner, ctx.now, now_unix)),
        SlotEvent::Mounted { .. }
        | SlotEvent::DidUnmount { .. }
        | SlotEvent::MountsRefreshed
        | SlotEvent::ConfigUpdated { .. } => unreachable!("reconciling events are handled above"),
    })
}

/// 备料、上锁、转移。输入过期时重新备料，最多重试 `MAX_STALE_RETRIES` 次；最后一次不再复核，按备料时的结果决策。
fn apply_event(
    inner: &Arc<RwLock<CoordinatorInner>>,
    mounts: &[MountedFsInfo],
    volumes_dir: &Path,
    event: SlotEvent<'_>,
    now: Instant,
) -> Transition {
    const MAX_STALE_RETRIES: usize = 3;
    let config = match event {
        SlotEvent::ConfigUpdated { config } => Some(config),
        _ => None,
    };
    for attempt in 0..=MAX_STALE_RETRIES {
        let inputs = if event.reconciles() {
            gather_reconcile_inputs(inner, config, mounts, volumes_dir)
        } else {
            ReconcileInputs::default()
        };
        let ctx = TransitionCtx {
            mounts,
            volumes_dir,
            now,
            inputs,
            require_current_inputs: attempt < MAX_STALE_RETRIES,
        };
        if let Ok(applied) = transition(&mut inner.write(), event, ctx) {
            return applied;
        }
    }
    unreachable!("the final attempt never requires current inputs")
}

/// 按协调器当前配置与 manifest 对账；路径划分在备料时已于锁外完成并经复核，这里直接取用
fn reconcile_current_targets(
    inner: &mut CoordinatorInner,
    ctx: &mut TransitionCtx<'_>,
    force_retry_missing: bool,
    newly_added_paths: &HashSet<String>,
) -> Transition {
    let mut effects = TransitionEffects::default();
    let loaded_entries = reconcile_into(inner, ctx, force_retry_missing, newly_added_paths, &mut effects);
    Transition::loaded(effects, loaded_entries)
}

fn reconcile_into(
    inner: &mut CoordinatorInner,
    ctx: &mut TransitionCtx<'_>,
    force_retry_missing: bool,
    newly_added_paths: &HashSet<String>,
    effects: &mut TransitionEffects,
) -> u64 {
    let targets = ctx
        .inputs
        .partition
        .take()
        .map(|p| p.mounted_targets)
        .unwrap_or_default();
    reconcile_partition_locked(
        inner,
        &targets,
        ctx.mounts,
        ctx.volumes_dir,
        &mut ctx.inputs.preloaded,
        force_retry_missing,
        newly_added_paths,
        ctx.now,
        effects,
    )
}

fn on_mounted(inner: &mut CoordinatorInner, mount_path: &Path, ctx: &mut TransitionCtx<'_>) -> Transition {
    let mounted_fs = ctx
        .mounts
        .iter()
        .find(|m| paths_equal_ci(Path::new(&m.mount_point), mount_path));
    for slot in &mut inner.slots {
        let mount_matches_identity = mounted_fs.is_some_and(|m| {
            match_mount_for_identity(&slot.identity, std::slice::from_ref(m)).is_some()
        });
        if slot.matches_mount_path(mount_path)
            || path_starts_with_ci(Path::new(&slot.configured_path), mount_path)
            || mount_matches_identity
        {
            slot.unmounting_until = None;
            slot.next_reconnect_retry = None;
            slot.skip_missing_rescan = false;
        }
    }
    reconcile_current_targets(inner, ctx, true, &HashSet::new())
}

fn on_did_unmount(inner: &mut CoordinatorInner, mount_path: &Path, ctx: &mut TransitionCtx<'_>) -> Transition {
    for slot in &mut inner.slots {
        if slot.matches_mount_path(mount_path) {
            slot.unmounting_until = None;
        }
    }
    reconcile_current_targets(inner, ctx, false, &HashSet::new())
}

fn on_will_unmount(inner: &mut CoordinatorInner, mount_path: &Path, ctx: &TransitionCtx<'_>) -> Transition {
    let unmount_deadline = ctx.now + UNMOUNT_GRACE_PERIOD;
    let cfg_snap = inner.config.clone();
    let mut effects = TransitionEffects::default();
    let mut matched = 0u32;
    for slot in &mut inner.slots {
        if slot.matches_mount_path(mount_path) {
            cancel_slot_work(slot, &mut effects);
            slot.state = VolumeState::Offline;
            slot.active_mount_root = None;
            slot.is_remounted = false;
            slot.unmounting_until = Some(unmount_deadline);
            slot.skip_missing_rescan = false;
            reconcile_offline_slot_scope(slot, &cfg_snap, &mut effects);
            slot.entry_count = slot.store.len() as u64;
            // 拔出前把内存中的改动写入缓存；记录随缓存落盘推进，避免 manifest 领先于磁盘上的分片
            effects.save_manifest |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, true, &mut effects);
            matched += 1;
        }
    }
    if matched > 0 {
        effects.notify = inner.on_status_change.clone();
    }
    Transition::accepted(effects, matched)
}

/// 配置变化：移除不再配置的卷（取消在途工作、删除分片缓存与 manifest 记录），再按新配置对账；
/// 本次新加且当前已挂载、无缓存的路径直接开始扫描，其余路径走常规对账决策
fn on_config_updated(
    inner: &mut CoordinatorInner,
    new_config: AppConfig,
    ctx: &mut TransitionCtx<'_>,
) -> Transition {
    let partition = ctx.inputs.partition.take();
    let primary_paths = partition.as_ref().map(|p| p.primary_paths.clone()).unwrap_or_default();
    let targets = partition.map(|p| p.mounted_targets).unwrap_or_default();
    let mut effects = TransitionEffects::default();
    let mut manifest_dirty = false;

    let prev_configured_paths: Vec<PathBuf> = inner
        .config
        .index
        .index_paths
        .iter()
        .map(|raw| crate::config::expand_tilde(raw))
        .collect();
    let mut newly_added_paths: HashSet<String> = HashSet::new();
    for target in &targets {
        let already_in_cfg = prev_configured_paths
            .iter()
            .any(|p| paths_equal_ci(p, &target.configured_path));
        let already_in_slots = inner.slots.iter().any(|s| {
            paths_equal_ci(Path::new(&s.configured_path), &target.configured_path)
                || target
                    .mounted
                    .as_ref()
                    .is_some_and(|m| m.identity.volume_id() == s.volume_id)
        });
        if !already_in_cfg && !already_in_slots {
            newly_added_paths.insert(target.configured_path.to_string_lossy().to_ascii_lowercase());
        }
    }

    // Identify slots removed from index_paths.
    let mut kept_slots = Vec::with_capacity(inner.slots.len());
    let mut removed_ids = Vec::new();
    let mut removed_paths = Vec::new();
    for mut slot in inner.slots.drain(..) {
        let still_configured = targets.iter().any(|target| {
            paths_equal_ci(Path::new(&slot.configured_path), &target.configured_path)
                || target
                    .mounted
                    .as_ref()
                    .is_some_and(|m| m.identity.volume_id() == slot.volume_id)
        });
        if still_configured {
            kept_slots.push(slot);
        } else {
            cancel_slot_work(&mut slot, &mut effects);
            removed_ids.push(slot.volume_id);
            removed_paths.push(slot.configured_path);
        }
    }
    inner.slots = kept_slots;

    for vid in &removed_ids {
        effects.push_cache_delete(vid.clone(), ctx.volumes_dir.join(format!("{vid}.cache")));
        if inner.manifest.remove_by_path_or_id(vid).is_some() {
            manifest_dirty = true;
        }
    }
    for p in &removed_paths {
        if let Some(removed_rec) = inner.manifest.remove_by_path_or_id(p) {
            let cache_path = ctx.volumes_dir.join(format!("{}.cache", removed_rec.volume_id));
            effects.push_cache_delete(removed_rec.volume_id, cache_path);
            manifest_dirty = true;
        }
    }

    inner.config = new_config;
    ctx.inputs.partition = Some(crate::volumes::PathPartition { primary_paths, mounted_targets: targets });
    let loaded_entries = reconcile_into(inner, ctx, false, &newly_added_paths, &mut effects);

    if manifest_dirty {
        effects.save_manifest = true;
    }
    if !removed_ids.is_empty() {
        effects.notify = inner.on_status_change.clone();
    }
    Transition::loaded(effects, loaded_entries)
}


fn on_start_scan(
    inner: &mut CoordinatorInner,
    path_or_id: &str,
    require_needs_confirmation: bool,
    ctx: &TransitionCtx<'_>,
) -> Transition {
    let cfg_snap = inner.config.clone();
    let manifest_snap = inner.manifest.clone();
    let mut effects = TransitionEffects::default();
    let Some(slot) = inner.slots.iter_mut().find(|s| s.matches_path_or_id(path_or_id)) else {
        return Transition::new(effects);
    };
    if require_needs_confirmation && slot.state != VolumeState::NeedsConfirmation {
        return Transition::new(effects);
    }
    let Some(resolved) = resolve_slot_mount(slot, ctx.mounts) else {
        return Transition::new(effects);
    };
    bind_resolved_mount_for_scan(slot, &resolved, &manifest_snap, &cfg_snap, &mut effects);
    let target_snapshot = VolumeScopeSnapshot::from_config(
        &cfg_snap,
        Path::new(&slot.configured_path),
        Path::new(&slot.active_configured_path),
    );
    prepare_slot_for_scan(slot, &cfg_snap, target_snapshot, ctx.now, &mut effects);
    effects.notify = inner.on_status_change.clone();
    Transition::accepted(effects, 1)
}

fn on_confirm_all(inner: &mut CoordinatorInner, ctx: &TransitionCtx<'_>) -> Transition {
    let cfg_snap = inner.config.clone();
    let manifest_snap = inner.manifest.clone();
    let mut effects = TransitionEffects::default();
    let mut started = 0u32;
    for slot in &mut inner.slots {
        if slot.state != VolumeState::NeedsConfirmation {
            continue;
        }
        let Some(resolved) = resolve_slot_mount(slot, ctx.mounts) else {
            continue;
        };
        bind_resolved_mount_for_scan(slot, &resolved, &manifest_snap, &cfg_snap, &mut effects);
        let target_snapshot = VolumeScopeSnapshot::from_config(
            &cfg_snap,
            Path::new(&slot.configured_path),
            Path::new(&slot.active_configured_path),
        );
        prepare_slot_for_scan(slot, &cfg_snap, target_snapshot, ctx.now, &mut effects);
        started += 1;
    }
    if started > 0 {
        effects.notify = inner.on_status_change.clone();
    }
    Transition::accepted(effects, started)
}

/// 取消扫描并无损回退：没有缓存回到待确认（首次扫描），有缓存则回到扫描前的待确认或在线，并重新挂接事件流
fn on_cancel_scan(inner: &mut CoordinatorInner, path_or_id: &str, ctx: &TransitionCtx<'_>) -> Transition {
    let cfg_snap = inner.config.clone();
    let mut effects = TransitionEffects::default();
    let Some(slot) = inner
        .slots
        .iter_mut()
        .find(|s| s.matches_path_or_id(path_or_id) && s.state == VolumeState::Syncing)
    else {
        return Transition::new(effects);
    };

    cancel_slot_work(slot, &mut effects);
    let target_snapshot = VolumeScopeSnapshot::from_config(
        &cfg_snap,
        Path::new(&slot.configured_path),
        Path::new(&slot.active_configured_path),
    );

    if !slot.has_cache {
        slot.pending_confirm_reason = Some(
            slot.pending_confirm_reason
                .unwrap_or(VolumeConfirmReason::InitialScan),
        );
        slot.state = VolumeState::NeedsConfirmation;
    } else if let Some(reason) = slot.pending_confirm_reason {
        slot.state = VolumeState::NeedsConfirmation;
        if reason.allows_live_stream() && slot.kind == VolumeKind::LocalExternal {
            enqueue_attach_stream_for_slot(slot, target_snapshot, true, &mut effects);
        }
    } else {
        slot.state = VolumeState::Online;
        if slot.kind == VolumeKind::LocalExternal {
            enqueue_attach_stream_for_slot(slot, target_snapshot, true, &mut effects);
        }
    }

    effects.save_manifest |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, &mut effects);
    effects.notify = inner.on_status_change.clone();
    Transition::accepted(effects, 1)
}

fn on_clear_cache(inner: &mut CoordinatorInner, path_or_id: &str, ctx: &TransitionCtx<'_>) -> Transition {
    let mut effects = TransitionEffects::default();
    let mut matched_ids = Vec::new();
    let mut kept = Vec::with_capacity(inner.slots.len());
    for mut slot in inner.slots.drain(..) {
        if slot.matches_path_or_id(path_or_id) {
            cancel_slot_work(&mut slot, &mut effects);
            matched_ids.push(slot.volume_id);
        } else {
            kept.push(slot);
        }
    }
    inner.slots = kept;

    let mut removed_from_manifest = false;
    while let Some(removed_rec) = inner.manifest.remove_by_path_or_id(path_or_id) {
        removed_from_manifest = true;
        let cache_path = ctx.volumes_dir.join(format!("{}.cache", removed_rec.volume_id));
        effects.push_cache_delete(removed_rec.volume_id, cache_path);
    }
    for vid in &matched_ids {
        effects.push_cache_delete(vid.clone(), ctx.volumes_dir.join(format!("{vid}.cache")));
        if inner.manifest.remove_by_path_or_id(vid).is_some() {
            removed_from_manifest = true;
        }
    }

    let removed = !matched_ids.is_empty() || removed_from_manifest;
    if removed {
        effects.save_manifest = true;
        effects.notify = inner.on_status_change.clone();
    }
    Transition::accepted(effects, u32::from(removed))
}

// ---- 后台任务完成事件 ----
//
// worker 只做耗时的 I/O（扫描目录、裁剪分片、等待事件日志、写缓存文件），结果一律作为完成事件交回协调器，
// 由 `on_completion` 在单次写锁内按卷 ID 与代际复核后决策，产出的副作用与外部事件共用同一执行器。
// 需要「缓存先落盘、再推进 manifest」的决策，不再依赖锁的临界区，而是把后半段写成缓存保存的后续动作：
// 执行器写完缓存文件后把结果作为 `CacheSaveFinished` 再交回转移，由它决定能否推进记录。

/// 缓存写盘之后要继续完成的决策
enum AfterSave {
    /// 只记录缓存已落盘
    MarkSaved,
    /// 缓存落盘后把 manifest 记录推进到与磁盘一致；槽位在此期间又有新改动时写入备料时的记录，
    /// 它对应的正是刚写入的缓存，manifest 因此永远不会领先于磁盘上的分片
    UpsertRecord { record: Box<VolumeRecord> },
    /// 扫描结果落盘后上线并挂接事件流
    CommitScan(Box<ScanCommit>),
    /// 裁剪结果落盘后推进范围快照
    CommitPrune(Box<PruneCommit>),
}

struct ScanCommit {
    kind: VolumeKind,
    mount_root: PathBuf,
    subpath: String,
    fstype: String,
    active_path: PathBuf,
    target_snapshot: VolumeScopeSnapshot,
    journal_uuid: Option<String>,
    checkpoint: Option<cache::Checkpoint>,
    store: IndexStore,
}

struct PruneCommit {
    volume_id: String,
    generation: u64,
    target_snapshot: VolumeScopeSnapshot,
    removed: usize,
    clear_filter_widened: bool,
    reattach_stream_after: bool,
}

enum SaveOutcome {
    Saved { cache_seq: u64 },
    /// 并发的另一次保存已覆盖这个序号
    AlreadySaved,
    Failed,
    /// 槽位已被移除或代际已推进，旧快照绝不能覆盖新代际的缓存文件
    Skipped,
}

impl SaveOutcome {
    fn on_disk(&self) -> bool {
        matches!(self, SaveOutcome::Saved { .. } | SaveOutcome::AlreadySaved)
    }
}

struct CacheSaveFinished {
    volume_id: String,
    generation: u64,
    applied_events: usize,
    cache_path: PathBuf,
    outcome: SaveOutcome,
    then: AfterSave,
}

struct ScanSuccess {
    job: ScanJob,
    compact: CompactIndex,
    scan_duration: Duration,
    event_id: u64,
    journal_uuid: Option<String>,
}

struct PruneApplied {
    job: PruneJob,
    removed: usize,
}

struct StreamAttached {
    volume_id: String,
    generation: u64,
    journal_uuid: Option<String>,
    persist_manifest: bool,
    target_snapshot: VolumeScopeSnapshot,
    handle: VolumeStreamHandle,
}

enum WorkerEvent {
    ScanSucceeded(Box<ScanSuccess>),
    /// 扫描途中卷断开：离线并在退避后重试
    ScanDisconnected { volume_id: String, generation: u64 },
    /// 扫描根不可用或条目超限：标记子路径缺失，等待挂载变化
    ScanRootUnavailable { volume_id: String, generation: u64 },
    /// 裁剪开始前发现已不需要（范围又变了、卷开始扫描等）
    PruneAbandoned { volume_id: String, generation: u64, target_snapshot: VolumeScopeSnapshot },
    PruneApplied(Box<PruneApplied>),
    StreamAttached(Box<StreamAttached>),
    /// 没有可用的实时事件流：只更新日志元数据，改由定时重扫保持最新
    StreamUnavailable {
        volume_id: String,
        generation: u64,
        journal_uuid: Option<String>,
        persist_manifest: bool,
    },
    JournalInvalidated { volume_id: String, generation: u64 },
    EventsApplied { volume_id: String, generation: u64, applied_id: u64, applied_events: usize, changed: bool },
    CacheSaveFinished(Box<CacheSaveFinished>),
}

impl CacheSave {
    fn then(mut self, after: AfterSave) -> Self {
        self.then = after;
        self
    }
}

/// manifest 中与缓存内容绑定的字段（检查点、同步时间、条目数、范围快照、日志 UUID）沿用已落盘的记录，
/// 其余状态字段（待确认原因、脏上界、挂载路径等）取槽位当前值
fn record_keeping_persisted_contents(slot: &VolumeSlot, persisted: &VolumeRecord) -> VolumeRecord {
    VolumeRecord {
        last_sync_at: persisted.last_sync_at,
        last_event_id: persisted.last_event_id,
        journal_uuid: persisted.journal_uuid.clone(),
        entry_count: persisted.entry_count,
        scope_snapshot: persisted.scope_snapshot.clone(),
        ..slot.to_record()
    }
}

/// 记录槽位的持久化状态，返回 manifest 是否已在本次转移中改变。
///
/// 缓存干净时直接写完整记录。缓存仍有未落盘的改动时，与缓存内容绑定的字段不得领先于磁盘上的分片，
/// 只写状态字段：待确认原因等安全标记因此不依赖写盘成败，重启后仍会提示；状态没变就不写，对账不会反复写盘。
/// `flush_cache` 为真（卸载、断连、定时与退出前落盘）时同时安排写缓存，写盘后再补齐完整记录；
/// 尚无记录的新卷也必须等缓存落盘后才写入第一条记录。
fn persist_slot_record(
    manifest: &mut VolumeManifest,
    slot: &VolumeSlot,
    volumes_dir: &Path,
    flush_cache: bool,
    effects: &mut TransitionEffects,
) -> bool {
    if matches!(slot.identity, VolumeIdentity::PendingPath { .. }) {
        return false;
    }
    if !slot.dirty_cache {
        return upsert_slot_record(manifest, slot);
    }
    let persisted = manifest.records.iter().find(|r| r.volume_id == slot.volume_id).cloned();
    let changed = persisted.as_ref().is_some_and(|persisted| {
        let record = record_keeping_persisted_contents(slot, persisted);
        let changed = record != *persisted;
        if changed {
            manifest.upsert(record);
        }
        changed
    });
    if flush_cache || persisted.is_none() {
        let after = AfterSave::UpsertRecord { record: Box::new(slot.to_record()) };
        match effects.cache_saves.iter_mut().find(|s| s.volume_id == slot.volume_id) {
            Some(save) if matches!(save.then, AfterSave::MarkSaved) => {
                *save = slot.cache_save(volumes_dir).then(after);
            }
            // 同一转移里已安排了扫描或裁剪提交的写盘：提交本身会在落盘后写入完整记录
            Some(_) => {}
            None => effects.cache_saves.push(slot.cache_save(volumes_dir).then(after)),
        }
    }
    changed
}

/// 仍是该代际且未被取消的槽位：代际已推进的旧 worker 结果一律丢弃
fn live_slot_index(inner: &CoordinatorInner, volume_id: &str, generation: u64) -> Option<usize> {
    inner.slots.iter().position(|s| {
        s.volume_id == volume_id && s.generation == generation && !s.cancel_token.load(Ordering::SeqCst)
    })
}

fn find_live_slot<'a>(inner: &'a mut CoordinatorInner, volume_id: &str, generation: u64) -> Option<&'a mut VolumeSlot> {
    live_slot_index(inner, volume_id, generation).map(move |idx| &mut inner.slots[idx])
}

/// 卷的槽位与 manifest 记录都已不存在：残留的缓存文件按孤儿处理，删除前执行器还会在路径锁内复核
fn push_orphan_cache_if_unclaimed(inner: &CoordinatorInner, volume_id: &str, cache_path: PathBuf, effects: &mut TransitionEffects) {
    let claimed = inner.slots.iter().any(|s| s.volume_id == volume_id)
        || inner.manifest.records.iter().any(|r| r.volume_id == volume_id);
    if !claimed {
        effects.push_cache_delete(volume_id.to_string(), cache_path);
    }
}

/// 后台任务完成事件的纯同步转移：只读写协调器内存状态并产出副作用
fn on_completion(inner: &mut CoordinatorInner, event: WorkerEvent, volumes_dir: &Path, now: Instant) -> Transition {
    let effects = match event {
        WorkerEvent::ScanSucceeded(success) => on_scan_succeeded(inner, *success, volumes_dir),
        WorkerEvent::ScanDisconnected { volume_id, generation } => {
            on_scan_disconnected(inner, &volume_id, generation, volumes_dir, now)
        }
        WorkerEvent::ScanRootUnavailable { volume_id, generation } => {
            on_scan_root_unavailable(inner, &volume_id, generation)
        }
        WorkerEvent::PruneAbandoned { volume_id, generation, target_snapshot } => {
            clear_in_flight_prune(inner, &volume_id, generation, &target_snapshot);
            TransitionEffects::default()
        }
        WorkerEvent::PruneApplied(applied) => on_prune_applied(inner, *applied, volumes_dir),
        WorkerEvent::StreamAttached(attached) => on_stream_attached(inner, *attached, volumes_dir),
        WorkerEvent::StreamUnavailable { volume_id, generation, journal_uuid, persist_manifest } => {
            on_stream_unavailable(inner, &volume_id, generation, journal_uuid, persist_manifest, volumes_dir)
        }
        WorkerEvent::JournalInvalidated { volume_id, generation } => {
            on_journal_invalidated(inner, &volume_id, generation, volumes_dir)
        }
        WorkerEvent::EventsApplied { volume_id, generation, applied_id, applied_events, changed } => {
            on_events_applied(inner, &volume_id, generation, applied_id, applied_events, changed)
        }
        WorkerEvent::CacheSaveFinished(finished) => on_cache_save_finished(inner, *finished, volumes_dir, now),
    };
    Transition::new(effects)
}

/// 完成事件的适配层：上锁转移，在锁外执行副作用
fn complete(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Mutex<()>,
    volumes_dir: &Path,
    queue: &WorkerQueue,
    event: WorkerEvent,
) {
    let applied = on_completion(&mut inner.write(), event, volumes_dir, Instant::now());
    applied.effects.execute(inner, manifest_save_lock, volumes_dir, queue);
}

fn on_scan_succeeded(inner: &mut CoordinatorInner, success: ScanSuccess, volumes_dir: &Path) -> TransitionEffects {
    let ScanSuccess { job, compact, scan_duration, event_id, journal_uuid } = success;
    let mut effects = TransitionEffects::default();
    // 扫描期间若有事件流仍挂着，它对应的是旧分片，换入新结果前一并摘下
    let stale_stream = inner.streams.remove(&job.volume_id);
    let Some(slot) = find_live_slot(inner, &job.volume_id, job.generation) else {
        if let Some(stale) = stale_stream {
            inner.streams.insert(job.volume_id.clone(), stale);
        }
        return effects;
    };
    if let Some(stale) = stale_stream {
        effects.handles_to_drop.push(stale.handle);
    }
    slot.attached_stream = None;
    slot.stream_snapshot = None;
    slot.in_flight_scan_snapshot = None;
    slot.in_flight_prune_snapshot = None;
    slot.scanned_count.store(0, Ordering::Relaxed);
    slot.store.replace_compact(compact);
    slot.scope_snapshot = Some(job.target_snapshot.clone());
    slot.dirty_upper_bound = false;
    slot.pending_confirm_reason = None;
    // 新结果先在内存中可搜；缓存落盘之前 manifest 保持原样，状态也保持扫描中
    slot.dirty_cache = true;
    slot.cache_seq = slot.cache_seq.wrapping_add(1);
    slot.has_cache = true;
    slot.skip_missing_rescan = false;
    slot.entry_count = slot.store.len() as u64;
    slot.last_sync_at = Some(current_unix_secs());
    slot.last_scan_duration = Some(scan_duration);
    slot.last_event_id = (event_id != 0).then_some(event_id);
    slot.journal_uuid = journal_uuid.clone();
    let commit = ScanCommit {
        kind: job.kind,
        mount_root: job.mount_root,
        subpath: job.subpath,
        fstype: job.fstype,
        active_path: job.root,
        target_snapshot: job.target_snapshot,
        journal_uuid,
        checkpoint: slot.checkpoint(),
        store: slot.store.clone(),
    };
    effects
        .cache_saves
        .push(slot.cache_save(volumes_dir).then(AfterSave::CommitScan(Box::new(commit))));
    effects
}

/// 扫描结果的缓存写盘结束（无论成败）：卷上线；缓存确已落盘才推进 manifest，否则留待定时落盘补写
fn on_commit_scan(
    inner: &mut CoordinatorInner,
    finished: &CacheSaveFinished,
    commit: ScanCommit,
    effects: &mut TransitionEffects,
) {
    let Some(slot) = find_live_slot(inner, &finished.volume_id, finished.generation) else {
        push_orphan_cache_if_unclaimed(inner, &finished.volume_id, finished.cache_path.clone(), effects);
        return;
    };
    slot.state = VolumeState::Online;
    // 扫描阶段已等待过事件日志就绪：持久日志卷仍拿不到 UUID 时先标记无实时流，避免上线瞬间闪烁「实时更新」；
    // 仍入队 AttachStream 以便日志稍后出现时能自动恢复。
    slot.stream_unavailable = commit.kind == VolumeKind::LocalExternal
        && fstype_supports_persistent_fsevents_journal(&commit.fstype)
        && commit.journal_uuid.is_none();
    let attach = (commit.kind == VolumeKind::LocalExternal).then(|| AttachStreamJob {
        volume_id: slot.volume_id.clone(),
        generation: slot.generation,
        mount_root: commit.mount_root,
        subpath: commit.subpath,
        fstype: commit.fstype,
        active_path: commit.active_path,
        since_event_id: commit.checkpoint.map(|c| c.event_id),
        stored_journal_uuid: commit.journal_uuid,
        require_journal_verify: false,
        target_snapshot: commit.target_snapshot,
        cancel: Arc::clone(&slot.cancel_token),
        store: commit.store,
    });
    let record = (!slot.dirty_cache && !matches!(slot.identity, VolumeIdentity::PendingPath { .. }))
        .then(|| slot.to_record());
    if let Some(rec) = record {
        inner.manifest.upsert(rec);
        effects.save_manifest = true;
    }
    if let Some(job) = attach {
        effects.tasks.push(WorkerTask::AttachStream(job));
    }
    effects.notify = inner.on_status_change.clone();
}

fn on_scan_disconnected(
    inner: &mut CoordinatorInner,
    volume_id: &str,
    generation: u64,
    volumes_dir: &Path,
    now: Instant,
) -> TransitionEffects {
    let cfg_snap = inner.config.clone();
    let mut effects = TransitionEffects::default();
    let Some(idx) = live_slot_index(inner, volume_id, generation) else {
        return effects;
    };
    let slot = &mut inner.slots[idx];
    cancel_slot_work(slot, &mut effects);
    slot.state = VolumeState::Offline;
    slot.active_mount_root = None;
    slot.is_remounted = false;
    slot.skip_missing_rescan = false;
    // 扫描期间遇到临时断连时设置 30 秒退避重试，避免网络恢复后永远停留在 Offline，也避免死挂载高频打扰
    slot.next_reconnect_retry = Some(now + Duration::from_secs(30));
    slot.entry_count = slot.store.len() as u64;
    reconcile_offline_slot_scope(slot, &cfg_snap, &mut effects);
    effects.save_manifest |= persist_slot_record(&mut inner.manifest, &inner.slots[idx], volumes_dir, true, &mut effects);
    effects.notify = inner.on_status_change.clone();
    effects
}

fn on_scan_root_unavailable(inner: &mut CoordinatorInner, volume_id: &str, generation: u64) -> TransitionEffects {
    let cfg_snap = inner.config.clone();
    let mut effects = TransitionEffects::default();
    let Some(slot) = find_live_slot(inner, volume_id, generation) else {
        return effects;
    };
    stop_attached_stream(slot, &mut effects);
    slot.in_flight_scan_snapshot = None;
    slot.stream_snapshot = None;
    slot.scanned_count.store(0, Ordering::Relaxed);
    slot.state = VolumeState::Missing;
    slot.skip_missing_rescan = true;
    reconcile_offline_slot_scope(slot, &cfg_snap, &mut effects);
    effects.notify = inner.on_status_change.clone();
    effects
}

fn clear_in_flight_prune(inner: &mut CoordinatorInner, volume_id: &str, generation: u64, target: &VolumeScopeSnapshot) {
    if let Some(slot) = inner.slots.iter_mut().find(|slot| {
        slot.volume_id == volume_id
            && slot.generation == generation
            && slot.in_flight_prune_snapshot.as_ref().is_some_and(|s| s.semantically_eq(target))
    }) {
        slot.in_flight_prune_snapshot = None;
    }
}

/// 裁剪前的复核：卷仍是同一代际、同一路径、有缓存且不在扫描中，且当前配置推导的范围与任务一致
fn prune_still_wanted(inner: &CoordinatorInner, job: &PruneJob) -> bool {
    inner.slots.iter().any(|slot| {
        if slot.volume_id != job.volume_id
            || slot.generation != job.generation
            || slot.cancel_token.load(Ordering::SeqCst)
            || !str_paths_equal_ci(&slot.configured_path, &job.configured_path)
            || !str_paths_equal_ci(&slot.active_configured_path, &job.active_configured_path)
            || !slot.has_cache
            || slot.store.is_empty()
            || slot.state == VolumeState::Syncing
        {
            return false;
        }
        VolumeScopeSnapshot::from_config(
            &inner.config,
            Path::new(&slot.configured_path),
            Path::new(&slot.active_configured_path),
        )
        .semantically_eq(&job.target_snapshot)
    })
}

/// 内存分片已按任务范围裁剪：有删减先写缓存，落盘后再推进范围快照；没有删减直接推进
fn on_prune_applied(inner: &mut CoordinatorInner, applied: PruneApplied, volumes_dir: &Path) -> TransitionEffects {
    let PruneApplied { job, removed } = applied;
    let mut effects = TransitionEffects::default();
    let cfg_snap = inner.config.clone();
    let Some(slot) = inner.slots.iter_mut().find(|slot| {
        slot.volume_id == job.volume_id
            && slot.generation == job.generation
            && !slot.cancel_token.load(Ordering::SeqCst)
            && str_paths_equal_ci(&slot.configured_path, &job.configured_path)
            && str_paths_equal_ci(&slot.active_configured_path, &job.active_configured_path)
            && slot.has_cache
            && slot.state != VolumeState::Syncing
    }) else {
        clear_in_flight_prune(inner, &job.volume_id, job.generation, &job.target_snapshot);
        return effects;
    };
    let live_target = VolumeScopeSnapshot::from_config(
        &cfg_snap,
        Path::new(&slot.configured_path),
        Path::new(&slot.active_configured_path),
    );
    if !live_target.semantically_eq(&job.target_snapshot) && removed == 0 {
        // 内存索引未发生删减，直接安全放弃且不写盘
        slot.in_flight_prune_snapshot = None;
        return effects;
    }
    slot.entry_count = slot.store.len() as u64;
    let commit = PruneCommit {
        volume_id: job.volume_id,
        generation: job.generation,
        target_snapshot: job.target_snapshot,
        removed,
        clear_filter_widened: job.clear_filter_widened,
        reattach_stream_after: job.reattach_stream_after,
    };
    if removed > 0 {
        slot.dirty_cache = true;
        slot.cache_seq = slot.cache_seq.wrapping_add(1);
        if !matches!(slot.identity, VolumeIdentity::PendingPath { .. }) {
            effects
                .cache_saves
                .push(slot.cache_save(volumes_dir).then(AfterSave::CommitPrune(Box::new(commit))));
            return effects;
        }
    }
    on_commit_prune(inner, commit, volumes_dir, &mut effects);
    effects
}

fn stream_job_for_slot(slot: &VolumeSlot, target_snapshot: VolumeScopeSnapshot) -> Option<AttachStreamJob> {
    let mount_root = slot.active_mount_root.as_deref()?;
    Some(AttachStreamJob {
        volume_id: slot.volume_id.clone(),
        generation: slot.generation,
        mount_root: PathBuf::from(mount_root),
        subpath: slot.subpath.clone(),
        fstype: slot.fstype.clone(),
        active_path: PathBuf::from(&slot.active_configured_path),
        since_event_id: slot.last_event_id,
        stored_journal_uuid: slot.journal_uuid.clone(),
        require_journal_verify: true,
        target_snapshot,
        cancel: Arc::clone(&slot.cancel_token),
        store: slot.store.clone(),
    })
}

/// 裁剪结果已落盘（或无需落盘）：推进范围快照、解除 FilterWidened 并续接事件流；
/// 期间配置又变了则基于已落盘的任务范围重新对账，绝不在改回宽配置后静默丢条目
fn on_commit_prune(inner: &mut CoordinatorInner, commit: PruneCommit, volumes_dir: &Path, effects: &mut TransitionEffects) {
    let cfg_snap = inner.config.clone();
    let Some(idx) = inner.slots.iter().position(|slot| {
        slot.volume_id == commit.volume_id
            && slot.generation == commit.generation
            && !slot.cancel_token.load(Ordering::SeqCst)
            && slot.state != VolumeState::Syncing
    }) else {
        let cache_path = volumes_dir.join(format!("{}.cache", commit.volume_id));
        push_orphan_cache_if_unclaimed(inner, &commit.volume_id, cache_path, effects);
        return;
    };
    let removed = commit.removed;
    let live_target = VolumeScopeSnapshot::from_config(
        &cfg_snap,
        Path::new(&inner.slots[idx].configured_path),
        Path::new(&inner.slots[idx].active_configured_path),
    );
    let target_matches_live = live_target.semantically_eq(&commit.target_snapshot);
    if !target_matches_live && removed == 0 {
        inner.slots[idx].in_flight_prune_snapshot = None;
        return;
    }
    let mut state_changed = false;
    let can_advance_manifest = !inner.slots[idx].dirty_cache;
    let mut should_upsert_manifest = can_advance_manifest;
    let slot = &mut inner.slots[idx];
    slot.in_flight_prune_snapshot = None;

    if can_advance_manifest {
        slot.scope_snapshot = Some(commit.target_snapshot.clone());
        slot.dirty_upper_bound = false;
        if target_matches_live {
            if commit.clear_filter_widened && slot.pending_confirm_reason == Some(VolumeConfirmReason::FilterWidened) {
                slot.pending_confirm_reason = None;
                if slot.state == VolumeState::NeedsConfirmation {
                    slot.state = VolumeState::Online;
                    state_changed = true;
                }
            }
            if commit.reattach_stream_after
                && slot.state == VolumeState::Online
                && slot.kind == VolumeKind::LocalExternal
                && slot.attached_stream.is_none()
            {
                if let Some(job) = stream_job_for_slot(slot, commit.target_snapshot.clone()) {
                    slot.stream_snapshot = Some(commit.target_snapshot.clone());
                    effects.tasks.push(WorkerTask::AttachStream(job));
                }
            }
        } else {
            match diff_volume_scope(&commit.target_snapshot, &live_target, false) {
                VolumeScopeAction::FullRebuild { reason } => {
                    let merged = VolumeConfirmReason::merge(slot.pending_confirm_reason, reason);
                    if slot.pending_confirm_reason != Some(merged) {
                        slot.pending_confirm_reason = Some(merged);
                        state_changed = true;
                    }
                    if slot.state == VolumeState::Online {
                        slot.state = VolumeState::NeedsConfirmation;
                        state_changed = true;
                    }
                    if slot.state == VolumeState::NeedsConfirmation
                        && merged.allows_live_stream()
                        && slot.kind == VolumeKind::LocalExternal
                        && slot.attached_stream.is_none()
                    {
                        if let Some(job) = stream_job_for_slot(slot, live_target.clone()) {
                            slot.stream_snapshot = Some(live_target.clone());
                            effects.tasks.push(WorkerTask::AttachStream(job));
                        }
                    }
                }
                VolumeScopeAction::PruneOnly => {
                    let blocked_by_higher = slot
                        .pending_confirm_reason
                        .is_some_and(|r| r != VolumeConfirmReason::FilterWidened);
                    let reattach_after = !blocked_by_higher
                        && slot.state == VolumeState::Online
                        && slot.kind == VolumeKind::LocalExternal;
                    enqueue_prune_for_slot(slot, live_target, !blocked_by_higher, reattach_after, effects);
                }
                VolumeScopeAction::NoOp => {}
            }
        }
    } else if !target_matches_live && removed > 0 {
        // 本次缓存未能落盘而内存已被裁减：标记脏上界并升格待确认，防止改回宽配置后永久漏文件。
        // 这里写入的记录不推进范围快照，只让重启后也知道需要用户确认，因此缓存未落盘时也照常写
        slot.dirty_upper_bound = true;
        if let VolumeScopeAction::FullRebuild { reason } =
            diff_volume_scope(&commit.target_snapshot, &live_target, true)
        {
            let merged = VolumeConfirmReason::merge(slot.pending_confirm_reason, reason);
            if slot.pending_confirm_reason != Some(merged) {
                slot.pending_confirm_reason = Some(merged);
                state_changed = true;
            }
            if slot.state == VolumeState::Online {
                slot.state = VolumeState::NeedsConfirmation;
                state_changed = true;
            }
            should_upsert_manifest = true;
        }
    }

    #[cfg(test)]
    if can_advance_manifest {
        effects.prunes_committed += 1;
    }

    if should_upsert_manifest && !matches!(inner.slots[idx].identity, VolumeIdentity::PendingPath { .. }) {
        let rec = inner.slots[idx].to_record();
        inner.manifest.upsert(rec);
        effects.save_manifest = true;
    }
    if removed > 0 || state_changed {
        effects.notify = inner.on_status_change.clone();
    }
}

fn on_stream_attached(inner: &mut CoordinatorInner, attached: StreamAttached, volumes_dir: &Path) -> TransitionEffects {
    let StreamAttached { volume_id, generation, journal_uuid, mut persist_manifest, target_snapshot, handle } = attached;
    let mut effects = TransitionEffects::default();
    let Some(idx) = inner.slots.iter().position(|s| {
        s.volume_id == volume_id
            && s.generation == generation
            && s.live_stream_allowed()
            && !s.cancel_token.load(Ordering::SeqCst)
    }) else {
        // 挂接期间卷已换代或离线：新流直接释放
        effects.handles_to_drop.push(handle);
        return effects;
    };
    let slot = &mut inner.slots[idx];
    if slot.journal_uuid != journal_uuid {
        slot.journal_uuid = journal_uuid;
        persist_manifest = true;
    }
    slot.stream_snapshot = Some(target_snapshot);
    if slot.state == VolumeState::NeedsConfirmation && !slot.dirty_upper_bound {
        slot.dirty_upper_bound = true;
        persist_manifest = true;
    }
    let mode_changed = slot.stream_unavailable;
    slot.attached_stream = Some(generation);
    slot.stream_unavailable = false;
    if mode_changed {
        effects.notify = inner.on_status_change.clone();
    }
    if persist_manifest {
        effects.save_manifest |= persist_slot_record(&mut inner.manifest, &inner.slots[idx], volumes_dir, false, &mut effects);
    }
    if let Some(stale) = inner.streams.insert(volume_id, AttachedStream { generation, handle }) {
        effects.handles_to_drop.push(stale.handle);
    }
    effects
}

fn on_stream_unavailable(
    inner: &mut CoordinatorInner,
    volume_id: &str,
    generation: u64,
    journal_uuid: Option<String>,
    persist_manifest: bool,
    volumes_dir: &Path,
) -> TransitionEffects {
    let mut effects = TransitionEffects::default();
    let Some(idx) = inner.slots.iter().position(|s| {
        s.volume_id == volume_id
            && s.generation == generation
            && s.live_stream_allowed()
            && !s.cancel_token.load(Ordering::SeqCst)
    }) else {
        return effects;
    };
    let slot = &mut inner.slots[idx];
    let changed = slot.journal_uuid != journal_uuid;
    let mode_changed = !slot.stream_unavailable;
    slot.journal_uuid = journal_uuid;
    slot.stream_snapshot = None;
    slot.stream_unavailable = true;
    if mode_changed {
        effects.notify = inner.on_status_change.clone();
    }
    if persist_manifest || changed {
        effects.save_manifest |= persist_slot_record(&mut inner.manifest, &inner.slots[idx], volumes_dir, false, &mut effects);
    }
    effects
}

/// 事件日志失效（持久日志卷 UUID 不符，或运行期出现不可恢复的丢事件）：停止实时流、保留旧缓存只读可搜，
/// 并升格为 `NeedsConfirmation(JournalInvalidated)`，绝不静默排入扫描
fn on_journal_invalidated(inner: &mut CoordinatorInner, volume_id: &str, generation: u64, volumes_dir: &Path) -> TransitionEffects {
    let mut effects = TransitionEffects::default();
    let Some(idx) = inner.slots.iter().position(|s| {
        s.volume_id == volume_id
            && s.generation == generation
            && matches!(s.state, VolumeState::Online | VolumeState::NeedsConfirmation)
            && !s.cancel_token.load(Ordering::SeqCst)
    }) else {
        return effects;
    };
    let slot = &mut inner.slots[idx];
    cancel_slot_work(slot, &mut effects);
    slot.pending_confirm_reason = Some(VolumeConfirmReason::merge(
        slot.pending_confirm_reason,
        VolumeConfirmReason::JournalInvalidated,
    ));
    slot.state = VolumeState::NeedsConfirmation;
    // 事件流可能已在挂接中途被换下，按卷摘下当前挂着的流；在流自身线程上释放句柄是安全的
    effects.streams_to_stop.retain(|stop| stop.volume_id != volume_id);
    if let Some(stale) = inner.streams.remove(volume_id) {
        effects.handles_to_drop.push(stale.handle);
    }
    effects.save_manifest |= persist_slot_record(&mut inner.manifest, &inner.slots[idx], volumes_dir, false, &mut effects);
    effects.notify = inner.on_status_change.clone();
    effects
}

/// 一批事件已写入卷分片：推进检查点并标记缓存待落盘
fn on_events_applied(
    inner: &mut CoordinatorInner,
    volume_id: &str,
    generation: u64,
    applied_id: u64,
    applied_events: usize,
    changed: bool,
) -> TransitionEffects {
    let mut effects = TransitionEffects::default();
    if let Some(slot) = inner
        .slots
        .iter_mut()
        .find(|s| s.volume_id == volume_id && s.generation == generation && s.live_stream_allowed())
    {
        slot.last_event_id = Some(applied_id);
        slot.entry_count = slot.store.len() as u64;
        slot.dirty_cache = true;
        slot.cache_seq = slot.cache_seq.wrapping_add(1);
        slot.cache_persistence.applied_events =
            slot.cache_persistence.applied_events.saturating_add(applied_events);
        if slot.state == VolumeState::NeedsConfirmation {
            slot.dirty_upper_bound = true;
        }
    }
    if changed {
        effects.notify = inner.on_status_change.clone();
    }
    effects
}

fn on_cache_save_finished(
    inner: &mut CoordinatorInner,
    finished: CacheSaveFinished,
    volumes_dir: &Path,
    now: Instant,
) -> TransitionEffects {
    let mut effects = TransitionEffects::default();
    if let SaveOutcome::Saved { cache_seq } = finished.outcome {
        if let Some(slot) = inner
            .slots
            .iter_mut()
            .find(|s| s.volume_id == finished.volume_id && s.generation == finished.generation)
        {
            slot.cache_persistence.saved_events = slot.cache_persistence.saved_events.max(finished.applied_events);
            slot.cache_persistence.last_save = now;
            slot.saved_cache_seq = slot.saved_cache_seq.max(cache_seq);
            if slot.cache_seq <= cache_seq {
                slot.dirty_cache = false;
            }
        }
    }
    let mut finished = finished;
    let then = std::mem::replace(&mut finished.then, AfterSave::MarkSaved);
    match then {
        AfterSave::MarkSaved => {}
        AfterSave::UpsertRecord { record } => {
            if finished.outcome.on_disk() {
                let current = inner
                    .slots
                    .iter()
                    .find(|s| s.volume_id == finished.volume_id && s.generation == finished.generation)
                    .map(|s| if s.dirty_cache { (*record).clone() } else { s.to_record() });
                if let Some(rec) = current {
                    if !inner.manifest.records.contains(&rec) {
                        inner.manifest.upsert(rec);
                        effects.save_manifest = true;
                    }
                }
            }
        }
        AfterSave::CommitScan(commit) => on_commit_scan(inner, &finished, *commit, &mut effects),
        AfterSave::CommitPrune(commit) => on_commit_prune(inner, *commit, volumes_dir, &mut effects),
    }
    effects
}

/// 落盘计划：`only_due` 为真时只保存实时流写入后已到期的脏分片（定时落盘），否则保存全部（退出前）。
/// 干净的槽位直接写记录，脏槽位的记录随缓存落盘再写入
fn plan_persist(inner: &mut CoordinatorInner, volumes_dir: &Path, now: Instant, only_due: bool) -> TransitionEffects {
    let mut effects = TransitionEffects::default();
    let mut manifest_changed = false;
    for idx in 0..inner.slots.len() {
        let slot = &mut inner.slots[idx];
        if only_due {
            if !(slot.dirty_cache && slot.live_stream_allowed() && slot.cache_persistence.is_due(now)) {
                continue;
            }
        } else {
            if matches!(slot.identity, VolumeIdentity::PendingPath { .. }) {
                continue;
            }
            slot.entry_count = slot.store.len() as u64;
        }
        manifest_changed |= persist_slot_record(&mut inner.manifest, &inner.slots[idx], volumes_dir, true, &mut effects);
    }
    // 退出前即使记录没有变化也写一次 manifest，保证磁盘与内存一致
    effects.save_manifest = manifest_changed || !only_due;
    effects
}

/// 在后台 `worker_queue` 执行已缓存卷分片的内存裁剪（允许作用于 Online / NeedsConfirmation / Offline / Missing，
/// 仅跳过 Syncing）。提交与落盘顺序由完成事件决定：`.cache` 写盘之后才推进 `scope_snapshot` 与 manifest。
fn execute_prune_job(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Mutex<()>,
    queue: &WorkerQueue,
    volumes_dir: &Path,
    job: PruneJob,
) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }
    if !prune_still_wanted(&inner.read(), &job) {
        let event = WorkerEvent::PruneAbandoned {
            volume_id: job.volume_id.clone(),
            generation: job.generation,
            target_snapshot: job.target_snapshot,
        };
        complete(inner, manifest_save_lock, volumes_dir, queue, event);
        return;
    }

    let active_root = Path::new(&job.active_configured_path);
    let filter = CompiledFilter::for_volume_snapshot(&job.target_snapshot, active_root);
    let include_hidden = job.target_snapshot.include_hidden;
    let removed = job.store.retain_paths(|path, is_dir| {
        // If the store was concurrently rebased onto a drifted mount root while off-lock,
        // leave entries untouched rather than letting a stale prefix HardDrop the whole shard.
        if !path_starts_with_ci(Path::new(path), active_root) {
            return true;
        }
        filter.evaluate_with_hidden(Path::new(path), is_dir, include_hidden)
            != crate::filter::ScopeDecision::HardDrop
    });
    complete(
        inner,
        manifest_save_lock,
        volumes_dir,
        queue,
        WorkerEvent::PruneApplied(Box::new(PruneApplied { job, removed })),
    );
}

/// 后台 worker：取出所属卷当前不在执行的任务，只做 I/O，结果作为完成事件交回协调器
fn run_worker_loop(
    inner: Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: Arc<Mutex<()>>,
    queue: Arc<WorkerQueue>,
    mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    journal_uuid_provider: JournalUuidProvider,
    journal_ready_wait: Duration,
    volumes_dir: PathBuf,
) {
    while let Some((task, _running)) = queue.pop_blocking() {
        match task {
            WorkerTask::Scan(job) => {
                execute_scan_job(
                    &inner,
                    &manifest_save_lock,
                    &queue,
                    &mount_lister,
                    &journal_uuid_provider,
                    journal_ready_wait,
                    &volumes_dir,
                    job,
                );
            }
            WorkerTask::AttachStream(job) => {
                attach_stream_for_job(
                    &inner,
                    &manifest_save_lock,
                    &queue,
                    &journal_uuid_provider,
                    journal_ready_wait,
                    &volumes_dir,
                    job,
                );
            }
            WorkerTask::Prune(job) => {
                execute_prune_job(&inner, &manifest_save_lock, &queue, &volumes_dir, job);
            }
        }
    }
}

/// 任务结束（含 panic 展开）时释放该卷的执行标记，避免 worker 永久卡在一个卷上。
struct RunningTaskGuard<'a> {
    queue: &'a WorkerQueue,
    volume_id: String,
}

impl Drop for RunningTaskGuard<'_> {
    fn drop(&mut self) {
        self.queue.finish(&self.volume_id);
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_scan_job(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Arc<Mutex<()>>,
    queue: &Arc<WorkerQueue>,
    mount_lister: &Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    journal_uuid_provider: &JournalUuidProvider,
    journal_ready_wait: Duration,
    volumes_dir: &Path,
    job: ScanJob,
) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }

    let event_id = if job.kind == VolumeKind::LocalExternal {
        fsevents::current_event_id()
    } else {
        0
    };
    let journal_uuid = if job.kind == VolumeKind::LocalExternal {
        let wait = if fstype_supports_persistent_fsevents_journal(&job.fstype) {
            journal_ready_wait
        } else {
            journal_ready_wait.min(Duration::from_millis(500))
        };
        poll_live_journal_uuid(journal_uuid_provider, &job.root, &job.cancel, wait)
    } else {
        None
    };

    let filter = CompiledFilter::for_volume_snapshot(&job.target_snapshot, &job.root);
    let mount_root_check = job.root.clone();
    let lister = Arc::clone(mount_lister);
    let is_mounted = move || {
        let mounts = (lister)();
        mounts.iter().any(|m| {
            !crate::volumes::is_system_mount_point(&m.mount_point)
                && path_starts_with_ci(&mount_root_check, Path::new(&m.mount_point))
        })
    };

    let scan_started = Instant::now();
    let notify_cb = inner.read().on_status_change.clone();
    let scanned_counter = Arc::clone(&job.scanned_count);
    let mut last_notify = Instant::now()
        .checked_sub(SCAN_PROGRESS_NOTIFY_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut progress = |count: u64| {
        scanned_counter.store(count, Ordering::Relaxed);
        if last_notify.elapsed() >= SCAN_PROGRESS_NOTIFY_INTERVAL {
            last_notify = Instant::now();
            if let Some(ref cb) = notify_cb {
                cb();
            }
        }
    };

    // 非旋转本地外置卷（SSD）启用多线程并行扫描；机械硬盘（HDD）、用户指定串行卷与网络卷采用单线程批量读取
    let scan_result = if job.kind == VolumeKind::LocalExternal && !job.uses_serial_scan() {
        scanner::scan_volume_compact_atomic_parallel(
            &job.root,
            &filter,
            &job.cancel,
            &is_mounted,
            &mut progress,
        )
    } else {
        scanner::scan_volume_compact_atomic(
            &job.root,
            &filter,
            &job.cancel,
            &is_mounted,
            &mut progress,
        )
    };

    // 强制卸载时，内核把已打开目录的读取截断成「正常读完」，扫描器拿到的是残缺结果却报告成功。
    // 结束时卷已不在挂载表中就按断连处理，绝不能用残缺结果覆盖已有缓存
    let scan_result = match scan_result {
        Ok(_) if !is_mounted() => Err(VolumeScanError::Disconnected(
            "volume left the mount table before the scan finished".to_string(),
        )),
        other => other,
    };

    let event = match scan_result {
        Ok(compact) => {
            let scan_duration = scan_started.elapsed();
            if job.cancel.load(Ordering::SeqCst) {
                return;
            }
            // Pre-build search query structures off-lock before touching the slot.
            compact.warm_query_index();
            WorkerEvent::ScanSucceeded(Box::new(ScanSuccess {
                job,
                compact,
                scan_duration,
                event_id,
                journal_uuid,
            }))
        }
        Err(VolumeScanError::Cancelled) => return,
        Err(VolumeScanError::Disconnected(_)) => WorkerEvent::ScanDisconnected {
            volume_id: job.volume_id,
            generation: job.generation,
        },
        Err(VolumeScanError::RootUnavailable(_)) | Err(VolumeScanError::IndexLimit(_)) => {
            WorkerEvent::ScanRootUnavailable {
                volume_id: job.volume_id,
                generation: job.generation,
            }
        }
    };
    complete(inner, manifest_save_lock, volumes_dir, queue, event);
}

fn open_volume_stream(
    mount_root: &Path,
    subpath: &str,
    active_path: &Path,
    since: u64,
    tx: mpsc::Sender<Vec<fsevents::Event>>,
) -> Option<fsevents::Stream> {
    match fsevents::watch_device(mount_root, subpath, since, tx.clone()) {
        Some(stream) => Some(stream),
        None => fsevents::watch(&[active_path.to_path_buf()], since, tx),
    }
}

enum StreamStartPlan {
    Start {
        since: u64,
        new_journal_uuid: Option<String>,
        persist_manifest: bool,
    },
    KeepWithoutStream {
        new_journal_uuid: Option<String>,
        persist_manifest: bool,
    },
    InvalidateJournal,
}

fn plan_stream_start(
    persistent: bool,
    require_journal_verify: bool,
    stored_journal_uuid: Option<&str>,
    live_uuid: Option<&str>,
    since_event_id: Option<u64>,
    now_id: u64,
) -> StreamStartPlan {
    if !require_journal_verify {
        let since = since_event_id
            .filter(|&id| id > 0 && id <= now_id)
            .unwrap_or(fsevents::SINCE_NOW);
        if live_uuid.is_some() || !persistent {
            return StreamStartPlan::Start {
                since,
                new_journal_uuid: live_uuid.map(str::to_owned),
                persist_manifest: false,
            };
        }
        return StreamStartPlan::KeepWithoutStream {
            new_journal_uuid: None,
            persist_manifest: false,
        };
    }

    // require_journal_verify == true（冷/热重启、拔插重挂、在线裁剪续接、FilterWidened 实时流）：
    // 同挂载会话内（UUID 匹配且检查点有效）：APFS/HFS+ 与 ExFAT 均从 last_event_id 回放历史并续接实时流
    if live_uuid.is_some() && stored_journal_uuid == live_uuid {
        if let Some(id) = since_event_id.filter(|&id| id > 0 && id <= now_id) {
            return StreamStartPlan::Start {
                since: id,
                new_journal_uuid: live_uuid.map(str::to_owned),
                persist_manifest: false,
            };
        }
        if persistent {
            return StreamStartPlan::InvalidateJournal;
        }
        return StreamStartPlan::Start {
            since: fsevents::SINCE_NOW,
            new_journal_uuid: live_uuid.map(str::to_owned),
            persist_manifest: false,
        };
    }

    // 上次与本次都读不到日志 UUID：卷从未有过事件日志（如以不浏览方式挂载的磁盘映像），
    // 不存在「日志被重置」，提示重扫只会每次挂载都误报。保持在线、不挂流，改由按卷定时重扫保持最新。
    if stored_journal_uuid.is_none() && live_uuid.is_none() {
        return StreamStartPlan::KeepWithoutStream {
            new_journal_uuid: None,
            persist_manifest: false,
        };
    }

    // 跨重启/拔插导致 UUID 轮换或缺失：
    // APFS/HFS+ 持久日志卷明确失效 -> NeedsConfirmation(JournalInvalidated)；
    // ExFAT/FAT32/NTFS 等非持久日志卷静默更新 UUID、复用旧缓存并从 SINCE_NOW 接实时流。
    if persistent {
        StreamStartPlan::InvalidateJournal
    } else {
        StreamStartPlan::Start {
            since: fsevents::SINCE_NOW,
            new_journal_uuid: live_uuid.map(str::to_owned),
            persist_manifest: stored_journal_uuid != live_uuid,
        }
    }
}

/// macOS 挂载卷时，`NSWorkspace.didMountNotification` 常比 `fseventsd` 加载 `.fseventsd/fseventsd-uuid`
/// 早数十至数百毫秒（大容量机械盘唤醒时可达 1~2 秒）；仅在首次返回 `None` 时按短退避重试，
/// 一旦拿到 UUID 或取消标记置位立即返回，彻底消除插盘瞬间的 `JournalInvalidated` 误判。
fn poll_live_journal_uuid(
    provider: &JournalUuidProvider,
    path: &Path,
    cancel: &AtomicBool,
    max_wait: Duration,
) -> Option<String> {
    if let Some(uuid) = (provider)(path) {
        return Some(uuid);
    }
    if max_wait.is_zero() {
        return None;
    }
    let deadline = Instant::now() + max_wait;
    let mut step = Duration::from_millis(100);
    while Instant::now() < deadline {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(step.min(remaining));
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(uuid) = (provider)(path) {
            return Some(uuid);
        }
        step = (step * 2).min(Duration::from_millis(500));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn attach_stream_for_job(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Arc<Mutex<()>>,
    queue: &Arc<WorkerQueue>,
    journal_uuid_provider: &JournalUuidProvider,
    journal_ready_wait: Duration,
    volumes_dir: &Path,
    job: AttachStreamJob,
) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }

    let persistent = fstype_supports_persistent_fsevents_journal(&job.fstype);
    let wait = if persistent || job.stored_journal_uuid.is_some() {
        journal_ready_wait
    } else {
        Duration::ZERO
    };
    let live_uuid = poll_live_journal_uuid(journal_uuid_provider, &job.active_path, &job.cancel, wait);
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }
    let now_id = fsevents::current_event_id();

    let unavailable = |journal_uuid, persist_manifest| WorkerEvent::StreamUnavailable {
        volume_id: job.volume_id.clone(),
        generation: job.generation,
        journal_uuid,
        persist_manifest,
    };
    let invalidated = || WorkerEvent::JournalInvalidated {
        volume_id: job.volume_id.clone(),
        generation: job.generation,
    };
    let (since, new_journal_uuid, persist_manifest) = match plan_stream_start(
        persistent,
        job.require_journal_verify,
        job.stored_journal_uuid.as_deref(),
        live_uuid.as_deref(),
        job.since_event_id,
        now_id,
    ) {
        StreamStartPlan::Start {
            since,
            new_journal_uuid,
            persist_manifest,
        } => (since, new_journal_uuid, persist_manifest),
        StreamStartPlan::KeepWithoutStream {
            new_journal_uuid,
            persist_manifest,
        } => {
            complete(inner, manifest_save_lock, volumes_dir, queue, unavailable(new_journal_uuid, persist_manifest));
            return;
        }
        StreamStartPlan::InvalidateJournal => {
            complete(inner, manifest_save_lock, volumes_dir, queue, invalidated());
            return;
        }
    };

    let (tx, rx) = mpsc::channel();
    let stream_opt = open_volume_stream(&job.mount_root, &job.subpath, &job.active_path, since, tx);
    let Some(stream) = stream_opt else {
        let event = if persistent && job.require_journal_verify {
            invalidated()
        } else {
            unavailable(new_journal_uuid, persist_manifest)
        };
        complete(inner, manifest_save_lock, volumes_dir, queue, event);
        return;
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
    let reopen_mount_root = job.mount_root.clone();
    let reopen_subpath = job.subpath.clone();
    let reopen_active_path = job.active_path.clone();
    let filter = CompiledFilter::for_volume_snapshot(&job.target_snapshot, &job.active_path);
    let include_hidden = job.target_snapshot.include_hidden;
    let store = job.store.clone();
    let initial_seen = if since == fsevents::SINCE_NOW {
        now_id
    } else {
        since
    };

    let loop_mount_root = reopen_mount_root.clone();
    let thread = std::thread::Builder::new()
        .name(format!("vol-fs-{}", &volume_id[..volume_id.len().min(8)]))
        .spawn(move || {
            run_volume_stream_loop(
                rx,
                stream_slot_loop,
                stop_flag,
                VolumeStreamTask {
                    target: VolumeStreamTarget {
                        inner: weak_inner,
                        queue: weak_queue,
                        manifest_save_lock: manifest_lock_loop,
                        volumes_dir: volumes_dir_loop,
                        volume_id,
                        generation,
                    },
                    scope: VolumeStreamScope {
                        mount_root: loop_mount_root,
                        active_root,
                        filter,
                        include_hidden,
                    },
                    store,
                    initial_seen,
                    gap_quiet: VOLUME_GAP_QUIET,
                },
                move |replay_since| {
                    let (new_tx, new_rx) = mpsc::channel();
                    let new_stream = open_volume_stream(
                        &reopen_mount_root,
                        &reopen_subpath,
                        &reopen_active_path,
                        replay_since,
                        new_tx,
                    )?;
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
        journal_uuid: new_journal_uuid,
        persist_manifest,
        target_snapshot: job.target_snapshot,
        handle,
    };
    complete(inner, manifest_save_lock, volumes_dir, queue, WorkerEvent::StreamAttached(Box::new(attached)));
}

/// 外置卷事件流的监听范围：事件是否进入索引只取决于这里的根路径与过滤规则。
struct VolumeStreamScope {
    /// 整卷挂载点
    mount_root: PathBuf,
    /// 实际监听的根（整卷或卷内子路径）
    active_root: PathBuf,
    filter: CompiledFilter,
    include_hidden: bool,
}

impl VolumeStreamScope {
    fn admits(&self, path: &Path) -> bool {
        path_starts_with_ci(path, &self.active_root)
            && !self.filter.is_excluded(path)
            && (self.include_hidden || !is_under_hidden_dir(&self.active_root, path))
    }

    fn is_subpath_root(&self) -> bool {
        !paths_equal_ci(&self.active_root, &self.mount_root)
    }
}

/// 卷内子路径根在收到删移类事件时的磁盘状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubpathRootState {
    /// 整卷已卸载：交由挂载生命周期处理，事件流不动索引
    MountGone,
    /// 卷仍挂载而子路径根已不存在
    RootMissing,
    RootPresent,
}

fn probe_subpath_root(scope: &VolumeStreamScope) -> SubpathRootState {
    if !scope.mount_root.exists() {
        SubpathRootState::MountGone
    } else if std::fs::symlink_metadata(&scope.active_root).is_err() {
        SubpathRootState::RootMissing
    } else {
        SubpathRootState::RootPresent
    }
}

/// 外置卷事件流对单个事件的处置。
///
/// 与主索引的处置不同：外置卷无法像主索引那样随时全量对账（可能是休眠的机械硬盘或慢速网络卷），
/// 因此一切「本会话改动已确定丢失」的信号都升级为日志失效，保留旧缓存只读可搜并等待用户确认重扫。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VolumeEventAction {
    /// 历史事件已全部送达
    HistoryDone,
    /// 用户态丢事件：冻结已应用位置，静默后重放
    UserDropped,
    /// 事件日志不可恢复：停止实时流，升级为待确认
    InvalidateJournal,
    /// 合并进待刷入批次
    Enqueue { flags: u32, inode: Option<u64> },
    Ignore,
}

/// 事件流级信号：无论是否处于丢事件冻结期都必须立即处理
fn volume_stream_signal(flags: u32) -> Option<VolumeEventAction> {
    if flags & fsevents::HISTORY_DONE != 0 {
        Some(VolumeEventAction::HistoryDone)
    } else if flags & (fsevents::IDS_WRAPPED | fsevents::KERNEL_DROPPED) != 0 {
        Some(VolumeEventAction::InvalidateJournal)
    } else if flags & fsevents::USER_DROPPED != 0 {
        Some(VolumeEventAction::UserDropped)
    } else {
        None
    }
}

/// 内容级事件处置；`probe` 仅在子路径根收到删移类事件时才会被调用，避免对卷做多余的 stat。
fn classify_volume_change(
    ev: &fsevents::Event,
    scope: &VolumeStreamScope,
    probe: impl FnOnce() -> SubpathRootState,
) -> VolumeEventAction {
    // 仅检查 MUST_SCAN_SUBDIRS；不再监听 MOUNT_CHANGED（挂载生命周期由 NSWorkspace 与协调器管理）
    if ev.flags & fsevents::MUST_SCAN_SUBDIRS != 0 {
        if path_starts_with_ci(&scope.active_root, &ev.path) {
            // 根级或根祖先 MUST_SCAN_SUBDIRS 表示本会话改动已明确丢失 -> 受控确认
            return VolumeEventAction::InvalidateJournal;
        }
        if scope.admits(&ev.path) {
            // 监听根内部局部子目录：按常规子树回扫处理
            return VolumeEventAction::Enqueue {
                flags: fsevents::ITEM_CREATED,
                inode: None,
            };
        }
        return VolumeEventAction::Ignore;
    }
    if ev.flags & fsevents::MOUNT_CHANGED != 0 {
        return VolumeEventAction::Ignore;
    }
    // 根路径普通事件纵深防御：
    // 1. 整卷挂载点根（active_root == mount_root）始终跳过：既防挂载幽灵事件触发同步全扫，也防卸载时误清离线缓存；
    // 2. 卷内子路径根（active_root != mount_root）若在卷仍挂载时被删移，则仅清理该子树；
    //    若被原位替换（ROOT_CHANGED）则标为日志失效交由用户确认。
    if paths_equal_ci(&ev.path, &scope.active_root) {
        let removal = fsevents::ITEM_REMOVED | fsevents::ITEM_RENAMED | fsevents::ROOT_CHANGED;
        if !scope.is_subpath_root() || ev.flags & removal == 0 {
            return VolumeEventAction::Ignore;
        }
        return match probe() {
            SubpathRootState::MountGone => VolumeEventAction::Ignore,
            SubpathRootState::RootMissing => VolumeEventAction::Enqueue {
                flags: fsevents::ITEM_REMOVED,
                inode: None,
            },
            SubpathRootState::RootPresent if ev.flags & fsevents::ROOT_CHANGED != 0 => {
                VolumeEventAction::InvalidateJournal
            }
            SubpathRootState::RootPresent => VolumeEventAction::Ignore,
        };
    }
    if !scope.admits(&ev.path) {
        return VolumeEventAction::Ignore;
    }
    VolumeEventAction::Enqueue {
        flags: ev.flags,
        inode: ev.inode,
    }
}

/// 事件流回写的目标槽位：按卷 ID 与代际定位，代际变化后（重挂载、重扫）旧流的写入自动失效。
struct VolumeStreamTarget {
    inner: Weak<RwLock<CoordinatorInner>>,
    queue: Weak<WorkerQueue>,
    manifest_save_lock: Arc<Mutex<()>>,
    volumes_dir: PathBuf,
    volume_id: String,
    generation: u64,
}

impl VolumeStreamTarget {
    /// 协调器已析构时事件流的结果直接丢弃
    fn complete(&self, event: WorkerEvent) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        // 队列随协调器一起析构；此时只剩不入队的副作用要执行，用一个空队列承接即可
        let queue = self.queue.upgrade().unwrap_or_else(|| Arc::new(WorkerQueue::new()));
        complete(&inner, &self.manifest_save_lock, &self.volumes_dir, &queue, event);
    }

    /// 一批事件已写入卷分片：推进检查点并标记缓存待落盘
    fn record_applied(&self, applied_id: u64, applied_events: usize, changed: bool) {
        self.complete(WorkerEvent::EventsApplied {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
            applied_id,
            applied_events,
            changed,
        });
    }

    fn invalidate_journal(&self) {
        self.complete(WorkerEvent::JournalInvalidated {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
        });
    }
}

/// 一条外置卷实时事件流的全部输入
struct VolumeStreamTask {
    target: VolumeStreamTarget,
    scope: VolumeStreamScope,
    store: IndexStore,
    /// 起始的已应用事件 ID（静默重放从这里重开）
    initial_seen: u64,
    gap_quiet: Duration,
}

fn run_volume_stream_loop<R>(
    mut rx: mpsc::Receiver<Vec<fsevents::Event>>,
    stream_slot: Arc<Mutex<Option<fsevents::Stream>>>,
    stop: Arc<AtomicBool>,
    task: VolumeStreamTask,
    mut reopen_stream: R,
) where
    R: FnMut(u64) -> Option<(fsevents::Stream, mpsc::Receiver<Vec<fsevents::Event>>)>,
{
    let VolumeStreamTask {
        target,
        scope,
        store,
        initial_seen,
        gap_quiet,
    } = task;
    let mut batch = EventBatcher::default();
    let mut applied_id = initial_seen;
    let mut seen = initial_seen;
    let mut gap = GapReplay::new(gap_quiet);
    let mut journal_invalidated = false;

    while !stop.load(Ordering::Acquire) {
        // 丢事件时已拦截达到重放上限的情况，此处到期一律从已安全应用的 applied_id 重开设备级流补齐历史事件
        if gap.take_due().is_some() {
            let Some((new_stream, new_rx)) = reopen_stream(applied_id) else {
                journal_invalidated = true;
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
            seen = applied_id;
            continue;
        }

        let timeout = match gap.remaining_quiet() {
            Some(remaining) => remaining.max(Duration::from_millis(5)),
            None => batch.debounce_timeout(),
        };

        let quiet = match rx.recv_timeout(timeout) {
            Ok(events) => {
                for ev in events {
                    let action = match volume_stream_signal(ev.flags) {
                        Some(signal) => signal,
                        // 等待 USER_DROPPED 静默重放期间不推进 seen/applied_id
                        None if gap.is_frozen() => continue,
                        None => {
                            seen = seen.max(ev.id);
                            classify_volume_change(&ev, &scope, || probe_subpath_root(&scope))
                        }
                    };
                    match action {
                        VolumeEventAction::HistoryDone => gap.history_caught_up(),
                        VolumeEventAction::UserDropped if gap.next_replay_gives_up() => {
                            journal_invalidated = true;
                            break;
                        }
                        VolumeEventAction::UserDropped => {
                            // 纯 USER_DROPPED：冻结 applied_id，丢弃未刷盘暂存事件，待静默后历史重放
                            gap.freeze();
                            batch.clear();
                        }
                        VolumeEventAction::InvalidateJournal => {
                            journal_invalidated = true;
                            break;
                        }
                        VolumeEventAction::Enqueue { flags, inode } => batch.enqueue(ev.path, flags, inode),
                        VolumeEventAction::Ignore => {}
                    }
                }
                false
            }
            Err(mpsc::RecvTimeoutError::Timeout) => true,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if journal_invalidated || stop.load(Ordering::Acquire) {
            break;
        }
        if gap.is_frozen() {
            continue;
        }

        if !batch.is_empty() && batch.is_due(quiet) {
            let (drained, applied_events) = batch.take();
            let (resolved, renames) = resolve_changes(drained, &store);
            match apply_batch(resolved, renames, &store, &scope.filter, scope.include_hidden) {
                Ok((added, removed)) => {
                    applied_id = seen;
                    target.record_applied(applied_id, applied_events, added + removed > 0);
                }
                Err(_) => {
                    journal_invalidated = true;
                    break;
                }
            }
        }
    }

    if journal_invalidated && !stop.load(Ordering::Acquire) {
        target.invalidate_journal();
    }
}

fn is_under_hidden_dir(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.parent().is_some_and(|dirs| {
        dirs.components()
            .any(|part| watcher::is_hidden(Path::new(part.as_os_str())))
    })
}

/// 将用户配置的开关与分钟数换算为周期重扫基础间隔；关闭或非正值返回 `None`，并使用饱和乘法防止极端手工配置溢出。
/// 协调器认为已挂载（在线、扫描中、待确认、子路径缺失）的卷，其挂载点已不在挂载表中。
/// 对账后这类卷都会转为离线且清空挂载点，因此不会在每次轮询中反复触发
fn slots_believe_vanished_mounts(slots: &[VolumeSlot], mounts: &[MountedFsInfo]) -> bool {
    slots.iter().any(|slot| {
        slot.state != VolumeState::Offline
            && slot.active_mount_root.as_deref().is_some_and(|root| {
                !mounts
                    .iter()
                    .any(|m| paths_equal_ci(Path::new(&m.mount_point), Path::new(root)))
            })
    })
}

fn effective_network_rescan_interval(enabled: bool, minutes: u64) -> Option<Duration> {
    if !enabled || minutes == 0 {
        return None;
    }
    Some(Duration::from_secs(minutes.saturating_mul(60)))
}

/// 判断在线网络卷是否到达周期重扫时机：仅允许干净 `Online` 且无待确认原因的网络卷触发，
/// 在用户配置间隔基础上引入上次扫描耗时 5 倍的自适应冷却（上限 6 小时）。
/// 网络卷定时重扫：对到期的在线网络卷槽位发起扫描。网络卷没有可回放的持久事件日志，
/// 只能靠定期全量扫描发现远端改动；到期判定含按上次扫描耗时自适应的冷却期。
fn network_rescan_tick(inner: &mut CoordinatorInner, now: Instant, now_unix: u64) -> TransitionEffects {
    let cfg_snap = inner.config.clone();
    let mut effects = TransitionEffects::default();
    let mut started = 0usize;
    for slot in &mut inner.slots {
        if slot_rescan_due(slot, &cfg_snap.index, now, now_unix) {
            let target_snapshot = VolumeScopeSnapshot::from_config(
                &cfg_snap,
                Path::new(&slot.configured_path),
                Path::new(&slot.active_configured_path),
            );
            prepare_slot_for_scan(slot, &cfg_snap, target_snapshot, now, &mut effects);
            started += 1;
        }
    }
    if started > 0 {
        effects.notify = inner.on_status_change.clone();
    }
    effects
}

/// 卷是否到了按自身重扫设置应当重扫的时机
fn slot_rescan_due(
    slot: &VolumeSlot,
    index: &crate::config::IndexConfig,
    now: Instant,
    now_unix: u64,
) -> bool {
    index
        .effective_volume_rescan_minutes(&slot.configured_path)
        .and_then(|minutes| effective_network_rescan_interval(true, minutes))
        .is_some_and(|interval| network_slot_rescan_due(slot, interval, now, now_unix))
}

fn network_slot_rescan_due(
    slot: &VolumeSlot,
    base_interval: Duration,
    now: Instant,
    now_unix: u64,
) -> bool {
    if !slot.needs_rescan_for_updates()
        || slot.state != VolumeState::Online
        || slot.pending_confirm_reason.is_some()
    {
        return false;
    }
    let adaptive_cap = base_interval.max(Duration::from_secs(6 * 3600));
    let adaptive_cooldown = slot
        .last_scan_duration
        .unwrap_or_default()
        .saturating_mul(5)
        .min(adaptive_cap);
    let effective_interval = base_interval.max(adaptive_cooldown);
    let elapsed_since_sync = slot
        .last_sync_at
        .map(|ts| now_unix.saturating_sub(ts) >= effective_interval.as_secs())
        .unwrap_or(true);
    let recently_triggered = slot
        .last_rescan_triggered
        .is_some_and(|at| now.saturating_duration_since(at) < effective_interval);
    elapsed_since_sync && !recently_triggered
}

/// 定时落盘：实时流写入后到期的脏分片写入缓存，manifest 记录随缓存落盘推进
fn persist_dirty_caches(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Mutex<()>,
    volumes_dir: &Path,
    queue: &WorkerQueue,
) {
    let now = Instant::now();
    // 先持读锁快速检查，绝大多数周期内无待落盘脏分片，避免无谓抢占 CoordinatorInner 写锁阻塞搜索
    let any_due = inner.read().slots.iter().any(|slot| {
        slot.dirty_cache && slot.live_stream_allowed() && slot.cache_persistence.is_due(now)
    });
    if any_due {
        let effects = plan_persist(&mut inner.write(), volumes_dir, now, true);
        effects.execute(inner, manifest_save_lock, volumes_dir, queue);
    }
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{CaseSensitivity, SearchMode};
    use crate::cache;
    use crate::compact_index::CompactIndex;
    use crate::indexer::FileEntry;
    use crate::volumes::{MountedFsInfo, VolumeIdentity, VolumeManifest, VolumeRecord};
    use parking_lot::Mutex;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    #[test]
    fn cancelling_slot_work_defers_token_until_effects_run_or_drop() {
        let mut slot = VolumeSlot::for_test(
            "vid",
            "/Volumes/Disk",
            VolumeKind::LocalExternal,
            VolumeIdentity::PendingPath {
                normalized_path: "/Volumes/Disk".to_string(),
            },
            IndexStore::new(),
        );
        let worker_token = Arc::clone(&slot.cancel_token);
        let generation = slot.generation;

        let mut effects = TransitionEffects::default();
        cancel_slot_work(&mut slot, &mut effects);
        assert_eq!(slot.generation, generation + 1, "代际在锁内立即推进，旧 worker 的提交被拒绝");
        assert!(!Arc::ptr_eq(&worker_token, &slot.cancel_token), "槽位换上新令牌");
        assert!(!worker_token.load(Ordering::SeqCst), "旧令牌留到锁外置位");

        drop(effects);
        assert!(worker_token.load(Ordering::SeqCst), "未执行即丢弃的副作用也必须让旧 worker 停下");
    }

    #[test]
    fn stopping_a_stream_only_detaches_the_generation_it_was_attached_under() {
        let idle_handle = || VolumeStreamHandle {
            stream: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        };
        let mut inner = CoordinatorInner {
            config: AppConfig::default(),
            manifest: VolumeManifest::default(),
            slots: vec![VolumeSlot {
                attached_stream: Some(3),
                ..VolumeSlot::for_test(
                    "vid",
                    "/Volumes/Disk",
                    VolumeKind::LocalExternal,
                    VolumeIdentity::PendingPath {
                        normalized_path: "/Volumes/Disk".to_string(),
                    },
                    IndexStore::new(),
                )
            }],
            streams: HashMap::from([(
                "vid".to_string(),
                AttachedStream {
                    generation: 3,
                    handle: idle_handle(),
                },
            )]),
            on_status_change: None,
            activity: TestActivity::default(),
        };

        let mut effects = TransitionEffects::default();
        stop_attached_stream(&mut inner.slots[0], &mut effects);
        assert!(inner.slots[0].attached_stream.is_none(), "决策立即反映在槽位上");
        assert!(inner.streams.contains_key("vid"), "句柄留到执行副作用时才摘下");

        // 停止请求执行前，事件流已按更新代际重新挂接：旧请求不得误停新流
        inner.streams.insert(
            "vid".to_string(),
            AttachedStream {
                generation: 4,
                handle: idle_handle(),
            },
        );
        let stale_stop = std::mem::take(&mut effects.streams_to_stop);
        assert!(inner.detach_streams(stale_stop).is_empty());
        assert!(inner.streams.contains_key("vid"));

        let current = vec![StreamStop {
            volume_id: "vid".to_string(),
            generation: 4,
        }];
        assert_eq!(inner.detach_streams(current).len(), 1);
        assert!(inner.streams.is_empty());
    }

    #[test]
    fn manifest_is_written_only_when_the_persisted_record_changes() {
        let mut slot = VolumeSlot::for_test(
            "vid",
            "/Volumes/Disk",
            VolumeKind::LocalExternal,
            VolumeIdentity::LocalUuid {
                uuid: "uuid".to_string(),
                subpath: String::new(),
            },
            IndexStore::new(),
        );
        let mut manifest = VolumeManifest::default();
        assert!(upsert_slot_record(&mut manifest, &slot), "新记录需要落盘");
        assert!(!upsert_slot_record(&mut manifest, &slot), "记录未变不重复写盘");

        slot.state = VolumeState::NeedsConfirmation;
        assert!(!upsert_slot_record(&mut manifest, &slot), "卷状态不持久化，仅状态变化不写盘");

        slot.pending_confirm_reason = Some(VolumeConfirmReason::InitialScan);
        assert!(upsert_slot_record(&mut manifest, &slot), "待确认原因属于持久化记录");
        assert_eq!(manifest.records.len(), 1);

        let pending = VolumeSlot::for_test(
            "pending",
            "/Volumes/Later",
            VolumeKind::Network,
            VolumeIdentity::PendingPath {
                normalized_path: "/volumes/later".to_string(),
            },
            IndexStore::new(),
        );
        assert!(!upsert_slot_record(&mut manifest, &pending), "待定路径没有稳定身份，不进入 manifest");
    }

    #[test]
    fn update_mode_reflects_stream_availability_and_rescan_setting() {
        let network = VolumeSlot::for_test(
            "nas",
            "/Volumes/NAS",
            VolumeKind::Network,
            VolumeIdentity::Network {
                fstype: "smbfs".to_string(),
                normalized_source: "nas/share".to_string(),
                subpath: String::new(),
            },
            IndexStore::new(),
        );
        let local = VolumeSlot::for_test(
            "disk",
            "/Volumes/Disk",
            VolumeKind::LocalExternal,
            VolumeIdentity::LocalUuid {
                uuid: "u".to_string(),
                subpath: String::new(),
            },
            IndexStore::new(),
        );
        let no_journal = VolumeSlot {
            stream_unavailable: true,
            ..local.clone()
        };
        let mut index = crate::config::IndexConfig::default();

        assert_eq!(local.update_mode(&index), VolumeUpdateMode::Live);
        assert_eq!(
            network.update_mode(&index),
            VolumeUpdateMode::Manual { reason: ManualUpdateReason::NetworkShare, explicit: false }
        );
        assert_eq!(
            no_journal.update_mode(&index),
            VolumeUpdateMode::Manual { reason: ManualUpdateReason::NoEventJournal, explicit: false }
        );

        index.network_rescan_enabled = true;
        index.network_rescan_minutes = 1440;
        assert_eq!(network.update_mode(&index), VolumeUpdateMode::Periodic { minutes: 1440, explicit: false });
        assert_eq!(no_journal.update_mode(&index), VolumeUpdateMode::Periodic { minutes: 1440, explicit: false });

        index.set_volume_rescan("/Volumes/NAS", crate::config::VolumeRescanSetting::EveryMinutes(2880));
        index.set_volume_rescan("/Volumes/Disk", crate::config::VolumeRescanSetting::Off);
        assert_eq!(network.update_mode(&index), VolumeUpdateMode::Periodic { minutes: 2880, explicit: true });
        assert_eq!(
            no_journal.update_mode(&index),
            VolumeUpdateMode::Manual { reason: ManualUpdateReason::NoEventJournal, explicit: true }
        );
        assert_eq!(local.update_mode(&index), VolumeUpdateMode::Live, "挂着实时事件流的卷不受重扫设置影响");
    }

    #[test]
    fn volume_without_event_journal_is_not_reattached_within_the_same_mount_session() {
        let snap = VolumeScopeSnapshot::from_config(
            &AppConfig::default(),
            Path::new("/Volumes/Quiet"),
            Path::new("/Volumes/Quiet"),
        );
        let mut slot = VolumeSlot {
            stream_unavailable: true,
            ..VolumeSlot::for_test(
                "quiet",
                "/Volumes/Quiet",
                VolumeKind::LocalExternal,
                VolumeIdentity::LocalUuid {
                    uuid: "q".to_string(),
                    subpath: String::new(),
                },
                IndexStore::new(),
            )
        };
        let mut effects = TransitionEffects::default();
        enqueue_attach_stream_for_slot(&mut slot, snap.clone(), true, &mut effects);
        assert!(effects.tasks.is_empty(), "同一挂载会话内不重复挂接，避免误判日志失效");

        slot.stream_unavailable = false;
        enqueue_attach_stream_for_slot(&mut slot, snap, true, &mut effects);
        assert!(matches!(effects.tasks.as_slice(), [WorkerTask::AttachStream(_)]), "重新挂载后照常校验挂接");
    }

    #[test]
    fn volume_event_policy_table() {
        use fsevents::{
            HISTORY_DONE, IDS_WRAPPED, ITEM_CREATED, ITEM_REMOVED, KERNEL_DROPPED, MOUNT_CHANGED,
            MUST_SCAN_SUBDIRS, ROOT_CHANGED, USER_DROPPED,
        };
        let mut config = AppConfig::default();
        config.index.exclude = vec![];
        let active = Path::new("/Volumes/Disk/Work");
        let snap = VolumeScopeSnapshot::from_config(&config, Path::new("/Volumes/Disk"), active);
        let scope = VolumeStreamScope {
            mount_root: PathBuf::from("/Volumes/Disk"),
            active_root: active.to_path_buf(),
            filter: CompiledFilter::for_volume_snapshot(&snap, active),
            include_hidden: true,
        };
        let ev = |path: &str, flags: u32| fsevents::Event {
            path: PathBuf::from(path),
            flags,
            id: 1,
            inode: Some(9),
        };

        // 事件流级信号：外置卷无法随时全量对账，ID 回绕与内核丢事件一律升级为日志失效
        assert_eq!(volume_stream_signal(HISTORY_DONE), Some(VolumeEventAction::HistoryDone));
        assert_eq!(volume_stream_signal(IDS_WRAPPED), Some(VolumeEventAction::InvalidateJournal));
        assert_eq!(volume_stream_signal(KERNEL_DROPPED), Some(VolumeEventAction::InvalidateJournal));
        assert_eq!(volume_stream_signal(USER_DROPPED | MUST_SCAN_SUBDIRS), Some(VolumeEventAction::UserDropped));
        assert_eq!(volume_stream_signal(ITEM_CREATED), None);

        let never_probed = || -> SubpathRootState { panic!("非子路径根删移事件不得探测磁盘") };
        let cases: [(&str, u32, SubpathRootState, VolumeEventAction); 9] = [
            ("/Volumes/Disk", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::InvalidateJournal),
            ("/Volumes/Disk/Work", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::InvalidateJournal),
            ("/Volumes/Disk/Work/sub", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::Enqueue { flags: ITEM_CREATED, inode: None }),
            ("/Volumes/Disk/Other", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::Ignore),
            ("/Volumes/Disk/Work/a", MOUNT_CHANGED, SubpathRootState::RootPresent, VolumeEventAction::Ignore),
            ("/Volumes/Disk/Work", ITEM_REMOVED, SubpathRootState::RootMissing, VolumeEventAction::Enqueue { flags: ITEM_REMOVED, inode: None }),
            ("/Volumes/Disk/Work", ROOT_CHANGED, SubpathRootState::RootPresent, VolumeEventAction::InvalidateJournal),
            ("/Volumes/Disk/Work", ITEM_REMOVED, SubpathRootState::MountGone, VolumeEventAction::Ignore),
            ("/Volumes/Disk/Work/a.txt", ITEM_CREATED, SubpathRootState::RootPresent, VolumeEventAction::Enqueue { flags: ITEM_CREATED, inode: Some(9) }),
        ];
        for (path, flags, root_state, expected) in cases {
            let event = ev(path, flags);
            let action = classify_volume_change(&event, &scope, || root_state);
            assert_eq!(action, expected, "path={path} flags={flags:#x}");
        }
        assert_eq!(
            classify_volume_change(&ev("/Volumes/Disk/Work", ITEM_CREATED), &scope, never_probed),
            VolumeEventAction::Ignore
        );
        assert_eq!(
            classify_volume_change(&ev("/Volumes/Other/a", ITEM_CREATED), &scope, never_probed),
            VolumeEventAction::Ignore
        );

        // 整卷挂载点根的删移事件始终跳过：防卸载时误清离线缓存
        let whole_volume = VolumeStreamScope {
            active_root: PathBuf::from("/Volumes/Disk"),
            ..scope
        };
        assert_eq!(
            classify_volume_change(&ev("/Volumes/Disk", ITEM_REMOVED), &whole_volume, never_probed),
            VolumeEventAction::Ignore
        );
    }

    fn make_entry(name: &str, path: &str, is_dir: bool) -> FileEntry {
        let extension = if is_dir {
            String::new()
        } else {
            Path::new(name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir,
            size: 64,
            modified: 1_700_000_000,
            created_at: 1_700_000_000,
            extension,
        }
    }

    fn seed_volume_cache(
        volumes_dir: &Path,
        record: &VolumeRecord,
        entries: Vec<FileEntry>,
    ) {
        let compact = CompactIndex::from_entries(entries).unwrap();
        let cache_file = volumes_dir.join(format!("{}.cache", record.volume_id));
        let cp = record.last_event_id.map(|id| cache::Checkpoint {
            event_id: id,
            fingerprint: 0,
        });
        cache::save_compact(&compact, cp, &cache_file).unwrap();
    }

    fn base_mounts() -> Vec<MountedFsInfo> {
        vec![MountedFsInfo {
            mount_point: "/".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk3s1s1".to_string(),
            is_local: true,
            uuid: Some("SYS-ROOT-UUID".to_string()),
            total_bytes: 1_000_000,
            volume_name: "Macintosh HD".to_string(),
        }]
    }

    fn make_network_record(
        configured_path: &str,
        active_configured_path: &str,
        active_mount_root: Option<&str>,
        subpath: &str,
        display_name: &str,
        share_source: &str,
        entry_count: u64,
        dirty_filter: bool,
    ) -> VolumeRecord {
        let identity = VolumeIdentity::Network {
            fstype: "smbfs".to_string(),
            normalized_source: share_source.to_string(),
            subpath: subpath.to_string(),
        };
        VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: configured_path.to_string(),
            active_configured_path: active_configured_path.to_string(),
            active_mount_root: active_mount_root.map(str::to_string),
            subpath: subpath.to_string(),
            display_name: display_name.to_string(),
            kind: VolumeKind::Network,
            fstype: "smbfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: None,
            journal_uuid: None,
            entry_count,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter,
            filter_fingerprint: None,
        }
    }

    #[test]
    fn incremental_volume_cache_waits_for_threshold_but_exit_flushes() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let record = make_network_record(
            "/Volumes/Share",
            "/Volumes/Share",
            Some("/Volumes/Share"),
            "",
            "Share",
            "//nas.local/Share",
            1,
            false,
        );
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![make_entry("note.txt", "/Volumes/Share/note.txt", false)],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![record.configured_path.clone()];
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
        );
        assert_eq!(coord.initialize(&config, Arc::new(|| {})), 1);
        {
            coord.inner.write().slots[0].state = VolumeState::Online;
        }

        let mark_dirty = |event_id, events, time_since_save| {
            let mut inner = coord.inner.write();
            let slot = &mut inner.slots[0];
            slot.dirty_cache = true;
            slot.last_event_id = Some(event_id);
            slot.cache_seq += 1;
            slot.cache_persistence.applied_events += events;
            slot.cache_persistence.last_save = Instant::now() - time_since_save;
        };
        let path = volumes_dir.join(format!("{}.cache", record.volume_id));
        let checkpoint = || {
            cache::load_compact(&path)
                .unwrap()
                .1
                .map(|checkpoint| checkpoint.event_id)
        };
        let autosave = || persist_dirty_caches(&coord.inner, &coord.manifest_save_lock, &volumes_dir, &coord.worker_queue);

        mark_dirty(101, PERSIST_EVENTS - 1, Duration::ZERO);
        autosave();
        assert_eq!(checkpoint(), None);
        assert!(coord.inner.read().slots[0].dirty_cache);

        mark_dirty(102, 1, Duration::ZERO);
        autosave();
        assert_eq!(checkpoint(), Some(102));
        assert_eq!(coord.inner.read().slots[0].cache_persistence.saved_events, PERSIST_EVENTS);

        mark_dirty(103, 1, PERSIST_EVERY);
        autosave();
        assert_eq!(checkpoint(), Some(103));

        mark_dirty(104, 1, Duration::ZERO);
        autosave();
        assert_eq!(checkpoint(), Some(103));
        coord.persist_all();
        assert_eq!(checkpoint(), Some(104));
        assert!(!coord.inner.read().slots[0].dirty_cache);
    }

    #[test]
    fn offline_cache_loads_on_init_and_remains_searchable() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");

        let record = make_network_record(
            "/Volumes/Share",
            "/Volumes/Share",
            Some("/Volumes/Share"),
            "",
            "Share",
            "//nas.local/Share",
            2,
            false,
        );
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("Share", "/Volumes/Share", true),
                make_entry("offline_notes.txt", "/Volumes/Share/offline_notes.txt", false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec!["/Volumes/Share".to_string()];

        let mounts = Arc::new(Mutex::new(base_mounts()));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        assert!(coord.peek_has_any_cache(&config));
        let loaded = coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(loaded, 2);

        let statuses = coord.statuses();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].state, VolumeState::Offline);
        assert_eq!(statuses[0].active_path, None);
        assert_eq!(statuses[0].entry_count, 2);
        assert!(!statuses[0].is_remounted);

        let primary = IndexStore::new();
        assert_eq!(coord.total_entry_count(&primary), 2);

        let (results_with_offline, _, err, _) = coord.search(
            &primary,
            "offline_notes",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            50,
            true,
        );
        assert!(err.is_none());
        assert_eq!(results_with_offline.len(), 1);
        assert!(results_with_offline[0].is_offline);
        assert_eq!(results_with_offline[0].volume_name.as_deref(), Some("Share"));

        let (results_online_only, _, _, _) = coord.search(
            &primary,
            "offline_notes",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            50,
            false,
        );
        assert!(results_online_only.is_empty());
    }

    #[test]
    fn remount_dash_one_drift_rebases_in_place_without_rescan() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");

        let record = make_network_record(
            "/Volumes/Share/Projects",
            "/Volumes/Share/Projects",
            Some("/Volumes/Share"),
            "Projects",
            "Share/Projects",
            "//nas.local/share",
            2,
            false,
        );
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("Projects", "/Volumes/Share/Projects", true),
                make_entry("spec.md", "/Volumes/Share/Projects/spec.md", false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec!["/Volumes/Share/Projects".to_string()];

        let mut initial_mounts = base_mounts();
        initial_mounts.push(MountedFsInfo {
            mount_point: "/Volumes/Share-1".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//bob:pass@NAS.LOCAL/share/".to_string(),
            is_local: false,
            uuid: None,
            total_bytes: 0,
            volume_name: "Share-1".to_string(),
        });
        let mounts = Arc::new(Mutex::new(initial_mounts));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        let loaded = coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(loaded, 2);

        let statuses = coord.statuses();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].state, VolumeState::Online);
        assert!(statuses[0].is_remounted);
        assert_eq!(
            statuses[0].active_path.as_deref(),
            Some("/Volumes/Share-1/Projects")
        );

        let primary = IndexStore::new();
        let (hits, _, _, _) = coord.search(
            &primary,
            "in:/Volumes/Share spec.md",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            50,
            true,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].result.entry.path, "/Volumes/Share-1/Projects/spec.md");
        assert!(!hits[0].is_offline);

        // Cache on disk must reflect rebased paths
        let (reloaded_idx, _) =
            cache::load_compact(&volumes_dir.join(format!("{}.cache", record.volume_id))).unwrap();
        let reloaded_paths: Vec<String> = reloaded_idx
            .iter()
            .map(|(_, v)| v.materialize().path)
            .collect();
        assert!(reloaded_paths.contains(&"/Volumes/Share-1/Projects/spec.md".to_string()));

        // Now unmount -> Offline, then remount back at /Volumes/Share -> reverse rebase
        *mounts.lock() = base_mounts();
        coord.notify_volume_did_unmount(Path::new("/Volumes/Share-1"));
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        let mut restored_mounts = base_mounts();
        restored_mounts.push(MountedFsInfo {
            mount_point: "/Volumes/Share".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//nas.local/share".to_string(),
            is_local: false,
            uuid: None,
            total_bytes: 0,
            volume_name: "Share".to_string(),
        });
        *mounts.lock() = restored_mounts;
        coord.notify_volume_mounted(Path::new("/Volumes/Share"));

        let statuses = coord.statuses();
        assert_eq!(statuses[0].state, VolumeState::Online);
        assert!(!statuses[0].is_remounted);
        assert_eq!(
            statuses[0].active_path.as_deref(),
            Some("/Volumes/Share/Projects")
        );
        let (hits_back, _, _, _) = coord.search(
            &primary,
            "spec.md",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            50,
            true,
        );
        assert_eq!(hits_back[0].result.entry.path, "/Volumes/Share/Projects/spec.md");
    }

    #[test]
    fn will_unmount_sets_cancel_token_preserves_cache_and_goes_offline() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();

        // Populate a non-trivial tree so scanning takes non-zero time
        for d in 0..25 {
            let sub = disk_root.join(format!("dir_{d}"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..20 {
                std::fs::write(sub.join(format!("item_{f}.txt")), "payload").unwrap();
            }
        }

        let disk_str = disk_root.to_string_lossy().to_string();
        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-CANCEL-UUID".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: "ExtCancel".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity: identity.clone(),
            last_sync_at: Some(1_700_000_000),
            last_event_id: None,
            journal_uuid: None,
            entry_count: 1,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: Some(VolumeConfirmReason::FilterWidened),
            dirty_filter: false,
            filter_fingerprint: None,
        };
        let sentinel_path = format!("{disk_str}/prior_snapshot.txt");
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![make_entry("prior_snapshot.txt", &sentinel_path, false)],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        let mut initial_mounts = base_mounts();
        initial_mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk9s1".to_string(),
            is_local: true,
            uuid: Some("EXT-CANCEL-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtCancel".to_string(),
        });
        let mounts = Arc::new(Mutex::new(initial_mounts));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        let loaded = coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(loaded, 1);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(coord.confirm_volume_scan(&record.volume_id), Ok(true));

        // Grab cancel token before unmount
        let token = coord.slot_cancel_token(&record.volume_id).unwrap();

        // Immediately trigger willUnmount
        *mounts.lock() = base_mounts();
        coord.notify_volume_will_unmount(&disk_root);

        assert!(token.load(Ordering::SeqCst));
        let statuses = coord.statuses();
        assert_eq!(statuses[0].state, VolumeState::Offline);

        // Give worker thread time to observe cancellation and finish aborting
        std::thread::sleep(Duration::from_millis(200));

        // Prior cache on disk and in store must remain untouched (sentinel preserved)
        let primary = IndexStore::new();
        let (hits, _, _, _) = coord.search(
            &primary,
            "prior_snapshot",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert_eq!(hits.len(), 1);
        assert!(hits[0].is_offline);

        let (disk_idx, _) =
            cache::load_compact(&volumes_dir.join(format!("{}.cache", record.volume_id))).unwrap();
        let disk_paths: Vec<String> = disk_idx.iter().map(|(_, v)| v.materialize().path).collect();
        assert_eq!(disk_paths, vec![sentinel_path]);
    }

    #[test]
    fn config_removal_and_clear_cache_delete_files_and_filter_change_marks_dirty() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");

        let rec_a = make_network_record(
            "/Volumes/VolA",
            "/Volumes/VolA",
            Some("/Volumes/VolA"),
            "",
            "VolA",
            "//nas/VolA",
            1,
            false,
        );
        let rec_b = make_network_record(
            "/Volumes/VolB",
            "/Volumes/VolB",
            Some("/Volumes/VolB"),
            "",
            "VolB",
            "//nas/VolB",
            1,
            false,
        );
        seed_volume_cache(
            &volumes_dir,
            &rec_a,
            vec![make_entry("a.txt", "/Volumes/VolA/a.txt", false)],
        );
        seed_volume_cache(
            &volumes_dir,
            &rec_b,
            vec![make_entry("b.txt", "/Volumes/VolB/b.txt", false)],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec_a.clone());
        manifest.upsert(rec_b.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec!["/Volumes/VolA".to_string(), "/Volumes/VolB".to_string()];

        let mounts = Arc::new(Mutex::new(base_mounts()));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );
        coord.initialize(&config, Arc::new(|| {}));

        // 1. Widen filter rule while offline -> pending_confirm_reason = Some(FilterWidened) in manifest
        let mut updated_filter_cfg = config.clone();
        updated_filter_cfg.index.include_hidden = true;
        coord.on_config_updated(&updated_filter_cfg);

        let m_after_filter = VolumeManifest::load_from_dir(&volumes_dir);
        assert!(m_after_filter
            .records
            .iter()
            .all(|r| r.pending_confirm_reason == Some(VolumeConfirmReason::FilterWidened)));

        // 2. Remove VolA from index_paths -> VolA .cache & manifest record removed
        let mut removed_cfg = updated_filter_cfg.clone();
        removed_cfg.index.index_paths = vec!["/Volumes/VolB".to_string()];
        coord.on_config_updated(&removed_cfg);

        assert!(!volumes_dir.join(format!("{}.cache", rec_a.volume_id)).exists());
        assert!(volumes_dir.join(format!("{}.cache", rec_b.volume_id)).exists());
        let m_after_remove = VolumeManifest::load_from_dir(&volumes_dir);
        assert_eq!(m_after_remove.records.len(), 1);
        assert_eq!(m_after_remove.records[0].volume_id, rec_b.volume_id);
        assert_eq!(coord.statuses().len(), 1);

        // 3. Explicit clear_volume_cache on VolB -> VolB .cache & manifest record removed
        assert_eq!(coord.clear_volume_cache("/Volumes/VolB"), Ok(true));
        assert!(!volumes_dir.join(format!("{}.cache", rec_b.volume_id)).exists());
        let m_after_clear = VolumeManifest::load_from_dir(&volumes_dir);
        assert!(m_after_clear.records.is_empty());
        assert!(coord.statuses().is_empty());
    }

    #[test]
    fn dirty_offline_volume_rescans_with_new_filters_when_mounted() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        std::fs::write(disk_root.join("keep.txt"), "ok").unwrap();
        std::fs::create_dir_all(disk_root.join("secret")).unwrap();
        std::fs::write(disk_root.join("secret/hidden.txt"), "no").unwrap();

        let disk_str = disk_root.to_string_lossy().to_string();
        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-DIRTY-UUID".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: None,
            subpath: String::new(),
            display_name: "ExtDirty".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity: identity.clone(),
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(fsevents::current_event_id()),
            journal_uuid: fsevents::journal_uuid_for_path(&disk_root),
            entry_count: 2,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("keep.txt", &format!("{disk_str}/keep.txt"), false),
                make_entry("hidden.txt", &format!("{disk_str}/secret/hidden.txt"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        let mounts = Arc::new(Mutex::new(base_mounts()));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );
        coord.initialize(&config, Arc::new(|| {}));

        // Add exclusion while offline -> PruneOnly evicts hidden.txt and advances snapshot
        let mut new_cfg = config.clone();
        new_cfg.index.exclude_paths.push(format!("{disk_str}/secret"));
        coord.on_config_updated(&new_cfg);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        // Now plug disk in and notify -> directly Online without full rescan
        let mut online_mounts = base_mounts();
        online_mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk10s1".to_string(),
            is_local: true,
            uuid: Some("EXT-DIRTY-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtDirty".to_string(),
        });
        *mounts.lock() = online_mounts;
        coord.notify_volume_mounted(&disk_root);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert_eq!(coord.scans_dispatched(), 0);

        let primary = IndexStore::new();
        let (keep_hits, _, _, _) = coord.search(
            &primary,
            "keep.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert_eq!(keep_hits.len(), 1);
        let (secret_hits, _, _, _) = coord.search(
            &primary,
            "hidden.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert!(secret_hits.is_empty());

        let m_final = VolumeManifest::load_from_dir(&volumes_dir);
        assert_eq!(m_final.records[0].pending_confirm_reason, None);
        assert!(m_final.records[0].scope_snapshot.is_some());
    }

    #[test]
    fn missing_subpath_while_mounted_transitions_to_missing_and_rescan_recovers() {
        let cache_dir = TempDir::new().unwrap();
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let subpath_dir = disk_root.join("Projects");

        let disk_str = disk_root.to_string_lossy().to_string();
        let configured_str = subpath_dir.to_string_lossy().to_string();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![configured_str.clone()];
        config.index.include_hidden = true;

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk11s1".to_string(),
            is_local: true,
            uuid: Some("EXT-MISSING-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtMissing".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if coord.statuses()[0].state == VolumeState::Missing {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Missing);

        // Now create the missing subpath on the mounted volume and trigger rescan
        std::fs::create_dir_all(&subpath_dir).unwrap();
        std::fs::write(subpath_dir.join("restored.md"), "ok").unwrap();
        assert_eq!(coord.rescan_volume(&configured_str), Ok(true));

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if coord.statuses()[0].state == VolumeState::Online {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);

        let primary = IndexStore::new();
        let (hits, _, _, _) = coord.search(
            &primary,
            "restored.md",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            false,
        );
        assert_eq!(hits.len(), 1);

        // Unmount -> rescan_volume returns Ok(false)
        *mounts_state.lock() = base_mounts();
        coord.notify_volume_did_unmount(&disk_root);
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);
        assert_eq!(coord.rescan_volume(&configured_str), Ok(false));
    }

    #[test]
    fn volume_swap_at_same_configured_path_resets_old_cache_and_scans_new_volume() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        // Create Disk B's file BEFORE seeding Disk A's cache + event checkpoint so FSEvents
        // cannot synthesize beta_only.txt if Disk A's store fails to reset on swap.
        std::fs::write(disk_root.join("beta_only.txt"), "disk-b").unwrap();

        let id_a = VolumeIdentity::LocalUuid {
            uuid: "SWAP-DISK-A".to_string(),
            subpath: String::new(),
        };
        let rec_a = VolumeRecord {
            volume_id: id_a.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: "ExtDisk".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity: id_a,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(fsevents::current_event_id()),
            journal_uuid: fsevents::journal_uuid_for_path(&disk_root),
            entry_count: 1,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &rec_a,
            vec![make_entry(
                "alpha_only.txt",
                &format!("{disk_str}/alpha_only.txt"),
                false,
            )],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec_a);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        let mut mounts_a = base_mounts();
        mounts_a.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk20s1".to_string(),
            is_local: true,
            uuid: Some("SWAP-DISK-A".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtDisk".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts_a));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);

        let primary = IndexStore::new();
        let (alpha_hits, _, _, _) = coord.search(
            &primary,
            "alpha_only.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            false,
        );
        assert_eq!(alpha_hits.len(), 1);

        // Unmount Disk A and mount a completely different Disk B at the same path
        *mounts_state.lock() = base_mounts();
        coord.notify_volume_did_unmount(&disk_root);
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        let mut mounts_b = base_mounts();
        mounts_b.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk21s1".to_string(),
            is_local: true,
            uuid: Some("SWAP-DISK-B".to_string()),
            total_bytes: 800_000,
            volume_name: "ExtDisk".to_string(),
        });
        *mounts_state.lock() = mounts_b;
        coord.notify_volume_mounted(&disk_root);

        let expected_vid_b = VolumeIdentity::LocalUuid {
            uuid: "SWAP-DISK-B".to_string(),
            subpath: String::new(),
        }
        .volume_id();

        // Passive swap to uncached Disk B wipes Disk A and waits for confirmation
        assert_eq!(coord.statuses()[0].volume_id, expected_vid_b);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::InitialScan)
        );
        assert_eq!(coord.confirm_volume_scan(&expected_vid_b), Ok(true));

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let st = coord.statuses();
            if st[0].volume_id == expected_vid_b && st[0].state == VolumeState::Online {
                let (beta_hits, _, _, _) = coord.search(
                    &primary,
                    "beta_only.txt",
                    SearchMode::Auto,
                    CaseSensitivity::Auto,
                    10,
                    false,
                );
                if !beta_hits.is_empty() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }

        let st = coord.statuses();
        assert_eq!(st[0].volume_id, expected_vid_b);
        assert_eq!(st[0].state, VolumeState::Online);

        let (alpha_after, _, _, _) = coord.search(
            &primary,
            "alpha_only.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert!(
            alpha_after.is_empty(),
            "old Disk A entries must be wiped when Disk B mounts at the same path"
        );

        let (beta_after, _, _, _) = coord.search(
            &primary,
            "beta_only.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            false,
        );
        assert_eq!(beta_after.len(), 1);
    }

    #[test]
    fn live_fsevents_updates_are_flushed_to_cache_on_will_unmount() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        std::fs::write(disk_root.join("initial_file.txt"), "v1").unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk22s1".to_string(),
            is_local: true,
            uuid: Some("EXT-LIVE-FLUSH-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtLive".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_state);
        let vid = VolumeIdentity::LocalUuid {
            uuid: "EXT-LIVE-FLUSH-UUID".to_string(),
            subpath: String::new(),
        }
        .volume_id();

        {
            let coord = VolumeCoordinator::with_mount_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(move || mounts_read.lock().clone()),
            );
            coord.initialize(&config, Arc::new(|| {}));
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if coord.statuses()[0].state == VolumeState::Online {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);

            // Give the per-volume FSEventStream thread a brief moment to register
            std::thread::sleep(Duration::from_millis(300));
            std::fs::write(disk_root.join("live_added.txt"), "live").unwrap();

            let primary = IndexStore::new();
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut seen_live = false;
            while Instant::now() < deadline {
                let (hits, _, _, _) = coord.search(
                    &primary,
                    "live_added.txt",
                    SearchMode::Auto,
                    CaseSensitivity::Auto,
                    10,
                    false,
                );
                if !hits.is_empty() {
                    seen_live = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(seen_live, "per-volume FSEvents must ingest live_added.txt");

            // Unmount immediately before the 60s periodic autosave fires
            coord.notify_volume_will_unmount(&disk_root);
            assert_eq!(coord.statuses()[0].state, VolumeState::Offline);
        }

        // Verify .cache on disk was flushed by willUnmount and retained live_added.txt
        let (reloaded_compact, _) = cache::load_compact(&volumes_dir.join(format!("{vid}.cache"))).unwrap();
        let paths: Vec<String> = reloaded_compact
            .iter()
            .map(|(_, v)| v.materialize().path)
            .collect();
        assert!(
            paths.iter().any(|p| p.ends_with("/live_added.txt")),
            "dirty store must be flushed on willUnmount before saving manifest"
        );
    }

    #[test]
    fn reconnecting_cached_local_external_with_missing_or_mismatched_journal_enters_needs_confirmation()
    {
        for stored_journal in [None, Some("STALE-MISMATCHED-UUID".to_string())] {
            let cache_dir = TempDir::new().unwrap();
            let volumes_dir = cache_dir.path().join("volumes");
            let disk_dir = TempDir::new().unwrap();
            let disk_root = disk_dir.path().canonicalize().unwrap();
            let disk_str = disk_root.to_string_lossy().to_string();

            std::fs::write(disk_root.join("offline_catchup.txt"), "new").unwrap();

            let identity = VolumeIdentity::LocalUuid {
                uuid: "EXT-JOURNAL-CHECK".to_string(),
                subpath: String::new(),
            };
            let record = VolumeRecord {
                volume_id: identity.volume_id(),
                configured_path: disk_str.clone(),
                active_configured_path: disk_str.clone(),
                active_mount_root: Some(disk_str.clone()),
                subpath: String::new(),
                display_name: "ExtJournal".to_string(),
                kind: VolumeKind::LocalExternal,
                fstype: "apfs".to_string(),
                identity: identity.clone(),
                last_sync_at: Some(1_700_000_000),
                last_event_id: stored_journal.as_ref().map(|_| 1),
                journal_uuid: stored_journal,
                entry_count: 1,
                scope_snapshot: None,
                dirty_upper_bound: false,
                pending_confirm_reason: None,
                dirty_filter: false,
                filter_fingerprint: None,
            };
            seed_volume_cache(
                &volumes_dir,
                &record,
                vec![make_entry(
                    "stale_cached.txt",
                    &format!("{disk_str}/stale_cached.txt"),
                    false,
                )],
            );
            let mut manifest = VolumeManifest::default();
            manifest.upsert(record);
            manifest.save_atomic(&volumes_dir).unwrap();

            let mut config = AppConfig::default();
            config.index.index_paths = vec![disk_str.clone()];
            config.index.include_hidden = true;

            let mut mounts = base_mounts();
            mounts.push(MountedFsInfo {
                mount_point: disk_str.clone(),
                fstype: "apfs".to_string(),
                from_name: "/dev/disk23s1".to_string(),
                is_local: true,
                uuid: Some("EXT-JOURNAL-CHECK".to_string()),
                total_bytes: 500_000,
                volume_name: "ExtJournal".to_string(),
            });
            let mounts_state = Arc::new(Mutex::new(mounts));
            let mounts_read = Arc::clone(&mounts_state);
            let coord = VolumeCoordinator::with_mount_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(move || mounts_read.lock().clone()),
            );

            coord.initialize(&config, Arc::new(|| {}));
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            // 持久日志卷 UUID 缺失或不匹配：绝不静默全扫，转入 NeedsConfirmation(JournalInvalidated) 并保留旧缓存可搜
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::JournalInvalidated)
            );
            let primary = IndexStore::new();
            let (stale_hits, _, _, _) = coord.search(
                &primary,
                "stale_cached.txt",
                SearchMode::Auto,
                CaseSensitivity::Auto,
                10,
                false,
            );
            assert_eq!(stale_hits.len(), 1);

            // 用户确认后才执行扫描并补齐离线新增文件
            assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut found = false;
            while Instant::now() < deadline {
                let (hits, _, _, _) = coord.search(
                    &primary,
                    "offline_catchup.txt",
                    SearchMode::Auto,
                    CaseSensitivity::Auto,
                    10,
                    false,
                );
                if !hits.is_empty() && coord.statuses()[0].state == VolumeState::Online {
                    found = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            assert!(found, "confirming JournalInvalidated volume must rescan cleanly");
        }
    }

    #[test]
    fn monitor_notices_unannounced_unmount_even_if_its_last_observation_already_lacked_the_mount() {
        // 监控线程上次轮询时盘不在；随后经系统通知插回、又在下一次轮询前被直接拔掉（无通知）。
        // 挂载表与监控线程上次看到的一样，但协调器仍认为盘在线，必须据此对账
        let cache_dir = TempDir::new().unwrap();
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();
        std::fs::write(disk_root.join("bounce.txt"), "ok").unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        let config_store = ConfigStore::new(config.clone());
        let disk_mount = MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk25s1".to_string(),
            is_local: true,
            uuid: Some("EXT-BOUNCE-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtBounce".to_string(),
        };
        let mounts_state = Arc::new(Mutex::new([base_mounts(), vec![disk_mount.clone()]].concat()));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        coord.start_monitor(config_store, Arc::new(|| {}));

        // 正常推出，并让监控线程至少轮询一次、记住「盘不在」
        coord.notify_volume_will_unmount(&disk_root);
        *mounts_state.lock() = base_mounts();
        coord.notify_volume_did_unmount(&disk_root);
        std::thread::sleep(MONITOR_POLL_INTERVAL + Duration::from_millis(500));
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        // 插回（有通知）后立刻无通知拔掉，两次动作落在同一轮询间隔内
        *mounts_state.lock() = [base_mounts(), vec![disk_mount]].concat();
        coord.notify_volume_mounted(&disk_root);
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        *mounts_state.lock() = base_mounts();

        let deadline = Instant::now() + MONITOR_POLL_INTERVAL * 3;
        while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Offline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline, "协调器认为在线的盘已不在挂载表中");
    }

    #[test]
    fn will_unmount_grace_prevents_monitor_bounce_until_did_unmount_or_mount() {
        let cache_dir = TempDir::new().unwrap();
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();
        std::fs::write(disk_root.join("eject_test.txt"), "ok").unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;
        let config_store = ConfigStore::new(config.clone());

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk24s1".to_string(),
            is_local: true,
            uuid: Some("EXT-GRACE-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtGrace".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        coord.start_monitor(config_store, Arc::new(|| {}));

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if coord.statuses()[0].state == VolumeState::Online {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);

        // Simulate macOS lag: willUnmount arrives while mount list still contains disk_root
        coord.notify_volume_will_unmount(&disk_root);
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        // Wait past one 3-second monitor poll cycle while mount list still includes disk_root
        std::thread::sleep(Duration::from_millis(3400));
        assert_eq!(
            coord.statuses()[0].state,
            VolumeState::Offline,
            "monitor poll must not bounce volume back Online during unmount grace period"
        );

        // Remount notification explicitly clears the grace window
        coord.notify_volume_mounted(&disk_root);
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    }

    #[test]
    fn dirty_filter_missing_subpath_does_not_spin_rescan_across_monitor_polls() {
        let cache_dir = TempDir::new().unwrap();
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let missing_sub = disk_root.join("DoesNotExistYet");
        let configured_str = missing_sub.to_string_lossy().to_string();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![configured_str.clone()];
        config.index.include_hidden = true;
        let config_store = ConfigStore::new(config.clone());

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_root.to_string_lossy().to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk25s1".to_string(),
            is_local: true,
            uuid: Some("EXT-MISSING-DIRTY-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtMissingDirty".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if coord.statuses()[0].state == VolumeState::Missing {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Missing);

        // Trigger filter narrowing while subpath is Missing: stays Missing and never spins.
        let mut updated = config.clone();
        updated.index.exclude.push("tmp_ignored".to_string());
        config_store.update(updated.clone());
        coord.on_config_updated(&updated);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Missing);

        let gen_after_settle = coord.slot_generation(&configured_str).unwrap();
        coord.start_monitor(config_store, Arc::new(|| {}));
        std::thread::sleep(Duration::from_millis(3500));

        assert_eq!(coord.statuses()[0].state, VolumeState::Missing);
        assert_eq!(
            coord.slot_generation(&configured_str),
            Some(gen_after_settle),
            "monitor poll must not repeatedly re-trigger Syncing on Missing"
        );
    }

    #[test]
    fn worker_queue_enqueue_enforces_generation_and_cancellation_monotonicity() {
        let queue = WorkerQueue::new();
        let active_cancel_2 = Arc::new(AtomicBool::new(false));
        let active_cancel_1 = Arc::new(AtomicBool::new(false));
        let cancelled_3 = Arc::new(AtomicBool::new(true));
        let snap = VolumeScopeSnapshot::from_config(
            &AppConfig::default(),
            Path::new("/Volumes/A"),
            Path::new("/Volumes/A"),
        );

        queue.enqueue(WorkerTask::Scan(ScanJob {
            volume_id: "vid-a".to_string(),
            generation: 2,
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            mount_root: PathBuf::from("/Volumes/A"),
            subpath: String::new(),
            root: PathBuf::from("/Volumes/A"),
            target_snapshot: snap.clone(),
            serial_scan_required: false,
            device_name: String::new(),
            scanned_count: Arc::new(AtomicU64::new(0)),
            cancel: Arc::clone(&active_cancel_2),
        }));

        // Stale lower-generation task must not evict generation 2
        queue.enqueue(WorkerTask::AttachStream(AttachStreamJob {
            volume_id: "vid-a".to_string(),
            generation: 1,
            mount_root: PathBuf::from("/Volumes/A"),
            subpath: String::new(),
            fstype: "apfs".to_string(),
            active_path: PathBuf::from("/Volumes/A"),
            since_event_id: Some(1),
            stored_journal_uuid: None,
            require_journal_verify: false,
            target_snapshot: snap.clone(),
            cancel: active_cancel_1,
            store: IndexStore::new(),
        }));

        // Cancelled task (even with higher generation) must not enqueue or evict
        queue.enqueue(WorkerTask::AttachStream(AttachStreamJob {
            volume_id: "vid-a".to_string(),
            generation: 3,
            mount_root: PathBuf::from("/Volumes/A"),
            subpath: String::new(),
            fstype: "apfs".to_string(),
            active_path: PathBuf::from("/Volumes/A"),
            since_event_id: Some(1),
            stored_journal_uuid: None,
            require_journal_verify: false,
            target_snapshot: snap.clone(),
            cancel: cancelled_3,
            store: IndexStore::new(),
        }));

        // Unrelated volume coexists independently
        queue.enqueue(WorkerTask::Scan(ScanJob {
            volume_id: "vid-b".to_string(),
            generation: 1,
            kind: VolumeKind::Network,
            fstype: "smbfs".to_string(),
            mount_root: PathBuf::from("/Volumes/B"),
            subpath: String::new(),
            root: PathBuf::from("/Volumes/B"),
            target_snapshot: snap.clone(),
            serial_scan_required: true,
            device_name: String::new(),
            scanned_count: Arc::new(AtomicU64::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
        }));

        let (first, running_a) = queue.pop_blocking().unwrap();
        assert_eq!(first.volume_id(), "vid-a");
        assert!(matches!(first, WorkerTask::Scan(ref j) if j.generation == 2));
        drop(running_a);

        let (second, _running_b) = queue.pop_blocking().unwrap();
        assert_eq!(second.volume_id(), "vid-b");

        // Newer non-cancelled task for same volume replaces older generation
        queue.enqueue(WorkerTask::Scan(ScanJob {
            volume_id: "vid-a".to_string(),
            generation: 2,
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            mount_root: PathBuf::from("/Volumes/A"),
            subpath: String::new(),
            root: PathBuf::from("/Volumes/A"),
            target_snapshot: snap.clone(),
            serial_scan_required: false,
            device_name: String::new(),
            scanned_count: Arc::new(AtomicU64::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
        }));
        queue.enqueue(WorkerTask::Scan(ScanJob {
            volume_id: "vid-a".to_string(),
            generation: 4,
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            mount_root: PathBuf::from("/Volumes/A"),
            subpath: String::new(),
            root: PathBuf::from("/Volumes/A"),
            target_snapshot: snap,
            serial_scan_required: false,
            device_name: String::new(),
            scanned_count: Arc::new(AtomicU64::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
        }));
        let newest = queue.pop_blocking().unwrap().0;
        assert!(matches!(newest, WorkerTask::Scan(ref j) if j.generation == 4));
    }

    #[test]
    fn initialize_same_path_swap_counts_only_active_volume_preloaded_entries() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        // Seed cached manifest + 2 entries for old Disk A at disk_str
        let id_a = VolumeIdentity::LocalUuid {
            uuid: "COUNT-DISK-A".to_string(),
            subpath: String::new(),
        };
        let rec_a = VolumeRecord {
            volume_id: id_a.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: "DiskA".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity: id_a,
            last_sync_at: Some(1_700_000_000),
            last_event_id: None,
            journal_uuid: None,
            entry_count: 2,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &rec_a,
            vec![
                make_entry("a1.txt", &format!("{disk_str}/a1.txt"), false),
                make_entry("a2.txt", &format!("{disk_str}/a2.txt"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec_a);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        // Live mount at disk_str is uncached Disk B
        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk30s1".to_string(),
            is_local: true,
            uuid: Some("COUNT-DISK-B".to_string()),
            total_bytes: 500_000,
            volume_name: "DiskB".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        let loaded = coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(
            loaded, 0,
            "discarded manifest cache from old Disk A must not be counted in initialize return value"
        );
    }

    #[test]
    fn reconcile_updates_display_name_and_fstype_without_swap() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");

        let record = make_network_record(
            "/Volumes/Share",
            "/Volumes/Share",
            Some("/Volumes/Share"),
            "",
            "OldLabel",
            "//nas.local/share",
            1,
            false,
        );
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![make_entry("doc.txt", "/Volumes/Share/doc.txt", false)],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec!["/Volumes/Share".to_string()];

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: "/Volumes/Share".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//nas.local/share".to_string(),
            is_local: false,
            uuid: None,
            total_bytes: 0,
            volume_name: "RenamedShare".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.statuses()[0].display_name, "RenamedShare");
    }

    #[test]
    fn scan_commit_after_cache_save_unlinks_orphan_and_never_reonlines_an_unmounted_volume() {
        // 情形 A：扫描结果写缓存期间卷被清除缓存（槽位与记录都已移除）-> 写盘后续动作发现无人认领，删除孤儿缓存
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let vid = VolumeIdentity::Network {
            fstype: "smbfs".to_string(),
            normalized_source: "//nas/orphan".to_string(),
            subpath: String::new(),
        }
        .volume_id();
        let cache_path = volumes_dir.join(format!("{vid}.cache"));
        let store = IndexStore::new();
        store.replace_compact(
            CompactIndex::from_entries(vec![make_entry(
                "orphan.txt",
                "/Volumes/Orphan/orphan.txt",
                false,
            )])
            .unwrap(),
        );

        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
        );
        {
            let mut inner = coord.inner.write();
            inner.slots.push(VolumeSlot {
                display_name: "Orphan".to_string(),
                fstype: "smbfs".to_string(),
                from_name: "//nas/orphan".to_string(),
                state: VolumeState::Syncing,
                entry_count: 1,
                last_sync_at: Some(1_700_000_000),
                has_cache: true,
                dirty_cache: true,
                cache_seq: 1,
                ..VolumeSlot::for_test(
                    vid.clone(),
                    "/Volumes/Orphan",
                    VolumeKind::Network,
                    VolumeIdentity::Network {
                        fstype: "smbfs".to_string(),
                        normalized_source: "//nas/orphan".to_string(),
                        subpath: String::new(),
                    },
                    store.clone(),
                )
            });
        }

        // 先清除缓存移除槽位，再模拟扫描结果的缓存写盘迟到完成
        assert_eq!(coord.clear_volume_cache(&vid), Ok(true));
        cache::save_compact(&store.read(), None, &cache_path).unwrap();
        assert!(cache_path.exists());

        complete(
            &coord.inner,
            &coord.manifest_save_lock,
            &volumes_dir,
            &coord.worker_queue,
            scan_commit_finished(&vid, 1, cache_path.clone(), &store),
        );
        assert!(
            !cache_path.exists(),
            "orphaned .cache written during clear_volume_cache race must be unlinked"
        );
        assert!(VolumeManifest::load_from_dir(&volumes_dir).records.is_empty());

        // 情形 B：扫描结果已换入内存、缓存尚未落盘时卷即将卸载 -> 即将卸载自行把新结果写入缓存，
        // 迟到的扫描写盘后续动作因代际已推进而放弃，卷保持离线
        let cache_dir2 = TempDir::new().unwrap();
        let volumes_dir2 = cache_dir2.path().join("volumes");
        let vid2 = VolumeIdentity::Network {
            fstype: "smbfs".to_string(),
            normalized_source: "//nas/race".to_string(),
            subpath: String::new(),
        }
        .volume_id();
        let cache_path2 = volumes_dir2.join(format!("{vid2}.cache"));
        let store2 = IndexStore::new();
        store2.replace_compact(
            CompactIndex::from_entries(vec![make_entry(
                "fresh_before_unmount.txt",
                "/Volumes/Race/fresh_before_unmount.txt",
                false,
            )])
            .unwrap(),
        );
        let coord2 = VolumeCoordinator::with_mount_lister(
            cache_dir2.path().to_path_buf(),
            Arc::new(base_mounts),
        );
        {
            let mut inner = coord2.inner.write();
            inner.slots.push(VolumeSlot {
                display_name: "Race".to_string(),
                fstype: "smbfs".to_string(),
                from_name: "//nas/race".to_string(),
                state: VolumeState::Syncing,
                entry_count: 1,
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(77),
                has_cache: true,
                dirty_cache: true,
                cache_seq: 1,
                ..VolumeSlot::for_test(
                    vid2.clone(),
                    "/Volumes/Race",
                    VolumeKind::Network,
                    VolumeIdentity::Network {
                        fstype: "smbfs".to_string(),
                        normalized_source: "//nas/race".to_string(),
                        subpath: String::new(),
                    },
                    store2.clone(),
                )
            });
        }

        coord2.notify_volume_will_unmount(Path::new("/Volumes/Race"));
        assert_eq!(coord2.statuses()[0].state, VolumeState::Offline);

        // 扫描结果的缓存写盘晚于即将卸载才结束：代际已推进，不得把卷重新标为在线
        complete(
            &coord2.inner,
            &coord2.manifest_save_lock,
            &volumes_dir2,
            &coord2.worker_queue,
            scan_commit_finished(&vid2, 1, cache_path2.clone(), &store2),
        );
        assert_eq!(coord2.statuses()[0].state, VolumeState::Offline);
        assert!(cache_path2.exists(), "willUnmount must flush the freshly scanned store to .cache");
        let (reloaded, cp) = cache::load_compact(&cache_path2).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(cp.map(|c| c.event_id), Some(77));
    }

    /// 扫描结果缓存写盘结束的完成事件
    fn scan_commit_finished(volume_id: &str, generation: u64, cache_path: PathBuf, store: &IndexStore) -> WorkerEvent {
        let root = PathBuf::from("/Volumes/Commit");
        WorkerEvent::CacheSaveFinished(Box::new(CacheSaveFinished {
            volume_id: volume_id.to_string(),
            generation,
            applied_events: 0,
            cache_path,
            outcome: SaveOutcome::Saved { cache_seq: 1 },
            then: AfterSave::CommitScan(Box::new(ScanCommit {
                kind: VolumeKind::Network,
                mount_root: root.clone(),
                subpath: String::new(),
                fstype: "smbfs".to_string(),
                active_path: root.clone(),
                target_snapshot: VolumeScopeSnapshot::from_config(&AppConfig::default(), &root, &root),
                journal_uuid: None,
                checkpoint: None,
                store: store.clone(),
            })),
        }))
    }

    fn attach_task(volume_id: &str, generation: u64) -> WorkerTask {
        WorkerTask::AttachStream(AttachStreamJob {
            volume_id: volume_id.to_string(),
            generation,
            mount_root: PathBuf::from("/tmp"),
            subpath: String::new(),
            fstype: "apfs".to_string(),
            active_path: PathBuf::from("/tmp"),
            since_event_id: None,
            stored_journal_uuid: None,
            require_journal_verify: false,
            target_snapshot: VolumeScopeSnapshot::from_config(
                &AppConfig::default(),
                Path::new("/tmp"),
                Path::new("/tmp"),
            ),
            cancel: Arc::new(AtomicBool::new(false)),
            store: IndexStore::new(),
        })
    }

    #[test]
    fn worker_queue_runs_volumes_in_parallel_but_serializes_the_same_volume() {
        let queue = WorkerQueue::new();
        queue.enqueue(attach_task("a", 1));
        let (first, running_a) = queue.pop_blocking().unwrap();
        assert_eq!(first.volume_id(), "a");

        // 同一卷正在执行时，后续任务必须排队；其他卷可以立即取走
        queue.enqueue(attach_task("a", 2));
        queue.enqueue(attach_task("b", 1));
        let (second, _running_b) = queue.pop_blocking().unwrap();
        assert_eq!(second.volume_id(), "b");

        drop(running_a);
        let (next, _running_a2) = queue.pop_blocking().unwrap();
        assert_eq!(next.volume_id(), "a");
        assert_eq!(next.generation(), 2);
    }

    #[test]
    fn monitor_refresh_preserves_syncing_state_for_cached_volume_rescan() {
        let cache_dir = tempfile::tempdir().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let mount = MountedFsInfo {
            mount_point: "/Volumes/NasSync".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//nas.local/NasSync".to_string(),
            is_local: false,
            uuid: None,
            total_bytes: 0,
            volume_name: "NasSync".to_string(),
        };
        let mounts = vec![mount.clone()];
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts.clone()),
        );
        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec!["/Volumes/NasSync".to_string()];

        let vid = VolumeIdentity::Network {
            fstype: "smbfs".to_string(),
            normalized_source: "//nas.local/NasSync".to_string(),
            subpath: String::new(),
        }
        .volume_id();

        let store = IndexStore::new();
        store.replace_compact(
            CompactIndex::from_entries(vec![make_entry(
                "existing.txt",
                "/Volumes/NasSync/existing.txt",
                false,
            )])
            .unwrap(),
        );

        {
            let mut inner = coord.inner.write();
            inner.config = cfg.clone();
            let snap = VolumeScopeSnapshot::from_config(
                &cfg,
                Path::new("/Volumes/NasSync"),
                Path::new("/Volumes/NasSync"),
            );
            inner.slots.push(VolumeSlot {
                display_name: "NasSync".to_string(),
                fstype: "smbfs".to_string(),
                from_name: "//nas.local/NasSync".to_string(),
                state: VolumeState::Syncing,
                entry_count: 1,
                last_sync_at: Some(1_700_000_000),
                scope_snapshot: Some(snap.clone()),
                in_flight_scan_snapshot: Some(snap),
                has_cache: true,
                generation: 2,
                last_rescan_triggered: Some(Instant::now()),
                ..VolumeSlot::for_test(
                    vid,
                    "/Volumes/NasSync",
                    VolumeKind::Network,
                    VolumeIdentity::Network {
                        fstype: "smbfs".to_string(),
                        normalized_source: "//nas.local/NasSync".to_string(),
                        subpath: String::new(),
                    },
                    store,
                )
            });
        }

        let effects = apply_event(&coord.inner, std::slice::from_ref(&mount), &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects;
        assert!(effects.tasks.is_empty(), "in-flight rescan must not be duplicated");
        assert!(effects.notify.is_none(), "unchanged Syncing state should not emit spurious status notifications");
        assert_eq!(coord.statuses()[0].state, VolumeState::Syncing);
    }

    #[test]
    fn network_periodic_rescan_applies_adaptive_cooldown_for_slow_scans() {
        let now = Instant::now();
        let now_unix = current_unix_secs();
        let mut slot = VolumeSlot {
            display_name: "SlowNas".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//nas.local/SlowNas".to_string(),
            entry_count: 100,
            last_sync_at: Some(now_unix.saturating_sub(120)),
            has_cache: true,
            // 上次扫描耗了 60 秒，自适应冷却至少 300 秒，即使配置了 60 秒基础间隔也不应立刻重扫
            last_scan_duration: Some(Duration::from_secs(60)),
            ..VolumeSlot::for_test(
                "slow-nas",
                "/Volumes/SlowNas",
                VolumeKind::Network,
                VolumeIdentity::Network {
                    fstype: "smbfs".to_string(),
                    normalized_source: "//nas.local/SlowNas".to_string(),
                    subpath: String::new(),
                },
                IndexStore::new(),
            )
        };

        assert!(!network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));

        // 超过 300 秒冷却期后应触发周期重扫
        slot.last_sync_at = Some(now_unix.saturating_sub(305));
        assert!(network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));

        // 存在待确认原因或处于 NeedsConfirmation 时禁止周期重扫越权覆盖
        slot.pending_confirm_reason = Some(VolumeConfirmReason::FilterWidened);
        assert!(!network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));
        slot.state = VolumeState::NeedsConfirmation;
        assert!(!network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));

        // 开关关闭或间隔为 0 时一律不调度周期重扫；超大分钟数使用饱和乘法避免溢出
        assert_eq!(effective_network_rescan_interval(false, 1440), None);
        assert_eq!(effective_network_rescan_interval(true, 0), None);
        assert_eq!(
            effective_network_rescan_interval(true, 1440),
            Some(Duration::from_secs(24 * 3600))
        );
        assert_eq!(
            effective_network_rescan_interval(true, u64::MAX),
            Some(Duration::from_secs(u64::MAX))
        );
    }

    #[test]
    fn network_rescan_tick_starts_due_network_slots_only_and_respects_recent_trigger() {
        let now = Instant::now();
        let now_unix = current_unix_secs();
        let network = |id: &str, path: &str| VolumeSlot {
            last_sync_at: Some(now_unix.saturating_sub(3600)),
            has_cache: true,
            ..VolumeSlot::for_test(
                id,
                path,
                VolumeKind::Network,
                VolumeIdentity::Network {
                    fstype: "smbfs".to_string(),
                    normalized_source: format!("//nas{path}"),
                    subpath: String::new(),
                },
                IndexStore::new(),
            )
        };
        let local = VolumeSlot {
            last_sync_at: Some(now_unix.saturating_sub(3600)),
            ..VolumeSlot::for_test(
                "local",
                "/Volumes/Disk",
                VolumeKind::LocalExternal,
                VolumeIdentity::PendingPath {
                    normalized_path: "/Volumes/Disk".to_string(),
                },
                IndexStore::new(),
            )
        };
        let mut inner = CoordinatorInner {
            config: AppConfig::default(),
            manifest: VolumeManifest::default(),
            slots: vec![network("nas-a", "/Volumes/A"), local, network("nas-b", "/Volumes/B")],
            streams: HashMap::new(),
            on_status_change: None,
            activity: TestActivity::default(),
        };
        inner.slots[2].last_sync_at = Some(now_unix);
        inner.config.index.network_rescan_enabled = true;
        inner.config.index.network_rescan_minutes = 1;

        let effects = network_rescan_tick(&mut inner, now, now_unix);
        let scanned: Vec<_> = effects
            .tasks
            .iter()
            .filter_map(|task| match task {
                WorkerTask::Scan(job) => Some(job.volume_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(scanned, ["nas-a"], "仅到期的在线网络卷发起重扫");
        assert_eq!(inner.slots[0].state, VolumeState::Syncing);
        assert_eq!(inner.slots[0].last_rescan_triggered, Some(now));
        assert!(effects.tasks.iter().all(|task| matches!(task, WorkerTask::Scan(job) if job.serial_scan_required)));

        inner.slots[0].state = VolumeState::Online;
        let again = network_rescan_tick(&mut inner, now + Duration::from_secs(1), now_unix);
        assert!(again.tasks.is_empty(), "刚触发过的槽位在冷却期内不重复发起");
    }

    #[test]
    fn on_config_updated_skips_redundant_reconcile_and_warms_loaded_shards() {
        let cache_dir = tempfile::tempdir().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let rec = make_network_record(
            "/Volumes/Archive",
            "/Volumes/Archive",
            Some("/Volumes/Archive"),
            "",
            "Archive",
            "//nas.local/archive",
            1,
            false,
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec.clone());
        manifest.save_atomic(&volumes_dir).unwrap();
        seed_volume_cache(
            &volumes_dir,
            &rec,
            vec![make_entry(
                "quarterly_report.pdf",
                "/Volumes/Archive/quarterly_report.pdf",
                false,
            )],
        );

        let mut config = AppConfig::default();
        config.index.index_paths = vec!["/Volumes/Archive".to_string()];
        config.index.exclude_paths = vec![];

        let mount_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mount_calls_ref = Arc::clone(&mount_calls);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || {
                mount_calls_ref.fetch_add(1, Ordering::SeqCst);
                base_mounts()
            }),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(mount_calls.load(Ordering::SeqCst), 1);

        // 传入与当前 index 完全一致的配置应直接短路，不触发重复挂载表探测
        coord.on_config_updated(&config);
        assert_eq!(
            mount_calls.load(Ordering::SeqCst),
            1,
            "unchanged IndexConfig must short-circuit without calling mount_lister"
        );

        // 真正修改 index 配置时应触发一次对账，再次重复传入则继续短路
        let mut next = config.clone();
        next.index.exclude.push("cache_tmp".to_string());
        coord.on_config_updated(&next);
        assert_eq!(mount_calls.load(Ordering::SeqCst), 2);
        coord.on_config_updated(&next);
        assert_eq!(mount_calls.load(Ordering::SeqCst), 2);

        // 后台预热应覆盖已加载的离线卷分片并保证立即可搜
        let stores = coord.loaded_stores();
        assert_eq!(stores.len(), 1);
        coord.warm_query_indexes();
        let primary = IndexStore::new();
        let (hits, _, err, _) = coord.search(
            &primary,
            "quarterly_report",
            SearchMode::Substring,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert!(err.is_none());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].result.entry.name, "quarterly_report.pdf");
    }

    #[test]
    fn local_fallback_matches_replugged_device_and_drifted_mount_without_collision() {
        let identity = VolumeIdentity::LocalFallback {
            fstype: "msdos".into(),
            source: "/dev/disk4s1".into(),
            total_bytes: 32_000_000_000,
            volume_name: "MyUSB".into(),
            subpath: String::new(),
            exact_name_key: false,
        };
        let drifted_mount = MountedFsInfo {
            mount_point: "/Volumes/MyUSB-1".into(),
            fstype: "msdos".into(),
            from_name: "/dev/disk5s1".into(),
            is_local: true,
            uuid: None,
            total_bytes: 32_000_000_000,
            volume_name: "MyUSB-1".into(),
        };
        let exact_other = MountedFsInfo {
            mount_point: "/Volumes/Photos-2025".into(),
            fstype: "msdos".into(),
            from_name: "/dev/disk6s1".into(),
            is_local: true,
            uuid: None,
            total_bytes: 32_000_000_000,
            volume_name: "Photos-2025".into(),
        };
        assert_eq!(
            match_mount_for_identity(&identity, &[exact_other.clone(), drifted_mount.clone()])
                .map(|m| m.mount_point.as_str()),
            Some("/Volumes/MyUSB-1")
        );

        let photos_id = VolumeIdentity::LocalFallback {
            fstype: "msdos".into(),
            source: "/dev/disk6s1".into(),
            total_bytes: 32_000_000_000,
            volume_name: "Photos".into(),
            subpath: String::new(),
            exact_name_key: false,
        };
        assert!(match_mount_for_identity(&photos_id, &[exact_other]).is_none());

        // 两张同容量同卷名无 UUID 盘在线时，精确卷名与原设备节点优先
        let same_name_other_dev = MountedFsInfo {
            mount_point: "/Volumes/MyUSB".into(),
            fstype: "msdos".into(),
            from_name: "/dev/disk7s1".into(),
            is_local: true,
            uuid: None,
            total_bytes: 32_000_000_000,
            volume_name: "MyUSB".into(),
        };
        let same_name_orig_dev = MountedFsInfo {
            mount_point: "/Volumes/MyUSB-orig".into(),
            fstype: "msdos".into(),
            from_name: "/dev/disk4s1".into(),
            is_local: true,
            uuid: None,
            total_bytes: 32_000_000_000,
            volume_name: "MyUSB".into(),
        };
        assert_eq!(
            match_mount_for_identity(&identity, &[same_name_other_dev, same_name_orig_dev, drifted_mount])
                .map(|m| m.from_name.as_str()),
            Some("/dev/disk4s1")
        );

        // 带有效 UUID 的同规格同名卷绝不能被无 UUID 的 LocalFallback 身份误匹配劫持
        let uuid_bearing_mount = MountedFsInfo {
            mount_point: "/Volumes/MyUSB".into(),
            fstype: "msdos".into(),
            from_name: "/dev/disk8s1".into(),
            is_local: true,
            uuid: Some("REAL-EXFAT-UUID-1234".into()),
            total_bytes: 32_000_000_000,
            volume_name: "MyUSB".into(),
        };
        assert!(
            match_mount_for_identity(&identity, &[uuid_bearing_mount]).is_none(),
            "LocalFallback must never hijack a local mount that carries a valid UUID"
        );
    }

    #[test]
    fn twin_local_fallback_drives_do_not_collide_or_steal_slots() {
        let cache_dir = TempDir::new().unwrap();
        let mounts_parent = TempDir::new().unwrap();
        let parent_canon = mounts_parent.path().canonicalize().unwrap();
        let drive1_root = parent_canon.join("Backup-1");
        let drive2_root = parent_canon.join("Backup-2");
        std::fs::create_dir_all(&drive1_root).unwrap();
        std::fs::create_dir_all(&drive2_root).unwrap();
        std::fs::write(drive1_root.join("alpha.txt"), "one").unwrap();
        std::fs::write(drive2_root.join("beta.txt"), "two").unwrap();

        let drive1_str = drive1_root.to_string_lossy().to_string();
        let drive2_str = drive2_root.to_string_lossy().to_string();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![drive1_str.clone(), drive2_str.clone()];
        config.index.include_hidden = true;

        let mut twin_mounts = base_mounts();
        twin_mounts.push(MountedFsInfo {
            mount_point: drive1_str.clone(),
            fstype: "exfat".into(),
            from_name: "/dev/disk4s1".into(),
            is_local: true,
            uuid: None,
            total_bytes: 64_000_000_000,
            volume_name: "Backup-1".into(),
        });
        twin_mounts.push(MountedFsInfo {
            mount_point: drive2_str.clone(),
            fstype: "exfat".into(),
            from_name: "/dev/disk5s1".into(),
            is_local: true,
            uuid: None,
            total_bytes: 64_000_000_000,
            volume_name: "Backup-2".into(),
        });
        let mounts = Arc::new(Mutex::new(twin_mounts));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        coord.initialize(&config, Arc::new(|| {}));
        let statuses = coord.statuses();
        assert_eq!(statuses.len(), 2, "两张同容量编号无 UUID 外置盘必须各自保留独立槽位");
        assert_ne!(
            statuses[0].volume_id, statuses[1].volume_id,
            "两张并发配置的编号无 UUID 外置盘必须拥有互不冲突的 volume_id"
        );
        let active_paths: HashSet<String> = statuses
            .iter()
            .filter_map(|s| s.active_path.clone())
            .collect();
        assert!(active_paths.contains(&drive1_str));
        assert!(active_paths.contains(&drive2_str));
    }

    #[test]
    fn local_fallback_replug_drift_rebases_cached_slot_without_rescan() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let mounts_parent = TempDir::new().unwrap();
        let parent_canon = mounts_parent.path().canonicalize().unwrap();
        let orig_root = parent_canon.join("MyUSB");
        let drifted_root = parent_canon.join("MyUSB-1");
        std::fs::create_dir_all(&drifted_root).unwrap();

        let orig_str = orig_root.to_string_lossy().to_string();
        let drifted_str = drifted_root.to_string_lossy().to_string();
        let live_journal = fsevents::journal_uuid_for_path(&drifted_root);
        let live_event_id = fsevents::current_event_id();

        let identity = VolumeIdentity::LocalFallback {
            fstype: "exfat".into(),
            source: "/dev/disk4s1".into(),
            total_bytes: 64_000_000_000,
            volume_name: "MyUSB".into(),
            subpath: String::new(),
            exact_name_key: false,
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: orig_str.clone(),
            active_configured_path: orig_str.clone(),
            active_mount_root: Some(orig_str.clone()),
            subpath: String::new(),
            display_name: "MyUSB".into(),
            kind: VolumeKind::LocalExternal,
            fstype: "exfat".into(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(live_event_id),
            journal_uuid: live_journal,
            entry_count: 2,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("MyUSB", &orig_str, true),
                make_entry("invoice.pdf", &format!("{orig_str}/invoice.pdf"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![orig_str.clone()];

        let mut replugged_mounts = base_mounts();
        replugged_mounts.push(MountedFsInfo {
            mount_point: drifted_str.clone(),
            fstype: "exfat".into(),
            from_name: "/dev/disk5s1".into(),
            is_local: true,
            uuid: None,
            total_bytes: 64_000_000_000,
            volume_name: "MyUSB-1".into(),
        });
        let mounts = Arc::new(Mutex::new(replugged_mounts));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        let loaded = coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(loaded, 2);

        let statuses = coord.statuses();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].state, VolumeState::Online);
        assert!(statuses[0].is_remounted);
        assert_eq!(statuses[0].active_path.as_deref(), Some(drifted_str.as_str()));

        let primary = IndexStore::new();
        let (hits, _, err, _) = coord.search(
            &primary,
            "invoice.pdf",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            20,
            true,
        );
        assert!(err.is_none());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].result.entry.path, format!("{drifted_str}/invoice.pdf"));
        assert!(!hits[0].is_offline);
    }

    #[test]
    fn offline_config_and_fda_fingerprint_change_prunes_and_rescans_across_restart() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        std::fs::write(disk_root.join("keep.txt"), "ok").unwrap();
        std::fs::create_dir_all(disk_root.join("secret")).unwrap();
        std::fs::write(disk_root.join("secret/hidden.txt"), "no").unwrap();

        let disk_str = disk_root.to_string_lossy().to_string();
        let mounted = vec![MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk41s1".to_string(),
            is_local: true,
            uuid: Some("EXT-FP-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtFp".to_string(),
        }];

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        // 1. Initial launch with FDA=false while mounted: confirm scan completes and stores scope_snapshot.
        {
            let mut m = base_mounts();
            m.extend(mounted.clone());
            let coord = VolumeCoordinator::with_mount_and_fda_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(move || m.clone()),
                Arc::new(|| false),
            );
            coord.initialize(&config, Arc::new(|| {}));
            assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
                std::thread::sleep(Duration::from_millis(25));
            }
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);
            coord.persist_all();
        }

        let manifest_after_scan = VolumeManifest::load_from_dir(&volumes_dir);
        assert_eq!(manifest_after_scan.records.len(), 1);
        assert!(manifest_after_scan.records[0].scope_snapshot.is_some());
        assert_eq!(manifest_after_scan.records[0].pending_confirm_reason, None);

        // 2. While quit and unplugged, user edits config.toml to exclude `secret/` (narrowing -> PruneOnly)
        // and flips FDA (completely isolated from external volumes).
        let mut offline_edited_config = config.clone();
        offline_edited_config
            .index
            .exclude_paths
            .push(format!("{disk_str}/secret"));
        let primary = IndexStore::new();
        let mounts_state = Arc::new(Mutex::new(base_mounts()));
        let mounts_read = Arc::clone(&mounts_state);
        {
            let coord = VolumeCoordinator::with_mount_and_fda_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(move || mounts_read.lock().clone()),
                Arc::new(|| true),
            );
            coord.initialize(&offline_edited_config, Arc::new(|| {}));
            assert!(
                coord.wait_for_workers_idle(Duration::from_secs(5)),
                "offline prune worker must finish in time"
            );
            assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

            // Immediately upon offline relaunch, excluded entries must already be pruned.
            let (secret_hits, _, _, _) = coord.search(
                &primary,
                "hidden.txt",
                SearchMode::Auto,
                CaseSensitivity::Auto,
                10,
                true,
            );
            assert!(
                secret_hits.is_empty(),
                "excluded secret/hidden.txt must be pruned immediately on offline relaunch"
            );
            let (keep_hits, _, _, _) = coord.search(
                &primary,
                "keep.txt",
                SearchMode::Auto,
                CaseSensitivity::Auto,
                10,
                true,
            );
            assert_eq!(keep_hits.len(), 1);
            let m_after_prune = VolumeManifest::load_from_dir(&volumes_dir);
            assert_eq!(m_after_prune.records[0].pending_confirm_reason, None);
            assert!(m_after_prune.records[0]
                .scope_snapshot
                .as_ref()
                .unwrap()
                .exclude_subpaths
                .contains(&"secret".to_string()));

            // Replug after pure narrowing + FDA flip -> directly Online with ZERO full rescan!
            let mut replugged = base_mounts();
            replugged.extend(mounted);
            *mounts_state.lock() = replugged;
            coord.notify_volume_mounted(&disk_root);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);
            assert_eq!(coord.scans_dispatched(), 0);
        }
    }

    #[test]
    fn runtime_exclude_evicts_offline_volume_cache_immediately() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let mounts_parent = TempDir::new().unwrap();
        let parent_canon = mounts_parent.path().canonicalize().unwrap();
        let orig_root = parent_canon.join("Drive");
        let drifted_root = parent_canon.join("Drive-1");
        std::fs::create_dir_all(drifted_root.join("private")).unwrap();
        std::fs::write(drifted_root.join("public.txt"), "ok").unwrap();
        std::fs::write(drifted_root.join("private/tax.pdf"), "secret").unwrap();

        let orig_str = orig_root.to_string_lossy().to_string();
        let drifted_str = drifted_root.to_string_lossy().to_string();
        let config_initial = {
            let mut cfg = AppConfig::default();
            cfg.index.index_paths = vec![orig_str.clone()];
            cfg.index.include_hidden = true;
            cfg
        };
        let initial_snap =
            VolumeScopeSnapshot::from_config(&config_initial, &orig_root, &drifted_root);

        let identity = VolumeIdentity::LocalUuid {
            uuid: "OFFLINE-EVICT-UUID".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: orig_str.clone(),
            active_configured_path: drifted_str.clone(),
            active_mount_root: Some(drifted_str.clone()),
            subpath: String::new(),
            display_name: "Drive".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: None,
            journal_uuid: None,
            entry_count: 2,
            scope_snapshot: Some(initial_snap),
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("public.txt", &format!("{drifted_str}/public.txt"), false),
                make_entry("tax.pdf", &format!("{drifted_str}/private/tax.pdf"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mounts = Arc::new(Mutex::new(base_mounts()));
        let mounts_read = Arc::clone(&mounts);
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
            Arc::new(|| true),
        );
        let notify_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let notify_hits_cb = Arc::clone(&notify_hits);
        coord.initialize(
            &config_initial,
            Arc::new(move || {
                notify_hits_cb.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        // Exclude using the configured path while the offline cache holds drifted paths.
        let mut updated = config_initial.clone();
        updated
            .index
            .exclude_paths
            .push(format!("{orig_str}/private"));
        let before_notify = notify_hits.load(Ordering::SeqCst);
        coord.on_config_updated(&updated);
        assert!(
            coord.wait_for_workers_idle(Duration::from_secs(5)),
            "runtime offline prune worker must finish in time"
        );
        assert!(
            notify_hits.load(Ordering::SeqCst) > before_notify,
            "evicting offline entries must emit status change notification"
        );

        let primary = IndexStore::new();
        let (tax_hits, _, _, _) = coord.search(
            &primary,
            "tax.pdf",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert!(
            tax_hits.is_empty(),
            "newly excluded path on offline remounted drive must disappear from offline search immediately"
        );
        let (pub_hits, _, _, _) = coord.search(
            &primary,
            "public.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert_eq!(pub_hits.len(), 1);
        assert_eq!(coord.statuses()[0].entry_count, 1);

        // Verify the pruned cache and advanced scope_snapshot were persisted to disk.
        let (persisted_compact, _) =
            cache::load_compact(&volumes_dir.join(format!("{}.cache", record.volume_id))).unwrap();
        assert_eq!(persisted_compact.len(), 1);
        let saved = VolumeManifest::load_from_dir(&volumes_dir);
        assert_eq!(saved.records[0].pending_confirm_reason, None);
        assert!(saved.records[0]
            .scope_snapshot
            .as_ref()
            .unwrap()
            .exclude_subpaths
            .contains(&"private".to_string()));
    }

    #[test]
    fn fda_only_flip_does_not_rescan_external_volume() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        std::fs::write(disk_root.join("initial.txt"), "ok").unwrap();

        let disk_str = disk_root.to_string_lossy().to_string();
        let mounted = vec![MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk42s1".to_string(),
            is_local: true,
            uuid: Some("EXT-FDA-FLIP-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtFdaFlip".to_string(),
        }];

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        {
            let mut m = base_mounts();
            m.extend(mounted.clone());
            let coord = VolumeCoordinator::with_mount_and_fda_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(move || m.clone()),
                Arc::new(|| false),
            );
            coord.initialize(&config, Arc::new(|| {}));
            assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
                std::thread::sleep(Duration::from_millis(25));
            }
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);
            coord.persist_all();
        }

        // Flip only has_fda false -> true while keeping config identical: zero rescan!
        let mut m = base_mounts();
        m.extend(mounted);
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || m.clone()),
            Arc::new(|| true),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert_eq!(
            coord.scans_dispatched(),
            0,
            "FDA-only flip must NEVER trigger external volume rescan"
        );
        assert_eq!(
            VolumeManifest::load_from_dir(&volumes_dir).records[0].pending_confirm_reason,
            None
        );
    }

    #[test]
    fn legacy_zero_fingerprint_upgrades_without_spurious_rescan_and_persists_snapshot() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let mounts_parent = TempDir::new().unwrap();
        let disk_root = mounts_parent.path().canonicalize().unwrap().join("LegacyVol");
        std::fs::create_dir_all(&disk_root).unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-LEGACY-ZERO-FP".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: None,
            subpath: String::new(),
            display_name: "LegacyVol".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(123),
            journal_uuid: None,
            entry_count: 1,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        let compact = CompactIndex::from_entries(vec![make_entry(
            "legacy_file.txt",
            &format!("{disk_str}/legacy_file.txt"),
            false,
        )])
        .unwrap();
        cache::save_compact(
            &compact,
            Some(cache::Checkpoint {
                event_id: 123,
                fingerprint: 0,
            }),
            &volumes_dir.join(format!("{}.cache", record.volume_id)),
        )
        .unwrap();
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        let expected_snap =
            VolumeScopeSnapshot::from_config(&config, &disk_root, &disk_root);

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.prunes_committed(), 0);
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        let upgraded = VolumeManifest::load_from_dir(&volumes_dir);
        assert_eq!(upgraded.records[0].scope_snapshot, Some(expected_snap));
        assert_eq!(upgraded.records[0].pending_confirm_reason, None);
        // 新版 manifest.json 不再写出旧 dirty_filter / filter_fingerprint 字段
        let raw_json = std::fs::read_to_string(volumes_dir.join("manifest.json")).unwrap();
        assert!(!raw_json.contains("\"dirty_filter\""));
        assert!(!raw_json.contains("\"filter_fingerprint\""));
    }

    #[test]
    fn offline_prune_applies_include_hidden_and_exclude_name_rules() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let root_str = "/Volumes/FilterRules";
        let mut config = AppConfig::default();
        config.index.index_paths = vec![root_str.to_string()];
        config.index.include_hidden = true;
        config.index.exclude.clear();

        let mut record = make_network_record(
            root_str,
            root_str,
            None,
            "",
            "FilterRules",
            "//nas.local/FilterRules",
            4,
            false,
        );
        record.scope_snapshot = Some(VolumeScopeSnapshot::from_config(
            &config,
            Path::new(root_str),
            Path::new(root_str),
        ));
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("readme.md", &format!("{root_str}/readme.md"), false),
                make_entry(".env", &format!("{root_str}/.env"), false),
                make_entry(".hidden_dir", &format!("{root_str}/.hidden_dir"), true),
                make_entry("secret.txt", &format!("{root_str}/.hidden_dir/secret.txt"), false),
                make_entry("bundle.js", &format!("{root_str}/dist/bundle.js"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record);
        manifest.save_atomic(&volumes_dir).unwrap();

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.total_entry_count(&IndexStore::new()), 5);

        let mut updated = config.clone();
        updated.index.include_hidden = false;
        updated.index.exclude = vec!["dist".to_string()];
        coord.on_config_updated(&updated);
        assert!(
            coord.wait_for_workers_idle(Duration::from_secs(5)),
            "offline prune worker must finish in time"
        );

        let primary = IndexStore::new();
        assert_eq!(
            coord.search(&primary, "readme.md", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.len(),
            1
        );
        assert!(
            coord.search(&primary, ".env", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.is_empty()
        );
        assert!(
            coord.search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.is_empty()
        );
        assert!(
            coord.search(&primary, "bundle.js", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.is_empty()
        );
        assert_eq!(coord.statuses()[0].entry_count, 1);
    }

    #[test]
    fn repeated_reconciles_do_not_reprune_and_mounted_confirm_scan_skips_prune() {
        // Part 1: Offline shard prunes once per scope_snapshot across repeated mount polls and restarts.
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let root_str = "/Volumes/NoReprune";
        let mut config = AppConfig::default();
        config.index.index_paths = vec![root_str.to_string()];
        config.index.include_hidden = true;

        let mut record = make_network_record(
            root_str,
            root_str,
            None,
            "",
            "NoReprune",
            "//nas.local/NoReprune",
            2,
            false,
        );
        record.scope_snapshot = Some(VolumeScopeSnapshot::from_config(
            &config,
            Path::new(root_str),
            Path::new(root_str),
        ));
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("keep.txt", &format!("{root_str}/keep.txt"), false),
                make_entry("drop.txt", &format!("{root_str}/blocked/drop.txt"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut edited_cfg = config.clone();
        edited_cfg.index.exclude.push("blocked".to_string());
        let expected_snap = VolumeScopeSnapshot::from_config(
            &edited_cfg,
            Path::new(root_str),
            Path::new(root_str),
        );

        {
            let coord = VolumeCoordinator::with_mount_and_fda_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(base_mounts),
                Arc::new(|| true),
            );
            coord.initialize(&config, Arc::new(|| {}));
            assert_eq!(coord.prunes_committed(), 0);

            coord.on_config_updated(&edited_cfg);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.prunes_committed(), 1);
            assert_eq!(
                VolumeManifest::load_from_dir(&volumes_dir).records[0].scope_snapshot,
                Some(expected_snap)
            );

            // Repeated mount-table reconciles while still offline must NOT re-prune.
            let dummy_mounts = base_mounts();
            coord.execute_effects(apply_event(&coord.inner, &dummy_mounts, &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects);
            coord.execute_effects(apply_event(&coord.inner, &dummy_mounts, &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.prunes_committed(), 1);
        }

        // Restarting with the same edited config still skips pruning because scope_snapshot persisted.
        {
            let coord_restart = VolumeCoordinator::with_mount_and_fda_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(base_mounts),
                Arc::new(|| true),
            );
            coord_restart.initialize(&edited_cfg, Arc::new(|| {}));
            assert!(coord_restart.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord_restart.prunes_committed(), 0);
        }

        // Part 2: Mounted FilterWidened slot enters NeedsConfirmation and skips pruning on confirm scan.
        let mounted_cache = TempDir::new().unwrap();
        let mounted_vols = mounted_cache.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();
        std::fs::write(disk_root.join("fresh.txt"), "ok").unwrap();

        let id_mounted = VolumeIdentity::LocalUuid {
            uuid: "EXT-MOUNTED-NO-PRUNE".to_string(),
            subpath: String::new(),
        };
        let mounted_record = VolumeRecord {
            volume_id: id_mounted.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: "MountedNoPrune".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity: id_mounted,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(fsevents::current_event_id()),
            journal_uuid: Some("MOUNTED-NO-PRUNE-JUUID".to_string()),
            entry_count: 1,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: Some(VolumeConfirmReason::FilterWidened),
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &mounted_vols,
            &mounted_record,
            vec![make_entry("old.txt", &format!("{disk_str}/blocked/old.txt"), false)],
        );
        let mut m2 = VolumeManifest::default();
        m2.upsert(mounted_record);
        m2.save_atomic(&mounted_vols).unwrap();

        let mut online_mounts = base_mounts();
        online_mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk44s1".to_string(),
            is_local: true,
            uuid: Some("EXT-MOUNTED-NO-PRUNE".to_string()),
            total_bytes: 500_000,
            volume_name: "MountedNoPrune".to_string(),
        });
        let mut mounted_cfg = AppConfig::default();
        mounted_cfg.index.index_paths = vec![disk_str];
        mounted_cfg.index.exclude.push("blocked".to_string());

        let coord_mounted = VolumeCoordinator::with_mount_and_journal_provider(
            mounted_cache.path().to_path_buf(),
            Arc::new(move || online_mounts.clone()),
            Arc::new(|_| Some("MOUNTED-NO-PRUNE-JUUID".to_string())),
        );
        coord_mounted.initialize(&mounted_cfg, Arc::new(|| {}));
        assert!(coord_mounted.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord_mounted.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord_mounted.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::FilterWidened)
        );
        assert_eq!(coord_mounted.prunes_committed(), 0);
        assert_eq!(coord_mounted.confirm_all_pending_volume_scans(), 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && coord_mounted.statuses()[0].state != VolumeState::Online {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(coord_mounted.statuses()[0].state, VolumeState::Online);
        assert_eq!(coord_mounted.prunes_committed(), 0);
    }

    #[test]
    fn execute_prune_job_skips_when_active_configured_path_drifted() {
        let cache_dir = TempDir::new().unwrap();
        let orig_root = "/Volumes/Drive";
        let drifted_root = "/Volumes/Drive-1";

        let mut config = AppConfig::default();
        config.index.index_paths = vec![orig_root.to_string()];
        config.index.exclude.push("blocked".to_string());
        config.index.include_hidden = true;
        let target_snap = VolumeScopeSnapshot::from_config(
            &config,
            Path::new(orig_root),
            Path::new(orig_root),
        );

        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-DRIFT-PRUNE-GUARD".to_string(),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let store = IndexStore::new();
        store.replace_compact(
            CompactIndex::from_entries(vec![
                make_entry("Drive", orig_root, true),
                make_entry("keep.txt", &format!("{orig_root}/keep.txt"), false),
                make_entry("secret.txt", &format!("{orig_root}/blocked/secret.txt"), false),
            ])
            .unwrap(),
        );

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        let stale_effects = {
            let mut inner = coord.inner.write();
            inner.config = config.clone();
            inner.slots.push(VolumeSlot {
                active_mount_root: None,
                display_name: "Drive".to_string(),
                fstype: "apfs".to_string(),
                from_name: "/dev/disk45s1".to_string(),
                state: VolumeState::Offline,
                entry_count: 3,
                last_sync_at: Some(1_700_000_000),
                has_cache: true,
                ..VolumeSlot::for_test(
                    vid.clone(),
                    orig_root.to_string(),
                    VolumeKind::LocalExternal,
                    identity,
                    store.clone(),
                )
            });
            let mut effects = TransitionEffects::default();
            enqueue_prune_for_slot(&mut inner.slots[0], target_snap.clone(), true, false, &mut effects);

            // Simulate mount-root drift between enqueue and off-lock prune execution.
            store.write().rebase_mount_root(orig_root, drifted_root).unwrap();
            inner.slots[0].active_configured_path = drifted_root.to_string();
            inner.slots[0].in_flight_prune_snapshot = None;
            inner.slots[0].is_remounted = true;
            effects
        };

        coord.execute_effects(stale_effects);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        assert_eq!(coord.prunes_committed(), 0, "drifted job must be skipped");
        assert_eq!(store.len(), 3, "drifted store must not be wiped");
        assert_eq!(coord.inner.read().slots[0].scope_snapshot, None);

        // Fresh enqueue against the updated drifted_root prunes only excluded entries.
        let drifted_snap = VolumeScopeSnapshot::from_config(
            &config,
            Path::new(orig_root),
            Path::new(drifted_root),
        );
        let fresh_effects = {
            let mut inner = coord.inner.write();
            let mut effects = TransitionEffects::default();
            enqueue_prune_for_slot(&mut inner.slots[0], drifted_snap.clone(), true, false, &mut effects);
            effects
        };
        coord.execute_effects(fresh_effects);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        assert_eq!(coord.prunes_committed(), 1);
        assert_eq!(coord.inner.read().slots[0].scope_snapshot, Some(drifted_snap));
        let remaining_paths: Vec<String> = store
            .read()
            .iter()
            .map(|(_, v)| v.materialize().path)
            .collect();
        assert_eq!(remaining_paths.len(), 2);
        assert!(remaining_paths.contains(&format!("{drifted_root}/keep.txt")));
        assert!(!remaining_paths.iter().any(|p| p.ends_with("secret.txt")));
    }

    #[test]
    fn execute_prune_job_skips_stale_target_snapshot_and_narrow_then_widen_flow() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let root_str = "/Volumes/FpGuard";

        let mut cfg_a = AppConfig::default();
        cfg_a.index.index_paths = vec![root_str.to_string()];
        cfg_a.index.include_hidden = true;
        cfg_a.index.exclude = vec!["alpha".to_string()];
        let snap_a = VolumeScopeSnapshot::from_config(&cfg_a, Path::new(root_str), Path::new(root_str));

        let mut cfg_b = cfg_a.clone();
        cfg_b.index.exclude.push("beta".to_string());
        let snap_b = VolumeScopeSnapshot::from_config(&cfg_b, Path::new(root_str), Path::new(root_str));
        assert_ne!(snap_a, snap_b);

        let mut record = make_network_record(
            root_str,
            root_str,
            None,
            "",
            "FpGuard",
            "//nas.local/FpGuard",
            3,
            false,
        );
        record.scope_snapshot = Some(snap_a.clone());
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("keep.txt", &format!("{root_str}/keep.txt"), false),
                make_entry("beta.txt", &format!("{root_str}/beta/beta.txt"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.initialize(&cfg_a, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        // Enqueue a job with stale target_snapshot while inner.config has moved to cfg_b.
        let mut stale_snap = snap_a.clone();
        stale_snap.exclude.push("stale_only".to_string());
        let stale_effects = {
            let mut inner = coord.inner.write();
            inner.config = cfg_b.clone();
            let mut effects = TransitionEffects::default();
            enqueue_prune_for_slot(&mut inner.slots[0], stale_snap, true, false, &mut effects);
            effects
        };
        coord.execute_effects(stale_effects);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.prunes_committed(), 0, "stale target_snapshot job must be skipped");
        assert_eq!(coord.inner.read().slots[0].store.len(), 2);

        // Reset inner.config to cfg_a, then narrow cfg_a -> cfg_b (PruneOnly) and widen cfg_b -> cfg_a (FilterWidened).
        {
            let mut inner = coord.inner.write();
            inner.config = cfg_a.clone();
            inner.slots[0].in_flight_prune_snapshot = None;
        }
        coord.on_config_updated(&cfg_b);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.prunes_committed(), 1);
        assert_eq!(coord.inner.read().slots[0].scope_snapshot, Some(snap_b.clone()));
        assert_eq!(coord.inner.read().slots[0].store.len(), 1);

        // Removing "beta" from exclude widens relative to snap_b -> pending_confirm_reason = FilterWidened
        coord.on_config_updated(&cfg_a);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.prunes_committed(), 1);
        assert_eq!(
            VolumeManifest::load_from_dir(&volumes_dir).records[0].pending_confirm_reason,
            Some(VolumeConfirmReason::FilterWidened)
        );
        assert_eq!(
            VolumeManifest::load_from_dir(&volumes_dir).records[0].scope_snapshot,
            Some(snap_b)
        );
    }

    #[test]
    fn hot_unplug_and_replug_resets_cancel_token_for_stream_reattach() {
        let cache_dir = TempDir::new().unwrap();
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        std::fs::write(disk_root.join("item.txt"), "ok").unwrap();

        let disk_str = disk_root.to_string_lossy().to_string();
        let mounted = vec![MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk55s1".to_string(),
            is_local: true,
            uuid: Some("EXT-HOT-REPLUG-STREAM-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "HotReplug".to_string(),
        }];

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        let mut initial_mounts = base_mounts();
        initial_mounts.extend(mounted.clone());
        let mounts_state = Arc::new(Mutex::new(initial_mounts));
        let mounts_read = Arc::clone(&mounts_state);

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
            Arc::new(|| true),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        let vid = coord.statuses()[0].volume_id.clone();
        let old_token = coord.slot_cancel_token(&vid).unwrap();

        // Simulate hot unplug: old token flips true, while the slot receives a fresh false token.
        *mounts_state.lock() = base_mounts();
        coord.notify_volume_will_unmount(&disk_root);
        assert!(old_token.load(Ordering::SeqCst));
        let reset_token = coord.slot_cancel_token(&vid).unwrap();
        assert!(
            !reset_token.load(Ordering::SeqCst),
            "cancel_slot_work must install a fresh uncancelled token for the new generation"
        );
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        // Hot replug while cache is already clean: AttachStreamJob must enqueue & attach.
        let mut replugged = base_mounts();
        replugged.extend(mounted);
        *mounts_state.lock() = replugged;
        coord.notify_volume_mounted(&disk_root);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert!(
            coord.inner.read().slots[0].attached_stream.is_some(),
            "AttachStreamJob must not be dropped on hot replug after willUnmount"
        );
    }

    #[test]
    fn failed_prune_cache_save_does_not_advance_scope_snapshot_until_persisted() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let root_a = "/Volumes/DirtyPruneA";
        let root_b = "/Volumes/DirtyPruneB";

        let mut config = AppConfig::default();
        config.index.index_paths = vec![root_b.to_string(), root_a.to_string()];
        config.index.include_hidden = true;
        let snap_a_initial =
            VolumeScopeSnapshot::from_config(&config, Path::new(root_a), Path::new(root_a));
        let snap_b_initial =
            VolumeScopeSnapshot::from_config(&config, Path::new(root_b), Path::new(root_b));

        let mut rec_a = make_network_record(
            root_a,
            root_a,
            None,
            "",
            "DirtyPruneA",
            "//nas.local/DirtyPruneA",
            2,
            false,
        );
        rec_a.scope_snapshot = Some(snap_a_initial.clone());
        let mut rec_b = make_network_record(
            root_b,
            root_b,
            None,
            "",
            "DirtyPruneB",
            "//nas.local/DirtyPruneB",
            1,
            false,
        );
        rec_b.scope_snapshot = Some(snap_b_initial);

        seed_volume_cache(
            &volumes_dir,
            &rec_a,
            vec![
                make_entry("keep.txt", &format!("{root_a}/keep.txt"), false),
                make_entry("drop.txt", &format!("{root_a}/blocked/drop.txt"), false),
            ],
        );
        seed_volume_cache(
            &volumes_dir,
            &rec_b,
            vec![make_entry("b.txt", &format!("{root_b}/b.txt"), false)],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec_a.clone());
        manifest.upsert(rec_b.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        // Replace rec_a's .cache with a non-empty directory so rename() fails like a disk/IO error.
        let cache_a = volumes_dir.join(format!("{}.cache", rec_a.volume_id));
        std::fs::remove_file(&cache_a).unwrap();
        std::fs::create_dir_all(cache_a.join("blocker")).unwrap();

        let mut updated = config.clone();
        updated.index.exclude.push("blocked".to_string());
        let snap_a_updated =
            VolumeScopeSnapshot::from_config(&updated, Path::new(root_a), Path::new(root_a));
        coord.on_config_updated(&updated);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        // Slot A's cache flush failed -> scope_snapshot must NOT advance in memory or manifest.json!
        {
            let guard = coord.inner.read();
            let slot_a = guard
                .slots
                .iter()
                .find(|s| s.volume_id == rec_a.volume_id)
                .unwrap();
            assert!(slot_a.dirty_cache);
            assert_eq!(slot_a.scope_snapshot, Some(snap_a_initial.clone()));
        }
        let saved_manifest = VolumeManifest::load_from_dir(&volumes_dir);
        let saved_a = saved_manifest
            .records
            .iter()
            .find(|r| r.volume_id == rec_a.volume_id)
            .unwrap();
        assert_eq!(
            saved_a.scope_snapshot,
            Some(snap_a_initial),
            "manifest must not advance scope_snapshot while pruned shard failed to flush"
        );

        // Once the disk obstacle is cleared, persist_all flushes slot A and next reconcile cleanly advances scope_snapshot.
        std::fs::remove_dir_all(&cache_a).unwrap();
        coord.persist_all();
        let dummy_mounts = base_mounts();
        coord.execute_effects(apply_event(&coord.inner, &dummy_mounts, &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        let flushed_manifest = VolumeManifest::load_from_dir(&volumes_dir);
        let flushed_a = flushed_manifest
            .records
            .iter()
            .find(|r| r.volume_id == rec_a.volume_id)
            .unwrap();
        assert_eq!(flushed_a.scope_snapshot, Some(snap_a_updated));
        let (reloaded_a, _) = cache::load_compact(&cache_a).unwrap();
        assert_eq!(reloaded_a.len(), 1);
    }

    #[test]
    fn stale_generation_save_does_not_overwrite_newer_cache_and_already_saved_reports_saved() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let root_str = "/Volumes/StaleGenSave";
        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-STALE-GEN-SAVE".to_string(),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let cache_path = volumes_dir.join(format!("{vid}.cache"));

        let old_store = IndexStore::new();
        old_store.replace_compact(
            CompactIndex::from_entries(vec![make_entry(
                "old.txt",
                &format!("{root_str}/old.txt"),
                false,
            )])
            .unwrap(),
        );
        let new_store = IndexStore::new();
        new_store.replace_compact(
            CompactIndex::from_entries(vec![
                make_entry("fresh1.txt", &format!("{root_str}/fresh1.txt"), false),
                make_entry("fresh2.txt", &format!("{root_str}/fresh2.txt"), false),
            ])
            .unwrap(),
        );

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        {
            let mut inner = coord.inner.write();
            inner.slots.push(VolumeSlot {
                display_name: "StaleGenSave".to_string(),
                fstype: "apfs".to_string(),
                from_name: "/dev/disk50s1".to_string(),
                entry_count: 2,
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(200),
                has_cache: true,
                dirty_cache: true,
                cache_seq: 3,
                saved_cache_seq: 2,
                generation: 2,
                ..VolumeSlot::for_test(
                    vid.clone(),
                    root_str.to_string(),
                    VolumeKind::LocalExternal,
                    identity,
                    new_store.clone(),
                )
            });
        }

        // First persist the current generation (gen=2) snapshot.
        // 写盘并把结果交回转移，返回缓存是否确实在盘上
        let settle = |save: CacheSave| {
            let finished = save_caches(&coord.inner, vec![save]).pop().unwrap();
            let on_disk = finished.outcome.on_disk();
            let _ = on_completion(
                &mut coord.inner.write(),
                WorkerEvent::CacheSaveFinished(Box::new(finished)),
                &volumes_dir,
                Instant::now(),
            );
            on_disk
        };
        let fresh_save = coord.inner.read().slots[0].cache_save(&volumes_dir);
        let redundant_save = coord.inner.read().slots[0].cache_save(&volumes_dir);
        assert!(settle(fresh_save));
        assert!(!coord.inner.read().slots[0].dirty_cache, "写盘成功后缓存标记为干净");

        // A stale generation (gen=1) save arriving late must be ignored and must not overwrite disk.
        let stale_save = CacheSave {
            volume_id: vid.clone(),
            generation: 1,
            cache_seq: 1,
            applied_events: 0,
            cache_path: cache_path.clone(),
            store: old_store,
            checkpoint: Some(cache::Checkpoint {
                event_id: 10,
                fingerprint: 1,
            }),
            then: AfterSave::MarkSaved,
        };
        assert!(!settle(stale_save), "stale generation save must not report saved");
        let (reloaded, cp) = cache::load_compact(&cache_path).unwrap();
        assert_eq!(reloaded.len(), 2, "newer generation cache must remain intact");
        assert_eq!(cp.unwrap().event_id, 200);

        // A redundant same-generation save after another saver already persisted seq=3
        // skips disk I/O while still reporting the volume as safely saved.
        assert!(
            settle(redundant_save),
            "already-persisted snapshot must report saved so persist_all updates manifest"
        );
    }

    #[test]
    fn failed_scan_fallback_to_missing_and_offline_prunes_dirty_cache() {
        // Case 1: RootUnavailable fallback to Missing prunes excluded entries.
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let mount_dir = TempDir::new().unwrap();
        let mount_root = mount_dir.path().canonicalize().unwrap();
        let missing_sub = mount_root.join("vanished_subdir");
        let missing_sub_str = missing_sub.to_string_lossy().to_string();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![missing_sub_str.clone()];
        cfg.index.include_hidden = true;
        let old_snap = VolumeScopeSnapshot::from_config(&cfg, &missing_sub, &missing_sub);

        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-SCAN-FAIL-MISSING".to_string(),
            subpath: "vanished_subdir".to_string(),
        };
        let rec = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: missing_sub_str.clone(),
            active_configured_path: missing_sub_str.clone(),
            active_mount_root: Some(mount_root.to_string_lossy().to_string()),
            subpath: "vanished_subdir".to_string(),
            display_name: "MissingFallback".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: None,
            journal_uuid: None,
            entry_count: 2,
            scope_snapshot: Some(old_snap),
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &rec,
            vec![
                make_entry("keep.txt", &format!("{missing_sub_str}/keep.txt"), false),
                make_entry("secret.txt", &format!("{missing_sub_str}/blocked/secret.txt"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: mount_root.to_string_lossy().to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk61s1".to_string(),
            is_local: true,
            uuid: Some("EXT-SCAN-FAIL-MISSING".to_string()),
            total_bytes: 500_000,
            volume_name: "MissingFallback".to_string(),
        });

        let mut edited = cfg.clone();
        edited.index.exclude.push("blocked".to_string());

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts.clone()),
            Arc::new(|| true),
        );
        coord.initialize(&edited, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        // Explicitly trigger rescan against vanished subpath -> falls back to Missing while keeping pruned cache
        assert_eq!(coord.rescan_volume(&missing_sub_str), Ok(true));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Missing);
        let primary = IndexStore::new();
        assert!(
            coord
                .search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .is_empty(),
            "RootUnavailable scan fallback to Missing must preserve pruned exclusions"
        );
        assert_eq!(
            coord
                .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .len(),
            1
        );

        // Case 2: Disconnected scan fallback to Offline prunes excluded entries.
        let cache_dir2 = TempDir::new().unwrap();
        let volumes_dir2 = cache_dir2.path().join("volumes");
        let disk_dir2 = TempDir::new().unwrap();
        let disk_root2 = disk_dir2.path().canonicalize().unwrap();
        std::fs::create_dir_all(disk_root2.join("blocked")).unwrap();
        std::fs::write(disk_root2.join("keep.txt"), "ok").unwrap();
        std::fs::write(disk_root2.join("blocked/secret.txt"), "no").unwrap();
        let disk_str2 = disk_root2.to_string_lossy().to_string();

        let mut cfg2 = AppConfig::default();
        cfg2.index.index_paths = vec![disk_str2.clone()];
        cfg2.index.include_hidden = true;
        let snap_old2 = VolumeScopeSnapshot::from_config(&cfg2, &disk_root2, &disk_root2);

        let mut rec2 = make_network_record(
            &disk_str2,
            &disk_str2,
            Some(&disk_str2),
            "",
            "DisconnFallback",
            "//nas.local/DisconnFallback",
            2,
            false,
        );
        rec2.scope_snapshot = Some(snap_old2);
        seed_volume_cache(
            &volumes_dir2,
            &rec2,
            vec![
                make_entry("keep.txt", &format!("{disk_str2}/keep.txt"), false),
                make_entry("secret.txt", &format!("{disk_str2}/blocked/secret.txt"), false),
            ],
        );
        let mut manifest2 = VolumeManifest::default();
        manifest2.upsert(rec2);
        manifest2.save_atomic(&volumes_dir2).unwrap();

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let disk_str2_clone = disk_str2.clone();
        // First two mount_lister calls (initialize + rescan_volume) see the share mounted;
        // subsequent call inside scan_volume_compact_atomic's is_mounted check reports disconnected.
        let coord2 = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir2.path().to_path_buf(),
            Arc::new(move || {
                let mut m = base_mounts();
                if calls_ref.fetch_add(1, Ordering::SeqCst) < 2 {
                    m.push(MountedFsInfo {
                        mount_point: disk_str2_clone.clone(),
                        fstype: "smbfs".to_string(),
                        from_name: "//nas.local/DisconnFallback".to_string(),
                        is_local: false,
                        uuid: None,
                        total_bytes: 500_000,
                        volume_name: "DisconnFallback".to_string(),
                    });
                }
                m
            }),
            Arc::new(|| true),
        );
        let mut edited2 = cfg2.clone();
        edited2.index.exclude.push("blocked".to_string());
        coord2.initialize(&edited2, Arc::new(|| {}));
        assert!(coord2.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord2.rescan_volume(&disk_str2), Ok(true));
        assert!(coord2.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord2.statuses()[0].state, VolumeState::Offline);
        assert!(
            coord2
                .search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .is_empty(),
            "Disconnected scan fallback to Offline must keep newly excluded entries pruned"
        );
        assert_eq!(
            coord2
                .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .len(),
            1
        );
    }

    #[test]
    fn scan_whose_volume_left_the_mount_table_keeps_the_previous_cache() {
        // 强制卸载会让内核把目录读取截断成「正常读完」：扫描报告成功但结果残缺。
        // 模拟方式：扫描开始前卷都在挂载表中，扫描结束时的复核看到它已经消失
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        std::fs::write(disk_root.join("survivor.txt"), "ok").unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![disk_str.clone()];
        let mut rec = make_network_record(
            &disk_str,
            &disk_str,
            Some(&disk_str),
            "",
            "Truncated",
            "//nas.local/Truncated",
            2,
            false,
        );
        rec.scope_snapshot = Some(VolumeScopeSnapshot::from_config(&cfg, &disk_root, &disk_root));
        seed_volume_cache(
            &volumes_dir,
            &rec,
            vec![
                make_entry("survivor.txt", &format!("{disk_str}/survivor.txt"), false),
                make_entry("only_in_cache.txt", &format!("{disk_str}/only_in_cache.txt"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec);
        manifest.save_atomic(&volumes_dir).unwrap();

        // 初始化、重新扫描与扫描器开头的挂载检查共三次看到卷在线，之后卷已脱落
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let mount_point = disk_str.clone();
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || {
                let mut mounts = base_mounts();
                if calls_ref.fetch_add(1, Ordering::SeqCst) < 3 {
                    mounts.push(MountedFsInfo {
                        mount_point: mount_point.clone(),
                        fstype: "smbfs".to_string(),
                        from_name: "//nas.local/Truncated".to_string(),
                        is_local: false,
                        uuid: None,
                        total_bytes: 500_000,
                        volume_name: "Truncated".to_string(),
                    });
                }
                mounts
            }),
            Arc::new(|| true),
        );
        coord.initialize(&cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.rescan_volume(&disk_str), Ok(true));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        assert_eq!(coord.statuses()[0].state, VolumeState::Offline, "按断连处理");
        let primary = IndexStore::new();
        assert_eq!(
            coord
                .search(&primary, "only_in_cache.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .len(),
            1,
            "残缺的扫描结果不得覆盖已有缓存"
        );
    }

    #[test]
    fn orphan_unlink_skips_volume_reclaimed_by_slot_or_manifest() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        std::fs::create_dir_all(&volumes_dir).unwrap();
        let rec = make_network_record(
            "/Volumes/Reclaimed",
            "/Volumes/Reclaimed",
            None,
            "",
            "Reclaimed",
            "//nas.local/Reclaimed",
            1,
            false,
        );
        let vid = rec.volume_id.clone();
        let cache_path = volumes_dir.join(format!("{vid}.cache"));
        std::fs::write(&cache_path, b"LOKI-NEW").unwrap();

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.inner.write().manifest.upsert(rec);

        // Must preserve cache file when manifest already contains the re-added volume.
        unlink_orphan_cache_if_still_absent(&coord.inner, &vid, &cache_path);
        assert!(cache_path.exists(), "reclaimed volume cache must not be unlinked");

        // Once absent from both slots and manifest, orphan file is unlinked cleanly.
        coord.inner.write().manifest.remove_by_path_or_id(&vid);
        unlink_orphan_cache_if_still_absent(&coord.inner, &vid, &cache_path);
        assert!(!cache_path.exists(), "true orphan cache file must be unlinked");
    }

    #[test]
    fn transition_effects_delete_skips_reclaimed_volume_cache() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        std::fs::create_dir_all(&volumes_dir).unwrap();
        let rec = make_network_record(
            "/Volumes/ReclaimedEffects",
            "/Volumes/ReclaimedEffects",
            None,
            "",
            "ReclaimedEffects",
            "//nas.local/ReclaimedEffects",
            1,
            false,
        );
        let vid = rec.volume_id.clone();
        let cache_path = volumes_dir.join(format!("{vid}.cache"));
        std::fs::write(&cache_path, b"LOKI-FRESH").unwrap();

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.inner.write().manifest.upsert(rec);

        let mut stale_effects = TransitionEffects::default();
        stale_effects.push_cache_delete(vid.clone(), cache_path.clone());
        stale_effects.push_cache_delete(vid.clone(), cache_path.clone());
        assert_eq!(stale_effects.files_to_delete.len(), 1);
        coord.execute_effects(stale_effects);
        assert!(
            cache_path.exists(),
            "TransitionEffects::execute must not unlink cache reclaimed by manifest/slots"
        );

        coord.inner.write().manifest.remove_by_path_or_id(&vid);
        let mut final_effects = TransitionEffects::default();
        final_effects.push_cache_delete(vid, cache_path.clone());
        coord.execute_effects(final_effects);
        assert!(
            !cache_path.exists(),
            "TransitionEffects::execute must unlink cache once absent from slots and manifest"
        );
    }

    #[test]
    fn drifted_mount_rescan_keeps_configured_exclude_paths_excluded() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let mounts_parent = TempDir::new().unwrap();
        let parent_canon = mounts_parent.path().canonicalize().unwrap();
        let orig_root = parent_canon.join("Drive");
        let drifted_root = parent_canon.join("Drive-1");
        std::fs::create_dir_all(drifted_root.join("private")).unwrap();
        std::fs::write(drifted_root.join("public.txt"), "ok").unwrap();
        std::fs::write(drifted_root.join("fresh.txt"), "new").unwrap();
        std::fs::write(drifted_root.join("private/tax.pdf"), "secret").unwrap();

        let orig_str = orig_root.to_string_lossy().to_string();
        let drifted_str = drifted_root.to_string_lossy().to_string();
        let mut config = AppConfig::default();
        config.index.index_paths = vec![orig_str.clone()];
        config.index.include_hidden = true;
        let initial_snap = VolumeScopeSnapshot::from_config(&config, &orig_root, &drifted_root);

        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-DRIFT-SCAN-EXCLUDE".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: orig_str.clone(),
            active_configured_path: drifted_str.clone(),
            active_mount_root: Some(drifted_str.clone()),
            subpath: String::new(),
            display_name: "Drive".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(fsevents::current_event_id()),
            journal_uuid: fsevents::journal_uuid_for_path(&drifted_root),
            entry_count: 2,
            scope_snapshot: Some(initial_snap),
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![
                make_entry("public.txt", &format!("{drifted_str}/public.txt"), false),
                make_entry("tax.pdf", &format!("{drifted_str}/private/tax.pdf"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mounts_state = Arc::new(Mutex::new(base_mounts()));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
            Arc::new(|| true),
        );
        let mut excluded_cfg = config.clone();
        excluded_cfg
            .index
            .exclude_paths
            .push(format!("{orig_str}/private"));
        coord.initialize(&excluded_cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        let primary = IndexStore::new();
        assert!(
            coord
                .search(&primary, "tax.pdf", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .is_empty(),
            "offline prune must remove configured exclude_paths under drifted mount"
        );

        // Replug at the drifted mount root (`Drive-1`) then run explicit rescan: must keep `private/tax.pdf` excluded.
        let mut replugged = base_mounts();
        replugged.push(MountedFsInfo {
            mount_point: drifted_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk72s1".to_string(),
            is_local: true,
            uuid: Some("EXT-DRIFT-SCAN-EXCLUDE".to_string()),
            total_bytes: 500_000,
            volume_name: "Drive-1".to_string(),
        });
        *mounts_state.lock() = replugged;
        coord.notify_volume_mounted(&drifted_root);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert_eq!(coord.scans_dispatched(), 0);

        assert_eq!(coord.rescan_volume(&orig_str), Ok(true));
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        assert!(
            coord
                .search(&primary, "tax.pdf", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .is_empty(),
            "drifted mount rescan must not resurrect entries excluded under configured_path"
        );
        assert_eq!(
            coord
                .search(&primary, "fresh.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .len(),
            1
        );
    }

    #[test]
    fn will_unmount_during_narrowing_rescan_prunes_offline_cache_immediately() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let root_str = "/Volumes/WillUnmountPrune";
        let mut old_cfg = AppConfig::default();
        old_cfg.index.index_paths = vec![root_str.to_string()];
        old_cfg.index.include_hidden = true;
        let old_snap =
            VolumeScopeSnapshot::from_config(&old_cfg, Path::new(root_str), Path::new(root_str));

        let mut cfg = old_cfg.clone();
        cfg.index.exclude.push("blocked".to_string());

        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-WILL-UNMOUNT-PRUNE".to_string(),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let store = IndexStore::new();
        store.replace_compact(
            CompactIndex::from_entries(vec![
                make_entry("keep.txt", &format!("{root_str}/keep.txt"), false),
                make_entry("secret.txt", &format!("{root_str}/blocked/secret.txt"), false),
            ])
            .unwrap(),
        );
        let cache_path = volumes_dir.join(format!("{vid}.cache"));
        cache::save_compact(&store.read(), None, &cache_path).unwrap();

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        {
            let mut inner = coord.inner.write();
            inner.config = cfg;
            inner.slots.push(VolumeSlot {
                display_name: "WillUnmountPrune".to_string(),
                fstype: "apfs".to_string(),
                from_name: "/dev/disk73s1".to_string(),
                state: VolumeState::Syncing,
                entry_count: 2,
                last_sync_at: Some(1_700_000_000),
                scope_snapshot: Some(old_snap),
                has_cache: true,
                ..VolumeSlot::for_test(
                    vid,
                    root_str.to_string(),
                    VolumeKind::LocalExternal,
                    identity,
                    store,
                )
            });
        }

        // Calling willUnmount alone (without didUnmount) must cancel the scan and prune immediately.
        coord.notify_volume_will_unmount(Path::new(root_str));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        let primary = IndexStore::new();
        assert!(
            coord
                .search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .is_empty(),
            "willUnmount interrupting a scan must prune excluded entries immediately"
        );
        assert_eq!(
            coord
                .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .len(),
            1
        );
    }

    #[test]
    fn cross_volume_isolation_and_online_drifted_prune() {
        let cache_dir = TempDir::new().unwrap();
        let mounts_parent = TempDir::new().unwrap();
        let parent_canon = mounts_parent.path().canonicalize().unwrap();
        let orig_root = parent_canon.join("Work22T");
        let drifted_root = parent_canon.join("Work22T-1");
        let local_dir = TempDir::new().unwrap();
        std::fs::create_dir_all(drifted_root.join("Cache")).unwrap();
        std::fs::write(drifted_root.join("keep.txt"), "ok").unwrap();
        std::fs::write(drifted_root.join("Cache/junk.tmp"), "drop").unwrap();

        let orig_str = orig_root.to_string_lossy().to_string();
        let drifted_str = drifted_root.to_string_lossy().to_string();
        let local_str = local_dir.path().canonicalize().unwrap().to_string_lossy().to_string();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![local_str.clone(), orig_str.clone()];
        config.index.index_apps = false;
        config.index.include_hidden = false;

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: drifted_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk80s1".to_string(),
            is_local: true,
            uuid: Some("EXT-ISOLATION-UUID".to_string()),
            total_bytes: 22_000_000_000_000,
            volume_name: "Work22T-1".to_string(),
        });
        let mounts_arc = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_arc);
        let fda = Arc::new(AtomicBool::new(false));
        let fda_read = Arc::clone(&fda);

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
            Arc::new(move || fda_read.load(Ordering::SeqCst)),
        );

        // Seed cached slot on drifted mount and initialize -> Online with live stream
        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-ISOLATION-UUID".to_string(),
            subpath: String::new(),
        };
        let volumes_dir = cache_dir.path().join("volumes");
        let init_snap = VolumeScopeSnapshot::from_config(&config, &orig_root, &drifted_root);
        let rec = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: orig_str.clone(),
            active_configured_path: drifted_str.clone(),
            active_mount_root: Some(drifted_str.clone()),
            subpath: String::new(),
            display_name: "Work22T".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(fsevents::current_event_id()),
            journal_uuid: fsevents::journal_uuid_for_path(&drifted_root),
            entry_count: 2,
            scope_snapshot: Some(init_snap),
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &rec,
            vec![
                make_entry("keep.txt", &format!("{drifted_str}/keep.txt"), false),
                make_entry("junk.tmp", &format!("{drifted_str}/Cache/junk.tmp"), false),
            ],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec);
        manifest.save_atomic(&volumes_dir).unwrap();

        coord.initialize(&config, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert_eq!(coord.scans_dispatched(), 0);
        let gen_before = coord.slot_generation(&orig_str).unwrap();
        assert!(coord.inner.read().slots[0].attached_stream.is_some());

        // 1. Mutate local index_paths, toggle index_apps, exclude a local path, flip has_fda:
        //    external volume MUST stay Online with no scan dispatched and untouched generation/stream!
        let mut cfg_local_edits = config.clone();
        cfg_local_edits.index.index_paths.push("/tmp".to_string());
        cfg_local_edits.index.index_apps = true;
        cfg_local_edits.index.exclude_paths.push(format!("{local_str}/local_skip"));
        fda.store(true, Ordering::SeqCst);
        coord.on_config_updated(&cfg_local_edits);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.prunes_committed(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert_eq!(coord.slot_generation(&orig_str), Some(gen_before));
        assert!(coord.inner.read().slots[0].attached_stream.is_some());

        // 2. Add configured exclude path `/Volumes/Work22T/Cache` while online in `-1` drifted state:
        //    PruneOnly evicts Cache/junk.tmp, advances scope_snapshot, keeps Online, reattaches stream, no scan dispatched!
        let mut cfg_vol_exclude = cfg_local_edits.clone();
        cfg_vol_exclude.index.exclude_paths.push(format!("{orig_str}/Cache"));
        coord.on_config_updated(&cfg_vol_exclude);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.prunes_committed(), 1);
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert!(coord.inner.read().slots[0].attached_stream.is_some());

        let primary = IndexStore::new();
        assert!(coord
            .search(&primary, "junk.tmp", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .is_empty());
        assert_eq!(
            coord
                .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .len(),
            1
        );
        let saved = VolumeManifest::load_from_dir(&volumes_dir);
        assert!(saved.records[0]
            .scope_snapshot
            .as_ref()
            .unwrap()
            .exclude_subpaths
            .contains(&"Cache".to_string()));
    }

    #[test]
    fn stream_loop_ignores_mount_and_root_events_replays_user_dropped_and_invalidates_journal() {
        // Test 1: MOUNT_CHANGED + root ITEM_CREATED + 2x USER_DROPPED replay cleanly; 4th USER_DROPPED -> JournalInvalidated
        for fstype in ["apfs", "exfat"] {
            let cache_dir = TempDir::new().unwrap();
            let volumes_dir = cache_dir.path().join("volumes");
            let disk_dir = TempDir::new().unwrap();
            let disk_root = disk_dir.path().canonicalize().unwrap();
            let disk_str = disk_root.to_string_lossy().to_string();
            // Create a disk file that is NOT in the store: if root ITEM_CREATED triggered dir_creates scan, it would appear!
            std::fs::write(disk_root.join("unindexed_canary.txt"), "canary").unwrap();

            let identity = VolumeIdentity::LocalUuid {
                uuid: format!("STREAM-GUARD-{fstype}"),
                subpath: String::new(),
            };
            let vid = identity.volume_id();
            let store = IndexStore::new();
            store.replace_compact(
                CompactIndex::from_entries(vec![make_entry(
                    "kept.txt",
                    &format!("{disk_str}/kept.txt"),
                    false,
                )])
                .unwrap(),
            );
            let cfg = AppConfig::default();
            let snap = VolumeScopeSnapshot::from_config(&cfg, &disk_root, &disk_root);

            let coord = VolumeCoordinator::with_mount_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(base_mounts),
            );
            {
                let mut inner = coord.inner.write();
                inner.slots.push(VolumeSlot {
                    display_name: "StreamGuard".to_string(),
                    fstype: fstype.to_string(),
                    from_name: "/dev/disk81s1".to_string(),
                    entry_count: 1,
                    last_sync_at: Some(1_700_000_000),
                    last_event_id: Some(500),
                    journal_uuid: Some("UUID-1".to_string()),
                    scope_snapshot: Some(snap.clone()),
                    stream_snapshot: Some(snap.clone()),
                    has_cache: true,
                    ..VolumeSlot::for_test(
                        vid.clone(),
                        disk_str.clone(),
                        VolumeKind::LocalExternal,
                        identity,
                        store.clone(),
                    )
                });
            }

            let (tx1, rx1) = mpsc::channel();
            let reopen_txs: Arc<Mutex<Vec<mpsc::Sender<Vec<fsevents::Event>>>>> =
                Arc::new(Mutex::new(Vec::new()));
            let reopen_ids: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
            let reopen_txs_cb = Arc::clone(&reopen_txs);
            let reopen_ids_cb = Arc::clone(&reopen_ids);
            let dummy_dir = TempDir::new().unwrap();
            let dummy_root = dummy_dir.path().canonicalize().unwrap();

            let stop = Arc::new(AtomicBool::new(false));
            let stop_loop = Arc::clone(&stop);
            let stream_slot = Arc::new(Mutex::new(None));
            let weak_inner = Arc::downgrade(&coord.inner);
            let weak_queue = Arc::downgrade(&coord.worker_queue);
            let manifest_lock = Arc::clone(&coord.manifest_save_lock);
            let vdir = volumes_dir.clone();
            let vid_loop = vid.clone();
            let active_loop = disk_root.clone();
            let mount_loop = disk_root.clone();
            let store_loop = store.clone();
            let filter = CompiledFilter::for_volume_snapshot(&snap, &disk_root);

            let handle = std::thread::spawn(move || {
                run_volume_stream_loop(
                    rx1,
                    stream_slot,
                    stop_loop,
                    VolumeStreamTask {
                        target: VolumeStreamTarget {
                            inner: weak_inner,
                            queue: weak_queue,
                            manifest_save_lock: manifest_lock,
                            volumes_dir: vdir,
                            volume_id: vid_loop,
                            generation: 1,
                        },
                        scope: VolumeStreamScope {
                            mount_root: mount_loop,
                            active_root: active_loop,
                            filter: filter,
                            include_hidden: false,
                        },
                        store: store_loop,
                        initial_seen: 500,
                        gap_quiet: Duration::from_millis(25),
                    },
                                        move |since| {
                        reopen_ids_cb.lock().push(since);
                        let (ntx, nrx) = mpsc::channel();
                        reopen_txs_cb.lock().push(ntx);
                        let (sink_tx, _sink_rx) = mpsc::channel();
                        let s = fsevents::watch(&[dummy_root.clone()], fsevents::SINCE_NOW, sink_tx)?;
                        Some((s, nrx))
                    },
                );
            });

            // 1. Inject MOUNT_CHANGED and root ITEM_CREATED | ITEM_IS_DIR -> must be ignored (no full scan!)
            tx1.send(vec![
                fsevents::Event {
                    path: disk_root.clone(),
                    flags: fsevents::MOUNT_CHANGED,
                    id: 501,
                    inode: None,
                },
                fsevents::Event {
                    path: disk_root.clone(),
                    flags: fsevents::ITEM_CREATED | 0x0002_0000, // ItemIsDir
                    id: 502,
                    inode: None,
                },
            ])
            .unwrap();
            std::thread::sleep(Duration::from_millis(250));
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(
                store.len(),
                1,
                "root ITEM_CREATED must never trigger dir_creates scan of unindexed_canary.txt"
            );

            // 2. Inject 1st & 2nd USER_DROPPED | MUST_SCAN_SUBDIRS -> silent replay from applied_id (500)
            tx1.send(vec![fsevents::Event {
                path: disk_root.clone(),
                flags: fsevents::USER_DROPPED | fsevents::MUST_SCAN_SUBDIRS,
                id: 503,
                inode: None,
            }])
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && reopen_txs.lock().is_empty() {
                std::thread::sleep(Duration::from_millis(15));
            }
            assert_eq!(reopen_ids.lock().as_slice(), &[500]);
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);

            // Drop 2, 3, 4 without HISTORY_DONE -> 3 replays allowed, 4th drop -> JournalInvalidated
            for attempt in 1..=3 {
                let latest_tx = reopen_txs.lock().last().unwrap().clone();
                latest_tx
                    .send(vec![fsevents::Event {
                        path: disk_root.clone(),
                        flags: fsevents::USER_DROPPED | fsevents::MUST_SCAN_SUBDIRS,
                        id: 503 + attempt as u64,
                        inode: None,
                    }])
                    .unwrap();
                if attempt < 3 {
                    let dl = Instant::now() + Duration::from_secs(3);
                    while Instant::now() < dl && reopen_txs.lock().len() <= attempt {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
                }
            }

            handle.join().unwrap();
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::JournalInvalidated)
            );
            assert_eq!(store.len(), 1, "old cache must remain intact");
        }

        // Test 2: Root MUST_SCAN_SUBDIRS, KERNEL_DROPPED, IDS_WRAPPED on both apfs and exfat -> JournalInvalidated
        for (fstype, flags) in [
            ("apfs", fsevents::MUST_SCAN_SUBDIRS),
            ("exfat", fsevents::MUST_SCAN_SUBDIRS),
            ("apfs", fsevents::KERNEL_DROPPED),
            ("exfat", fsevents::IDS_WRAPPED),
        ] {
            let cache_dir = TempDir::new().unwrap();
            let volumes_dir = cache_dir.path().join("volumes");
            let disk_root = PathBuf::from("/Volumes/DropMatrix");
            let identity = VolumeIdentity::LocalUuid {
                uuid: format!("DROP-{fstype}-{flags}"),
                subpath: String::new(),
            };
            let vid = identity.volume_id();
            let store = IndexStore::new();
            store.replace_compact(
                CompactIndex::from_entries(vec![make_entry(
                    "kept.txt",
                    "/Volumes/DropMatrix/kept.txt",
                    false,
                )])
                .unwrap(),
            );
            let snap = VolumeScopeSnapshot::from_config(&AppConfig::default(), &disk_root, &disk_root);
            let coord = VolumeCoordinator::with_mount_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(base_mounts),
            );
            {
                let mut inner = coord.inner.write();
                inner.slots.push(VolumeSlot {
                    display_name: "DropMatrix".to_string(),
                    fstype: fstype.to_string(),
                    from_name: "/dev/disk82s1".to_string(),
                    entry_count: 1,
                    last_sync_at: Some(1_700_000_000),
                    last_event_id: Some(700),
                    journal_uuid: Some("UUID-2".to_string()),
                    scope_snapshot: Some(snap.clone()),
                    stream_snapshot: Some(snap.clone()),
                    has_cache: true,
                    ..VolumeSlot::for_test(
                        vid.clone(),
                        "/Volumes/DropMatrix",
                        VolumeKind::LocalExternal,
                        identity,
                        store.clone(),
                    )
                });
            }

            let (tx, rx) = mpsc::channel();
            tx.send(vec![fsevents::Event {
                path: disk_root.clone(),
                flags,
                id: 701,
                inode: None,
            }])
            .unwrap();
            let filter = CompiledFilter::for_volume_snapshot(&snap, &disk_root);
            run_volume_stream_loop(
                rx,
                Arc::new(Mutex::new(None)),
                Arc::new(AtomicBool::new(false)),
                VolumeStreamTask {
                    target: VolumeStreamTarget {
                        inner: Arc::downgrade(&coord.inner),
                        queue: Arc::downgrade(&coord.worker_queue),
                        manifest_save_lock: Arc::clone(&coord.manifest_save_lock),
                        volumes_dir: volumes_dir,
                        volume_id: vid,
                        generation: 1,
                    },
                    scope: VolumeStreamScope {
                        mount_root: disk_root.clone(),
                        active_root: disk_root,
                        filter: filter,
                        include_hidden: false,
                    },
                    store: store.clone(),
                    initial_seen: 700,
                    gap_quiet: Duration::from_millis(20),
                },
                                |_| None,
            );
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::JournalInvalidated)
            );
            assert_eq!(store.len(), 1);
        }
    }

    #[test]
    fn exfat_ntfs_apfs_journal_split_matrix() {
        let cases: &[(&str, Option<&str>, Option<&str>, VolumeState, Option<VolumeConfirmReason>, bool)] = &[
            // ExFAT 同挂载会话重启应用（UUID 匹配）-> 历史追赶并保持 Online
            ("exfat", Some("EXFAT-UUID-1"), Some("EXFAT-UUID-1"), VolumeState::Online, None, false),
            // ExFAT 跨关机重启 UUID 轮换 -> 静默更新 UUID、复用旧缓存保持 Online
            ("exfat", Some("EXFAT-UUID-OLD"), Some("EXFAT-UUID-NEW"), VolumeState::Online, None, false),
            // NTFS live_uuid == None -> 复用旧缓存保持 Online
            ("ntfs", None, None, VolumeState::Online, None, false),
            // APFS UUID 不匹配 -> NeedsConfirmation(JournalInvalidated) 且保留旧缓存
            ("apfs", Some("APFS-UUID-OLD"), Some("APFS-UUID-NEW"), VolumeState::NeedsConfirmation, Some(VolumeConfirmReason::JournalInvalidated), true),
            // APFS 之前有日志、本次读不到 -> 仍视为日志失效
            ("apfs", Some("APFS-UUID-OLD"), None, VolumeState::NeedsConfirmation, Some(VolumeConfirmReason::JournalInvalidated), true),
            // APFS 从未有过事件日志（上次与本次均无 UUID）-> 不误报日志重置，保持 Online 复用旧缓存
            ("apfs", None, None, VolumeState::Online, None, true),
        ];

        for (idx, (fstype, saved_uuid, live_uuid, expected_state, expected_reason, expected_persistent)) in
            cases.iter().enumerate()
        {
            let cache_dir = TempDir::new().unwrap();
            let volumes_dir = cache_dir.path().join("volumes");
            let disk_dir = TempDir::new().unwrap();
            let disk_root = disk_dir.path().canonicalize().unwrap();
            let disk_str = disk_root.to_string_lossy().to_string();

            let mut cfg = AppConfig::default();
            cfg.index.index_paths = vec![disk_str.clone()];
            let snap = VolumeScopeSnapshot::from_config(&cfg, &disk_root, &disk_root);

            let identity = VolumeIdentity::LocalUuid {
                uuid: format!("MATRIX-{fstype}-{idx}"),
                subpath: String::new(),
            };
            let rec = VolumeRecord {
                volume_id: identity.volume_id(),
                configured_path: disk_str.clone(),
                active_configured_path: disk_str.clone(),
                active_mount_root: Some(disk_str.clone()),
                subpath: String::new(),
                display_name: format!("Vol{idx}"),
                kind: VolumeKind::LocalExternal,
                fstype: (*fstype).to_string(),
                identity,
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(fsevents::current_event_id()),
                journal_uuid: saved_uuid.map(str::to_string),
                entry_count: 1,
                scope_snapshot: Some(snap),
                dirty_upper_bound: false,
                pending_confirm_reason: None,
                dirty_filter: false,
                filter_fingerprint: None,
            };
            seed_volume_cache(
                &volumes_dir,
                &rec,
                vec![make_entry("cached.txt", &format!("{disk_str}/cached.txt"), false)],
            );
            let mut manifest = VolumeManifest::default();
            manifest.upsert(rec);
            manifest.save_atomic(&volumes_dir).unwrap();

            let mut mounts = base_mounts();
            mounts.push(MountedFsInfo {
                mount_point: disk_str.clone(),
                fstype: (*fstype).to_string(),
                from_name: format!("/dev/disk9{idx}s1"),
                is_local: true,
                uuid: Some(format!("MATRIX-{fstype}-{idx}")),
                total_bytes: 1_000_000,
                volume_name: format!("Vol{idx}"),
            });
            let live_owned = live_uuid.map(str::to_string);
            let coord = VolumeCoordinator::with_mount_and_journal_provider(
                cache_dir.path().to_path_buf(),
                Arc::new(move || mounts.clone()),
                Arc::new(move |_| live_owned.clone()),
            );

            coord.initialize(&cfg, Arc::new(|| {}));
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

            let st = &coord.statuses()[0];
            assert_eq!(st.state, *expected_state, "case {idx} ({fstype})");
            assert_eq!(st.confirm_reason, *expected_reason, "case {idx} ({fstype})");
            assert_eq!(st.supports_persistent_journal, *expected_persistent);
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(st.entry_count, 1, "old cache must remain intact");
            if *fstype == "apfs" && saved_uuid.is_none() && live_uuid.is_none() {
                let slot_state = coord.inner.read();
                assert!(slot_state.slots[0].stream_unavailable, "从未有日志的卷标记为无实时事件流，交由定时重扫");
            }

            if *fstype == "exfat" && saved_uuid != live_uuid {
                let updated_manifest = VolumeManifest::load_from_dir(&volumes_dir);
                assert_eq!(
                    updated_manifest.records[0].journal_uuid.as_deref(),
                    *live_uuid,
                    "ExFAT rotated UUID must be silently persisted"
                );
            }
        }
    }

    #[test]
    fn needs_confirmation_priority_aba_rollback_and_lossless_cancel() {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();
        std::fs::write(disk_root.join("base.txt"), "ok").unwrap();

        let mut base_cfg = AppConfig::default();
        base_cfg.index.index_paths = vec![disk_str.clone()];
        base_cfg.index.include_hidden = false;

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk85s1".to_string(),
            is_local: true,
            uuid: Some("EXT-ABA-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "AbaDisk".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts.clone()));
        let live_journal = Arc::new(Mutex::new(Some("JUUID-A".to_string())));

        // 1. Seed online APFS volume -> widen filter -> NeedsConfirmation(FilterWidened) + live stream + dirty_upper_bound
        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-ABA-UUID".to_string(),
            subpath: String::new(),
        };
        let base_snap = VolumeScopeSnapshot::from_config(&base_cfg, &disk_root, &disk_root);
        let init_rec = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: "AbaDisk".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(fsevents::current_event_id()),
            journal_uuid: Some("JUUID-A".to_string()),
            entry_count: 1,
            scope_snapshot: Some(base_snap.clone()),
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &init_rec,
            vec![make_entry("base.txt", &format!("{disk_str}/base.txt"), false)],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(init_rec.clone());
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut widened_cfg = base_cfg.clone();
        widened_cfg.index.include_hidden = true;

        let primary = IndexStore::new();
        {
            let m_read = Arc::clone(&mounts_state);
            let j_read = Arc::clone(&live_journal);
            let coord = VolumeCoordinator::with_mount_and_journal_provider(
                cache_dir.path().to_path_buf(),
                Arc::new(move || m_read.lock().clone()),
                Arc::new(move |_| j_read.lock().clone()),
            );
            coord.initialize(&base_cfg, Arc::new(|| {}));
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);

            coord.on_config_updated(&widened_cfg);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::FilterWidened)
            );
            assert!(coord.inner.read().slots[0].dirty_upper_bound);
            assert!(coord.inner.read().slots[0].attached_stream.is_some());

            // Write a hidden file during deferral -> ingested via widened live stream!
            std::thread::sleep(Duration::from_millis(250));
            std::fs::write(disk_root.join(".deferred_hidden.txt"), "h").unwrap();
            let dl = Instant::now() + Duration::from_secs(8);
            let mut saw_hidden = false;
            while Instant::now() < dl {
                if !coord
                    .search(&primary, ".deferred_hidden.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, false)
                    .0
                    .is_empty()
                {
                    saw_hidden = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            assert!(saw_hidden, "live stream must ingest hidden file during FilterWidened deferral");
            coord.persist_all();
        }

        // 2. Restart with widened_cfg -> stays NeedsConfirmation(FilterWidened) with live stream
        {
            let m_read = Arc::clone(&mounts_state);
            let j_read = Arc::clone(&live_journal);
            let coord = VolumeCoordinator::with_mount_and_journal_provider(
                cache_dir.path().to_path_buf(),
                Arc::new(move || m_read.lock().clone()),
                Arc::new(move |_| j_read.lock().clone()),
            );
            coord.initialize(&widened_cfg, Arc::new(|| {}));
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::FilterWidened)
            );
            assert!(coord.inner.read().slots[0].attached_stream.is_some());

            // Online ABA rollback back to base_cfg -> auto PruneJob evicts .deferred_hidden.txt & restores Online!
            coord.on_config_updated(&base_cfg);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.prunes_committed(), 1);
            assert_eq!(coord.statuses()[0].state, VolumeState::Online);
            assert!(!coord.inner.read().slots[0].dirty_upper_bound);
            assert!(coord
                .search(&primary, ".deferred_hidden.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
                .0
                .is_empty());

            // Widen again, go offline, rotate journal UUID -> replug: JournalInvalidated overrides FilterWidened & no stream!
            coord.on_config_updated(&widened_cfg);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            *mounts_state.lock() = base_mounts();
            coord.notify_volume_will_unmount(&disk_root);
            let saved_ev_id = coord.inner.read().slots[0].last_event_id;
            *live_journal.lock() = Some("JUUID-ROTATED".to_string());
            *mounts_state.lock() = mounts.clone();
            coord.notify_volume_mounted(&disk_root);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::JournalInvalidated)
            );
            assert!(
                coord.inner.read().slots[0].attached_stream.is_none(),
                "JournalInvalidated must NOT attach live stream"
            );
            assert_eq!(coord.inner.read().slots[0].last_event_id, saved_ev_id);

            // Cancel flow 1: confirm scan on NeedsConfirmation then cancel immediately -> preserves old cache & returns to NeedsConfirmation
            {
                let mut inner = coord.inner.write();
                inner.slots[0].state = VolumeState::Syncing;
            }
            assert_eq!(coord.cancel_volume_scan(&init_rec.volume_id), Ok(true));
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::JournalInvalidated)
            );
            assert_eq!(
                coord
                    .search(&primary, "base.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, false)
                    .0
                    .len(),
                1
            );
        }

        // 3. Cancel flow 2: actively adding an uncached mounted volume enters Syncing; cancel restores NeedsConfirmation(InitialScan)
        let cache_dir2 = TempDir::new().unwrap();
        let disk2 = TempDir::new().unwrap();
        let disk2_root = disk2.path().canonicalize().unwrap();
        let disk2_str = disk2_root.to_string_lossy().to_string();
        let mut mounts2 = base_mounts();
        mounts2.push(MountedFsInfo {
            mount_point: disk2_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk86s1".to_string(),
            is_local: true,
            uuid: Some("EXT-ACTIVE-ADD-CANCEL".to_string()),
            total_bytes: 500_000,
            volume_name: "NewDisk".to_string(),
        });
        let gate = Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new()));
        let gate_cb = Arc::clone(&gate);
        let main_tid = std::thread::current().id();
        let coord2 = VolumeCoordinator::with_mount_lister(
            cache_dir2.path().to_path_buf(),
            Arc::new(move || {
                if std::thread::current().id() != main_tid {
                    let (lock, cvar) = &*gate_cb;
                    let mut hold = lock.lock().unwrap();
                    while *hold {
                        hold = cvar.wait(hold).unwrap();
                    }
                }
                mounts2.clone()
            }),
        );
        let mut cfg_before = AppConfig::default();
        cfg_before.index.index_paths = vec![];
        coord2.initialize(&cfg_before, Arc::new(|| {}));

        let mut cfg_after = cfg_before.clone();
        cfg_after.index.index_paths = vec![disk2_str.clone()];
        coord2.on_config_updated(&cfg_after);
        assert_eq!(coord2.statuses()[0].state, VolumeState::Syncing);
        assert_eq!(coord2.cancel_volume_scan(&disk2_str), Ok(true));
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = false;
            cvar.notify_all();
        }
        assert!(coord2.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord2.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord2.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::InitialScan)
        );
        assert!(!coord2.statuses()[0].has_cache);
    }

    #[test]
    fn legacy_manifest_upgrade_and_corrupt_manifest_boundary_cases() {
        // Case 1: d410c85 manifest with legacy fp(has_fda=false) claimed cleanly even when has_fda=true
        {
            let cache_dir = TempDir::new().unwrap();
            let volumes_dir = cache_dir.path().join("volumes");
            let root_str = "/Volumes/LegacyClaim";
            let mut cfg = AppConfig::default();
            cfg.index.index_paths = vec![root_str.to_string()];
            let legacy_fp_no_fda = legacy_volume_filter_fingerprint(&cfg, false);

            let mut rec = make_network_record(
                root_str,
                root_str,
                None,
                "",
                "LegacyClaim",
                "//nas/LegacyClaim",
                1,
                false,
            );
            rec.filter_fingerprint = Some(legacy_fp_no_fda);
            seed_volume_cache(
                &volumes_dir,
                &rec,
                vec![make_entry("a.txt", "/Volumes/LegacyClaim/a.txt", false)],
            );
            // Serialize legacy JSON explicitly with dirty_filter and filter_fingerprint
            let legacy_json = serde_json::json!({
                "records": [{
                    "volume_id": rec.volume_id,
                    "configured_path": rec.configured_path,
                    "active_configured_path": rec.active_configured_path,
                    "active_mount_root": rec.active_mount_root,
                    "subpath": rec.subpath,
                    "display_name": rec.display_name,
                    "kind": rec.kind,
                    "fstype": rec.fstype,
                    "identity": rec.identity,
                    "last_sync_at": rec.last_sync_at,
                    "last_event_id": rec.last_event_id,
                    "journal_uuid": rec.journal_uuid,
                    "entry_count": rec.entry_count,
                    "dirty_filter": false,
                    "filter_fingerprint": legacy_fp_no_fda,
                    "pruned_for_fp": null
                }]
            });
            std::fs::write(
                volumes_dir.join("manifest.json"),
                serde_json::to_string_pretty(&legacy_json).unwrap(),
            )
            .unwrap();

            let coord = VolumeCoordinator::with_mount_and_fda_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(base_mounts),
                Arc::new(|| true),
            );
            coord.initialize(&cfg, Arc::new(|| {}));
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.prunes_committed(), 0);
            let saved = VolumeManifest::load_from_dir(&volumes_dir);
            assert!(saved.records[0].scope_snapshot.is_some());
            assert_eq!(saved.records[0].pending_confirm_reason, None);
            let raw = std::fs::read_to_string(volumes_dir.join("manifest.json")).unwrap();
            assert!(!raw.contains("\"dirty_filter\""));
            assert!(!raw.contains("\"filter_fingerprint\""));
        }

        // Case 2: dirty_filter == false but legacy filter_fingerprint mismatches (offline edit) ->
        // scope_snapshot == None, NeedsConfirmation(FilterWidened), modifying config does NOT trigger ABA rollback!
        {
            let cache_dir = TempDir::new().unwrap();
            let volumes_dir = cache_dir.path().join("volumes");
            let disk_dir = TempDir::new().unwrap();
            let disk_root = disk_dir.path().canonicalize().unwrap();
            let disk_str = disk_root.to_string_lossy().to_string();

            let mut cfg = AppConfig::default();
            cfg.index.index_paths = vec![disk_str.clone()];
            let identity = VolumeIdentity::LocalUuid {
                uuid: "LEGACY-MISMATCH-UUID".to_string(),
                subpath: String::new(),
            };
            let vid = identity.volume_id();
            let rec = VolumeRecord {
                volume_id: vid.clone(),
                configured_path: disk_str.clone(),
                active_configured_path: disk_str.clone(),
                active_mount_root: Some(disk_str.clone()),
                subpath: String::new(),
                display_name: "LegacyMismatch".to_string(),
                kind: VolumeKind::LocalExternal,
                fstype: "exfat".to_string(),
                identity: identity.clone(),
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(10),
                journal_uuid: Some("EXFAT-J".to_string()),
                entry_count: 1,
                scope_snapshot: None,
                dirty_upper_bound: false,
                pending_confirm_reason: None,
                dirty_filter: false,
                filter_fingerprint: Some(0xDEAD_BEEF_1234_5678),
            };
            seed_volume_cache(
                &volumes_dir,
                &rec,
                vec![make_entry("doc.txt", &format!("{disk_str}/doc.txt"), false)],
            );
            let legacy_json = serde_json::json!({
                "records": [{
                    "volume_id": rec.volume_id,
                    "configured_path": rec.configured_path,
                    "active_configured_path": rec.active_configured_path,
                    "active_mount_root": rec.active_mount_root,
                    "subpath": rec.subpath,
                    "display_name": rec.display_name,
                    "kind": rec.kind,
                    "fstype": rec.fstype,
                    "identity": rec.identity,
                    "last_sync_at": rec.last_sync_at,
                    "last_event_id": rec.last_event_id,
                    "journal_uuid": rec.journal_uuid,
                    "entry_count": rec.entry_count,
                    "dirty_filter": false,
                    "filter_fingerprint": 0xDEAD_BEEF_1234_5678u64
                }]
            });
            std::fs::write(
                volumes_dir.join("manifest.json"),
                serde_json::to_string_pretty(&legacy_json).unwrap(),
            )
            .unwrap();

            let mut mounts = base_mounts();
            mounts.push(MountedFsInfo {
                mount_point: disk_str.clone(),
                fstype: "exfat".to_string(),
                from_name: "/dev/disk88s1".to_string(),
                is_local: true,
                uuid: Some("LEGACY-MISMATCH-UUID".to_string()),
                total_bytes: 500_000,
                volume_name: "LegacyMismatch".to_string(),
            });
            let coord = VolumeCoordinator::with_mount_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(move || mounts.clone()),
            );
            coord.initialize(&cfg, Arc::new(|| {}));
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::FilterWidened)
            );
            assert!(coord.inner.read().slots[0].scope_snapshot.is_none());

            // Modifying config while scope_snapshot == None must NOT trigger ABA rollback
            let mut next_cfg = cfg.clone();
            next_cfg.index.exclude.push("unrelated".to_string());
            coord.on_config_updated(&next_cfg);
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.prunes_committed(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        }

        // Case 3: Corrupt manifest.json with surviving .cache on both APFS and ExFAT ->
        // directly NeedsConfirmation(JournalInvalidated), no live stream, old cache searchable
        for fstype in ["apfs", "exfat"] {
            let cache_dir = TempDir::new().unwrap();
            let volumes_dir = cache_dir.path().join("volumes");
            let disk_dir = TempDir::new().unwrap();
            let disk_root = disk_dir.path().canonicalize().unwrap();
            let disk_str = disk_root.to_string_lossy().to_string();

            let identity = VolumeIdentity::LocalUuid {
                uuid: format!("CORRUPT-MANIFEST-{fstype}"),
                subpath: String::new(),
            };
            let vid = identity.volume_id();
            std::fs::create_dir_all(&volumes_dir).unwrap();
            let compact = CompactIndex::from_entries(vec![make_entry(
                "survivor.txt",
                &format!("{disk_str}/survivor.txt"),
                false,
            )])
            .unwrap();
            cache::save_compact(
                &compact,
                Some(cache::Checkpoint {
                    event_id: 99,
                    fingerprint: 0,
                }),
                &volumes_dir.join(format!("{vid}.cache")),
            )
            .unwrap();
            // Write corrupted JSON as manifest.json
            std::fs::write(volumes_dir.join("manifest.json"), b"{corrupt json").unwrap();

            let mut cfg = AppConfig::default();
            cfg.index.index_paths = vec![disk_str.clone()];
            let mut mounts = base_mounts();
            mounts.push(MountedFsInfo {
                mount_point: disk_str.clone(),
                fstype: fstype.to_string(),
                from_name: "/dev/disk89s1".to_string(),
                is_local: true,
                uuid: Some(format!("CORRUPT-MANIFEST-{fstype}")),
                total_bytes: 500_000,
                volume_name: "CorruptVol".to_string(),
            });
            let coord = VolumeCoordinator::with_mount_lister(
                cache_dir.path().to_path_buf(),
                Arc::new(move || mounts.clone()),
            );
            coord.initialize(&cfg, Arc::new(|| {}));
            assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
            assert_eq!(coord.scans_dispatched(), 0);
            assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
            assert_eq!(
                coord.statuses()[0].confirm_reason,
                Some(VolumeConfirmReason::JournalInvalidated)
            );
            assert!(
                coord.inner.read().slots[0].attached_stream.is_none(),
                "corrupt manifest must not attach live stream even on {fstype}"
            );
            assert_eq!(coord.inner.read().slots[0].last_event_id, Some(99));
            let primary = IndexStore::new();
            assert_eq!(
                coord
                    .search(&primary, "survivor.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, false)
                    .0
                    .len(),
                1
            );
        }
    }

    #[test]
    fn poll_live_journal_uuid_waits_for_delayed_fseventsd_and_honors_cancel() {
        let attempts = Arc::new(AtomicU64::new(0));
        let attempts_cb = Arc::clone(&attempts);
        let provider: JournalUuidProvider = Arc::new(move |_| {
            let n = attempts_cb.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                None
            } else {
                Some("DELAYED-APFS-UUID".to_string())
            }
        });
        let cancel = AtomicBool::new(false);
        let got = poll_live_journal_uuid(
            &provider,
            Path::new("/Volumes/DelayedAPFS"),
            &cancel,
            Duration::from_secs(2),
        );
        assert_eq!(got.as_deref(), Some("DELAYED-APFS-UUID"));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        // Cancelled token must abort retry immediately without waiting full timeout.
        let never: JournalUuidProvider = Arc::new(|_| None);
        let cancelled = AtomicBool::new(true);
        let start = Instant::now();
        let none = poll_live_journal_uuid(
            &never,
            Path::new("/Volumes/CancelledAPFS"),
            &cancelled,
            Duration::from_secs(5),
        );
        assert_eq!(none, None);
        assert!(start.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn aborted_prune_job_clears_in_flight_prune_snapshot_for_re_enqueue() {
        let cache_dir = TempDir::new().unwrap();
        let disk_str = "/Volumes/OfflinePruneAbort".to_string();
        let mut cfg_s0 = AppConfig::default();
        cfg_s0.index.index_paths = vec![disk_str.clone()];
        cfg_s0.index.exclude = vec![];
        cfg_s0.index.include_hidden = true;

        let snap_s0 =
            VolumeScopeSnapshot::from_config(&cfg_s0, Path::new(&disk_str), Path::new(&disk_str));
        let mut cfg_s1 = cfg_s0.clone();
        cfg_s1.index.exclude = vec!["dropme".to_string()];
        let snap_s1 =
            VolumeScopeSnapshot::from_config(&cfg_s1, Path::new(&disk_str), Path::new(&disk_str));
        let mut cfg_s2 = cfg_s0.clone();
        cfg_s2.index.exclude = vec!["other".to_string()];

        let store = IndexStore::new();
        let compact = crate::compact_index::CompactIndex::from_entries(vec![
            make_entry("keep.txt", &format!("{disk_str}/keep.txt"), false),
            make_entry("drop.txt", &format!("{disk_str}/dropme/drop.txt"), false),
        ])
        .unwrap();
        store.replace_compact(compact);

        let identity = VolumeIdentity::LocalUuid {
            uuid: "ABORT-PRUNE-UUID".to_string(),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
        );
        {
            let mut guard = coord.inner.write();
            guard.config = cfg_s1.clone();
            guard.slots.push(VolumeSlot {
                active_mount_root: None,
                display_name: "OfflinePruneAbort".to_string(),
                fstype: "apfs".to_string(),
                from_name: "/dev/disk91s1".to_string(),
                state: VolumeState::Offline,
                entry_count: 2,
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(10),
                journal_uuid: Some("ABORT-JUUID".to_string()),
                scope_snapshot: Some(snap_s0),
                has_cache: true,
                ..VolumeSlot::for_test(
                    vid.clone(),
                    disk_str.clone(),
                    VolumeKind::LocalExternal,
                    identity,
                    store.clone(),
                )
            });
        }

        // 1. 入队 S1 裁剪任务
        let mut eff1 = TransitionEffects::default();
        {
            let mut guard = coord.inner.write();
            reconcile_offline_slot_scope(&mut guard.slots[0], &cfg_s1, &mut eff1);
            assert!(guard.slots[0].in_flight_prune_snapshot.is_some());
        }
        let job_s1 = match eff1.tasks.pop() {
            Some(WorkerTask::Prune(job)) => job,
            other => panic!("expected PruneJob, got {:?}", other.is_some()),
        };

        // 2. 在 job_s1 执行前配置改为 S2（live_target != S1），令其命中 !should_prune 早退
        coord.inner.write().config = cfg_s2;
        execute_prune_job(&coord.inner, &coord.manifest_save_lock, &coord.worker_queue, &coord.volumes_dir(), job_s1);
        assert!(
            coord.inner.read().slots[0]
                .in_flight_prune_snapshot
                .is_none(),
            "aborted prune job must clear in_flight_prune_snapshot so future identical prunes are not deadlocked"
        );

        // 3. 切回 S1 后必须允许重新入队并成功完成裁剪
        let mut eff2 = TransitionEffects::default();
        {
            let mut guard = coord.inner.write();
            guard.config = cfg_s1.clone();
            reconcile_offline_slot_scope(&mut guard.slots[0], &cfg_s1, &mut eff2);
        }
        let job_s1_retry = match eff2.tasks.pop() {
            Some(WorkerTask::Prune(job)) => job,
            _ => panic!("re-enqueue after aborted prune must produce a fresh PruneJob"),
        };
        execute_prune_job(&coord.inner, &coord.manifest_save_lock, &coord.worker_queue, &coord.volumes_dir(), job_s1_retry);
        let guard = coord.inner.read();
        assert_eq!(guard.slots[0].scope_snapshot.as_ref(), Some(&snap_s1));
        assert!(guard.slots[0].in_flight_prune_snapshot.is_none());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn subpath_root_move_evicts_subtree_while_whole_volume_root_keeps_cache() {
        let cache_dir = TempDir::new().unwrap();
        let disk_dir = TempDir::new().unwrap();
        let mount_root = disk_dir.path().canonicalize().unwrap();
        let subpath_root = mount_root.join("Work");
        let moved_dest = mount_root.join("WorkMoved");
        std::fs::create_dir_all(&subpath_root).unwrap();
        let file = subpath_root.join("doc.txt");
        std::fs::write(&file, "x").unwrap();

        let cfg = AppConfig::default();
        let snap = VolumeScopeSnapshot::from_config(&cfg, &subpath_root, &subpath_root);
        let store = IndexStore::new();
        let compact = crate::compact_index::CompactIndex::from_entries(vec![
            make_entry("Work", &subpath_root.to_string_lossy(), true),
            make_entry("doc.txt", &file.to_string_lossy(), false),
        ])
        .unwrap();
        store.replace_compact(compact);

        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
        );
        // 移走卷内子路径，卷挂载点仍存在 -> 收到根路径 ITEM_RENAMED 后清理子树
        std::fs::rename(&subpath_root, &moved_dest).unwrap();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = Arc::clone(&stop);
        let store_loop = store.clone();
        let filter = CompiledFilter::for_volume_snapshot(&snap, &subpath_root);
        let volumes_dir = cache_dir.path().join("volumes");
        let handle = std::thread::spawn(move || {
            run_volume_stream_loop(
                rx,
                Arc::new(Mutex::new(None)),
                stop_loop,
                VolumeStreamTask {
                    target: VolumeStreamTarget {
                        inner: Arc::downgrade(&coord.inner),
                        queue: Arc::downgrade(&coord.worker_queue),
                        manifest_save_lock: Arc::clone(&coord.manifest_save_lock),
                        volumes_dir: volumes_dir,
                        volume_id: "subpath-vid".to_string(),
                        generation: 1,
                    },
                    scope: VolumeStreamScope {
                        mount_root: mount_root,
                        active_root: subpath_root,
                        filter: filter,
                        include_hidden: true,
                    },
                    store: store_loop,
                    initial_seen: 100,
                    gap_quiet: Duration::from_millis(20),
                },
                                |_| None,
            );
        });
        tx.send(vec![fsevents::Event {
            path: moved_dest.with_file_name("Work"),
            flags: fsevents::ITEM_RENAMED,
            id: 101,
            inode: None,
        }])
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !store.is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::SeqCst);
        drop(tx);
        let _ = handle.join();
        assert!(
            store.is_empty(),
            "moved volume subpath root must evict stale subtree entries"
        );
    }

    #[test]
    fn prune_reverted_mid_flight_after_removing_entries_marks_filter_widened_instead_of_losing_files()
    {
        let cache_dir = TempDir::new().unwrap();
        let disk_str = "/Volumes/MidFlightPruneRevert".to_string();
        let mut cfg_o = AppConfig::default();
        cfg_o.index.index_paths = vec![disk_str.clone()];
        cfg_o.index.exclude = vec![];
        cfg_o.index.include_hidden = true;
        let snap_o =
            VolumeScopeSnapshot::from_config(&cfg_o, Path::new(&disk_str), Path::new(&disk_str));

        let mut cfg_a = cfg_o.clone();
        cfg_a.index.exclude = vec!["dropme".to_string()];
        let snap_a =
            VolumeScopeSnapshot::from_config(&cfg_a, Path::new(&disk_str), Path::new(&disk_str));

        let store = IndexStore::new();
        let compact = crate::compact_index::CompactIndex::from_entries(vec![
            make_entry("keep.txt", &format!("{disk_str}/keep.txt"), false),
            make_entry("drop.txt", &format!("{disk_str}/dropme/drop.txt"), false),
        ])
        .unwrap();
        store.replace_compact(compact);

        let identity = VolumeIdentity::LocalUuid {
            uuid: "MID-FLIGHT-PRUNE-UUID".to_string(),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let coord = Arc::new(VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
        ));
        {
            let mut guard = coord.inner.write();
            guard.config = cfg_a.clone();
            guard.slots.push(VolumeSlot {
                active_mount_root: None,
                display_name: "MidFlightPruneRevert".to_string(),
                fstype: "apfs".to_string(),
                from_name: "/dev/disk92s1".to_string(),
                state: VolumeState::Offline,
                entry_count: 2,
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(10),
                journal_uuid: Some("MID-FLIGHT-JUUID".to_string()),
                scope_snapshot: Some(snap_o),
                has_cache: true,
                ..VolumeSlot::for_test(
                    vid.clone(),
                    disk_str.clone(),
                    VolumeKind::LocalExternal,
                    identity,
                    store.clone(),
                )
            });
        }

        let mut eff = TransitionEffects::default();
        {
            let mut guard = coord.inner.write();
            reconcile_offline_slot_scope(&mut guard.slots[0], &cfg_a, &mut eff);
        }
        let job_a = match eff.tasks.pop() {
            Some(WorkerTask::Prune(job)) => job,
            _ => panic!("expected PruneJob"),
        };

        // 持住 store 读锁让 execute_prune_job 通过 should_prune 后停在 retain_paths 写锁前，
        // 期间并发把配置改回原值 O，再释放读锁令其执行完裁剪并进入复核阶段。
        let hold_read = store.read();
        let coord_worker = Arc::clone(&coord);
        let worker = std::thread::spawn(move || {
            execute_prune_job(
                &coord_worker.inner,
                &coord_worker.manifest_save_lock,
                &coord_worker.worker_queue,
                &coord_worker.volumes_dir(),
                job_a,
            );
        });
        std::thread::sleep(Duration::from_millis(60));
        coord.inner.write().config = cfg_o;
        drop(hold_read);
        worker.join().unwrap();

        let guard = coord.inner.read();
        assert_eq!(store.len(), 1);
        assert_eq!(guard.slots[0].entry_count, 1);
        assert_eq!(
            guard.slots[0].scope_snapshot.as_ref(),
            Some(&snap_a),
            "pruned cache must advance scope_snapshot to match RAM and disk"
        );
        assert_eq!(
            guard.slots[0].pending_confirm_reason,
            Some(VolumeConfirmReason::FilterWidened),
            "reverting config back to wider O mid-prune must raise FilterWidened instead of silently losing entries"
        );
        assert!(guard.slots[0].in_flight_prune_snapshot.is_none());
    }

    // ---- 纯状态转移：只构造内存状态与事件，断言转移后的槽位与副作用，不启动 worker、不碰磁盘 ----

    const PURE_VOLUMES_DIR: &str = "/nonexistent/lokii-pure-transition";

    fn pure_disk_mount() -> MountedFsInfo {
        MountedFsInfo {
            mount_point: "/Volumes/Disk".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk9s1".to_string(),
            is_local: true,
            uuid: Some("DISK-UUID".to_string()),
            total_bytes: 1_000_000,
            volume_name: "Disk".to_string(),
        }
    }

    fn pure_disk_identity() -> VolumeIdentity {
        VolumeIdentity::LocalUuid {
            uuid: "DISK-UUID".to_string(),
            subpath: String::new(),
        }
    }

    /// 已建立缓存、范围快照与当前配置一致的外置盘槽位
    fn pure_cached_disk_slot(config: &AppConfig) -> VolumeSlot {
        let identity = pure_disk_identity();
        let store = IndexStore::new();
        store.replace_compact(CompactIndex::from_entries(vec![make_entry(
            "cached.txt",
            "/Volumes/Disk/cached.txt",
            false,
        )]).unwrap());
        VolumeSlot {
            has_cache: true,
            fstype: "apfs".to_string(),
            from_name: "/dev/disk9s1".to_string(),
            scope_snapshot: Some(VolumeScopeSnapshot::from_config(
                config,
                Path::new("/Volumes/Disk"),
                Path::new("/Volumes/Disk"),
            )),
            ..VolumeSlot::for_test(identity.volume_id(), "/Volumes/Disk", VolumeKind::LocalExternal, identity, store)
        }
    }

    fn pure_inner(config: AppConfig, slots: Vec<VolumeSlot>) -> CoordinatorInner {
        CoordinatorInner {
            config,
            manifest: VolumeManifest::default(),
            slots,
            streams: HashMap::new(),
            on_status_change: Some(Arc::new(|| {})),
            activity: TestActivity::default(),
        }
    }

    fn pure_disk_config() -> AppConfig {
        let mut config = AppConfig::default();
        config.index.index_paths = vec!["/Volumes/Disk".to_string()];
        config
    }

    /// 不读磁盘的对账输入：划分路径，并把所有候选卷标记为「已检查、没有缓存文件」
    fn pure_inputs(inner: &CoordinatorInner, config: &AppConfig, mounts: &[MountedFsInfo]) -> ReconcileInputs {
        let partition = partition_index_paths(config, &inner.manifest, mounts);
        let probed = reconcile_cache_candidates(&inner.manifest, &partition.mounted_targets, mounts)
            .into_iter()
            .collect();
        ReconcileInputs {
            partition: Some(partition),
            basis_index: Some(config.index.clone()),
            basis_manifest_paths: manifest_path_keys(&inner.manifest),
            preloaded: HashMap::new(),
            probed,
        }
    }

    fn pure_transition(
        inner: &mut CoordinatorInner,
        event: SlotEvent<'_>,
        mounts: &[MountedFsInfo],
        now: Instant,
    ) -> Transition {
        let config = match event {
            SlotEvent::ConfigUpdated { config } => config.clone(),
            _ => inner.config.clone(),
        };
        let inputs = if event.reconciles() {
            pure_inputs(inner, &config, mounts)
        } else {
            ReconcileInputs::default()
        };
        let ctx = TransitionCtx {
            mounts,
            volumes_dir: Path::new(PURE_VOLUMES_DIR),
            now,
            inputs,
            require_current_inputs: true,
        };
        transition(inner, event, ctx).expect("pure inputs are always current")
    }

    fn task_kinds(effects: &TransitionEffects) -> Vec<&'static str> {
        effects
            .tasks
            .iter()
            .map(|task| match task {
                WorkerTask::Scan(_) => "scan",
                WorkerTask::AttachStream(_) => "attach",
                WorkerTask::Prune(_) => "prune",
            })
            .collect()
    }

    #[test]
    fn transition_mounted_clears_unmount_grace_and_reconciles_atomically() {
        let now = Instant::now();
        let config = pure_disk_config();
        let mounts = [base_mounts(), vec![pure_disk_mount()]].concat();

        // 卸载宽限期内的挂载表残影不得让卷重新上线
        let mut grace_slot = pure_cached_disk_slot(&config);
        grace_slot.state = VolumeState::Offline;
        grace_slot.active_mount_root = None;
        grace_slot.unmounting_until = Some(now + Duration::from_secs(10));
        let mut inner = pure_inner(config.clone(), vec![grace_slot.clone()]);
        pure_transition(&mut inner, SlotEvent::MountsRefreshed, &mounts, now);
        assert_eq!(inner.slots[0].state, VolumeState::Offline, "宽限期内的普通对账保持离线");

        // 真正的挂载通知在同一次转移里清掉宽限并对账：卷直接在线并重新挂接事件流
        let mut inner = pure_inner(config, vec![grace_slot]);
        let applied = pure_transition(
            &mut inner,
            SlotEvent::Mounted { mount_path: Path::new("/Volumes/Disk") },
            &mounts,
            now,
        );
        let slot = &inner.slots[0];
        assert_eq!(slot.state, VolumeState::Online);
        assert!(slot.unmounting_until.is_none() && slot.next_reconnect_retry.is_none());
        assert_eq!(task_kinds(&applied.effects), ["attach"]);
        assert!(applied.effects.notify.is_some());
    }

    #[test]
    fn transition_table_covers_user_actions_and_unmount_notifications() {
        struct Case {
            name: &'static str,
            start: fn(&AppConfig) -> VolumeSlot,
            event: SlotEvent<'static>,
            mounted: bool,
            accepted: u32,
            state: Option<VolumeState>,
            reason: Option<VolumeConfirmReason>,
            tasks: &'static [&'static str],
        }
        fn online(config: &AppConfig) -> VolumeSlot {
            pure_cached_disk_slot(config)
        }
        fn syncing_uncached(config: &AppConfig) -> VolumeSlot {
            VolumeSlot {
                state: VolumeState::Syncing,
                has_cache: false,
                scope_snapshot: None,
                ..pure_cached_disk_slot(config)
            }
        }
        fn syncing_cached(config: &AppConfig) -> VolumeSlot {
            VolumeSlot { state: VolumeState::Syncing, ..pure_cached_disk_slot(config) }
        }
        fn pending(config: &AppConfig) -> VolumeSlot {
            VolumeSlot {
                state: VolumeState::NeedsConfirmation,
                pending_confirm_reason: Some(VolumeConfirmReason::FilterWidened),
                ..pure_cached_disk_slot(config)
            }
        }
        const DISK: &str = "/Volumes/Disk";
        let cases = [
            Case { name: "即将卸载：在线卷立即离线", start: online, event: SlotEvent::WillUnmount { mount_path: Path::new(DISK) }, mounted: true, accepted: 1, state: Some(VolumeState::Offline), reason: None, tasks: &[] },
            Case { name: "即将卸载：其他挂载点不受影响", start: online, event: SlotEvent::WillUnmount { mount_path: Path::new("/Volumes/Other") }, mounted: true, accepted: 0, state: Some(VolumeState::Online), reason: None, tasks: &[] },
            Case { name: "重新扫描：在线卷开始扫描", start: online, event: SlotEvent::Rescan { path_or_id: DISK }, mounted: true, accepted: 1, state: Some(VolumeState::Syncing), reason: None, tasks: &["scan"] },
            Case { name: "重新扫描：卷未挂载时拒绝", start: online, event: SlotEvent::Rescan { path_or_id: DISK }, mounted: false, accepted: 0, state: Some(VolumeState::Online), reason: None, tasks: &[] },
            Case { name: "确认：非待确认卷拒绝", start: online, event: SlotEvent::Confirm { path_or_id: DISK }, mounted: true, accepted: 0, state: Some(VolumeState::Online), reason: None, tasks: &[] },
            Case { name: "确认：待确认卷开始扫描", start: pending, event: SlotEvent::Confirm { path_or_id: DISK }, mounted: true, accepted: 1, state: Some(VolumeState::Syncing), reason: Some(VolumeConfirmReason::FilterWidened), tasks: &["scan"] },
            Case { name: "全部确认：只启动在线的待确认卷", start: pending, event: SlotEvent::ConfirmAll, mounted: false, accepted: 0, state: Some(VolumeState::NeedsConfirmation), reason: Some(VolumeConfirmReason::FilterWidened), tasks: &[] },
            Case { name: "取消：首次扫描回到待确认", start: syncing_uncached, event: SlotEvent::Cancel { path_or_id: DISK }, mounted: true, accepted: 1, state: Some(VolumeState::NeedsConfirmation), reason: Some(VolumeConfirmReason::InitialScan), tasks: &[] },
            Case { name: "取消：有缓存回到在线并重新挂流", start: syncing_cached, event: SlotEvent::Cancel { path_or_id: DISK }, mounted: true, accepted: 1, state: Some(VolumeState::Online), reason: None, tasks: &["attach"] },
            Case { name: "取消：未在扫描的卷拒绝", start: online, event: SlotEvent::Cancel { path_or_id: DISK }, mounted: true, accepted: 0, state: Some(VolumeState::Online), reason: None, tasks: &[] },
            Case { name: "清除缓存：槽位移除", start: online, event: SlotEvent::ClearCache { path_or_id: DISK }, mounted: true, accepted: 1, state: None, reason: None, tasks: &[] },
        ];

        let now = Instant::now();
        for case in cases {
            let config = pure_disk_config();
            let mut inner = pure_inner(config.clone(), vec![(case.start)(&config)]);
            let mounts = if case.mounted {
                [base_mounts(), vec![pure_disk_mount()]].concat()
            } else {
                base_mounts()
            };
            let applied = pure_transition(&mut inner, case.event, &mounts, now);
            assert_eq!(applied.outcome.accepted, case.accepted, "{}", case.name);
            assert_eq!(inner.slots.first().map(|s| s.state), case.state, "{}", case.name);
            if let Some(slot) = inner.slots.first() {
                assert_eq!(slot.pending_confirm_reason, case.reason, "{}", case.name);
            }
            assert_eq!(task_kinds(&applied.effects), case.tasks, "{}", case.name);
            assert_eq!(applied.effects.notify.is_some(), case.accepted > 0, "{}：作用到卷才通知界面", case.name);
        }
    }

    #[test]
    fn transition_will_then_did_unmount_ends_grace_and_keeps_offline_cache() {
        let now = Instant::now();
        let config = pure_disk_config();
        let mut inner = pure_inner(config.clone(), vec![pure_cached_disk_slot(&config)]);
        let disk = Path::new("/Volumes/Disk");

        pure_transition(&mut inner, SlotEvent::WillUnmount { mount_path: disk }, &[], now);
        assert_eq!(inner.slots[0].unmounting_until, Some(now + UNMOUNT_GRACE_PERIOD));
        assert_eq!(inner.slots[0].state, VolumeState::Offline);

        pure_transition(&mut inner, SlotEvent::DidUnmount { mount_path: disk }, &base_mounts(), now);
        let slot = &inner.slots[0];
        assert!(slot.unmounting_until.is_none(), "卸载完成即结束宽限");
        assert_eq!(slot.state, VolumeState::Offline);
        assert_eq!(slot.store.len(), 1, "离线保留缓存可搜");
    }

    #[test]
    fn transition_config_update_is_noop_for_unchanged_index_and_removes_dropped_paths() {
        let now = Instant::now();
        let config = pure_disk_config();
        let mounts = [base_mounts(), vec![pure_disk_mount()]].concat();
        let mut inner = pure_inner(config.clone(), vec![pure_cached_disk_slot(&config)]);

        let unchanged = pure_transition(&mut inner, SlotEvent::ConfigUpdated { config: &config }, &mounts, now);
        assert!(unchanged.effects.tasks.is_empty() && unchanged.effects.notify.is_none());
        assert_eq!(inner.slots.len(), 1);

        let mut dropped = config.clone();
        dropped.index.index_paths.clear();
        let applied = pure_transition(&mut inner, SlotEvent::ConfigUpdated { config: &dropped }, &mounts, now);
        assert!(inner.slots.is_empty(), "移出配置的卷槽位被移除");
        assert_eq!(applied.effects.files_to_delete.len(), 1, "同时删除其分片缓存");
        assert!(applied.effects.notify.is_some());
        assert_eq!(inner.config.index, dropped.index);
    }

    #[test]
    fn transition_rejects_stale_reconcile_inputs_until_retries_are_exhausted() {
        let now = Instant::now();
        let config = pure_disk_config();
        let mounts = [base_mounts(), vec![pure_disk_mount()]].concat();
        let mut inner = pure_inner(config.clone(), vec![pure_cached_disk_slot(&config)]);
        let inputs_for_old_config = || pure_inputs(&inner, &config, &mounts);
        let stale = inputs_for_old_config();

        // 备料之后配置被另一路事件改掉：输入不再对应当前状态
        inner.config.index.index_paths.push("/Volumes/Other".to_string());
        let ctx = |inputs, require| TransitionCtx {
            mounts: &mounts,
            volumes_dir: Path::new(PURE_VOLUMES_DIR),
            now,
            inputs,
            require_current_inputs: require,
        };
        assert!(transition(&mut inner, SlotEvent::MountsRefreshed, ctx(stale, true)).is_err());

        // 需要的缓存既未载入也未检查过：同样视为过期，避免把有缓存的卷误判为首次扫描
        let mut uncovered = pure_inputs(&inner, &inner.config.clone(), &mounts);
        uncovered.probed.clear();
        inner.slots[0].has_cache = false;
        assert!(transition(&mut inner, SlotEvent::MountsRefreshed, ctx(uncovered, true)).is_err());

        // 重试用尽后不再复核，事件照常生效
        let last = pure_inputs(&inner, &config, &mounts);
        assert!(transition(&mut inner, SlotEvent::MountsRefreshed, ctx(last, false)).is_ok());
    }

    #[test]
    fn executor_counts_dispatched_scans_so_zero_scan_assertions_stay_meaningful() {
        // 其余测试多以「扫描派发数为 0」断言没有误扫；这里确认统计本身会计数，防止它悄悄失效
        let cache_dir = TempDir::new().unwrap();
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();
        std::fs::write(disk_root.join("counted.txt"), "ok").unwrap();
        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "smbfs".to_string(),
            from_name: "//nas.local/Counted".to_string(),
            is_local: false,
            uuid: None,
            total_bytes: 500_000,
            volume_name: "Counted".to_string(),
        });
        let coord = VolumeCoordinator::with_mount_lister(cache_dir.path().to_path_buf(), Arc::new(move || mounts.clone()));
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 1);

        assert_eq!(coord.rescan_volume(&disk_str), Ok(true));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 2);
        assert_eq!(coord.confirm_all_pending_volume_scans(), 0);
        assert_eq!(coord.scans_dispatched(), 2, "没有待确认卷时不派发扫描");
    }

    #[test]
    fn queued_attach_never_evicts_a_same_generation_prune_or_scan() {
        let queue = WorkerQueue::new();
        let snapshot = VolumeScopeSnapshot::from_config(&AppConfig::default(), Path::new("/tmp"), Path::new("/tmp"));
        let prune = |generation| {
            WorkerTask::Prune(PruneJob {
                volume_id: "v".to_string(),
                generation,
                configured_path: "/tmp".to_string(),
                active_configured_path: "/tmp".to_string(),
                target_snapshot: snapshot.clone(),
                clear_filter_widened: false,
                reattach_stream_after: true,
                cancel: Arc::new(AtomicBool::new(false)),
                store: IndexStore::new(),
            })
        };
        let kinds = |queue: &WorkerQueue| {
            queue
                .state
                .lock()
                .queue
                .iter()
                .map(|t| matches!(t, WorkerTask::Prune(_)))
                .collect::<Vec<_>>()
        };

        queue.enqueue(prune(2));
        queue.enqueue(attach_task("v", 2));
        assert_eq!(kinds(&queue), [true], "同代际的裁剪保留，完成后会按需重新挂接事件流");

        queue.enqueue(attach_task("v", 3));
        assert_eq!(kinds(&queue), [false], "更新代际的挂接照常替换旧任务");

        queue.enqueue(prune(3));
        assert_eq!(kinds(&queue), [true], "裁剪可以替换同代际的挂接");
    }

    #[test]
    fn reconcile_of_an_unchanged_dirty_volume_schedules_no_cache_write() {
        let now = Instant::now();
        let config = pure_disk_config();
        let slot = VolumeSlot { dirty_cache: true, cache_seq: 4, last_event_id: Some(7), ..pure_cached_disk_slot(&config) };
        let mut inner = pure_inner(config, vec![slot]);
        inner.manifest.upsert(inner.slots[0].to_record());
        let mounts = [base_mounts(), vec![pure_disk_mount()]].concat();

        for _ in 0..2 {
            let applied = pure_transition(&mut inner, SlotEvent::MountsRefreshed, &mounts, now);
            assert!(applied.effects.cache_saves.is_empty(), "实时流写入的脏分片交给定时落盘，对账不重写整片缓存");
        }
    }

    #[test]
    fn confirmation_flags_reach_the_manifest_even_while_the_cache_is_dirty() {
        let now = Instant::now();
        let config = pure_disk_config();
        let persisted = VolumeSlot { last_event_id: Some(10), entry_count: 1, ..pure_cached_disk_slot(&config) };
        let vid = persisted.volume_id.clone();
        let dirty = VolumeSlot {
            dirty_cache: true,
            cache_seq: 9,
            last_event_id: Some(55),
            entry_count: 3,
            ..persisted.clone()
        };
        let mut inner = pure_inner(config, vec![dirty]);
        inner.manifest.upsert(persisted.to_record());

        let effects = pure_complete(&mut inner, WorkerEvent::JournalInvalidated { volume_id: vid.clone(), generation: 1 }, now);
        let record = manifest_record_for(&inner, &vid).unwrap();
        assert_eq!(record.pending_confirm_reason, Some(VolumeConfirmReason::JournalInvalidated), "待确认原因立即落盘，不依赖缓存写盘成败");
        assert_eq!(record.last_event_id, Some(10), "与缓存内容绑定的检查点仍停在已落盘的位置");
        assert_eq!(record.entry_count, 1);
        assert!(effects.save_manifest);
    }

    // ---- 后台任务完成事件的纯转移 ----

    fn pure_save_finished(save: CacheSave, outcome: SaveOutcome) -> WorkerEvent {
        WorkerEvent::CacheSaveFinished(Box::new(CacheSaveFinished {
            volume_id: save.volume_id,
            generation: save.generation,
            applied_events: save.applied_events,
            cache_path: save.cache_path,
            outcome,
            then: save.then,
        }))
    }

    fn pure_complete(inner: &mut CoordinatorInner, event: WorkerEvent, now: Instant) -> TransitionEffects {
        on_completion(inner, event, Path::new(PURE_VOLUMES_DIR), now).effects
    }

    fn manifest_record_for<'a>(inner: &'a CoordinatorInner, volume_id: &str) -> Option<&'a VolumeRecord> {
        inner.manifest.records.iter().find(|r| r.volume_id == volume_id)
    }

    #[test]
    fn completion_manifest_never_runs_ahead_of_the_cache_on_disk() {
        let now = Instant::now();
        let config = pure_disk_config();
        for (outcome, expect_record) in [
            (SaveOutcome::Saved { cache_seq: 5 }, true),
            (SaveOutcome::AlreadySaved, true),
            (SaveOutcome::Failed, false),
            (SaveOutcome::Skipped, false),
        ] {
            let dirty = VolumeSlot {
                dirty_cache: true,
                cache_seq: 5,
                last_event_id: Some(42),
                ..pure_cached_disk_slot(&config)
            };
            let vid = dirty.volume_id.clone();
            let mut inner = pure_inner(config.clone(), vec![dirty]);

            // 即将卸载：脏分片先排队写缓存，manifest 在本次转移中保持不动
            let mut applied = pure_transition(&mut inner, SlotEvent::WillUnmount { mount_path: Path::new("/Volumes/Disk") }, &[], now);
            assert!(manifest_record_for(&inner, &vid).is_none(), "缓存未落盘前不写记录");
            assert!(!applied.effects.save_manifest);
            let save = applied.effects.cache_saves.pop().expect("脏分片排队写缓存");
            assert!(matches!(save.then, AfterSave::UpsertRecord { .. }));

            // 写盘结果交回：只有确实在盘上才推进记录
            let effects = pure_complete(&mut inner, pure_save_finished(save, outcome), now);
            assert_eq!(manifest_record_for(&inner, &vid).is_some(), expect_record);
            assert_eq!(effects.save_manifest, expect_record);
            if expect_record {
                assert_eq!(manifest_record_for(&inner, &vid).unwrap().last_event_id, Some(42));
            }
        }
    }

    #[test]
    fn completion_scan_goes_online_after_the_cache_save_and_records_only_when_saved() {
        let now = Instant::now();
        let config = pure_disk_config();
        for (outcome, expect_record) in [(SaveOutcome::Saved { cache_seq: 1 }, true), (SaveOutcome::Failed, false)] {
            let syncing = VolumeSlot {
                state: VolumeState::Syncing,
                has_cache: false,
                scope_snapshot: None,
                cache_seq: 0,
                ..pure_cached_disk_slot(&config)
            };
            let vid = syncing.volume_id.clone();
            let mut inner = pure_inner(config.clone(), vec![syncing]);
            let mut effects = TransitionEffects::default();
            prepare_slot_for_scan(&mut inner.slots[0], &config, VolumeScopeSnapshot::from_config(&config, Path::new("/Volumes/Disk"), Path::new("/Volumes/Disk")), now, &mut effects);
            let Some(WorkerTask::Scan(job)) = effects.tasks.pop() else { panic!("expected a scan task") };
            drop(effects);
            let compact = CompactIndex::from_entries(vec![
                make_entry("a.txt", "/Volumes/Disk/a.txt", false),
                make_entry("b.txt", "/Volumes/Disk/b.txt", false),
            ])
            .unwrap();

            let mut scanned = pure_complete(
                &mut inner,
                WorkerEvent::ScanSucceeded(Box::new(ScanSuccess { job, compact, scan_duration: Duration::from_secs(1), event_id: 9, journal_uuid: None })),
                now,
            );
            let slot = &inner.slots[0];
            assert_eq!(slot.state, VolumeState::Syncing, "缓存落盘前仍是扫描中");
            assert_eq!(slot.store.len(), 2, "新结果已在内存中可搜");
            assert!(manifest_record_for(&inner, &vid).is_none());
            let save = scanned.cache_saves.pop().expect("扫描结果排队写缓存");
            assert!(matches!(save.then, AfterSave::CommitScan(_)));

            let committed = pure_complete(&mut inner, pure_save_finished(save, outcome), now);
            assert_eq!(inner.slots[0].state, VolumeState::Online, "写盘成败都上线，失败的缓存留待定时落盘补写");
            assert_eq!(manifest_record_for(&inner, &vid).is_some(), expect_record);
            assert_eq!(task_kinds(&committed), ["attach"], "本地外置盘上线后挂接事件流");
            assert!(committed.notify.is_some());
        }
    }

    #[test]
    fn completion_events_from_an_older_generation_are_ignored() {
        let now = Instant::now();
        let config = pure_disk_config();
        let slot = VolumeSlot { generation: 3, ..pure_cached_disk_slot(&config) };
        let vid = slot.volume_id.clone();
        let stale_gen = 2;
        let events: Vec<(&str, WorkerEvent)> = vec![
            ("事件已写入", WorkerEvent::EventsApplied { volume_id: vid.clone(), generation: stale_gen, applied_id: 99, applied_events: 3, changed: false }),
            ("日志失效", WorkerEvent::JournalInvalidated { volume_id: vid.clone(), generation: stale_gen }),
            ("扫描断连", WorkerEvent::ScanDisconnected { volume_id: vid.clone(), generation: stale_gen }),
            ("扫描根不可用", WorkerEvent::ScanRootUnavailable { volume_id: vid.clone(), generation: stale_gen }),
            ("无实时流", WorkerEvent::StreamUnavailable { volume_id: vid.clone(), generation: stale_gen, journal_uuid: Some("X".into()), persist_manifest: true }),
        ];
        for (name, event) in events {
            let mut inner = pure_inner(config.clone(), vec![slot.clone()]);
            let effects = pure_complete(&mut inner, event, now);
            let after = &inner.slots[0];
            assert_eq!(after.state, VolumeState::Online, "{name}");
            assert_eq!(after.generation, 3, "{name}");
            assert!(!after.dirty_cache && after.last_event_id.is_none() && after.journal_uuid.is_none(), "{name}");
            assert!(effects.tasks.is_empty() && effects.cache_saves.is_empty() && !effects.save_manifest, "{name}");
            assert!(inner.manifest.records.is_empty(), "{name}");
        }
    }

    #[test]
    fn completion_journal_invalidation_stops_live_work_and_asks_for_confirmation() {
        let now = Instant::now();
        let config = pure_disk_config();
        let slot = VolumeSlot { attached_stream: Some(1), ..pure_cached_disk_slot(&config) };
        let vid = slot.volume_id.clone();
        let old_token = Arc::clone(&slot.cancel_token);
        let mut inner = pure_inner(config, vec![slot]);

        let effects = pure_complete(&mut inner, WorkerEvent::JournalInvalidated { volume_id: vid.clone(), generation: 1 }, now);
        let slot = &inner.slots[0];
        assert_eq!(slot.state, VolumeState::NeedsConfirmation);
        assert_eq!(slot.pending_confirm_reason, Some(VolumeConfirmReason::JournalInvalidated));
        assert_eq!(slot.generation, 2, "推进代际，在途工作的结果作废");
        assert!(slot.attached_stream.is_none());
        assert!(effects.cancelled.iter().any(|c| Arc::ptr_eq(&c.token, &old_token)), "旧令牌在锁外置位");
        assert!(effects.save_manifest && manifest_record_for(&inner, &vid).is_some(), "待确认原因持久化，重启后仍提示");
        assert!(effects.notify.is_some());
    }

    #[test]
    fn stream_availability_changes_notify_ui_only_on_actual_transition() {
        let now = Instant::now();
        let config = pure_disk_config();
        let slot = pure_cached_disk_slot(&config);
        let vid = slot.volume_id.clone();
        let snap = slot.scope_snapshot.clone().unwrap();
        let mut inner = pure_inner(config.clone(), vec![slot]);

        // 首次确认无事件日志：从「实时更新」切为无实时流，必须通知前端刷新快照
        let first_unavailable = pure_complete(
            &mut inner,
            WorkerEvent::StreamUnavailable {
                volume_id: vid.clone(),
                generation: 1,
                journal_uuid: None,
                persist_manifest: false,
            },
            now,
        );
        assert!(inner.slots[0].stream_unavailable);
        assert!(first_unavailable.notify.is_some());
        assert!(!matches!(inner.slots[0].update_mode(&config.index), VolumeUpdateMode::Live));

        // 同一状态重复上报时不重复通知
        let repeat_unavailable = pure_complete(
            &mut inner,
            WorkerEvent::StreamUnavailable {
                volume_id: vid.clone(),
                generation: 1,
                journal_uuid: None,
                persist_manifest: false,
            },
            now,
        );
        assert!(repeat_unavailable.notify.is_none());

        // 后续重新挂上实时事件流：从无实时流恢复为 Live，必须通知前端刷新
        let make_attach = |journal_uuid: &str| {
            WorkerEvent::StreamAttached(Box::new(StreamAttached {
                volume_id: vid.clone(),
                generation: 1,
                journal_uuid: Some(journal_uuid.to_string()),
                persist_manifest: true,
                target_snapshot: snap.clone(),
                handle: VolumeStreamHandle {
                    stream: Arc::new(Mutex::new(None)),
                    stop: Arc::new(AtomicBool::new(false)),
                    thread: None,
                },
            }))
        };
        let recovered = pure_complete(&mut inner, make_attach("J-1"), now);
        assert!(!inner.slots[0].stream_unavailable);
        assert!(recovered.notify.is_some());
        assert_eq!(inner.slots[0].update_mode(&config.index), VolumeUpdateMode::Live);

        // 本来就是 Live 时再次挂接不重复发状态变化通知
        let already_live = pure_complete(&mut inner, make_attach("J-1"), now);
        assert!(already_live.notify.is_none());
    }

    #[test]
    fn volume_swap_resets_stream_unavailable_for_incoming_disk() {
        let now = Instant::now();
        let config = pure_disk_config();
        let old_slot = VolumeSlot {
            stream_unavailable: true,
            ..pure_cached_disk_slot(&config)
        };
        let mut inner = pure_inner(config, vec![old_slot]);
        let mut other_disk = pure_disk_mount();
        other_disk.uuid = Some("OTHER-DISK-UUID".to_string());
        let mounts = [base_mounts(), vec![other_disk]].concat();

        pure_transition(&mut inner, SlotEvent::MountsRefreshed, &mounts, now);
        assert_eq!(inner.slots.len(), 1);
        assert!(!inner.slots[0].stream_unavailable, "同路径换入新盘后不得沿用旧盘的无日志标记");
    }

    #[test]
    fn commit_scan_marks_persistent_volume_without_journal_unavailable_immediately() {
        let now = Instant::now();
        let config = pure_disk_config();
        let snap = VolumeScopeSnapshot::from_config(&config, Path::new("/Volumes/Disk"), Path::new("/Volumes/Disk"));

        for (journal_uuid, expect_unavailable, expect_live) in [
            (None, true, false),
            (Some("J-APFS".to_string()), false, true),
        ] {
            let syncing = VolumeSlot {
                state: VolumeState::Syncing,
                has_cache: false,
                scope_snapshot: None,
                cache_seq: 1,
                stream_unavailable: journal_uuid.is_some(),
                ..pure_cached_disk_slot(&config)
            };
            let vid = syncing.volume_id.clone();
            let store = syncing.store.clone();
            let mut inner = pure_inner(config.clone(), vec![syncing]);
            let save = CacheSave {
                volume_id: vid.clone(),
                generation: 1,
                cache_path: PathBuf::from(PURE_VOLUMES_DIR).join(format!("{vid}.cache")),
                cache_seq: 1,
                applied_events: 0,
                checkpoint: None,
                store: store.clone(),
                then: AfterSave::CommitScan(Box::new(ScanCommit {
                    kind: VolumeKind::LocalExternal,
                    mount_root: PathBuf::from("/Volumes/Disk"),
                    subpath: String::new(),
                    fstype: "apfs".to_string(),
                    active_path: PathBuf::from("/Volumes/Disk"),
                    target_snapshot: snap.clone(),
                    journal_uuid: journal_uuid.clone(),
                    checkpoint: None,
                    store,
                })),
            };

            let committed = pure_complete(&mut inner, pure_save_finished(save, SaveOutcome::Saved { cache_seq: 1 }), now);
            assert_eq!(inner.slots[0].state, VolumeState::Online);
            assert_eq!(inner.slots[0].stream_unavailable, expect_unavailable);
            assert_eq!(matches!(inner.slots[0].update_mode(&config.index), VolumeUpdateMode::Live), expect_live);
            assert_eq!(task_kinds(&committed), ["attach"]);
            assert!(committed.notify.is_some());
        }
    }
}
