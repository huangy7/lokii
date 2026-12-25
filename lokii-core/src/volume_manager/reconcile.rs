use super::*;

pub(in crate::volume_manager) struct PreloadedCache {
    pub(in crate::volume_manager) compact: CompactIndex,
    pub(in crate::volume_manager) checkpoint: Option<cache::Checkpoint>,
}

/// 对账所需、必须在锁外备好的输入：挂载路径划分（读取 /Volumes 入口符号链接，挂起的网络卷上可能阻塞）
/// 与按需预读的分片缓存（磁盘读取与解码）。记录备料时依据的配置与 manifest 路径集合，
/// 转移在写锁内据此复核输入是否仍然对应当前状态，过期则由调用方重新备料，决策本身不做任何 I/O。
#[derive(Default)]
pub(in crate::volume_manager) struct ReconcileInputs {
    pub(in crate::volume_manager) partition: Option<crate::volumes::PathPartition>,
    pub(in crate::volume_manager) basis_index: Option<IndexConfig>,
    pub(in crate::volume_manager) basis_manifest_paths: Vec<String>,
    pub(in crate::volume_manager) preloaded: HashMap<String, PreloadedCache>,
    /// 已检查过磁盘缓存文件的卷 ID（无论文件是否存在），用于区分「没有缓存」与「没来得及预读」
    pub(in crate::volume_manager) probed: HashSet<String>,
}

pub(in crate::volume_manager) fn manifest_path_keys(manifest: &VolumeManifest) -> Vec<String> {
    let mut keys: Vec<String> = manifest
        .records
        .iter()
        .map(|r| r.configured_path.to_ascii_lowercase())
        .collect();
    keys.sort();
    keys
}

