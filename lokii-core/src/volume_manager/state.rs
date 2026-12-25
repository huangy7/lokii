use super::*;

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
    pub network_live_watch_state: NetworkLiveWatchState,
    pub mount_url: Option<String>,
}

/// 网络卷实时事件监听在当前挂载会话内的状态：
/// `Disabled`（开关关闭、流不可用或卷未在线）、`Listening`（已挂接路径流等待通知）、`Active`（当前挂载会话已实际收到变更事件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkLiveWatchState {
    Disabled,
    Listening,
    Active,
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

pub(in crate::volume_manager) struct VolumeStreamHandle {
    pub(in crate::volume_manager) stream: Arc<Mutex<Option<fsevents::Stream>>>,
    pub(in crate::volume_manager) stop: Arc<AtomicBool>,
    pub(in crate::volume_manager) thread: Option<JoinHandle<()>>,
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

pub(in crate::volume_manager) fn str_paths_equal_ci(a: &str, b: &str) -> bool {
    paths_equal_ci(Path::new(a), Path::new(b))
}

#[derive(Clone)]
pub(in crate::volume_manager) struct CachePersistence {
    pub(in crate::volume_manager) applied_events: usize,
    pub(in crate::volume_manager) saved_events: usize,
    pub(in crate::volume_manager) last_save: Instant,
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
    pub(in crate::volume_manager) fn is_due(&self, now: Instant) -> bool {
        self.applied_events.saturating_sub(self.saved_events) >= PERSIST_EVENTS
            || now.duration_since(self.last_save) >= PERSIST_EVERY
    }
}

/// 可克隆：纯状态转移测试可以在转移前后各留一份快照比较
#[derive(Clone)]
pub(in crate::volume_manager) struct VolumeSlot {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) configured_path: String,
    /// Prefix reflected in `store`; retained across offline periods so alias searches
    /// and reverse mount rebases know the previous path prefix.
    pub(in crate::volume_manager) active_configured_path: String,
    pub(in crate::volume_manager) active_mount_root: Option<String>,
    pub(in crate::volume_manager) subpath: String,
    pub(in crate::volume_manager) display_name: String,
    pub(in crate::volume_manager) kind: VolumeKind,
    pub(in crate::volume_manager) fstype: String,
    pub(in crate::volume_manager) from_name: String,
    pub(in crate::volume_manager) mount_url: Option<String>,
    pub(in crate::volume_manager) identity: VolumeIdentity,
    pub(in crate::volume_manager) state: VolumeState,
    pub(in crate::volume_manager) entry_count: u64,
    pub(in crate::volume_manager) last_sync_at: Option<u64>,
    pub(in crate::volume_manager) last_event_id: Option<u64>,
    pub(in crate::volume_manager) journal_uuid: Option<String>,
    pub(in crate::volume_manager) scope_snapshot: Option<VolumeScopeSnapshot>,
    pub(in crate::volume_manager) dirty_upper_bound: bool,
    pub(in crate::volume_manager) pending_confirm_reason: Option<VolumeConfirmReason>,
    pub(in crate::volume_manager) in_flight_scan_snapshot: Option<VolumeScopeSnapshot>,
    pub(in crate::volume_manager) in_flight_prune_snapshot: Option<VolumeScopeSnapshot>,
    pub(in crate::volume_manager) stream_snapshot: Option<VolumeScopeSnapshot>,
    pub(in crate::volume_manager) scanned_count: Arc<AtomicU64>,
    pub(in crate::volume_manager) is_remounted: bool,
    pub(in crate::volume_manager) has_cache: bool,
    pub(in crate::volume_manager) dirty_cache: bool,
    pub(in crate::volume_manager) cache_seq: u64,
    pub(in crate::volume_manager) saved_cache_seq: u64,
    pub(in crate::volume_manager) cache_persistence: CachePersistence,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) cancel_token: Arc<AtomicBool>,
    pub(in crate::volume_manager) store: IndexStore,
    /// 实时事件流挂接时所在的代际；句柄本身存放在协调器的事件流表中，槽位因此可以克隆与比较
    pub(in crate::volume_manager) attached_stream: Option<u64>,
    /// 本地卷最近一次挂接事件流因缺少事件日志而失败：只能靠定时或手动重扫更新
    pub(in crate::volume_manager) stream_unavailable: bool,
    /// 当前挂载会话内，网络卷是否已实际通过实时事件流收到并处理过文件系统通知
    pub(in crate::volume_manager) network_live_events_observed: bool,
    pub(in crate::volume_manager) last_rescan_triggered: Option<Instant>,
    /// 最近一次扫描耗时，用于对慢速网络卷做周期重扫自适应冷却，防止扫完立刻再扫
    pub(in crate::volume_manager) last_scan_duration: Option<Duration>,
    /// 扫描中遇到临时断连转离线后的下次自动重连探测时刻，防止假离线永久卡死又避免死卷高频重试
    pub(in crate::volume_manager) next_reconnect_retry: Option<Instant>,
    pub(in crate::volume_manager) unmounting_until: Option<Instant>,
    pub(in crate::volume_manager) skip_missing_rescan: bool,
}

