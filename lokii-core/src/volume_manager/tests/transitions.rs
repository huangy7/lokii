use super::*;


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
    let default_index = IndexConfig::default();
    let mut effects = TransitionEffects::default();
    enqueue_attach_stream_for_slot(&mut slot, snap.clone(), true, &default_index, &mut effects);
    assert!(effects.tasks.is_empty(), "同一挂载会话内不重复挂接，避免误判日志失效");

    slot.stream_unavailable = false;
    enqueue_attach_stream_for_slot(&mut slot, snap, true, &default_index, &mut effects);
    assert!(matches!(effects.tasks.as_slice(), [WorkerTask::AttachStream(_)]), "重新挂载后照常校验挂接");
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
            WorkerEvent::ScanSucceeded(Box::new(ScanSuccess {
                job,
                compact,
                scan_duration: Duration::from_secs(1),
                event_id: 9,
                journal_uuid: None,
                network_capture: None,
            })),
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
        (
            "事件已写入",
            WorkerEvent::EventsApplied {
                volume_id: vid.clone(),
                generation: stale_gen,
                applied_id: Some(99),
                applied_events: 3,
                changed: false,
                mark_live_observed: false,
            },
        ),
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
                network_capture: None,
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

fn pure_network_mount() -> MountedFsInfo {
    MountedFsInfo {
        mount_point: "/Volumes/NAS".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/Share".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 2_000_000,
        volume_name: "NAS".to_string(),
    }
}

fn pure_network_identity() -> VolumeIdentity {
    build_identity_for_mount(&pure_network_mount(), "").1
}

fn pure_network_config(live_watch: bool) -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec!["/Volumes/NAS".to_string()];
    cfg.index.network_live_watch = live_watch;
    cfg
}

fn pure_cached_network_slot(config: &AppConfig) -> VolumeSlot {
    let snapshot = VolumeScopeSnapshot::from_config(config, Path::new("/Volumes/NAS"), Path::new("/Volumes/NAS"));
    let vid = pure_network_identity().volume_id();
    let store = IndexStore::new();
    store.replace_compact(
        CompactIndex::from_entries(vec![make_entry("readme.md", "/Volumes/NAS/readme.md", false)]).unwrap(),
    );
    VolumeSlot {
        display_name: "NAS".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/Share".to_string(),
        entry_count: 1,
        has_cache: true,
        scope_snapshot: Some(snapshot),
        ..VolumeSlot::for_test(vid, "/Volumes/NAS", VolumeKind::Network, pure_network_identity(), store)
    }
}

