use super::*;

/// 卷槽位的同步外部事件。调用方在锁外备好挂载表与对账输入，`transition` 在单次写锁内完成全部决策：
/// 挂载/卸载通知不再「先改标志、放锁、再对账」，两段之间的空窗里不会插入别的对账。
#[derive(Clone, Copy)]
pub(in crate::volume_manager) enum SlotEvent<'a> {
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
    /// 系统休眠唤醒：重接在线网络卷实时事件流，跨休眠断线重连后恢复变更通知。
    SystemDidWake,
}

impl SlotEvent<'_> {
    /// 需要先在锁外备好对账输入的事件
    pub(in crate::volume_manager) fn reconciles(&self) -> bool {
        matches!(
            self,
            SlotEvent::Mounted { .. }
                | SlotEvent::DidUnmount { .. }
                | SlotEvent::MountsRefreshed
                | SlotEvent::ConfigUpdated { .. }
        )
    }

    /// 需要当前挂载表的事件；其余事件只依据槽位已有信息决策，不必探测挂载表
    pub(in crate::volume_manager) fn needs_mounts(&self) -> bool {
        self.reconciles()
            || matches!(
                self,
                SlotEvent::Rescan { .. } | SlotEvent::Confirm { .. } | SlotEvent::ConfirmAll
            )
    }
}

pub(in crate::volume_manager) struct TransitionCtx<'a> {
    pub(in crate::volume_manager) mounts: &'a [MountedFsInfo],
    pub(in crate::volume_manager) volumes_dir: &'a Path,
    pub(in crate::volume_manager) now: Instant,
    pub(in crate::volume_manager) inputs: ReconcileInputs,
    /// 为 false 时即使输入过期也照常决策：重试用尽后退回到与备料时刻一致的结果，保证事件不被丢弃
    pub(in crate::volume_manager) require_current_inputs: bool,
}

/// 对账输入在备料到上锁之间已过期，调用方应重新备料后再试
#[derive(Debug)]
pub(in crate::volume_manager) struct StaleInputs;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::volume_manager) struct EventOutcome {
    /// 事件实际作用到的卷数（启动扫描、取消、清除缓存等），供公开接口返回
    pub(in crate::volume_manager) accepted: u32,
    /// 本次对账从磁盘缓存载入的条目数
    pub(in crate::volume_manager) loaded_entries: u64,
}

pub(in crate::volume_manager) struct Transition {
    pub(in crate::volume_manager) effects: TransitionEffects,
    pub(in crate::volume_manager) outcome: EventOutcome,
}

impl Transition {
    pub(in crate::volume_manager) fn new(effects: TransitionEffects) -> Self {
        Self { effects, outcome: EventOutcome::default() }
    }

    pub(in crate::volume_manager) fn accepted(effects: TransitionEffects, accepted: u32) -> Self {
        Self { effects, outcome: EventOutcome { accepted, loaded_entries: 0 } }
    }

    pub(in crate::volume_manager) fn loaded(effects: TransitionEffects, loaded_entries: u64) -> Self {
        Self { effects, outcome: EventOutcome { accepted: 0, loaded_entries } }
    }
}

/// 纯同步状态转移：只读写协调器内存状态并产出副作用，不做文件、挂载表或 IOKit 访问，也不释放锁
pub(in crate::volume_manager) fn transition(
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
        SlotEvent::SystemDidWake => on_system_did_wake(inner),
        SlotEvent::Mounted { .. }
        | SlotEvent::DidUnmount { .. }
        | SlotEvent::MountsRefreshed
        | SlotEvent::ConfigUpdated { .. } => unreachable!("reconciling events are handled above"),
    })
}

