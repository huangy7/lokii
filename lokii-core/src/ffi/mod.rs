use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::cache;
use crate::config::{self, AppConfig, ConfigStore};
use crate::indexer::IndexStore;
use crate::metrics::WatcherMetrics;
use crate::permissions;
use crate::primary_index;
use crate::scope_diff::{
    diff_primary_scope_lexical, PrimaryScopeAction, PrimaryScopeSnapshot, VolumeConfirmReason,
};
use crate::search::{self, MultiSearchResult, SearchMode};
use crate::startup;
use crate::volume_manager::{VolumeCoordinator, VolumeState, VolumeStatusInfo};
use crate::volumes::VolumeKind;
use crate::watcher;


mod config_bridge;
mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod volume_e2e;

pub use types::*;
use types::convert_multi_results;

/// RAII progress polling guard that emits live scan counts every 50ms and cleanly
/// joins its background thread when the scan completes or unwinds.
struct ProgressPoller {
    done: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ProgressPoller {
    fn start(
        phase: &'static str,
        progress: Arc<AtomicUsize>,
        event_handler: Arc<dyn EventHandler>,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let poll_done = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            while !poll_done.load(Ordering::Relaxed) {
                let count = progress.load(Ordering::Relaxed);
                event_handler.on_index_progress(phase.to_string(), count as u64);
                std::thread::park_timeout(std::time::Duration::from_millis(50));
            }
        });
        Self {
            done,
            handle: Some(handle),
        }
    }

    fn finish(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

impl Drop for ProgressPoller {
    fn drop(&mut self) {
        self.finish();
    }
}

// ── LokiiCore Object ───────────────────────────────────────────────────

type ActiveDuplicateScanSlot = Arc<Mutex<Option<(u64, Arc<AtomicBool>)>>>;

/// Main entry point for the Lokii Rust core, exposed to Swift via UniFFI.
#[derive(uniffi::Object)]
pub struct LokiiCore {
    store: IndexStore,
    config_store: ConfigStore,
    volumes: Arc<VolumeCoordinator>,
    cache_dir: PathBuf,
    /// Where the index service picks up once started: set by initialization.
    resume: Mutex<Option<watcher::Resume>>,
    /// The running index service, once `start_watcher` has been called.
    watcher: Mutex<Option<watcher::WatcherHandle>>,
    /// The running config file watcher, once `start_config_watcher` has been called.
    config_watcher: Mutex<Option<config::ConfigWatcherHandle>>,
    /// Prevents concurrent full scans (rebuild vs the service's reconciliation).
    scan_lock: Arc<Mutex<()>>,
    /// Serializes `update_config_from_json` read-merge-persist-rollback transactions.
    config_update_lock: Mutex<()>,
    /// Watcher diagnostics metrics.
    metrics: Arc<WatcherMetrics>,
    /// True once initial startup has completed and `on_index_ready` has been emitted.
    initialized: Arc<AtomicBool>,
    /// 启动读取 `config.toml` 时捕获的解析/读取错误，待 `initialize` 拿到 `EventHandler` 后上报。
    startup_config_error: Mutex<Option<String>>,
    /// Monotonic task id generator for duplicate file scans.
    next_duplicate_task_id: AtomicU64,
    /// Tracks the single active duplicate scan task so preemption, cancellation, and Drop
    /// can signal cancellation without retaining a reference to `LokiiCore`.
    active_duplicate_scan: ActiveDuplicateScanSlot,
}

impl Drop for LokiiCore {
    fn drop(&mut self) {
        let guard = self
            .active_duplicate_scan
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((_, cancel)) = guard.as_ref() {
            cancel.store(true, Ordering::Release);
        }
    }
}

#[uniffi::export]
impl LokiiCore {
    /// Create a new LokiiCore instance. Loads config from disk.
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        let (config, config_error) = config::load_or_create_config();
        if let Some(ref error) = config_error {
            eprintln!("[Lokii] {error}");
        }
        let cache_dir = AppConfig::config_dir();
        cache::cleanup_stale_temp_files(&cache_dir);
        cache::cleanup_stale_temp_files(&cache_dir.join("volumes"));
        let config_store = ConfigStore::new(config);
        let store = IndexStore::new();
        let volumes = Arc::new(VolumeCoordinator::new(cache_dir.clone()));
        Arc::new(Self {
            store,
            config_store,
            volumes,
            cache_dir,
            resume: Mutex::new(None),
            watcher: Mutex::new(None),
            config_watcher: Mutex::new(None),
            scan_lock: Arc::new(Mutex::new(())),
            config_update_lock: Mutex::new(()),
            metrics: Arc::new(WatcherMetrics::new()),
            initialized: Arc::new(AtomicBool::new(false)),
            startup_config_error: Mutex::new(config_error),
            next_duplicate_task_id: AtomicU64::new(1),
            active_duplicate_scan: Arc::new(Mutex::new(None)),
        })
    }

    /// Peek whether startup needs a cold scan (true when neither primary cache nor
    /// any configured volume cache exists on disk). Uses zero blocking stat calls on volumes.
    pub fn peek_startup_is_cold_start(&self) -> bool {
        let config = self.config_store.read().clone();
        !self.volumes.peek_has_any_cache(&config)
    }

    /// Initialize the file index (hot start from cache or cold start via scan) and
    /// reconcile configured mounted volume slots.
    /// This is blocking — call from a background thread on the Swift side.
    pub fn initialize(&self, event_handler: Arc<dyn EventHandler>) -> FfiStartupMode {
        self.initialized.store(false, Ordering::SeqCst);
        if let Some(err) = self
            .startup_config_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            event_handler.on_watcher_error(err);
        }
        let config = self.config_store.read().clone();
        let cache_file = primary_index::cache_file(&self.cache_dir);
        let volumes_dir = primary_index::volumes_dir(&self.cache_dir);
        let (primary_roots, excluded_mount_roots) =
            watcher::primary_scope_inputs(&config, &volumes_dir);

        let progress = Arc::new(AtomicUsize::new(0));
        let poller = (!primary_roots.is_empty() && !cache_file.exists()).then(|| {
            ProgressPoller::start(
                "scanning",
                Arc::clone(&progress),
                Arc::clone(&event_handler),
            )
        });

        let mut on_progress = |phase: &str, count: u64| {
            event_handler.on_index_progress(phase.to_string(), count);
        };

        let (mode, cold_checkpoint) = match startup::initialize_primary_index_deferred_persist(
            &self.store,
            &config,
            &primary_roots,
            &excluded_mount_roots,
            progress,
            &mut on_progress,
            &cache_file,
        ) {
            Ok(res) => res,
            Err(startup::InitError::Index(error)) => (startup::StartupMode::Failed(error), None),
            Err(startup::InitError::Io(message)) => {
                drop(poller);
                return FfiStartupMode::Failed {
                    message: format!("Index initialization failed: {message}"),
                };
            }
        };
        drop(poller);

        self.finish_initialization(mode, cold_checkpoint, event_handler)
    }
}