impl VolumeSlot {
    /// 新认领的槽位一律从离线开始：尚未核实挂载、无在途工作、无事件流，由本轮对账决定后续状态。
    /// 分片条目数随传入的分片取得（预加载缓存后即为缓存条目数）。
    pub(in crate::volume_manager) fn offline(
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
            mount_url: None,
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
            network_live_events_observed: false,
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
    pub(in crate::volume_manager) fn for_test(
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
    pub(in crate::volume_manager) fn to_record(&self) -> VolumeRecord {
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
            mount_url: self.mount_url.clone(),
            dirty_filter: false,
            filter_fingerprint: None,
        }
    }

    /// 卷当前配置是否允许挂接实时事件流：本地外置卷始终支持，网络卷跟随 `network_live_watch` 开关。
    pub(in crate::volume_manager) fn supports_live_stream(
        &self,
        index: &crate::config::IndexConfig,
    ) -> bool {
        match self.kind {
            VolumeKind::LocalExternal => true,
            VolumeKind::Network => index.network_live_watch,
        }
    }

    /// 计算网络卷当前实时监听状态的公开快照。
    pub(in crate::volume_manager) fn network_live_watch_state(
        &self,
        index: &crate::config::IndexConfig,
    ) -> NetworkLiveWatchState {
        if self.kind != VolumeKind::Network
            || !index.network_live_watch
            || self.stream_unavailable
            || !self.live_stream_allowed()
        {
            return NetworkLiveWatchState::Disabled;
        }
        if self.network_live_events_observed {
            NetworkLiveWatchState::Active
        } else {
            NetworkLiveWatchState::Listening
        }
    }

    /// 卷是否只能靠重扫保持最新（网络共享，或挂不上事件流的本地卷）
    pub(in crate::volume_manager) fn needs_rescan_for_updates(&self) -> bool {
        self.kind == VolumeKind::Network || self.stream_unavailable
    }

    pub(in crate::volume_manager) fn update_mode(&self, index: &crate::config::IndexConfig) -> VolumeUpdateMode {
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

    pub(in crate::volume_manager) fn status_info(&self, index: &crate::config::IndexConfig) -> VolumeStatusInfo {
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
            network_live_watch_state: self.network_live_watch_state(index),
            mount_url: self.mount_url.clone(),
        }
    }

    pub(in crate::volume_manager) fn checkpoint(&self) -> Option<cache::Checkpoint> {
        self.last_event_id.map(|event_id| cache::Checkpoint {
            event_id,
            fingerprint: self
                .scope_snapshot
                .as_ref()
                .map_or(0, VolumeScopeSnapshot::fingerprint_fnv1a),
        })
    }

    pub(in crate::volume_manager) fn cache_save(&self, volumes_dir: &Path) -> CacheSave {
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

    pub(in crate::volume_manager) fn matches_path_or_id(&self, path_or_id: &str) -> bool {
        self.volume_id == path_or_id
            || str_paths_equal_ci(&self.configured_path, path_or_id)
            || str_paths_equal_ci(&self.active_configured_path, path_or_id)
    }

    pub(in crate::volume_manager) fn matches_mount_path(&self, mount_path: &Path) -> bool {
        if let Some(mr) = self.active_mount_root.as_deref() {
            path_starts_with_ci(Path::new(mr), mount_path)
                || path_starts_with_ci(Path::new(&self.active_configured_path), mount_path)
        } else {
            path_starts_with_ci(Path::new(&self.active_configured_path), mount_path)
                || path_starts_with_ci(Path::new(&self.configured_path), mount_path)
        }
    }

    pub(in crate::volume_manager) fn live_stream_allowed(&self) -> bool {
        self.state == VolumeState::Online
            || (self.state == VolumeState::NeedsConfirmation
                && self
                    .pending_confirm_reason
                    .is_some_and(VolumeConfirmReason::allows_live_stream))
    }
}

pub(in crate::volume_manager) struct CoordinatorInner {
    pub(in crate::volume_manager) config: AppConfig,
    pub(in crate::volume_manager) manifest: VolumeManifest,
    pub(in crate::volume_manager) slots: Vec<VolumeSlot>,
    /// 各卷实时事件流句柄（按卷 ID）。句柄析构会 join 线程，必须在锁外释放，故与槽位决策数据分开存放
    pub(in crate::volume_manager) streams: HashMap<String, AttachedStream>,
    pub(in crate::volume_manager) on_status_change: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 测试观测：执行器统计实际派发的扫描与推进了范围快照的裁剪，决策代码本身不记账
    #[cfg(test)]
    pub(in crate::volume_manager) activity: TestActivity,
}

#[cfg(test)]
#[derive(Default)]
pub(in crate::volume_manager) struct TestActivity {
    pub(in crate::volume_manager) scans_dispatched: usize,
    pub(in crate::volume_manager) prunes_committed: usize,
}

pub(in crate::volume_manager) struct ScanJob {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) kind: VolumeKind,
    pub(in crate::volume_manager) fstype: String,
    pub(in crate::volume_manager) mount_root: PathBuf,
    pub(in crate::volume_manager) subpath: String,
    pub(in crate::volume_manager) root: PathBuf,
    pub(in crate::volume_manager) target_snapshot: VolumeScopeSnapshot,
    /// 网络卷或用户指定串行扫描的路径：无论设备类型都按单线程扫描
    pub(in crate::volume_manager) serial_scan_required: bool,
    /// 设备节点名；是否机械硬盘需查询 IOKit，留到 worker 线程中判定，不在协调器锁内阻塞
    pub(in crate::volume_manager) device_name: String,
    /// 网络卷扫描期间同步开启的 FSEvents 监听与脏目录捕获窗口，供扫描提交后无缝交接给实时流
    pub(in crate::volume_manager) network_live_watch: bool,
    pub(in crate::volume_manager) scanned_count: Arc<AtomicU64>,
    pub(in crate::volume_manager) cancel: Arc<AtomicBool>,
}

/// 网络卷全量扫描窗口期间预先开启的路径事件流与已捕获的脏目录队列。
pub(in crate::volume_manager) struct NetworkScanCapture {
    pub(in crate::volume_manager) stream: fsevents::Stream,
    pub(in crate::volume_manager) rx: mpsc::Receiver<Vec<fsevents::Event>>,
    pub(in crate::volume_manager) dirty_dirs: Vec<PathBuf>,
    pub(in crate::volume_manager) overflowed: bool,
}

impl ScanJob {
    /// 机械硬盘并发随机读会严重寻道抖动，与网络卷一样改为串行扫描
    pub(in crate::volume_manager) fn uses_serial_scan(&self) -> bool {
        self.serial_scan_required || is_rotational_device(&self.device_name)
    }
}

pub(in crate::volume_manager) struct AttachStreamJob {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) kind: VolumeKind,
    pub(in crate::volume_manager) mount_root: PathBuf,
    pub(in crate::volume_manager) subpath: String,
    pub(in crate::volume_manager) fstype: String,
    pub(in crate::volume_manager) active_path: PathBuf,
    pub(in crate::volume_manager) since_event_id: Option<u64>,
    pub(in crate::volume_manager) stored_journal_uuid: Option<String>,
    pub(in crate::volume_manager) require_journal_verify: bool,
    pub(in crate::volume_manager) target_snapshot: VolumeScopeSnapshot,
    pub(in crate::volume_manager) cancel: Arc<AtomicBool>,
    pub(in crate::volume_manager) store: IndexStore,
    pub(in crate::volume_manager) network_capture: Option<NetworkScanCapture>,
}


