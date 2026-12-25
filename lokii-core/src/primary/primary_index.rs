//! 主索引生命周期的共享环节：冷启动、手动重建与运行期全量对账都走同一条
//! 「范围快照 → 回放检查点 → 扫盘」流水线，并通过同一处定位与写入主索引缓存文件。
//!
//! 把这条流水线收拢在一处，是为了让检查点取值时机、扫描过滤器构造与落盘错误处理
//! 只有一种写法：三条入口任何一处改动都会自动作用到另外两处。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::cache::Checkpoint;
use crate::compact_index::{CompactIndex, IndexError};
use crate::config::AppConfig;
use crate::filter::CompiledFilter;
use crate::indexer::{IndexStore, REMMAP_MIN_ENTRIES};
use crate::primary_scope::PrimaryScope;
use crate::scope_diff::PrimaryScopeSnapshot;
use crate::store_persist::StagedRebuildPersist;
use crate::watcher::WatcherHandle;

/// RAII 进度轮询守卫：在后台扫描期间每 50ms 推送一次实时计数，退出作用域时自动唤醒并回收线程。
pub(crate) struct ProgressPoller {
    done: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

type ProgressCallback = Arc<dyn Fn(&str, u64) + Send + Sync>;

impl ProgressPoller {
    pub(crate) fn start(
        phase: &'static str,
        progress: Arc<AtomicUsize>,
        on_progress: ProgressCallback,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let poll_done = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            while !poll_done.load(Ordering::Relaxed) {
                let count = progress.load(Ordering::Relaxed);
                on_progress(phase, count as u64);
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        Self {
            done,
            handle: Some(handle),
        }
    }

    pub(crate) fn finish(&mut self) {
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

/// 已完成扫盘与发布、待在无锁状态下执行 fsync 与原子落盘的重建结果。
pub(crate) struct PublishedRebuild {
    pub staged: Option<StagedRebuildPersist>,
    pub post_epoch: u64,
    pub expected_commit_seq: u64,
    pub watcher_for_commit: Option<WatcherHandle>,
}

/// 执行主索引全量重建：扫盘 → 锁外暂存 v7 文件 → 经 watcher 换入或直接替换 `store`（含大索引内存归还与后台预热）。
pub(crate) fn rebuild_and_publish(
    store: &IndexStore,
    scope: &PrimaryScope,
    cache_path: &Path,
    watcher_slot: &std::sync::Mutex<Option<WatcherHandle>>,
    on_progress: ProgressCallback,
) -> Result<PublishedRebuild, IndexError> {
    let progress = Arc::new(AtomicUsize::new(0));
    let poller = ProgressPoller::start("rebuilding", Arc::clone(&progress), on_progress);
    let scan_res = scan_scope(scope, progress);
    drop(poller);

    let PrimaryScan {
        index: fresh,
        checkpoint,
        snapshot,
    } = scan_res?;

    let staged = match StagedRebuildPersist::stage(
        &fresh,
        checkpoint,
        &snapshot,
        cache_path,
        REMMAP_MIN_ENTRIES,
    ) {
        Ok(staged) => Some(staged),
        Err(error) => {
            eprintln!("[Lokii] index cache stage failed: {error}");
            None
        }
    };

    let watcher = watcher_slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let watcher_for_commit = watcher.clone();
    let (post_epoch, unswapped) = match watcher {
        Some(watcher) => match watcher.replace_with_epoch(fresh, checkpoint, snapshot) {
            Ok(epoch) => (Some(epoch), None),
            Err(boxed) => (None, Some(*boxed)),
        },
        None => (None, Some(fresh)),
    };
    let post_epoch = if let Some(fresh) = unswapped {
        *watcher_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let is_large = fresh.len() >= 65_536;
        store.replace_compact(fresh);
        if is_large {
            crate::memory::release_allocator_memory();
        }
        let warm_store = store.clone();
        std::thread::spawn(move || {
            warm_store.warm_primary_indexes();
        });
        store.mutation_epoch()
    } else {
        post_epoch.unwrap_or_else(|| store.mutation_epoch())
    };
    let expected_commit_seq = crate::cache::path_commit_seq(cache_path);
    Ok(PublishedRebuild {
        staged,
        post_epoch,
        expected_commit_seq,
        watcher_for_commit,
    })
}

const CACHE_FILE_NAME: &str = "index.cache";
const VOLUMES_DIR_NAME: &str = "volumes";

/// 主索引缓存文件位置（位于应用缓存目录根部）。
pub(crate) fn cache_file(cache_dir: &Path) -> PathBuf {
    cache_dir.join(CACHE_FILE_NAME)
}

/// 卷分片缓存目录；主索引范围计算需要它来隔离已由卷协调器接管的挂载目录。
pub(crate) fn volumes_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join(VOLUMES_DIR_NAME)
}

/// 一次完整扫盘的产物：索引内容、扫描开始前取得的回放检查点以及扫描所依据的范围快照。
/// 三者天然自洽，可直接换入或落盘。
pub(crate) struct PrimaryScan {
    pub index: CompactIndex,
    pub checkpoint: Checkpoint,
    pub snapshot: PrimaryScopeSnapshot,
}

/// 按已解析的范围扫盘。
///
/// 检查点在扫描开始前读取系统当前事件 ID：扫描期间发生的变更 ID 都大于它，
/// 换入后从该处重放即可补齐，绝不会因扫描耗时而漏掉事件。
pub(crate) fn scan(
    snapshot: PrimaryScopeSnapshot,
    roots: &[PathBuf],
    filter: Arc<CompiledFilter>,
    include_hidden: bool,
    progress: Arc<AtomicUsize>,
) -> Result<PrimaryScan, IndexError> {
    let checkpoint = Checkpoint {
        event_id: crate::fsevents::current_event_id(),
        fingerprint: snapshot.fingerprint_fnv1a(),
    };
    let skip_paths = crate::permissions::active_protected_paths(
        snapshot.has_fda,
        &snapshot.granted_protected_dirs,
    );
    let index = crate::scanner::scan_compact_with_skip_paths(
        roots,
        filter,
        include_hidden,
        &skip_paths,
        progress,
    )?;
    Ok(PrimaryScan {
        index,
        checkpoint,
        snapshot,
    })
}

/// 使用已解析的 `PrimaryScope` 扫盘，避免重复推导快照与过滤器。
pub(crate) fn scan_scope(
    scope: &PrimaryScope,
    progress: Arc<AtomicUsize>,
) -> Result<PrimaryScan, IndexError> {
    scan(
        scope.snapshot.clone(),
        &scope.scan_paths,
        Arc::new(scope.filter.clone()),
        scope.include_hidden,
        progress,
    )
}

/// 由配置与主索引根推导范围快照与过滤器后扫盘。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn scan_config(
    config: &AppConfig,
    primary_roots: &[PathBuf],
    excluded_mount_roots: &[PathBuf],
    has_fda: bool,
    progress: Arc<AtomicUsize>,
) -> Result<PrimaryScan, IndexError> {
    scan_config_with_granted(
        config,
        primary_roots,
        excluded_mount_roots,
        has_fda,
        &[],
        progress,
    )
}

pub(crate) fn scan_config_with_granted(
    config: &AppConfig,
    primary_roots: &[PathBuf],
    excluded_mount_roots: &[PathBuf],
    has_fda: bool,
    granted_protected_dirs: &[String],
    progress: Arc<AtomicUsize>,
) -> Result<PrimaryScan, IndexError> {
    let snapshot = PrimaryScopeSnapshot::from_inputs_with_granted(
        config,
        primary_roots,
        excluded_mount_roots,
        has_fda,
        granted_protected_dirs,
    );
    let filter = Arc::new(CompiledFilter::from_primary_config(
        config,
        primary_roots,
        excluded_mount_roots,
    ));
    scan(
        snapshot,
        primary_roots,
        filter,
        config.index.include_hidden,
        progress,
    )
}

/// 将已在短读锁内完成内存编码的索引字节流连同检查点与结构化快照原子落盘为 v6 缓存。
/// 落盘失败只影响下次启动是否需要全量扫描，因此记录日志而不向上传播。
#[cfg(test)]
pub(crate) fn persist(
    encoded: &[u8],
    checkpoint: Checkpoint,
    snapshot: &PrimaryScopeSnapshot,
    cache_file: &Path,
) {
    if let Err(error) =
        crate::cache::save_encoded_compact_with_snapshot(encoded, checkpoint, snapshot, cache_file)
    {
        eprintln!("[Lokii] index cache save failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache;
    use std::fs;
    use tempfile::TempDir;

    fn scoped_config(root: &Path) -> AppConfig {
        let mut config = AppConfig::default();
        config.index.index_paths = vec![root.to_string_lossy().to_string()];
        config.index.exclude = vec![];
        config.index.include_hidden = true;
        config
    }

    #[test]
    fn scan_takes_checkpoint_before_scanning_and_matches_snapshot() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("a.txt"), "a").unwrap();
        let config = scoped_config(root.path());
        let roots = vec![root.path().to_path_buf()];

        let before = crate::fsevents::current_event_id();
        let scanned =
            scan_config(&config, &roots, &[], false, Arc::new(AtomicUsize::new(0))).unwrap();
        let after = crate::fsevents::current_event_id();

        assert!(scanned.checkpoint.event_id >= before && scanned.checkpoint.event_id <= after);
        assert_eq!(
            scanned.checkpoint.fingerprint,
            scanned.snapshot.fingerprint_fnv1a()
        );
        assert!(!scanned.index.is_empty());
    }

    #[test]
    fn persisted_scan_round_trips_through_cache_file() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("a.txt"), "a").unwrap();
        let cache_dir = TempDir::new().unwrap();
        let file = cache_file(cache_dir.path());
        let config = scoped_config(root.path());
        let scanned = scan_config(
            &config,
            &[root.path().to_path_buf()],
            &[],
            false,
            Arc::new(AtomicUsize::new(0)),
        )
        .unwrap();

        persist(
            &cache::encode_compact(&scanned.index),
            scanned.checkpoint,
            &scanned.snapshot,
            &file,
        );

        let (index, checkpoint, snapshot) = cache::load_compact_with_snapshot(&file).unwrap();
        assert_eq!(index.len(), scanned.index.len());
        assert_eq!(checkpoint, Some(scanned.checkpoint));
        assert_eq!(
            snapshot.map(|s| s.fingerprint_fnv1a()),
            Some(scanned.snapshot.fingerprint_fnv1a())
        );
    }
}