impl LokiiCore {
    #[cfg(test)]
    fn for_test(
        cache_dir: PathBuf,
        config: AppConfig,
        mount_lister: Arc<dyn Fn() -> Vec<crate::volumes::MountedFsInfo> + Send + Sync>,
    ) -> Self {
        Self {
            store: IndexStore::new(),
            config_store: ConfigStore::new(config),
            volumes: Arc::new(VolumeCoordinator::with_mount_lister(
                cache_dir.clone(),
                mount_lister,
            )),
            cache_dir,
            resume: Mutex::new(None),
            watcher: Mutex::new(None),
            config_watcher: Mutex::new(None),
            scan_lock: Arc::new(Mutex::new(())),
            config_update_lock: Mutex::new(()),
            metrics: Arc::new(WatcherMetrics::new()),
            initialized: Arc::new(AtomicBool::new(false)),
            startup_config_error: Mutex::new(None),
            next_duplicate_task_id: AtomicU64::new(1),
            active_duplicate_scan: Arc::new(Mutex::new(None)),
        }
    }

    fn make_status_callback(
        &self,
        event_handler: Arc<dyn EventHandler>,
        status_notified: Option<Arc<AtomicBool>>,
    ) -> Arc<dyn Fn() + Send + Sync> {
        // Capture Weak<VolumeCoordinator> so storing this callback inside VolumeCoordinator
        // cannot form a retain cycle that keeps threads alive after LokiiCore drops.
        let weak_volumes = Arc::downgrade(&self.volumes);
        let store = self.store.clone();
        let initialized = Arc::clone(&self.initialized);
        Arc::new(move || {
            let total_if_initialized = {
                let Some(volumes) = weak_volumes.upgrade() else {
                    return;
                };
                if initialized.load(Ordering::SeqCst) {
                    Some(volumes.total_entry_count(&store))
                } else {
                    None
                }
            };
            // 先释放强引用 Arc<VolumeCoordinator> 再进入跨 FFI 回调，避免外层析构竞态时在后台线程自 join 死锁
            if let Some(ref flag) = status_notified {
                flag.store(true, Ordering::Release);
            }
            event_handler.on_volume_statuses_changed();
            if let Some(total) = total_if_initialized {
                event_handler.on_index_updated(total);
            }
        })
    }

