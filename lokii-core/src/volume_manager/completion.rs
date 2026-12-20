use super::*;

// ---- 后台任务完成事件 ----
//
// worker 只做耗时的 I/O（扫描目录、裁剪分片、等待事件日志、写缓存文件），结果一律作为完成事件交回协调器，
// 由 `on_completion` 在单次写锁内按卷 ID 与代际复核后决策，产出的副作用与外部事件共用同一执行器。
// 需要「缓存先落盘、再推进 manifest」的决策，不再依赖锁的临界区，而是把后半段写成缓存保存的后续动作：
// 执行器写完缓存文件后把结果作为 `CacheSaveFinished` 再交回转移，由它决定能否推进记录。

/// 缓存写盘之后要继续完成的决策
pub(in crate::volume_manager) enum AfterSave {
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

pub(in crate::volume_manager) struct ScanCommit {
    pub(in crate::volume_manager) kind: VolumeKind,
    pub(in crate::volume_manager) mount_root: PathBuf,
    pub(in crate::volume_manager) subpath: String,
    pub(in crate::volume_manager) fstype: String,
    pub(in crate::volume_manager) active_path: PathBuf,
    pub(in crate::volume_manager) target_snapshot: VolumeScopeSnapshot,
    pub(in crate::volume_manager) journal_uuid: Option<String>,
    pub(in crate::volume_manager) checkpoint: Option<cache::Checkpoint>,
    pub(in crate::volume_manager) store: IndexStore,
    pub(in crate::volume_manager) network_capture: Option<NetworkScanCapture>,
}

pub(in crate::volume_manager) struct PruneCommit {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) target_snapshot: VolumeScopeSnapshot,
    pub(in crate::volume_manager) removed: usize,
    pub(in crate::volume_manager) clear_filter_widened: bool,
    pub(in crate::volume_manager) reattach_stream_after: bool,
}

pub(in crate::volume_manager) enum SaveOutcome {
    Saved { cache_seq: u64 },
    /// 并发的另一次保存已覆盖这个序号
    AlreadySaved,
    Failed,
    /// 槽位已被移除或代际已推进，旧快照绝不能覆盖新代际的缓存文件
    Skipped,
}

impl SaveOutcome {
    pub(in crate::volume_manager) fn on_disk(&self) -> bool {
        matches!(self, SaveOutcome::Saved { .. } | SaveOutcome::AlreadySaved)
    }
}

pub(in crate::volume_manager) struct CacheSaveFinished {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) applied_events: usize,
    pub(in crate::volume_manager) cache_path: PathBuf,
    pub(in crate::volume_manager) outcome: SaveOutcome,
    pub(in crate::volume_manager) then: AfterSave,
}

pub(in crate::volume_manager) struct ScanSuccess {
    pub(in crate::volume_manager) job: ScanJob,
    pub(in crate::volume_manager) compact: CompactIndex,
    pub(in crate::volume_manager) scan_duration: Duration,
    pub(in crate::volume_manager) event_id: u64,
    pub(in crate::volume_manager) journal_uuid: Option<String>,
    pub(in crate::volume_manager) network_capture: Option<NetworkScanCapture>,
}

pub(in crate::volume_manager) struct PruneApplied {
    pub(in crate::volume_manager) job: PruneJob,
    pub(in crate::volume_manager) removed: usize,
}

pub(in crate::volume_manager) struct StreamAttached {
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
    pub(in crate::volume_manager) journal_uuid: Option<String>,
    pub(in crate::volume_manager) persist_manifest: bool,
    pub(in crate::volume_manager) target_snapshot: VolumeScopeSnapshot,
    pub(in crate::volume_manager) handle: VolumeStreamHandle,
}