#[test]
fn network_live_watch_attaches_only_when_enabled_and_toggles_without_rescan() {
    let now = Instant::now();
    let mounts = [base_mounts(), vec![pure_network_mount()]].concat();

    // 1. Reconcile with network_live_watch == true -> attaches network stream, state Listening
    let enabled_cfg = pure_network_config(true);
    let slot_on = pure_cached_network_slot(&enabled_cfg);
    let mut inner_on = pure_inner(enabled_cfg.clone(), vec![slot_on]);
    let attach_fx = pure_transition(&mut inner_on, SlotEvent::MountsRefreshed, &mounts, now).effects;
    assert_eq!(task_kinds(&attach_fx), ["attach"]);
    assert_eq!(
        inner_on.slots[0].network_live_watch_state(&inner_on.config.index),
        NetworkLiveWatchState::Listening
    );
    assert!(matches!(
        attach_fx.tasks[0],
        WorkerTask::AttachStream(ref j)
            if j.kind == VolumeKind::Network && j.since_event_id.is_none() && j.stored_journal_uuid.is_none()
    ));

    // Simulate stream attached & live events observed -> Active
    inner_on.slots[0].attached_stream = Some(1);
    let vid = inner_on.slots[0].volume_id.clone();
    inner_on.slots[0].network_live_events_observed = true;

    // 2. Toggle network_live_watch OFF -> stops stream, resets observed flag, notifies UI, 0 scans
    let disabled_cfg = pure_network_config(false);
    let off_fx = pure_transition(
        &mut inner_on,
        SlotEvent::ConfigUpdated { config: &disabled_cfg },
        &mounts,
        now,
    )
    .effects;
    assert!(off_fx.tasks.is_empty(), "关闭开关不得触发扫描或重挂流");
    assert_eq!(off_fx.streams_to_stop.len(), 1);
    assert!(inner_on.slots[0].attached_stream.is_none());
    assert!(!inner_on.slots[0].network_live_events_observed);
    assert_eq!(
        inner_on.slots[0].network_live_watch_state(&inner_on.config.index),
        NetworkLiveWatchState::Disabled
    );
    assert!(off_fx.notify.is_some());

    // 3. Reconcile while disabled -> stays unattached; mark stream_unavailable to verify ON clears it
    let still_off = pure_transition(&mut inner_on, SlotEvent::MountsRefreshed, &mounts, now).effects;
    assert!(still_off.tasks.is_empty());

    inner_on.slots[0].stream_unavailable = true;
    // 4. Toggle network_live_watch ON -> clears stream_unavailable, attaches stream immediately, 0 scans
    let on_fx = pure_transition(
        &mut inner_on,
        SlotEvent::ConfigUpdated { config: &enabled_cfg },
        &mounts,
        now,
    )
    .effects;
    assert_eq!(task_kinds(&on_fx), ["attach"]);
    assert!(!inner_on.slots[0].stream_unavailable);
    assert_eq!(
        inner_on.slots[0].network_live_watch_state(&inner_on.config.index),
        NetworkLiveWatchState::Listening
    );
    assert!(on_fx.notify.is_some());
    assert_eq!(inner_on.slots[0].volume_id, vid);
}

#[test]
fn network_events_applied_keeps_event_id_none_transitions_to_active_and_avoids_dirty_on_noop() {
    let now = Instant::now();
    let cfg = pure_network_config(true);
    let slot = VolumeSlot {
        attached_stream: Some(1),
        ..pure_cached_network_slot(&cfg)
    };
    let vid = slot.volume_id.clone();
    let mut inner = pure_inner(cfg.clone(), vec![slot]);

    // First live observation with no net index mutation (changed == false): transitions Listening -> Active,
    // notifies UI, keeps last_event_id == None, and does NOT dirty cache.
    let noop_live = pure_complete(
        &mut inner,
        WorkerEvent::EventsApplied {
            volume_id: vid.clone(),
            generation: 1,
            applied_id: None,
            applied_events: 2,
            changed: false,
            mark_live_observed: true,
        },
        now,
    );
    assert!(inner.slots[0].last_event_id.is_none());
    assert!(inner.slots[0].network_live_events_observed);
    assert!(!inner.slots[0].dirty_cache);
    assert_eq!(
        inner.slots[0].network_live_watch_state(&cfg.index),
        NetworkLiveWatchState::Active
    );
    assert!(noop_live.notify.is_some());

    // Subsequent live observation with changed == false: already Active, silent no-op.
    let repeat_noop = pure_complete(
        &mut inner,
        WorkerEvent::EventsApplied {
            volume_id: vid.clone(),
            generation: 1,
            applied_id: None,
            applied_events: 1,
            changed: false,
            mark_live_observed: true,
        },
        now,
    );
    assert!(repeat_noop.notify.is_none());
    assert!(!inner.slots[0].dirty_cache);

    // Real mutation with changed == true: dirties cache & notifies UI, still keeps last_event_id == None.
    let changed_live = pure_complete(
        &mut inner,
        WorkerEvent::EventsApplied {
            volume_id: vid,
            generation: 1,
            applied_id: None,
            applied_events: 1,
            changed: true,
            mark_live_observed: true,
        },
        now,
    );
    assert!(inner.slots[0].last_event_id.is_none());
    assert!(inner.slots[0].dirty_cache);
    assert!(changed_live.notify.is_some());
}