    fn finish_initialization(
        &self,
        mode: startup::StartupMode,
        cold_persist: Option<(cache::Checkpoint, crate::scope_diff::PrimaryScopeSnapshot)>,
        event_handler: Arc<dyn EventHandler>,
    ) -> FfiStartupMode {
        if let startup::StartupMode::Failed(error) = mode {
            return FfiStartupMode::Failed {
                message: format!("Index initialization failed: {error}"),
            };
        }

        let config = self.config_store.read().clone();
        let status_notified = Arc::new(AtomicBool::new(false));
        let status_cb =
            self.make_status_callback(Arc::clone(&event_handler), Some(Arc::clone(&status_notified)));
        self.volumes.initialize(&config, status_cb);

        if !self.volumes.statuses().is_empty() && !status_notified.load(Ordering::Acquire) {
            event_handler.on_volume_statuses_changed();
        }

        // Publish initialization completion before reading total_entry_count so concurrent
        // volume scans never miss delivering on_index_updated after on_index_ready.
        self.initialized.store(true, Ordering::SeqCst);
        let total = self.volumes.total_entry_count(&self.store);
        event_handler.on_index_ready(total);

        // 在首屏解锁后于后台统一预热主索引与全部已加载卷分片的查询侧结构（CSR/签名/排序表），
        // 快照卷分片 IndexStore 避免后台线程持有 Arc<VolumeCoordinator> 干扰析构。
        let warm_store = self.store.clone();
        let warm_volume_stores = self.volumes.loaded_stores();
        std::thread::spawn(move || {
            warm_store.warm_query_index();
            for volume_store in warm_volume_stores {
                volume_store.warm_query_index();
            }
        });

        // Hand off the replay checkpoint and structural scope snapshot to the primary watcher service.
        let cold_snapshot = cold_persist.as_ref().map(|(_, snap)| snap.clone());
        *self.resume.lock().unwrap_or_else(|e| e.into_inner()) = Some(match &mode {
            startup::StartupMode::HotStart {
                checkpoint: Some(checkpoint),
                saved_snapshot,
                upgrade_rescans,
                needs_v6_persist,
                ..
            } => watcher::Resume::with_snapshot(
                checkpoint.event_id,
                saved_snapshot.clone(),
                upgrade_rescans.clone(),
                *needs_v6_persist,
            ),
            startup::StartupMode::HotStart { .. } => watcher::Resume::Verify,
            startup::StartupMode::ColdStart { event_id, .. } => watcher::Resume::with_snapshot(
                *event_id,
                cold_snapshot,
                Vec::new(),
                false,
            ),
            startup::StartupMode::Failed(_) => unreachable!("failed startup returned before ready"),
        });

        // 冷启动已在上面发布索引并派发 on_index_ready 解锁 UI，此刻在短读锁内编码并无锁原子落盘 v6 缓存，
        // 既不阻塞首屏搜索交互，又保证 initialize() 返回时缓存文件已原子就绪。
        if let Some((checkpoint, snapshot)) = cold_persist {
            let encoded = {
                let guard = self.store.read();
                cache::encode_compact(&guard)
            };
            primary_index::persist(
                &encoded,
                checkpoint,
                &snapshot,
                &primary_index::cache_file(&self.cache_dir),
            );
        }

        match mode {
            startup::StartupMode::HotStart { .. } => FfiStartupMode::HotStart {
                cached_count: total,
            },
            startup::StartupMode::ColdStart { .. } => FfiStartupMode::ColdStart {
                scanned_count: total,
            },
            startup::StartupMode::Failed(_) => unreachable!("failed startup returned before ready"),
        }
    }