pub(in crate::volume_manager) struct CacheSave {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) cache_seq: u64,
    pub(in crate::volume_manager) applied_events: usize,
    pub(in crate::volume_manager) cache_path: PathBuf,
    pub(in crate::volume_manager) store: IndexStore,
    pub(in crate::volume_manager) checkpoint: Option<cache::Checkpoint>,
    pub(in crate::volume_manager) then: AfterSave,
}

pub(in crate::volume_manager) struct ShardSnapshot {
    pub(in crate::volume_manager) store: IndexStore,
    pub(in crate::volume_manager) configured_path: String,
    pub(in crate::volume_manager) active_configured_path: String,
    pub(in crate::volume_manager) display_name: String,
    pub(in crate::volume_manager) is_offline: bool,
}

pub(in crate::volume_manager) struct PruneJob {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) configured_path: String,
    pub(in crate::volume_manager) active_configured_path: String,
    pub(in crate::volume_manager) target_snapshot: VolumeScopeSnapshot,
    pub(in crate::volume_manager) clear_filter_widened: bool,
    pub(in crate::volume_manager) reattach_stream_after: bool,
    pub(in crate::volume_manager) cancel: Arc<AtomicBool>,
    pub(in crate::volume_manager) store: IndexStore,
}

pub(in crate::volume_manager) struct AttachedStream {
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) handle: VolumeStreamHandle,
}

