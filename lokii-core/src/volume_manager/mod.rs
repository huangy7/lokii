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


mod completion;
mod effects;
mod network_stream;
mod reconcile;
mod state;
mod stream;
mod transition;
mod worker;

#[cfg(test)]
mod tests;

pub use state::{
    ManualUpdateReason, NetworkLiveWatchState, VolumeState, VolumeStatusInfo, VolumeUpdateMode,
};
use completion::*;
use effects::*;
use network_stream::*;
use reconcile::*;
use state::*;
use stream::*;
use transition::*;
use worker::*;

/// Target shard routing scope for multi-index search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShardScope<'a> {
    All,
    LocalOnly,
    VolumeId(&'a str),
}

fn snapshot_slot(slot: &VolumeSlot) -> ShardSnapshot {
    ShardSnapshot {
        store: slot.store.clone(),
        configured_path: slot.configured_path.clone(),
        active_configured_path: slot.active_configured_path.clone(),
        display_name: slot.display_name.clone(),
        // NeedsConfirmation 保持旧缓存在线可搜（is_offline = false）
        is_offline: matches!(slot.state, VolumeState::Offline | VolumeState::Missing),
    }
}

/// 生产环境已有 NSWorkspace 实时挂载/卸载通知，监控线程仅作兜底与网络卷周期重扫触发；
/// 单测保持 3 秒周期避免拉长异步等待测试耗时。
#[cfg(not(test))]
pub(in crate::volume_manager) const MONITOR_POLL_INTERVAL: Duration = Duration::from_secs(10);
#[cfg(test)]
pub(in crate::volume_manager) const MONITOR_POLL_INTERVAL: Duration = Duration::from_secs(3);
pub(in crate::volume_manager) const UNMOUNT_GRACE_PERIOD: Duration = Duration::from_secs(15);
/// shortcut: 固定 4 个卷任务 worker；每个卡死的卷各占住一个，其余卷继续，卷更多且多个同时卡死时仍会排队，按实测再调。
pub(in crate::volume_manager) const WORKER_THREADS: usize = 4;
pub(in crate::volume_manager) const VOLUME_GAP_QUIET: Duration = Duration::from_secs(2);
pub(in crate::volume_manager) const SCAN_PROGRESS_NOTIFY_INTERVAL: Duration = Duration::from_millis(150);

pub(in crate::volume_manager) type JournalUuidProvider = Arc<dyn Fn(&Path) -> Option<String> + Send + Sync>;

/// 供大文件分析等工具模块按分片安全读取内存索引的只读快照。
#[derive(Clone)]
pub struct VolumeShardSnapshot {
    pub store: IndexStore,
    pub volume_id: String,
    pub display_name: String,
    pub configured_path: String,
    pub active_configured_path: String,
    pub is_offline: bool,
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
            let fast_mount_lister = Arc::clone(&self.fast_mount_lister);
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
                        fast_mount_lister,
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
        self.search_scoped(primary, request, include_offline, ShardScope::All)
    }

    /// 按指定分片作用域检索主索引与卷分片：
    /// - `All`：检索主索引与全部卷分片，遵守 `include_offline`；
    /// - `LocalOnly`：仅检索主索引，跳过卷锁与外置/网络分片；
    /// - `VolumeId(id)`：定向检索单个目标分片，显式选中离线卷时仍允许查询其保留缓存；
    ///   若目标卷不存在则以空切片执行计划构建，以保持一致的正则错误与模式裁决。
    pub fn search_scoped(
        &self,
        primary: &IndexStore,
        request: &search::SearchRequest<'_>,
        include_offline: bool,
        scope: ShardScope<'_>,
    ) -> search::SearchOutcome<MultiSearchResult> {
        match scope {
            ShardScope::LocalOnly => {
                let primary_guard = primary.read();
                let single = [SearchShard {
                    index: &primary_guard,
                    configured_path: None,
                    active_path: None,
                    volume_name: None,
                    is_offline: false,
                }];
                search::search_shards(&single, request, false)
            }
            ShardScope::VolumeId(volume_id) => {
                let snapshot = {
                    let inner = self.inner.read();
                    inner
                        .slots
                        .iter()
                        .find(|slot| slot.volume_id == volume_id)
                        .map(snapshot_slot)
                };
                let Some(snap) = snapshot else {
                    return search::search_shards(&[], request, true);
                };
                let guard = snap.store.read();
                let single = [SearchShard {
                    index: &guard,
                    configured_path: Some(snap.configured_path.as_str()),
                    active_path: Some(snap.active_configured_path.as_str()),
                    volume_name: Some(snap.display_name.as_str()),
                    is_offline: snap.is_offline,
                }];
                search::search_shards(&single, request, true)
            }
            ShardScope::All => {
                // 在短读锁下复制分片句柄与元数据后立即释放协调器锁，避免检索阻塞挂载事件处理。
                let snapshots: Vec<ShardSnapshot> = {
                    let inner = self.inner.read();
                    inner.slots.iter().map(snapshot_slot).collect()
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
        }
    }

    /// 短读锁复制各卷分片的 `IndexStore` 引用与元数据后立即释放锁，不阻塞事件流或检索热路径。
    pub fn volume_shard_snapshots(&self) -> Vec<VolumeShardSnapshot> {
        let inner = self.inner.read();
        inner
            .slots
            .iter()
            .map(|slot| VolumeShardSnapshot {
                store: slot.store.clone(),
                volume_id: slot.volume_id.clone(),
                display_name: slot.display_name.clone(),
                configured_path: slot.configured_path.clone(),
                active_configured_path: slot.active_configured_path.clone(),
                // NeedsConfirmation 保持旧缓存在线可读（is_offline = false），仅离线或缺失卷视为不可达。
                is_offline: matches!(slot.state, VolumeState::Offline | VolumeState::Missing),
            })
            .collect()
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

    pub fn notify_system_did_wake(&self) {
        self.handle_event(SlotEvent::SystemDidWake);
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


/// 定时落盘：实时流写入后到期的脏分片写入缓存，manifest 记录随缓存落盘推进
pub(in crate::volume_manager) fn persist_dirty_caches(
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

pub(in crate::volume_manager) fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