    /// Guard file/Finder actions against offline or unmounted volume paths so we never
    /// wake Finder or stall on a disconnected share.
    fn ensure_path_accessible(&self, path: &str) -> Result<(), FfiError> {
        self.volumes
            .ensure_path_accessible(path)
            .map_err(|message| FfiError::IoError { message })
    }

    fn run_open_command(&self, args: &[&str], target_path: &str) -> Result<bool, FfiError> {
        self.ensure_path_accessible(target_path)?;
        std::process::Command::new("open")
            .args(args)
            .status()
            .map(|s| s.success())
            .map_err(|e| FfiError::IoError {
                message: format!("Failed to invoke open for '{target_path}': {e}"),
            })
    }
    fn rebuild_index_impl(
        &self,
        event_handler: Arc<dyn EventHandler>,
        also_rescan_volumes: bool,
    ) -> bool {
        let guard = match self.scan_lock.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::WouldBlock) => {
                return false;
            }
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        };

        let config = self.config_store.read().clone();
        if also_rescan_volumes {
            self.volumes.on_config_updated(&config);
            for status in self.volumes.statuses() {
                if !matches!(status.state, VolumeState::Syncing) {
                    let _ = self.volumes.rescan_volume(&status.volume_id);
                }
            }
        }

        let volumes_dir = primary_index::volumes_dir(&self.cache_dir);
        let (primary_roots, excluded_mount_roots) =
            watcher::primary_scope_inputs(&config, &volumes_dir);
        let has_fda = permissions::has_full_disk_access();

        let progress = Arc::new(AtomicUsize::new(0));
        let poller = ProgressPoller::start(
            "rebuilding",
            Arc::clone(&progress),
            Arc::clone(&event_handler),
        );
        let scan_res = primary_index::scan_config(
            &config,
            &primary_roots,
            &excluded_mount_roots,
            has_fda,
            progress,
        );
        drop(poller);

        let primary_index::PrimaryScan {
            index: fresh,
            checkpoint,
            snapshot,
        } = match scan_res {
            Ok(scanned) => scanned,
            Err(error) => {
                event_handler.on_watcher_error(format!("Index rebuild failed: {error}"));
                return false;
            }
        };

        // 先在锁外对新索引完成内存编码，随后立即发布新索引并通知 UI 就绪，最后在完全无锁状态下写盘与 sync_data()。
        // 写出的是「扫描结果 + 扫描前检查点 + 扫描所依据的快照」这一自洽三元组，
        // 即使随后服务线程已因配置变更裁剪了内存索引，下次启动也会按快照差异与事件重放收敛。
        let encoded = cache::encode_compact(&fresh);

        let watcher = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let unswapped = match watcher {
            Some(watcher) => watcher.replace(fresh, checkpoint, snapshot.clone()).err(),
            None => Some(fresh),
        };
        if let Some(fresh) = unswapped {
            *self.watcher.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.store.replace_compact(fresh);
            let warm_store = self.store.clone();
            std::thread::spawn(move || warm_store.warm_query_index());
        }

        drop(guard);
        event_handler.on_index_ready(self.volumes.total_entry_count(&self.store));
        primary_index::persist(
            &encoded,
            checkpoint,
            &snapshot,
            &primary_index::cache_file(&self.cache_dir),
        );
        true
    }

    fn build_primary_snapshot_fast(&self, cfg: &AppConfig, has_fda: bool) -> PrimaryScopeSnapshot {
        let manifest = self.volumes.manifest_snapshot();
        let fast_mounts = self.volumes.mounted_volumes_fast();
        let (primary_roots, excluded_mount_roots) =
            watcher::primary_scope_inputs_with(cfg, &manifest, &fast_mounts);
        PrimaryScopeSnapshot::from_inputs(cfg, &primary_roots, &excluded_mount_roots, has_fda)
    }
}