/// 对账可能需要从磁盘载入缓存的卷 ID：目标当前挂载身份，以及 manifest 记录的旧身份与其重挂后的身份
pub(in crate::volume_manager) fn reconcile_cache_candidates(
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
pub(in crate::volume_manager) fn gather_reconcile_inputs(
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
    pub(in crate::volume_manager) fn is_current_for(&self, inner: &CoordinatorInner, config: &AppConfig, mounts: &[MountedFsInfo]) -> bool {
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

pub(in crate::volume_manager) fn join_mount_subpath(mount_root: &Path, subpath: &str) -> String {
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

pub(in crate::volume_manager) fn build_identity_for_mount(m: &MountedFsInfo, subpath: &str) -> (VolumeKind, VolumeIdentity) {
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

pub(in crate::volume_manager) fn match_mount_for_identity<'a>(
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

pub(in crate::volume_manager) fn resolve_mounted_for_target(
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
    } else {
        let rec = existing_record?;
        (&rec.identity, &rec.subpath, &rec.display_name)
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

pub(in crate::volume_manager) fn cancel_slot_work(slot: &mut VolumeSlot, effects: &mut TransitionEffects) {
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

pub(in crate::volume_manager) fn config_matches_serial_scan_paths(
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

pub(in crate::volume_manager) fn prepare_slot_for_scan(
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
        network_live_watch: config.index.network_live_watch,
        scanned_count: Arc::clone(&slot.scanned_count),
        cancel: Arc::clone(&slot.cancel_token),
    }));
}

pub(in crate::volume_manager) fn enqueue_attach_stream_for_slot(
    slot: &mut VolumeSlot,
    target_snapshot: VolumeScopeSnapshot,
    require_journal_verify: bool,
    index: &IndexConfig,
    effects: &mut TransitionEffects,
) {
    // 本次挂载会话已确认该卷没有事件日志，或当前配置未启用该卷实时流：
    // 卷离线或配置开关重新开启时会清除 unavailable 标记，再照常挂接。
    if slot.stream_unavailable || !slot.supports_live_stream(index) {
        return;
    }
    let mount_root = slot
        .active_mount_root
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&slot.active_configured_path));
    stop_attached_stream(slot, effects);
    slot.stream_snapshot = Some(target_snapshot.clone());
    let is_local = slot.kind == VolumeKind::LocalExternal;
    effects.tasks.push(WorkerTask::AttachStream(AttachStreamJob {
        volume_id: slot.volume_id.clone(),
        generation: slot.generation,
        kind: slot.kind,
        mount_root,
        subpath: slot.subpath.clone(),
        fstype: slot.fstype.clone(),
        active_path: PathBuf::from(&slot.active_configured_path),
        since_event_id: if is_local { slot.last_event_id } else { None },
        stored_journal_uuid: if is_local { slot.journal_uuid.clone() } else { None },
        require_journal_verify: is_local && require_journal_verify,
        target_snapshot,
        cancel: Arc::clone(&slot.cancel_token),
        store: slot.store.clone(),
        network_capture: None,
    }));
}

pub(in crate::volume_manager) fn enqueue_prune_for_slot(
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

fn resolved_mount_url(res: &ResolvedMountMatch) -> Option<String> {
    if res.kind == VolumeKind::Network {
        crate::volumes::build_sanitized_mount_url(&res.fstype, &res.from_name)
    } else {
        None
    }
}

pub(in crate::volume_manager) fn bind_resolved_mount_for_scan(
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
        if let Some(url) = resolved_mount_url(resolved) {
            slot.mount_url = Some(url);
        }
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
pub(in crate::volume_manager) fn resolve_record_scope_on_load(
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
        let mut claimed = VolumeScopeSnapshot::from_config(
            config,
            Path::new(&rec.configured_path),
            Path::new(active_configured_path),
        );
        claimed.filter_rules_version = 0;
        // 旧指纹只能证明精确名称规则已经应用；新增通配规则仍需裁剪。
        claimed.exclude_globs.clear();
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

pub(in crate::volume_manager) fn reset_slot_for_volume_swap(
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
    slot.mount_url = resolved_mount_url(res);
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
    slot.network_live_events_observed = false;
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
            if slot.mount_url.is_none() {
                slot.mount_url = rec.mount_url.clone();
            }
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

pub(in crate::volume_manager) fn resolve_slot_mount(slot: &VolumeSlot, mounts: &[MountedFsInfo]) -> Option<ResolvedMountMatch> {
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
pub(in crate::volume_manager) fn reconcile_offline_slot_scope(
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
pub(in crate::volume_manager) struct SlotOutcome {
    pub(in crate::volume_manager) loaded: u64,
    pub(in crate::volume_manager) manifest_changed: bool,
    pub(in crate::volume_manager) status_changed: bool,
}

/// 对账开始前槽位的可见状态，用于判定是否需要通知界面
pub(in crate::volume_manager) struct PrevSlot {
    pub(in crate::volume_manager) state: VolumeState,
    pub(in crate::volume_manager) active: Option<String>,
    pub(in crate::volume_manager) reason: Option<VolumeConfirmReason>,
    pub(in crate::volume_manager) live_watch_state: NetworkLiveWatchState,
}

/// 一轮对账共享的输入
pub(in crate::volume_manager) struct ReconcileCtx<'a> {
    pub(in crate::volume_manager) config: &'a AppConfig,
    pub(in crate::volume_manager) volumes_dir: &'a Path,
    pub(in crate::volume_manager) force_retry_missing: bool,
    pub(in crate::volume_manager) newly_added_paths: &'a HashSet<String>,
    pub(in crate::volume_manager) now: Instant,
}

/// 认领到的槽位：沿用现存槽位，或按 manifest 记录 / 当前挂载 / 待定路径新建（新建槽位一律从离线开始）
pub(in crate::volume_manager) struct ClaimedSlot {
    pub(in crate::volume_manager) slot: VolumeSlot,
    pub(in crate::volume_manager) loaded: u64,
    /// 认领过程中升级了持久化记录（旧版范围快照认领、缓存尚存而 manifest 丢失）
    pub(in crate::volume_manager) manifest_dirty: bool,
}

/// 槽位持久化记录与 manifest 中现存记录不同时才写入并要求落盘；
/// 卷状态等不持久化的字段变化不会触发写盘。待定路径槽位没有稳定身份，不进入 manifest。
pub(in crate::volume_manager) fn upsert_slot_record(manifest: &mut VolumeManifest, slot: &VolumeSlot) -> bool {
    if matches!(slot.identity, VolumeIdentity::PendingPath { .. }) {
        return false;
    }
    let record = slot.to_record();
    if manifest.records.contains(&record) {
        return false;
    }
    manifest.upsert(record);
    true
}

#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn claim_or_create_slot(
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
        let fresh_mount_url = resolved.as_ref().and_then(|res| resolved_mount_url(res));
        let mount_url = if fresh_mount_url.is_some() {
            if fresh_mount_url != rec.mount_url {
                manifest_dirty = true;
            }
            fresh_mount_url
        } else {
            rec.mount_url.clone()
        };
        VolumeSlot {
            active_mount_root: rec.active_mount_root,
            subpath: rec.subpath,
            fstype: rec.fstype,
            from_name: resolved
                .as_ref()
                .map(|r| r.from_name.clone())
                .unwrap_or_default(),
            mount_url,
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
    } else if let Some(res) = resolved {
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
            mount_url: resolved_mount_url(res),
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
#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn decide_mounted(
    inner: &mut CoordinatorInner,
    slot: &mut VolumeSlot,
    res: ResolvedMountMatch,
    prev: &PrevSlot,
    slot_manifest_dirty: bool,
    preloaded: &mut HashMap<String, PreloadedCache>,
    ctx: &ReconcileCtx<'_>,
    effects: &mut TransitionEffects,
) -> SlotOutcome {
    let mut outcome = SlotOutcome::default();
    let mut mount_url_updated = false;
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
        let new_mount_url = resolved_mount_url(&res);
        mount_url_updated = new_mount_url.is_some() && slot.mount_url != new_mount_url;
        let meta_changed = slot.display_name != res.display_name
            || slot.fstype != res.fstype
            || slot.subpath != res.subpath
            || mount_url_updated;
        slot.identity = res.identity;
        slot.kind = res.kind;
        slot.fstype = res.fstype;
        slot.from_name = res.from_name;
        if let Some(url) = new_mount_url {
            slot.mount_url = Some(url);
        }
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
    let needs_manifest_flush = slot_manifest_dirty || mount_url_updated;
    if needs_manifest_flush && !outcome.manifest_changed {
        outcome.manifest_changed |=
            persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
    }
    outcome
}

/// 已挂载但没有分片缓存：首次见到的卷需用户确认首扫，设置页刚加入的路径直接开扫，
/// 上次扫描已判定根不可用的同一挂载保持缺失，避免反复无效重扫。
pub(in crate::volume_manager) fn decide_uncached(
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
pub(in crate::volume_manager) fn decide_cached_scope(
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
    let diff = diff_volume_scope(old_snap, &target_snapshot, slot.dirty_upper_bound);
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

                if merged.allows_live_stream() && slot.supports_live_stream(&ctx.config.index)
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
                            &ctx.config.index,
                            effects,
                        );
                    }
                } else {
                    stop_attached_stream(slot, effects);
                    slot.stream_snapshot = None;
                    slot.network_live_events_observed = false;
                }

                manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
            }
            VolumeScopeAction::PruneOnly => {
                let blocked_by_higher = slot
                    .pending_confirm_reason
                    .is_some_and(|r| r != VolumeConfirmReason::FilterWidened);
                let clear_widened = !blocked_by_higher;
                let reattach_after =
                    !blocked_by_higher && slot.supports_live_stream(&ctx.config.index);

                if slot.store.is_empty() {
                    slot.scope_snapshot = Some(target_snapshot.clone());
                    slot.dirty_upper_bound = false;
                    slot.in_flight_prune_snapshot = None;
                    if clear_widened {
                        slot.pending_confirm_reason = None;
                        slot.state = VolumeState::Online;
                        if slot.supports_live_stream(&ctx.config.index) {
                            if slot.attached_stream.is_none() {
                                enqueue_attach_stream_for_slot(
                                    slot,
                                    target_snapshot,
                                    true,
                                    &ctx.config.index,
                                    effects,
                                );
                            }
                        } else {
                            stop_attached_stream(slot, effects);
                            slot.stream_snapshot = None;
                            slot.network_live_events_observed = false;
                            slot.stream_unavailable = false;
                        }
                    } else {
                        slot.state = VolumeState::NeedsConfirmation;
                        stop_attached_stream(slot, effects);
                        slot.stream_snapshot = None;
                        slot.network_live_events_observed = false;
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
                    slot.network_live_events_observed = false;
                    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
                } else {
                    slot.state = VolumeState::Online;
                    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);
                    if slot.supports_live_stream(&ctx.config.index) {
                        if slot.attached_stream.is_none() {
                            enqueue_attach_stream_for_slot(
                                slot,
                                target_snapshot,
                                true,
                                &ctx.config.index,
                                effects,
                            );
                        }
                    } else {
                        stop_attached_stream(slot, effects);
                        slot.stream_snapshot = None;
                        slot.network_live_events_observed = false;
                        slot.stream_unavailable = false;
                    }
                }
            }
        }
    }

    manifest_changed
}

/// 已挂载且有缓存但缺少范围快照（旧版未认领或 manifest 损坏）：不做自动回退，按有效原因决定能否挂接事件流
pub(in crate::volume_manager) fn decide_unclaimed_cache(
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

    if reason.allows_live_stream() && slot.supports_live_stream(&ctx.config.index) {
        let stream_matches = slot.attached_stream.is_some()
            && slot
                .stream_snapshot
                .as_ref()
                .is_some_and(|s| s.semantically_eq(&target_snapshot));
        if !stream_matches {
            enqueue_attach_stream_for_slot(slot, target_snapshot, true, &ctx.config.index, effects);
        }
    } else {
        stop_attached_stream(slot, effects);
        slot.stream_snapshot = None;
        slot.network_live_events_observed = false;
    }

    manifest_changed |= persist_slot_record(&mut inner.manifest, slot, ctx.volumes_dir, false, effects);

    manifest_changed
}

/// 卷未挂载（或处于卸载宽限期内）：停止在途工作转为离线，并按新配置调整离线分片范围
pub(in crate::volume_manager) fn decide_unmounted(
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
    slot.network_live_events_observed = false;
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

#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn reconcile_partition_locked(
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
            live_watch_state: slot.network_live_watch_state(&cfg_snap.index),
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
            Some(res) => decide_mounted(
                inner,
                &mut slot,
                res,
                &prev,
                slot_manifest_dirty,
                preloaded,
                &ctx,
                effects,
            ),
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
            || slot.network_live_watch_state(&cfg_snap.index) != prev.live_watch_state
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


/// 协调器认为已挂载（在线、扫描中、待确认、子路径缺失）的卷，其挂载点已不在挂载表中。
/// 对账后这类卷都会转为离线且清空挂载点，因此不会在每次轮询中反复触发
pub(in crate::volume_manager) fn slots_believe_vanished_mounts(slots: &[VolumeSlot], mounts: &[MountedFsInfo]) -> bool {
    slots.iter().any(|slot| {
        slot.state != VolumeState::Offline
            && slot.active_mount_root.as_deref().is_some_and(|root| {
                !mounts
                    .iter()
                    .any(|m| paths_equal_ci(Path::new(&m.mount_point), Path::new(root)))
            })
    })
}