pub(in crate::volume_manager) enum WorkerEvent {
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
    EventsApplied {
        volume_id: String,
        generation: u64,
        applied_id: Option<u64>,
        applied_events: usize,
        changed: bool,
        mark_live_observed: bool,
    },
    /// 网络卷实时事件流发生丢事件或重建流窗口：按卷兜底策略决定是否安排全量重扫。
    NetworkStreamGap { volume_id: String, generation: u64 },
    CacheSaveFinished(Box<CacheSaveFinished>),
}

impl CacheSave {
    pub(in crate::volume_manager) fn then(mut self, after: AfterSave) -> Self {
        self.then = after;
        self
    }
}

/// manifest 中与缓存内容绑定的字段（检查点、同步时间、条目数、范围快照、日志 UUID）沿用已落盘的记录，
/// 其余状态字段（待确认原因、脏上界、挂载路径等）取槽位当前值
pub(in crate::volume_manager) fn record_keeping_persisted_contents(slot: &VolumeSlot, persisted: &VolumeRecord) -> VolumeRecord {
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
pub(in crate::volume_manager) fn persist_slot_record(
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
pub(in crate::volume_manager) fn live_slot_index(inner: &CoordinatorInner, volume_id: &str, generation: u64) -> Option<usize> {
    inner.slots.iter().position(|s| {
        s.volume_id == volume_id && s.generation == generation && !s.cancel_token.load(Ordering::SeqCst)
    })
}

pub(in crate::volume_manager) fn find_live_slot<'a>(inner: &'a mut CoordinatorInner, volume_id: &str, generation: u64) -> Option<&'a mut VolumeSlot> {
    live_slot_index(inner, volume_id, generation).map(move |idx| &mut inner.slots[idx])
}

/// 卷的槽位与 manifest 记录都已不存在：残留的缓存文件按孤儿处理，删除前执行器还会在路径锁内复核
pub(in crate::volume_manager) fn push_orphan_cache_if_unclaimed(inner: &CoordinatorInner, volume_id: &str, cache_path: PathBuf, effects: &mut TransitionEffects) {
    let claimed = inner.slots.iter().any(|s| s.volume_id == volume_id)
        || inner.manifest.records.iter().any(|r| r.volume_id == volume_id);
    if !claimed {
        effects.push_cache_delete(volume_id.to_string(), cache_path);
    }
}

/// 后台任务完成事件的纯同步转移：只读写协调器内存状态并产出副作用
pub(in crate::volume_manager) fn on_completion(inner: &mut CoordinatorInner, event: WorkerEvent, volumes_dir: &Path, now: Instant) -> Transition {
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
        WorkerEvent::EventsApplied {
            volume_id,
            generation,
            applied_id,
            applied_events,
            changed,
            mark_live_observed,
        } => on_events_applied(
            inner,
            &volume_id,
            generation,
            applied_id,
            applied_events,
            changed,
            mark_live_observed,
        ),
        WorkerEvent::NetworkStreamGap { volume_id, generation } => {
            on_network_stream_gap(inner, &volume_id, generation, now)
        }
        WorkerEvent::CacheSaveFinished(finished) => on_cache_save_finished(inner, *finished, volumes_dir, now),
    };
    Transition::new(effects)
}

/// 完成事件的适配层：上锁转移，在锁外执行副作用
pub(in crate::volume_manager) fn complete(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Mutex<()>,
    volumes_dir: &Path,
    queue: &WorkerQueue,
    event: WorkerEvent,
) {
    let applied = on_completion(&mut inner.write(), event, volumes_dir, Instant::now());
    applied.effects.execute(inner, manifest_save_lock, volumes_dir, queue);
}