#[uniffi::export]
impl LokiiCore {
    /// Start the primary file system watcher and the mounted volume monitor.
    /// Non-blocking (spawns background threads internally).
    pub fn start_watcher(&self, event_handler: Arc<dyn EventHandler>) {
        let resume = self
            .resume
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_else(watcher::Resume::now);
        let batch_handler = Arc::clone(&event_handler);
        let weak_volumes_for_batch = Arc::downgrade(&self.volumes);
        let store_for_batch = self.store.clone();
        let weak_volumes_for_cfg = Arc::downgrade(&self.volumes);
        let cache_file_for_persist = primary_index::cache_file(&self.cache_dir);

        let reconcile_progress_handler = Arc::clone(&event_handler);
        let reconcile_ready_handler = Arc::clone(&event_handler);
        let reconcile_error_handler = Arc::clone(&event_handler);
        let scope_applied_handler = Arc::clone(&event_handler);
        let weak_volumes_for_ready = Arc::downgrade(&self.volumes);
        let store_for_ready = self.store.clone();
        let options = watcher::WatcherOptions {
            cache_dir: self.cache_dir.clone(),
            on_config_updated: Some(Arc::new(move |new_config| {
                if let Some(volumes) = weak_volumes_for_cfg.upgrade() {
                    volumes.on_config_updated(new_config);
                }
            })),
            on_reconcile_progress: Some(Arc::new(move |phase, count| {
                reconcile_progress_handler.on_index_progress(phase.to_string(), count);
            })),
            on_reconcile_ready: Some(Arc::new(move || {
                let total = weak_volumes_for_ready
                    .upgrade()
                    .map(|v| v.total_entry_count(&store_for_ready))
                    .unwrap_or_else(|| store_for_ready.len() as u64);
                reconcile_ready_handler.on_index_ready(total);
            })),
            on_reconcile_error: Some(Arc::new(move |msg| {
                reconcile_error_handler.on_watcher_error(msg);
            })),
            on_scope_applied: Some(Arc::new(move || {
                scope_applied_handler.on_config_reloaded();
            })),
        };

        let handle = watcher::start_primary_watcher(
            self.store.clone(),
            self.config_store.clone(),
            Arc::clone(&self.metrics),
            resume,
            Arc::clone(&self.scan_lock),
            options,
            move |_primary_total| {
                let Some(volumes) = weak_volumes_for_batch.upgrade() else {
                    return;
                };
                let total = volumes.total_entry_count(&store_for_batch);
                batch_handler.on_index_updated(total);
            },
            move |encoded, checkpoint, snapshot| {
                primary_index::persist(encoded, checkpoint, snapshot, &cache_file_for_persist);
            },
        );
        *self.watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);