#[test]
fn network_stream_gap_respects_rescan_setting_and_cooldown() {
    let now = Instant::now();

    // When periodic rescan is Off -> NetworkStreamGap must do nothing
    let cfg_off = pure_network_config(true);
    let slot_off = pure_cached_network_slot(&cfg_off);
    let vid_off = slot_off.volume_id.clone();
    let mut inner_off = pure_inner(cfg_off, vec![slot_off]);
    let gap_off = pure_complete(
        &mut inner_off,
        WorkerEvent::NetworkStreamGap {
            volume_id: vid_off,
            generation: 1,
        },
        now,
    );
    assert!(gap_off.tasks.is_empty());
    assert_eq!(inner_off.slots[0].state, VolumeState::Online);

    // When periodic rescan is enabled -> triggers scan once, then blocks inside cooldown
    let mut cfg_on = pure_network_config(true);
    cfg_on.index.network_rescan_enabled = true;
    cfg_on.index.network_rescan_minutes = 60;
    let mut slot_on = pure_cached_network_slot(&cfg_on);
    slot_on.last_scan_duration = Some(Duration::from_secs(10));
    let vid_on = slot_on.volume_id.clone();
    let mut inner_on = pure_inner(cfg_on, vec![slot_on]);

    let gap_first = pure_complete(
        &mut inner_on,
        WorkerEvent::NetworkStreamGap {
            volume_id: vid_on.clone(),
            generation: 1,
        },
        now,
    );
    assert_eq!(task_kinds(&gap_first), ["scan"]);
    assert_eq!(inner_on.slots[0].state, VolumeState::Syncing);

    // Reset back to Online inside 300s cooldown -> second gap suppressed
    inner_on.slots[0].state = VolumeState::Online;
    let gen_after = inner_on.slots[0].generation;
    let gap_cooldown = pure_complete(
        &mut inner_on,
        WorkerEvent::NetworkStreamGap {
            volume_id: vid_on.clone(),
            generation: gen_after,
        },
        now + Duration::from_secs(100),
    );
    assert!(gap_cooldown.tasks.is_empty());

    // After cooldown expires -> gap rescan allowed again
    let gap_after = pure_complete(
        &mut inner_on,
        WorkerEvent::NetworkStreamGap {
            volume_id: vid_on,
            generation: gen_after,
        },
        now + Duration::from_secs(301),
    );
    assert_eq!(task_kinds(&gap_after), ["scan"]);
}

#[test]
fn system_did_wake_reattaches_network_stream_preserving_observed_and_unmount_resets_it() {
    let now = Instant::now();
    let cfg = pure_network_config(true);
    let slot = VolumeSlot {
        attached_stream: Some(1),
        network_live_events_observed: true,
        stream_unavailable: true,
        ..pure_cached_network_slot(&cfg)
    };
    let mounts = [base_mounts(), vec![pure_network_mount()]].concat();
    let mut inner = pure_inner(cfg, vec![slot]);

    // Wake reattaches network stream, clears stream_unavailable, and preserves observed state
    let wake_fx = pure_transition(&mut inner, SlotEvent::SystemDidWake, &mounts, now).effects;
    assert_eq!(task_kinds(&wake_fx), ["attach"]);
    assert!(!inner.slots[0].stream_unavailable);
    assert!(inner.slots[0].network_live_events_observed);
    assert_eq!(
        inner.slots[0].network_live_watch_state(&inner.config.index),
        NetworkLiveWatchState::Active
    );

    // WillUnmount -> goes offline & resets network_live_events_observed
    let unmount_fx = pure_transition(
        &mut inner,
        SlotEvent::WillUnmount {
            mount_path: Path::new("/Volumes/NAS"),
        },
        &mounts,
        now,
    )
    .effects;
    assert!(unmount_fx.notify.is_some());
    assert_eq!(inner.slots[0].state, VolumeState::Offline);
    assert!(!inner.slots[0].network_live_events_observed);
    assert_eq!(
        inner.slots[0].network_live_watch_state(&inner.config.index),
        NetworkLiveWatchState::Disabled
    );
}