/// 停止某卷在指定代际挂接的事件流；若期间已换上更新代际的流则不受影响
pub(in crate::volume_manager) struct StreamStop {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
}

impl CoordinatorInner {
    /// 摘下与停止请求代际一致的事件流句柄，交由调用方在锁外释放
    pub(in crate::volume_manager) fn detach_streams(&mut self, stops: Vec<StreamStop>) -> Vec<VolumeStreamHandle> {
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

    pub(in crate::volume_manager) fn drain_streams(&mut self) -> Vec<VolumeStreamHandle> {
        self.streams.drain().map(|(_, attached)| attached.handle).collect()
    }
}

/// 决策中停止槽位的实时事件流：只记录停止请求，句柄在执行副作用时于锁外释放
pub(in crate::volume_manager) fn stop_attached_stream(slot: &mut VolumeSlot, effects: &mut TransitionEffects) {
    if let Some(generation) = slot.attached_stream.take() {
        effects.streams_to_stop.push(StreamStop {
            volume_id: slot.volume_id.clone(),
            generation,
        });
    }
}

/// 被取消的在途工作：旧取消令牌在锁外统一置位。
/// 延后置位是安全的：所有提交点都在锁内复核代际，代际已推进的旧 worker 结果一律丢弃。
pub(in crate::volume_manager) struct CancelledWork {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) token: Arc<AtomicBool>,
}