        let status_cb = self.make_status_callback(event_handler, None);
        self.volumes
            .start_monitor(self.config_store.clone(), status_cb);
    }

    /// Start the config file watcher for hot-reload.
    pub fn start_config_watcher(&self, event_handler: Arc<dyn EventHandler>) {
        let handler = Arc::clone(&event_handler);
        let error_handler = Arc::clone(&event_handler);
        let weak_volumes = Arc::downgrade(&self.volumes);

        match config::start_config_watcher(
            self.config_store.clone(),
            move |new_config| {
                if let Some(volumes) = weak_volumes.upgrade() {
                    volumes.on_config_updated(new_config);
                }
                handler.on_config_reloaded();
            },
            move |msg| {
                eprintln!("{msg}");
                error_handler.on_watcher_error(msg);
            },
        ) {
            Ok(handle) => {
                *self
                    .config_watcher
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(handle);
            }
            Err(e) => {
                eprintln!("Failed to start config watcher: {e}");
            }
        }
    }

    /// Start the local query socket used by the `lokii` CLI and external scripts.
    pub fn start_query_server(&self) {
        if let Err(e) = crate::query_server::start_with_coordinator(
            self.store.clone(),
            Some(Arc::clone(&self.volumes)),
            self.config_store.clone(),
        ) {
            eprintln!("[Lokii] Failed to start query server: {e}");
        }
    }

    /// Search across primary and mounted volume shards (including offline caches by default).
    pub fn search(
        &self,
        query: String,
        mode: FfiSearchMode,
        case_sensitivity: FfiCaseSensitivity,
    ) -> FfiSearchResponse {
        self.search_with_options(query, mode, case_sensitivity, true)
    }

    /// Search across primary and mounted volume shards with explicit control over offline caches.
    pub fn search_with_options(
        &self,
        query: String,
        mode: FfiSearchMode,
        case_sensitivity: FfiCaseSensitivity,
        include_offline: bool,
    ) -> FfiSearchResponse {
        self.search_with_sort(
            query,
            mode,
            case_sensitivity,
            include_offline,
            FfiSearchSort::Relevance,
        )
    }

    /// Search across primary and mounted volume shards with explicit offline cache control and server-side Top-K sort.
    pub fn search_with_sort(
        &self,
        query: String,
        mode: FfiSearchMode,
        case_sensitivity: FfiCaseSensitivity,
        include_offline: bool,
        sort: FfiSearchSort,
    ) -> FfiSearchResponse {
        let max_results = self.config_store.read().index.max_results;
        let request = search::SearchRequest {
            mode: SearchMode::from(&mode),
            case_sensitivity: case_sensitivity.into(),
            sort: sort.into(),
            ..search::SearchRequest::new(&query, max_results)
        };
        let outcome = self.volumes.search_all(&self.store, &request, include_offline);
        let hint = crate::filter::empty_results_hint(
            outcome.results.len(),
            &query,
            &self.config_store.read(),
        );

        FfiSearchResponse {
            results: convert_multi_results(outcome.results),
            error: outcome.error,
            is_case_sensitive: outcome.is_case_sensitive,
            effective_mode: outcome.effective_mode.into(),
            hint,
        }
    }

    /// Get current index statistics across primary and volume shards.
    pub fn get_stats(&self) -> FfiIndexStats {
        let total_count = self.volumes.total_entry_count(&self.store);
        FfiIndexStats {
            total_count,
            is_ready: total_count > 0 || self.initialized.load(Ordering::Acquire),
        }
    }

    /// Check if a primary background scan or any mounted volume sync is currently running.
    pub fn is_scanning(&self) -> bool {
        let primary_scanning = match self.scan_lock.try_lock() {
            Ok(_guard) => false,
            Err(std::sync::TryLockError::WouldBlock) => true,
            Err(std::sync::TryLockError::Poisoned(_)) => false,
        };
        primary_scanning
            || self
                .volumes
                .statuses()
                .iter()
                .any(|s| matches!(s.state, VolumeState::Syncing))
    }

    /// Rebuild the primary index from scratch and schedule rescans for online mounted volumes.
    /// Blocking — call from a background thread.
    pub fn rebuild_index(&self, event_handler: Arc<dyn EventHandler>) -> bool {
        self.rebuild_index_impl(event_handler, true)
    }

    /// Rebuild only the local primary index without triggering any external/network volume rescan.
    /// Blocking — call from a background thread.
    pub fn rebuild_primary_index(&self, event_handler: Arc<dyn EventHandler>) -> bool {
        self.rebuild_index_impl(event_handler, false)
    }

    /// Save the primary index checkpoint and all dirty volume shard caches/manifest.
    pub fn persist_index(&self) {
        let watcher = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((encoded, checkpoint, snapshot)) =
            watcher.and_then(|watcher| watcher.encode_persistable(&self.store))
        {
            primary_index::persist(
                &encoded,
                checkpoint,
                &snapshot,
                &primary_index::cache_file(&self.cache_dir),
            );
        }
        self.volumes.persist_all();
    }

    /// Check if macOS Full Disk Access is granted.
    pub fn check_fda(&self) -> bool {
        permissions::has_full_disk_access()
    }

    /// Open a file with the default application (macOS `open` command).
    /// Returns `FfiError::IoError` immediately if the path belongs to an offline or unmounted volume.
    pub fn open_file(&self, path: String) -> Result<bool, FfiError> {
        self.run_open_command(&[&path], &path)
    }

    /// Reveal a file in Finder (select it in its parent directory).
    /// Returns `FfiError::IoError` immediately if the path belongs to an offline or unmounted volume.
    pub fn reveal_in_finder(&self, path: String) -> Result<bool, FfiError> {
        self.run_open_command(&["-R", &path], &path)
    }

    /// Get watcher diagnostic metrics as a JSON string.
    pub fn get_metrics(&self) -> String {
        self.metrics.snapshot_json()
    }

    /// 读取当前生效配置（强类型，字段与默认值由核心唯一定义）。
    pub fn get_config(&self) -> FfiAppConfig {
        FfiAppConfig::from(self.config_store.read().clone())
    }

    /// 为单个卷设置定时重扫方式（按卷路径）；立即生效，无需重建索引。
    pub fn set_volume_rescan(&self, configured_path: String, setting: FfiVolumeRescanSetting) -> bool {
        let updated = self.commit_config_update(|current| {
            let mut config = current.clone();
            config.index.set_volume_rescan(&configured_path, setting.into());
            Some(config)
        });
        if updated {
            self.volumes.notify_status_listeners();
        }
        updated
    }

    /// 以强类型配置更新并原子落盘；前端未建模的字段沿用当前值。
    pub fn update_config(&self, config: FfiAppConfig) -> bool {
        self.commit_config_update(|current| Some(config.applied_to(current)))
    }

    /// 预览草稿配置保存后主索引将执行的范围动作。
    pub fn preview_scope_action(&self, draft: FfiAppConfig) -> FfiPrimaryScopeAction {
        let draft = draft.applied_to(&self.config_store.read());
        self.preview_scope_action_for(&draft)
    }

    /// 诊断路径在草稿配置下是否会被索引及其原因。
    pub fn diagnose_path_with(&self, path: String, draft: FfiAppConfig) -> FfiPathDiagnosis {
        let draft = draft.applied_to(&self.config_store.read());
        self.diagnose_path_for(&path, &draft)
    }

    /// Start an asynchronous duplicate file scan on a background thread.
    /// Any previously active duplicate scan is signalled for cancellation before the new task starts.
    pub fn start_duplicate_scan(
        &self,
        request: FfiDuplicateScanRequest,
        callback: Arc<dyn DuplicateScanCallback>,
    ) -> u64 {
        let task_id = self.next_duplicate_task_id.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut slot = self
                .active_duplicate_scan
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((_, prev_cancel)) = slot.replace((task_id, Arc::clone(&cancel))) {
                prev_cancel.store(true, Ordering::Release);
            }
        }

        let store = self.store.clone();
        let volumes = Arc::clone(&self.volumes);
        let active_slot = Arc::clone(&self.active_duplicate_scan);
        let core_request: crate::duplicates::DuplicateScanRequest = request.into();
        let thread_cancel = Arc::clone(&cancel);
        let thread_callback = Arc::clone(&callback);

        let spawn_result = std::thread::Builder::new()
            .name("lokii-dup-scan".into())
            .spawn(move || {
                struct ActiveScanGuard {
                    slot: ActiveDuplicateScanSlot,
                    task_id: u64,
                }
                impl Drop for ActiveScanGuard {
                    fn drop(&mut self) {
                        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
                        if slot.as_ref().is_some_and(|(id, _)| *id == self.task_id) {
                            *slot = None;
                        }
                    }
                }

                let active_guard = ActiveScanGuard {
                    slot: active_slot,
                    task_id,
                };

                let outcome = crate::duplicates::scan_duplicates(
                    &store,
                    &volumes,
                    &core_request,
                    &thread_cancel,
                    |progress| {
                        thread_callback.on_progress((task_id, progress).into());
                    },
                );

                // Release the active slot before invoking terminal callbacks so callers can
                // immediately inspect idle state or start a follow-up scan inside the handler.
                drop(active_guard);

                match outcome {
                    Ok(crate::duplicates::DuplicateScanOutcome::Completed(report)) => {
                        if thread_cancel.load(Ordering::Acquire) {
                            thread_callback.on_cancelled(task_id);
                        } else {
                            thread_callback.on_completed((task_id, report).into());
                        }
                    }
                    Ok(crate::duplicates::DuplicateScanOutcome::Cancelled) => {
                        thread_callback.on_cancelled(task_id);
                    }
                    Err(message) => {
                        thread_callback.on_error(task_id, message);
                    }
                }
            });

        if let Err(err) = spawn_result {
            let mut slot = self
                .active_duplicate_scan
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|(id, _)| *id == task_id) {
                *slot = None;
            }
            drop(slot);
            callback.on_error(task_id, format!("Failed to spawn duplicate scan thread: {err}"));
        }

        task_id
    }

    /// Cancel an active duplicate scan matching `task_id`, or any active scan when `task_id == 0`.
    pub fn cancel_duplicate_scan(&self, task_id: u64) {
        let slot = self
            .active_duplicate_scan
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((active_id, cancel)) = slot.as_ref() {
            if task_id == 0 || *active_id == task_id {
                cancel.store(true, Ordering::Release);
            }
        }
    }
}