pub(in crate::volume_manager) fn on_scan_succeeded(inner: &mut CoordinatorInner, success: ScanSuccess, volumes_dir: &Path) -> TransitionEffects {
    let ScanSuccess { job, compact, scan_duration, event_id, journal_uuid, network_capture } = success;
    let mut effects = TransitionEffects::default();
    // 扫描期间若有事件流仍挂着，它对应的是旧分片，换入新结果前一并摘下
    let stale_stream = inner.streams.remove(&job.volume_id);
    let Some(slot) = find_live_slot(inner, &job.volume_id, job.generation) else {
        if let Some(stale) = stale_stream {
            inner.streams.insert(job.volume_id.clone(), stale);
        }
        if let Some(capture) = network_capture {
            effects.raw_streams_to_drop.push(capture.stream);
        }
        return effects;
    };
    if let Some(stale) = stale_stream {
        effects.handles_to_drop.push(stale.handle);
    }
    slot.attached_stream = None;
    slot.stream_snapshot = None;
    slot.stream_unavailable = false;
    slot.network_live_events_observed = false;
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
        network_capture,
    };
    effects
        .cache_saves
        .push(slot.cache_save(volumes_dir).then(AfterSave::CommitScan(Box::new(commit))));
    effects
}

/// 扫描结果的缓存写盘结束（无论成败）：卷上线；缓存确已落盘才推进 manifest，否则留待定时落盘补写
pub(in crate::volume_manager) fn on_commit_scan(
    inner: &mut CoordinatorInner,
    finished: &CacheSaveFinished,
    mut commit: ScanCommit,
    effects: &mut TransitionEffects,
) {
    let Some(idx) = live_slot_index(inner, &finished.volume_id, finished.generation) else {
        if let Some(capture) = commit.network_capture.take() {
            effects.raw_streams_to_drop.push(capture.stream);
        }
        push_orphan_cache_if_unclaimed(inner, &finished.volume_id, finished.cache_path.clone(), effects);
        return;
    };
    let should_attach = inner.slots[idx].supports_live_stream(&inner.config.index);
    let slot = &mut inner.slots[idx];
    slot.state = VolumeState::Online;
    // 扫描阶段已等待过事件日志就绪：持久日志卷仍拿不到 UUID 时先标记无实时流，避免上线瞬间闪烁「实时更新」；
    // 仍入队 AttachStream 以便日志稍后出现时能自动恢复。
    slot.stream_unavailable = commit.kind == VolumeKind::LocalExternal
        && fstype_supports_persistent_fsevents_journal(&commit.fstype)
        && commit.journal_uuid.is_none();
    let attach = if should_attach {
        let is_local = commit.kind == VolumeKind::LocalExternal;
        Some(AttachStreamJob {
            volume_id: slot.volume_id.clone(),
            generation: slot.generation,
            kind: commit.kind,
            mount_root: commit.mount_root,
            subpath: commit.subpath,
            fstype: commit.fstype,
            active_path: commit.active_path,
            since_event_id: if is_local { commit.checkpoint.map(|c| c.event_id) } else { None },
            stored_journal_uuid: if is_local { commit.journal_uuid } else { None },
            require_journal_verify: false,
            target_snapshot: commit.target_snapshot,
            cancel: Arc::clone(&slot.cancel_token),
            store: commit.store,
            network_capture: if is_local { None } else { commit.network_capture.take() },
        })
    } else {
        if let Some(capture) = commit.network_capture.take() {
            effects.raw_streams_to_drop.push(capture.stream);
        }
        None
    };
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

pub(in crate::volume_manager) fn on_scan_disconnected(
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
    slot.stream_unavailable = false;
    slot.network_live_events_observed = false;
    // 扫描期间遇到临时断连时设置 30 秒退避重试，避免网络恢复后永远停留在 Offline，也避免死挂载高频打扰
    slot.next_reconnect_retry = Some(now + Duration::from_secs(30));
    slot.entry_count = slot.store.len() as u64;
    reconcile_offline_slot_scope(slot, &cfg_snap, &mut effects);
    effects.save_manifest |= persist_slot_record(&mut inner.manifest, &inner.slots[idx], volumes_dir, true, &mut effects);
    effects.notify = inner.on_status_change.clone();
    effects
}

pub(in crate::volume_manager) fn on_scan_root_unavailable(inner: &mut CoordinatorInner, volume_id: &str, generation: u64) -> TransitionEffects {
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

pub(in crate::volume_manager) fn clear_in_flight_prune(inner: &mut CoordinatorInner, volume_id: &str, generation: u64, target: &VolumeScopeSnapshot) {
    if let Some(slot) = inner.slots.iter_mut().find(|slot| {
        slot.volume_id == volume_id
            && slot.generation == generation
            && slot.in_flight_prune_snapshot.as_ref().is_some_and(|s| s.semantically_eq(target))
    }) {
        slot.in_flight_prune_snapshot = None;
    }
}

/// 裁剪前的复核：卷仍是同一代际、同一路径、有缓存且不在扫描中，且当前配置推导的范围与任务一致
pub(in crate::volume_manager) fn prune_still_wanted(inner: &CoordinatorInner, job: &PruneJob) -> bool {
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
pub(in crate::volume_manager) fn on_prune_applied(inner: &mut CoordinatorInner, applied: PruneApplied, volumes_dir: &Path) -> TransitionEffects {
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

pub(in crate::volume_manager) fn stream_job_for_slot(slot: &VolumeSlot, target_snapshot: VolumeScopeSnapshot) -> Option<AttachStreamJob> {
    let mount_root = slot.active_mount_root.as_deref()?;
    let is_local = slot.kind == VolumeKind::LocalExternal;
    Some(AttachStreamJob {
        volume_id: slot.volume_id.clone(),
        generation: slot.generation,
        kind: slot.kind,
        mount_root: PathBuf::from(mount_root),
        subpath: slot.subpath.clone(),
        fstype: slot.fstype.clone(),
        active_path: PathBuf::from(&slot.active_configured_path),
        since_event_id: if is_local { slot.last_event_id } else { None },
        stored_journal_uuid: if is_local { slot.journal_uuid.clone() } else { None },
        require_journal_verify: is_local,
        target_snapshot,
        cancel: Arc::clone(&slot.cancel_token),
        store: slot.store.clone(),
        network_capture: None,
    })
}

/// 裁剪结果已落盘（或无需落盘）：推进范围快照、解除 FilterWidened 并续接事件流；
/// 期间配置又变了则基于已落盘的任务范围重新对账，绝不在改回宽配置后静默丢条目
pub(in crate::volume_manager) fn on_commit_prune(inner: &mut CoordinatorInner, commit: PruneCommit, volumes_dir: &Path, effects: &mut TransitionEffects) {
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
                && slot.supports_live_stream(&cfg_snap.index)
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
                        && slot.supports_live_stream(&cfg_snap.index)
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
                        && slot.supports_live_stream(&cfg_snap.index);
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

pub(in crate::volume_manager) fn on_stream_attached(inner: &mut CoordinatorInner, attached: StreamAttached, volumes_dir: &Path) -> TransitionEffects {
    let StreamAttached { volume_id, generation, journal_uuid, mut persist_manifest, target_snapshot, handle } = attached;
    let mut effects = TransitionEffects::default();
    let Some(idx) = inner.slots.iter().position(|s| {
        s.volume_id == volume_id
            && s.generation == generation
            && s.live_stream_allowed()
            && s.supports_live_stream(&inner.config.index)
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

pub(in crate::volume_manager) fn on_stream_unavailable(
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
            && s.supports_live_stream(&inner.config.index)
            && !s.cancel_token.load(Ordering::SeqCst)
    }) else {
        return effects;
    };
    let slot = &mut inner.slots[idx];
    let changed = slot.journal_uuid != journal_uuid;
    let was_live_observed = slot.network_live_events_observed;
    let had_stream = slot.attached_stream.is_some();
    let mode_changed = !slot.stream_unavailable || was_live_observed || had_stream;
    slot.journal_uuid = journal_uuid;
    slot.attached_stream = None;
    slot.stream_snapshot = None;
    slot.network_live_events_observed = false;
    slot.stream_unavailable = true;
    effects.streams_to_stop.retain(|stop| stop.volume_id != volume_id);
    if let Some(stale) = inner.streams.remove(volume_id) {
        effects.handles_to_drop.push(stale.handle);
    }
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
pub(in crate::volume_manager) fn on_journal_invalidated(inner: &mut CoordinatorInner, volume_id: &str, generation: u64, volumes_dir: &Path) -> TransitionEffects {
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

/// 一批事件已写入卷分片：推进检查点（若存在）并标记缓存待落盘。
pub(in crate::volume_manager) fn on_events_applied(
    inner: &mut CoordinatorInner,
    volume_id: &str,
    generation: u64,
    applied_id: Option<u64>,
    applied_events: usize,
    changed: bool,
    mark_live_observed: bool,
) -> TransitionEffects {
    let mut effects = TransitionEffects::default();
    let mut newly_observed = false;
    let mut matched = false;
    if let Some(slot) = inner
        .slots
        .iter_mut()
        .find(|s| s.volume_id == volume_id && s.generation == generation && s.live_stream_allowed())
    {
        matched = true;
        if let Some(id) = applied_id {
            slot.last_event_id = Some(id);
        }
        if changed || applied_id.is_some() {
            slot.entry_count = slot.store.len() as u64;
            slot.dirty_cache = true;
            slot.cache_seq = slot.cache_seq.wrapping_add(1);
            slot.cache_persistence.applied_events =
                slot.cache_persistence.applied_events.saturating_add(applied_events);
            if slot.state == VolumeState::NeedsConfirmation {
                slot.dirty_upper_bound = true;
            }
        }
        if mark_live_observed
            && slot.kind == VolumeKind::Network
            && applied_events > 0
            && !slot.network_live_events_observed
        {
            slot.network_live_events_observed = true;
            newly_observed = true;
        }
    }
    if matched && (changed || newly_observed) {
        effects.notify = inner.on_status_change.clone();
    }
    effects
}

/// 网络卷事件流出现丢事件/重建流窗口：
/// 仅当该卷开启了定时重扫兜底且距上次触发超过自适应冷却期时，安排一次后台兜底重扫；
/// 定时重扫为关闭时绝不擅自扫描网络共享。
pub(in crate::volume_manager) fn on_network_stream_gap(
    inner: &mut CoordinatorInner,
    volume_id: &str,
    generation: u64,
    now: Instant,
) -> TransitionEffects {
    let cfg_snap = inner.config.clone();
    let mut effects = TransitionEffects::default();
    let Some(slot) = inner.slots.iter_mut().find(|s| {
        s.volume_id == volume_id
            && s.generation == generation
            && s.kind == VolumeKind::Network
            && s.state == VolumeState::Online
            && s.pending_confirm_reason.is_none()
            && !s.cancel_token.load(Ordering::SeqCst)
    }) else {
        return effects;
    };
    if cfg_snap
        .index
        .effective_volume_rescan_minutes(&slot.configured_path)
        .is_none()
    {
        return effects;
    }
    let cooldown = Duration::from_secs(300).max(
        slot.last_scan_duration
            .unwrap_or_default()
            .saturating_mul(5),
    );
    if slot
        .last_rescan_triggered
        .is_some_and(|at| now.saturating_duration_since(at) < cooldown)
    {
        return effects;
    }
    let target_snapshot = VolumeScopeSnapshot::from_config(
        &cfg_snap,
        Path::new(&slot.configured_path),
        Path::new(&slot.active_configured_path),
    );
    prepare_slot_for_scan(slot, &cfg_snap, target_snapshot, now, &mut effects);
    effects.notify = inner.on_status_change.clone();
    effects
}

pub(in crate::volume_manager) fn on_cache_save_finished(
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
pub(in crate::volume_manager) fn plan_persist(inner: &mut CoordinatorInner, volumes_dir: &Path, now: Instant, only_due: bool) -> TransitionEffects {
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

