use super::*;

#[derive(Default)]
pub(in crate::volume_manager) struct TransitionEffects {
    pub(in crate::volume_manager) handles_to_drop: Vec<VolumeStreamHandle>,
    pub(in crate::volume_manager) raw_streams_to_drop: Vec<fsevents::Stream>,
    pub(in crate::volume_manager) streams_to_stop: Vec<StreamStop>,
    pub(in crate::volume_manager) cancelled: Vec<CancelledWork>,
    pub(in crate::volume_manager) files_to_delete: Vec<(String, PathBuf)>,
    pub(in crate::volume_manager) cache_saves: Vec<CacheSave>,
    pub(in crate::volume_manager) tasks: Vec<WorkerTask>,
    pub(in crate::volume_manager) save_manifest: bool,
    pub(in crate::volume_manager) notify: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 推进了范围快照的裁剪提交数，仅供测试观测
    #[cfg(test)]
    pub(in crate::volume_manager) prunes_committed: usize,
}

impl TransitionEffects {
    pub(in crate::volume_manager) fn push_cache_delete(&mut self, volume_id: String, cache_path: PathBuf) {
        if !self.files_to_delete.iter().any(|(vid, _)| vid == &volume_id) {
            self.files_to_delete.push((volume_id, cache_path));
        }
    }
}

/// 在路径锁内写缓存文件，返回每次保存的结果交回转移处理；写盘与编码都不持有协调器写锁
pub(in crate::volume_manager) fn save_caches(inner: &Arc<RwLock<CoordinatorInner>>, saves: Vec<CacheSave>) -> Vec<CacheSaveFinished> {
    saves
        .into_iter()
        .map(|save| {
            let path_lock = cache::path_write_lock(&save.cache_path);
            let mut path_guard = path_lock.lock();
            let snapshot_meta = {
                let guard = inner.read();
                guard
                    .slots
                    .iter()
                    .find(|s| s.volume_id == save.volume_id && s.generation == save.generation)
                    .map(|s| (s.cache_seq, s.saved_cache_seq, s.dirty_cache, s.checkpoint()))
            };
            let (outcome, remmap_ready) = match snapshot_meta {
                None => (SaveOutcome::Skipped, None),
                Some((current_seq, saved_seq, dirty_cache, _))
                    if !dirty_cache && saved_seq >= save.cache_seq && saved_seq >= current_seq =>
                {
                    (SaveOutcome::AlreadySaved, None)
                }
                Some((current_seq, _, _, current_cp)) => {
                    let target_seq = current_seq.max(save.cache_seq);
                    // 在已持有的路径锁内流式落盘并提交 v7 文件，释放路径锁后再尝试 remmap，防止锁序反转
                    match crate::store_persist::stage_and_commit_unlocked(
                        &save.store,
                        current_cp.or(save.checkpoint),
                        None,
                        &save.cache_path,
                        crate::indexer::REMMAP_MIN_ENTRIES,
                        || true,
                        &mut path_guard,
                    ) {
                        Ok(remmap) => (SaveOutcome::Saved { cache_seq: target_seq }, remmap),
                        Err(_) => (SaveOutcome::Failed, None),
                    }
                }
            };
            drop(path_guard);
            if let Some((epoch, base)) = remmap_ready {
                save.store.try_remmap_if_epoch_matches(epoch, base);
            }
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
pub(in crate::volume_manager) fn unlink_orphan_cache_if_still_absent(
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

pub(in crate::volume_manager) fn save_latest_manifest_locked(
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
    pub(in crate::volume_manager) fn execute(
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
        drop(std::mem::take(&mut self.raw_streams_to_drop));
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