#[test]
fn network_live_watch_disabled_in_initial_scan_confirm_and_stream_unavailable_cleans_up() {
    let now = Instant::now();
    let cfg = pure_network_config(true);
    let mut slot = pure_cached_network_slot(&cfg);
    slot.state = VolumeState::NeedsConfirmation;
    slot.pending_confirm_reason = Some(VolumeConfirmReason::InitialScan);
    assert_eq!(
        slot.network_live_watch_state(&cfg.index),
        NetworkLiveWatchState::Disabled,
        "InitialScan without live stream must not report Listening"
    );

    // Online + live events observed, then StreamUnavailable arrives -> resets observed & stream
    let online_slot = VolumeSlot {
        attached_stream: Some(1),
        network_live_events_observed: true,
        ..pure_cached_network_slot(&cfg)
    };
    let vid = online_slot.volume_id.clone();
    let mut inner = pure_inner(cfg, vec![online_slot]);
    let fx = pure_complete(
        &mut inner,
        WorkerEvent::StreamUnavailable {
            volume_id: vid,
            generation: 1,
            journal_uuid: None,
            persist_manifest: false,
        },
        now,
    );
    assert!(fx.notify.is_some());
    assert!(inner.slots[0].stream_unavailable);
    assert!(inner.slots[0].attached_stream.is_none());
    assert!(!inner.slots[0].network_live_events_observed);
    assert_eq!(
        inner.slots[0].network_live_watch_state(&inner.config.index),
        NetworkLiveWatchState::Disabled
    );
}

#[test]
fn worker_queue_enqueue_preserves_network_scan_capture_on_redundant_attach() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let Some(stream) = fsevents::watch_network(&root, false, tx) else {
        return;
    };
    let queue = WorkerQueue::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let store = IndexStore::new();
    let snap = VolumeScopeSnapshot::from_config(&AppConfig::default(), &root, &root);

    let first = WorkerTask::AttachStream(AttachStreamJob {
        volume_id: "vol-net".into(),
        generation: 3,
        kind: VolumeKind::Network,
        mount_root: root.clone(),
        subpath: String::new(),
        fstype: "smbfs".into(),
        active_path: root.clone(),
        since_event_id: None,
        stored_journal_uuid: None,
        require_journal_verify: false,
        target_snapshot: snap.clone(),
        cancel: Arc::clone(&cancel),
        store: store.clone(),
        network_capture: Some(NetworkScanCapture {
            stream,
            rx,
            dirty_dirs: vec![root.join("Sub")],
            overflowed: true,
        }),
    });
    queue.enqueue(first);

    let redundant = WorkerTask::AttachStream(AttachStreamJob {
        volume_id: "vol-net".into(),
        generation: 3,
        kind: VolumeKind::Network,
        mount_root: root.clone(),
        subpath: String::new(),
        fstype: "smbfs".into(),
        active_path: root.clone(),
        since_event_id: None,
        stored_journal_uuid: None,
        require_journal_verify: false,
        target_snapshot: snap,
        cancel,
        store,
        network_capture: None,
    });
    queue.enqueue(redundant);

    let state = queue.state.lock();
    assert_eq!(state.queue.len(), 1);
    match &state.queue[0] {
        WorkerTask::AttachStream(job) => {
            let cap = job.network_capture.as_ref().expect("capture must be preserved");
            assert_eq!(cap.dirty_dirs, vec![root.join("Sub")]);
            assert!(cap.overflowed);
        }
        _ => panic!("expected AttachStream"),
    }
    drop(state);
    queue.shutdown();
}