/// 备料、上锁、转移。输入过期时重新备料，最多重试 `MAX_STALE_RETRIES` 次；最后一次不再复核，按备料时的结果决策。
pub(in crate::volume_manager) fn apply_event(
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
pub(in crate::volume_manager) fn reconcile_current_targets(
    inner: &mut CoordinatorInner,
    ctx: &mut TransitionCtx<'_>,
    force_retry_missing: bool,
    newly_added_paths: &HashSet<String>,
) -> Transition {
    let mut effects = TransitionEffects::default();
    let loaded_entries = reconcile_into(inner, ctx, force_retry_missing, newly_added_paths, &mut effects);
    Transition::loaded(effects, loaded_entries)
}

pub(in crate::volume_manager) fn reconcile_into(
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

pub(in crate::volume_manager) fn on_mounted(inner: &mut CoordinatorInner, mount_path: &Path, ctx: &mut TransitionCtx<'_>) -> Transition {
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

pub(in crate::volume_manager) fn on_did_unmount(inner: &mut CoordinatorInner, mount_path: &Path, ctx: &mut TransitionCtx<'_>) -> Transition {
    for slot in &mut inner.slots {
        if slot.matches_mount_path(mount_path) {
            slot.unmounting_until = None;
        }
    }
    reconcile_current_targets(inner, ctx, false, &HashSet::new())
}

pub(in crate::volume_manager) fn on_will_unmount(inner: &mut CoordinatorInner, mount_path: &Path, ctx: &TransitionCtx<'_>) -> Transition {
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
            slot.stream_unavailable = false;
            slot.network_live_events_observed = false;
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
pub(in crate::volume_manager) fn on_config_updated(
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

    let prev_network_live_watch = inner.config.index.network_live_watch;
    let new_network_live_watch = new_config.index.network_live_watch;
    if prev_network_live_watch != new_network_live_watch {
        for slot in &mut inner.slots {
            if slot.kind == VolumeKind::Network {
                slot.stream_unavailable = false;
                if !new_network_live_watch {
                    slot.network_live_events_observed = false;
                }
            }
        }
    }

    inner.config = new_config;
    ctx.inputs.partition = Some(crate::volumes::PathPartition { primary_paths, mounted_targets: targets });
    let loaded_entries = reconcile_into(inner, ctx, false, &newly_added_paths, &mut effects);

    if manifest_dirty {
        effects.save_manifest = true;
    }
    if !removed_ids.is_empty()
        || (prev_network_live_watch != new_network_live_watch
            && inner.slots.iter().any(|s| s.kind == VolumeKind::Network))
    {
        effects.notify = inner.on_status_change.clone();
    }
    Transition::loaded(effects, loaded_entries)
}


pub(in crate::volume_manager) fn on_start_scan(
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

pub(in crate::volume_manager) fn on_confirm_all(inner: &mut CoordinatorInner, ctx: &TransitionCtx<'_>) -> Transition {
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
pub(in crate::volume_manager) fn on_cancel_scan(inner: &mut CoordinatorInner, path_or_id: &str, ctx: &TransitionCtx<'_>) -> Transition {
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
        if reason.allows_live_stream() && slot.supports_live_stream(&cfg_snap.index) {
            enqueue_attach_stream_for_slot(slot, target_snapshot, true, &cfg_snap.index, &mut effects);
        }
    } else {
        slot.state = VolumeState::Online;
        if slot.supports_live_stream(&cfg_snap.index) {
            enqueue_attach_stream_for_slot(slot, target_snapshot, true, &cfg_snap.index, &mut effects);
        }
    }

    effects.save_manifest |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, &mut effects);
    effects.notify = inner.on_status_change.clone();
    Transition::accepted(effects, 1)
}

pub(in crate::volume_manager) fn on_clear_cache(inner: &mut CoordinatorInner, path_or_id: &str, ctx: &TransitionCtx<'_>) -> Transition {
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


/// 将用户配置的开关与分钟数换算为周期重扫基础间隔；关闭或非正值返回 `None`，并使用饱和乘法防止极端手工配置溢出。
pub(in crate::volume_manager) fn effective_network_rescan_interval(enabled: bool, minutes: u64) -> Option<Duration> {
    if !enabled || minutes == 0 {
        return None;
    }
    Some(Duration::from_secs(minutes.saturating_mul(60)))
}

/// 判断在线网络卷是否到达周期重扫时机：仅允许干净 `Online` 且无待确认原因的网络卷触发，
/// 在用户配置间隔基础上引入上次扫描耗时 5 倍的自适应冷却（上限 6 小时）。
/// 网络卷定时重扫：对到期的在线网络卷槽位发起扫描。网络卷没有可回放的持久事件日志，
/// 只能靠定期全量扫描发现远端改动；到期判定含按上次扫描耗时自适应的冷却期。
pub(in crate::volume_manager) fn network_rescan_tick(inner: &mut CoordinatorInner, now: Instant, now_unix: u64) -> TransitionEffects {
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
pub(in crate::volume_manager) fn slot_rescan_due(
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

pub(in crate::volume_manager) fn network_slot_rescan_due(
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

/// 系统唤醒时重建在线网络卷 FSEvents 流：睡眠重连 SMB 后，旧路径流可能失活，
/// 重新挂流可恢复实时监听且保留本会话已观测到实时通知的状态。
pub(in crate::volume_manager) fn on_system_did_wake(inner: &mut CoordinatorInner) -> Transition {
    let cfg_snap = inner.config.clone();
    let mut effects = TransitionEffects::default();
    if !cfg_snap.index.network_live_watch {
        return Transition::new(effects);
    }
    for slot in &mut inner.slots {
        if slot.kind == VolumeKind::Network
            && slot.live_stream_allowed()
            && slot.active_mount_root.is_some()
        {
            slot.stream_unavailable = false;
            let target_snapshot = VolumeScopeSnapshot::from_config(
                &cfg_snap,
                Path::new(&slot.configured_path),
                Path::new(&slot.active_configured_path),
            );
            enqueue_attach_stream_for_slot(
                slot,
                target_snapshot,
                false,
                &cfg_snap.index,
                &mut effects,
            );
        }
    }
    Transition::new(effects)
}

