//! 统一的 v7 缓存持久化与 remmap 协议。
//!
//! 把「短读锁抓取 epoch 并写临时文件 → 释放读锁后 fsync → 提交前复核 → 原子 rename →
//! 释放路径锁后按 epoch 校验 remmap」收拢为单一实现，供冷启动、手动重建、定时落盘、
//! 退出存盘与外置卷分片共用，避免锁序反转或不同入口间的一致性规则分叉。

use std::path::Path;
use std::sync::Arc;

use crate::cache::{self, CacheError, Checkpoint, StagedV7File};
use crate::compact_index::CompactIndex;
use crate::indexer::{IndexStore, REMMAP_MIN_ENTRIES};
use crate::scope_diff::PrimaryScopeSnapshot;
use crate::v7_format::MmapV7Base;

/// 在调用方已持有 `cache::path_write_lock(path)` 的前提下完成暂存、fsync 与条件提交。
/// 返回 `Some((epoch, base))`，调用方必须在释放路径锁后再调用 `store.try_remmap_if_epoch_matches`。
pub(crate) fn stage_and_commit_unlocked(
    store: &IndexStore,
    checkpoint: Option<Checkpoint>,
    snapshot: Option<&PrimaryScopeSnapshot>,
    path: &Path,
    remmap_min_entries: usize,
    can_commit: impl Fn() -> bool,
    seq_guard: &mut u64,
) -> Result<Option<(u64, Arc<MmapV7Base>)>, CacheError> {
    let (epoch, should_remmap, staged, file) = {
        let guard = store.read();
        let epoch = store.mutation_epoch();
        let should_remmap = guard.should_remmap_after_persist() && guard.len() >= remmap_min_entries;
        let (staged, file) = cache::write_v7_temp_unsynced(&guard, checkpoint, snapshot, path)?;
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
    // 原子重命名成功后无条件递增提交序号，防止旧重建任务通过 `path_commit_seq` 校验。
    *seq_guard = seq_guard.wrapping_add(1);
    Ok(base_opt.map(|base| (epoch, base)))
}

/// 持有目标路径写锁完成条件持久化，释放路径锁后再尝试按 epoch 切换到 `MmapV7`。
pub(crate) fn persist_with_guard(
    store: &IndexStore,
    checkpoint: Option<Checkpoint>,
    snapshot: Option<&PrimaryScopeSnapshot>,
    path: &Path,
    remmap_min_entries: usize,
    can_commit: impl Fn() -> bool,
) -> Result<(), CacheError> {
    let remmap_info = {
        let lock = cache::path_write_lock(path);
        let mut path_guard = lock.lock();
        stage_and_commit_unlocked(
            store,
            checkpoint,
            snapshot,
            path,
            remmap_min_entries,
            can_commit,
            &mut path_guard,
        )?
    };
    if let Some((epoch, base)) = remmap_info {
        store.try_remmap_if_epoch_matches(epoch, base);
    }
    Ok(())
}

/// 按默认 `REMMAP_MIN_ENTRIES` 阈值无条件持久化 `IndexStore`。
pub(crate) fn persist(
    store: &IndexStore,
    checkpoint: Option<Checkpoint>,
    snapshot: Option<&PrimaryScopeSnapshot>,
    path: &Path,
) -> Result<(), CacheError> {
    persist_with_guard(store, checkpoint, snapshot, path, REMMAP_MIN_ENTRIES, || true)
}

/// 在持有 `path_write_lock` 与 `store.read()` 期间原子采集检查点快照并写出 v7 临时文件，
/// 保证落盘的索引内容与 `checkpoint` 严格同代；释放索引读锁后再执行 `sync_data()` 与提交前校验。
pub(crate) fn persist_locked_snapshot(
    store: &IndexStore,
    path: &Path,
    remmap_min_entries: usize,
    capture: impl FnOnce() -> Option<(Checkpoint, PrimaryScopeSnapshot)>,
    can_commit: impl Fn(&Checkpoint) -> bool,
) -> Result<bool, CacheError> {
    let remmap_info = {
        let lock = cache::path_write_lock(path);
        let mut path_guard = lock.lock();
        let (checkpoint, epoch, should_remmap, staged, file) = {
            let guard = store.read();
            let Some((checkpoint, snapshot)) = capture() else {
                return Ok(false);
            };
            let epoch = store.mutation_epoch();
            let should_remmap =
                guard.should_remmap_after_persist() && guard.len() >= remmap_min_entries;
            let (staged, file) =
                cache::write_v7_temp_unsynced(&guard, Some(checkpoint), Some(&snapshot), path)?;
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
        store.try_remmap_if_epoch_matches(epoch, base);
    }
    Ok(true)
}

/// 已在锁外完成临时文件编码、等待换入后无锁 fsync 与原子提交的重建落盘句柄。
pub(crate) struct StagedRebuildPersist {
    staged: StagedV7File,
    file: std::fs::File,
    open_mmap: bool,
}

impl StagedRebuildPersist {
    pub(crate) fn stage(
        index: &CompactIndex,
        checkpoint: Checkpoint,
        snapshot: &PrimaryScopeSnapshot,
        path: &Path,
        remmap_min_entries: usize,
    ) -> Result<Self, CacheError> {
        let open_mmap = index.should_remmap_after_persist() && index.len() >= remmap_min_entries;
        let (staged, file) = cache::write_v7_temp_unsynced(index, Some(checkpoint), Some(snapshot), path)?;
        Ok(Self {
            staged,
            file,
            open_mmap,
        })
    }

    pub(crate) fn commit_and_maybe_remmap(
        self,
        store: &IndexStore,
        post_epoch: u64,
        expected_commit_seq: u64,
        can_commit: impl Fn() -> bool,
    ) -> Result<(), CacheError> {
        self.file.sync_data()?;
        drop(self.file);
        if let Some(base) = self
            .staged
            .commit_and_open_v7_if(self.open_mmap, expected_commit_seq, can_commit)?
        {
            store.try_remmap_if_epoch_matches(post_epoch, base);
        }
        Ok(())
    }
}