impl LokiiCore {
    fn preview_scope_action_for(&self, draft: &AppConfig) -> FfiPrimaryScopeAction {
        let has_fda = permissions::has_full_disk_access();
        let current = self.config_store.read().clone();
        let old_snapshot = self
            .watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|handle| handle.current_applied_snapshot())
            .unwrap_or_else(|| self.build_primary_snapshot_fast(&current, has_fda));
        let new_snapshot = self.build_primary_snapshot_fast(draft, has_fda);
        diff_primary_scope_lexical(&old_snapshot, &new_snapshot).into()
    }

    fn diagnose_path_for(&self, path: &str, draft: &AppConfig) -> FfiPathDiagnosis {
        let has_fda = permissions::has_full_disk_access();
        let is_offline_volume = self.volumes.offline_volume_probe();
        crate::filter::diagnose_path_runtime(path, draft, has_fda, is_offline_volume).into()
    }

    /// 配置更新的唯一提交路径：在更新锁内基于当前配置计算新配置，原子写盘后发布，
    /// 索引范围变化时标脏并唤醒 watcher。
    fn commit_config_update(&self, build: impl FnOnce(&AppConfig) -> Option<AppConfig>) -> bool {
        let _config_guard = self
            .config_update_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = self.config_store.read().clone();
        let Some(new_config) = build(&current) else {
            return false;
        };

        let config_path = self.cache_dir.join("config.toml");
        let toml_str = match toml::to_string_pretty(&new_config) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[Lokii] Failed to serialize config to TOML: {e}");
                return false;
            }
        };

        // Publish to config_store under CONFIG_WRITE_LOCK only after rename succeeds so
        // background pollers never observe uncommitted changes on write failure, while
        // start_config_watcher still sees the updated config before re-reading the file.
        if let Err(e) = config::write_config_atomic_then(&config_path, &toml_str, || {
            self.config_store.update(new_config.clone());
        }) {
            eprintln!("[Lokii] Failed to write config file: {e}");
            return false;
        }

        // 仅当索引相关配置变更时标记脏序号并即时唤醒 watcher，由后台单线程统一完成裁剪/增量补扫/重建，
        // 避免在主线程持写锁全表预裁、二次重复扫描以及 ABA 快速切回造成条目永久丢失。
        if current.index != new_config.index {
            let watcher_handle = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(handle) = watcher_handle {
                handle.mark_scope_dirty();
                handle.request_scope_refresh();
            }
            self.volumes.on_config_updated(&new_config);
        }
        true
    }
}
