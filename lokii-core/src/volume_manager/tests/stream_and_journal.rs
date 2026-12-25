use super::*;


#[test]
fn volume_event_policy_table() {
    use fsevents::{
        HISTORY_DONE, IDS_WRAPPED, ITEM_CREATED, ITEM_REMOVED, KERNEL_DROPPED, MOUNT_CHANGED,
        MUST_SCAN_SUBDIRS, ROOT_CHANGED, USER_DROPPED,
    };
    let mut config = AppConfig::default();
    config.index.exclude = vec![];
    let active = Path::new("/Volumes/Disk/Work");
    let snap = VolumeScopeSnapshot::from_config(&config, Path::new("/Volumes/Disk"), active);
    let scope = VolumeStreamScope {
        mount_root: PathBuf::from("/Volumes/Disk"),
        active_root: active.to_path_buf(),
        filter: CompiledFilter::for_volume_snapshot(&snap, active),
        include_hidden: true,
    };
    let ev = |path: &str, flags: u32| fsevents::Event {
        path: PathBuf::from(path),
        flags,
        id: 1,
        inode: Some(9),
    };

    // 事件流级信号：外置卷无法随时全量对账，ID 回绕与内核丢事件一律升级为日志失效
    assert_eq!(volume_stream_signal(HISTORY_DONE), Some(VolumeEventAction::HistoryDone));
    assert_eq!(volume_stream_signal(IDS_WRAPPED), Some(VolumeEventAction::InvalidateJournal));
    assert_eq!(volume_stream_signal(KERNEL_DROPPED), Some(VolumeEventAction::InvalidateJournal));
    assert_eq!(volume_stream_signal(USER_DROPPED | MUST_SCAN_SUBDIRS), Some(VolumeEventAction::UserDropped));
    assert_eq!(volume_stream_signal(ITEM_CREATED), None);

    let never_probed = || -> SubpathRootState { panic!("非子路径根删移事件不得探测磁盘") };
    let cases: [(&str, u32, SubpathRootState, VolumeEventAction); 9] = [
        ("/Volumes/Disk", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::InvalidateJournal),
        ("/Volumes/Disk/Work", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::InvalidateJournal),
        ("/Volumes/Disk/Work/sub", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::Enqueue { flags: ITEM_CREATED, inode: None }),
        ("/Volumes/Disk/Other", MUST_SCAN_SUBDIRS, SubpathRootState::RootPresent, VolumeEventAction::Ignore),
        ("/Volumes/Disk/Work/a", MOUNT_CHANGED, SubpathRootState::RootPresent, VolumeEventAction::Ignore),
        ("/Volumes/Disk/Work", ITEM_REMOVED, SubpathRootState::RootMissing, VolumeEventAction::Enqueue { flags: ITEM_REMOVED, inode: None }),
        ("/Volumes/Disk/Work", ROOT_CHANGED, SubpathRootState::RootPresent, VolumeEventAction::InvalidateJournal),
        ("/Volumes/Disk/Work", ITEM_REMOVED, SubpathRootState::MountGone, VolumeEventAction::Ignore),
        ("/Volumes/Disk/Work/a.txt", ITEM_CREATED, SubpathRootState::RootPresent, VolumeEventAction::Enqueue { flags: ITEM_CREATED, inode: Some(9) }),
    ];
    for (path, flags, root_state, expected) in cases {
        let event = ev(path, flags);
        let action = classify_volume_change(&event, &scope, || root_state);
        assert_eq!(action, expected, "path={path} flags={flags:#x}");
    }
    assert_eq!(
        classify_volume_change(&ev("/Volumes/Disk/Work", ITEM_CREATED), &scope, never_probed),
        VolumeEventAction::Ignore
    );
    assert_eq!(
        classify_volume_change(&ev("/Volumes/Other/a", ITEM_CREATED), &scope, never_probed),
        VolumeEventAction::Ignore
    );

    // 整卷挂载点根的删移事件始终跳过：防卸载时误清离线缓存
    let whole_volume = VolumeStreamScope {
        active_root: PathBuf::from("/Volumes/Disk"),
        ..scope
    };
    assert_eq!(
        classify_volume_change(&ev("/Volumes/Disk", ITEM_REMOVED), &whole_volume, never_probed),
        VolumeEventAction::Ignore
    );
}

#[test]
fn live_fsevents_updates_are_flushed_to_cache_on_will_unmount() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();

    std::fs::write(disk_root.join("initial_file.txt"), "v1").unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk22s1".to_string(),
        is_local: true,
        uuid: Some("EXT-LIVE-FLUSH-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtLive".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts));
    let mounts_read = Arc::clone(&mounts_state);
    let vid = VolumeIdentity::LocalUuid {
        uuid: "EXT-LIVE-FLUSH-UUID".to_string(),
        subpath: String::new(),
    }
    .volume_id();

    {
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if coord.statuses()[0].state == VolumeState::Online {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);

        // Give the per-volume FSEventStream thread a brief moment to register
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(disk_root.join("live_added.txt"), "live").unwrap();

        let primary = IndexStore::new();
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut seen_live = false;
        while Instant::now() < deadline {
            let (hits, _, _, _) = coord.search(
                &primary,
                "live_added.txt",
                SearchMode::Auto,
                CaseSensitivity::Auto,
                10,
                false,
            );
            if !hits.is_empty() {
                seen_live = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen_live, "per-volume FSEvents must ingest live_added.txt");

        // Unmount immediately before the 60s periodic autosave fires
        coord.notify_volume_will_unmount(&disk_root);
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);
    }

    // Verify .cache on disk was flushed by willUnmount and retained live_added.txt
    let (reloaded_compact, _) = cache::load_compact(&volumes_dir.join(format!("{vid}.cache"))).unwrap();
    let paths: Vec<String> = reloaded_compact
        .iter()
        .map(|(_, v)| v.materialize().path)
        .collect();
    assert!(
        paths.iter().any(|p| p.ends_with("/live_added.txt")),
        "dirty store must be flushed on willUnmount before saving manifest"
    );
}

#[test]
fn reconnecting_cached_local_external_with_missing_or_mismatched_journal_enters_needs_confirmation()
{
    for stored_journal in [None, Some("STALE-MISMATCHED-UUID".to_string())] {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        std::fs::write(disk_root.join("offline_catchup.txt"), "new").unwrap();

        let identity = VolumeIdentity::LocalUuid {
            uuid: "EXT-JOURNAL-CHECK".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: "ExtJournal".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "apfs".to_string(),
            identity: identity.clone(),
            last_sync_at: Some(1_700_000_000),
            last_event_id: stored_journal.as_ref().map(|_| 1),
            journal_uuid: stored_journal,
            entry_count: 1,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
            mount_url: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &record,
            vec![make_entry(
                "stale_cached.txt",
                &format!("{disk_str}/stale_cached.txt"),
                false,
            )],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut config = AppConfig::default();
        config.index.index_paths = vec![disk_str.clone()];
        config.index.include_hidden = true;

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk23s1".to_string(),
            is_local: true,
            uuid: Some("EXT-JOURNAL-CHECK".to_string()),
            total_bytes: 500_000,
            volume_name: "ExtJournal".to_string(),
        });
        let mounts_state = Arc::new(Mutex::new(mounts));
        let mounts_read = Arc::clone(&mounts_state);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
        );

        coord.initialize(&config, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        // 持久日志卷 UUID 缺失或不匹配：绝不静默全扫，转入 NeedsConfirmation(JournalInvalidated) 并保留旧缓存可搜
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::JournalInvalidated)
        );
        let primary = IndexStore::new();
        let (stale_hits, _, _, _) = coord.search(
            &primary,
            "stale_cached.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            false,
        );
        assert_eq!(stale_hits.len(), 1);

        // 用户确认后才执行扫描并补齐离线新增文件
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found = false;
        while Instant::now() < deadline {
            let (hits, _, _, _) = coord.search(
                &primary,
                "offline_catchup.txt",
                SearchMode::Auto,
                CaseSensitivity::Auto,
                10,
                false,
            );
            if !hits.is_empty() && coord.statuses()[0].state == VolumeState::Online {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(found, "confirming JournalInvalidated volume must rescan cleanly");
    }
}

#[test]
fn hot_unplug_and_replug_resets_cancel_token_for_stream_reattach() {
    let cache_dir = TempDir::new().unwrap();
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    std::fs::write(disk_root.join("item.txt"), "ok").unwrap();

    let disk_str = disk_root.to_string_lossy().to_string();
    let mounted = vec![MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk55s1".to_string(),
        is_local: true,
        uuid: Some("EXT-HOT-REPLUG-STREAM-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "HotReplug".to_string(),
    }];

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    let mut initial_mounts = base_mounts();
    initial_mounts.extend(mounted.clone());
    let mounts_state = Arc::new(Mutex::new(initial_mounts));
    let mounts_read = Arc::clone(&mounts_state);

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
        Arc::new(|| true),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    let vid = coord.statuses()[0].volume_id.clone();
    let old_token = coord.slot_cancel_token(&vid).unwrap();

    // Simulate hot unplug: old token flips true, while the slot receives a fresh false token.
    *mounts_state.lock() = base_mounts();
    coord.notify_volume_will_unmount(&disk_root);
    assert!(old_token.load(Ordering::SeqCst));
    let reset_token = coord.slot_cancel_token(&vid).unwrap();
    assert!(
        !reset_token.load(Ordering::SeqCst),
        "cancel_slot_work must install a fresh uncancelled token for the new generation"
    );
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

    // Hot replug while cache is already clean: AttachStreamJob must enqueue & attach.
    let mut replugged = base_mounts();
    replugged.extend(mounted);
    *mounts_state.lock() = replugged;
    coord.notify_volume_mounted(&disk_root);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert!(
        coord.inner.read().slots[0].attached_stream.is_some(),
        "AttachStreamJob must not be dropped on hot replug after willUnmount"
    );
}

#[test]
fn stream_loop_ignores_mount_and_root_events_replays_user_dropped_and_invalidates_journal() {
    // Test 1: MOUNT_CHANGED + root ITEM_CREATED + 2x USER_DROPPED replay cleanly; 4th USER_DROPPED -> JournalInvalidated
    for fstype in ["apfs", "exfat"] {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();
        // Create a disk file that is NOT in the store: if root ITEM_CREATED triggered dir_creates scan, it would appear!
        std::fs::write(disk_root.join("unindexed_canary.txt"), "canary").unwrap();

        let identity = VolumeIdentity::LocalUuid {
            uuid: format!("STREAM-GUARD-{fstype}"),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let store = IndexStore::new();
        store.replace_compact(
            CompactIndex::from_entries(vec![make_entry(
                "kept.txt",
                &format!("{disk_str}/kept.txt"),
                false,
            )])
            .unwrap(),
        );
        let cfg = AppConfig::default();
        let snap = VolumeScopeSnapshot::from_config(&cfg, &disk_root, &disk_root);

        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
        );
        {
            let mut inner = coord.inner.write();
            inner.slots.push(VolumeSlot {
                display_name: "StreamGuard".to_string(),
                fstype: fstype.to_string(),
                from_name: "/dev/disk81s1".to_string(),
                entry_count: 1,
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(500),
                journal_uuid: Some("UUID-1".to_string()),
                scope_snapshot: Some(snap.clone()),
                stream_snapshot: Some(snap.clone()),
                has_cache: true,
                ..VolumeSlot::for_test(
                    vid.clone(),
                    disk_str.clone(),
                    VolumeKind::LocalExternal,
                    identity,
                    store.clone(),
                )
            });
        }

        let (tx1, rx1) = mpsc::channel();
        let reopen_txs: Arc<Mutex<Vec<mpsc::Sender<Vec<fsevents::Event>>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let reopen_ids: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
        let reopen_txs_cb = Arc::clone(&reopen_txs);
        let reopen_ids_cb = Arc::clone(&reopen_ids);
        let dummy_dir = TempDir::new().unwrap();
        let dummy_root = dummy_dir.path().canonicalize().unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = Arc::clone(&stop);
        let stream_slot = Arc::new(Mutex::new(None));
        let weak_inner = Arc::downgrade(&coord.inner);
        let weak_queue = Arc::downgrade(&coord.worker_queue);
        let manifest_lock = Arc::clone(&coord.manifest_save_lock);
        let vdir = volumes_dir.clone();
        let vid_loop = vid.clone();
        let active_loop = disk_root.clone();
        let mount_loop = disk_root.clone();
        let store_loop = store.clone();
        let filter = CompiledFilter::for_volume_snapshot(&snap, &disk_root);

        let handle = std::thread::spawn(move || {
            run_volume_stream_loop(
                rx1,
                stream_slot,
                stop_loop,
                VolumeStreamTask {
                    target: VolumeStreamTarget {
                        inner: weak_inner,
                        queue: weak_queue,
                        manifest_save_lock: manifest_lock,
                        volumes_dir: vdir,
                        volume_id: vid_loop,
                        generation: 1,
                    },
                    scope: VolumeStreamScope {
                        mount_root: mount_loop,
                        active_root: active_loop,
                        filter,
                        include_hidden: false,
                    },
                    store: store_loop,
                    initial_seen: 500,
                    gap_quiet: Duration::from_millis(25),
                },
                move |since| {
                    let (sink_tx, _sink_rx) = mpsc::channel();
                    let s = fsevents::watch(
                        std::slice::from_ref(&dummy_root),
                        fsevents::SINCE_NOW,
                        sink_tx,
                    )?;
                    let (ntx, nrx) = mpsc::channel();
                    reopen_ids_cb.lock().push(since);
                    reopen_txs_cb.lock().push(ntx);
                    Some((s, nrx))
                },
            );
        });

        // 1. Inject MOUNT_CHANGED and root ITEM_CREATED | ITEM_IS_DIR -> must be ignored (no full scan!)
        tx1.send(vec![
            fsevents::Event {
                path: disk_root.clone(),
                flags: fsevents::MOUNT_CHANGED,
                id: 501,
                inode: None,
            },
            fsevents::Event {
                path: disk_root.clone(),
                flags: fsevents::ITEM_CREATED | 0x0002_0000, // ItemIsDir
                id: 502,
                inode: None,
            },
        ])
        .unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(
            store.len(),
            1,
            "root ITEM_CREATED must never trigger dir_creates scan of unindexed_canary.txt"
        );

        // 2. Inject 1st & 2nd USER_DROPPED | MUST_SCAN_SUBDIRS -> silent replay from applied_id (500)
        tx1.send(vec![fsevents::Event {
            path: disk_root.clone(),
            flags: fsevents::USER_DROPPED | fsevents::MUST_SCAN_SUBDIRS,
            id: 503,
            inode: None,
        }])
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && reopen_txs.lock().is_empty() {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(reopen_ids.lock().as_slice(), &[500]);
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);

        // Drop 2, 3, 4 without HISTORY_DONE -> 3 replays allowed, 4th drop -> JournalInvalidated
        for attempt in 1..=3 {
            let latest_tx = reopen_txs.lock().last().unwrap().clone();
            latest_tx
                .send(vec![fsevents::Event {
                    path: disk_root.clone(),
                    flags: fsevents::USER_DROPPED | fsevents::MUST_SCAN_SUBDIRS,
                    id: 503 + attempt as u64,
                    inode: None,
                }])
                .unwrap();
            if attempt < 3 {
                let dl = Instant::now() + Duration::from_secs(15);
                while Instant::now() < dl && reopen_txs.lock().len() <= attempt {
                    std::thread::sleep(Duration::from_millis(15));
                }
                assert!(
                    reopen_txs.lock().len() > attempt,
                    "timed out waiting for stream reopen attempt {}",
                    attempt + 1
                );
                assert_eq!(coord.statuses()[0].state, VolumeState::Online);
            }
        }

        handle.join().unwrap();
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::JournalInvalidated)
        );
        assert_eq!(store.len(), 1, "old cache must remain intact");
    }

    // Test 2: Root MUST_SCAN_SUBDIRS, KERNEL_DROPPED, IDS_WRAPPED on both apfs and exfat -> JournalInvalidated
    for (fstype, flags) in [
        ("apfs", fsevents::MUST_SCAN_SUBDIRS),
        ("exfat", fsevents::MUST_SCAN_SUBDIRS),
        ("apfs", fsevents::KERNEL_DROPPED),
        ("exfat", fsevents::IDS_WRAPPED),
    ] {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_root = PathBuf::from("/Volumes/DropMatrix");
        let identity = VolumeIdentity::LocalUuid {
            uuid: format!("DROP-{fstype}-{flags}"),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let store = IndexStore::new();
        store.replace_compact(
            CompactIndex::from_entries(vec![make_entry(
                "kept.txt",
                "/Volumes/DropMatrix/kept.txt",
                false,
            )])
            .unwrap(),
        );
        let snap = VolumeScopeSnapshot::from_config(&AppConfig::default(), &disk_root, &disk_root);
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
        );
        {
            let mut inner = coord.inner.write();
            inner.slots.push(VolumeSlot {
                display_name: "DropMatrix".to_string(),
                fstype: fstype.to_string(),
                from_name: "/dev/disk82s1".to_string(),
                entry_count: 1,
                last_sync_at: Some(1_700_000_000),
                last_event_id: Some(700),
                journal_uuid: Some("UUID-2".to_string()),
                scope_snapshot: Some(snap.clone()),
                stream_snapshot: Some(snap.clone()),
                has_cache: true,
                ..VolumeSlot::for_test(
                    vid.clone(),
                    "/Volumes/DropMatrix",
                    VolumeKind::LocalExternal,
                    identity,
                    store.clone(),
                )
            });
        }

        let (tx, rx) = mpsc::channel();
        tx.send(vec![fsevents::Event {
            path: disk_root.clone(),
            flags,
            id: 701,
            inode: None,
        }])
        .unwrap();
        let filter = CompiledFilter::for_volume_snapshot(&snap, &disk_root);
        run_volume_stream_loop(
            rx,
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicBool::new(false)),
            VolumeStreamTask {
                target: VolumeStreamTarget {
                    inner: Arc::downgrade(&coord.inner),
                    queue: Arc::downgrade(&coord.worker_queue),
                    manifest_save_lock: Arc::clone(&coord.manifest_save_lock),
                    volumes_dir,
                    volume_id: vid,
                    generation: 1,
                },
                scope: VolumeStreamScope {
                    mount_root: disk_root.clone(),
                    active_root: disk_root,
                    filter,
                    include_hidden: false,
                },
                store: store.clone(),
                initial_seen: 700,
                gap_quiet: Duration::from_millis(20),
            },
                            |_| None,
        );
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::JournalInvalidated)
        );
        assert_eq!(store.len(), 1);
    }
}

#[test]
fn exfat_ntfs_apfs_journal_split_matrix() {
    type JournalCase<'a> = (
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        VolumeState,
        Option<VolumeConfirmReason>,
        bool,
    );
    let cases: &[JournalCase<'_>] = &[
        // ExFAT 同挂载会话重启应用（UUID 匹配）-> 历史追赶并保持 Online
        ("exfat", Some("EXFAT-UUID-1"), Some("EXFAT-UUID-1"), VolumeState::Online, None, false),
        // ExFAT 跨关机重启 UUID 轮换 -> 静默更新 UUID、复用旧缓存保持 Online
        ("exfat", Some("EXFAT-UUID-OLD"), Some("EXFAT-UUID-NEW"), VolumeState::Online, None, false),
        // NTFS live_uuid == None -> 复用旧缓存保持 Online
        ("ntfs", None, None, VolumeState::Online, None, false),
        // APFS UUID 不匹配 -> NeedsConfirmation(JournalInvalidated) 且保留旧缓存
        ("apfs", Some("APFS-UUID-OLD"), Some("APFS-UUID-NEW"), VolumeState::NeedsConfirmation, Some(VolumeConfirmReason::JournalInvalidated), true),
        // APFS 之前有日志、本次读不到 -> 仍视为日志失效
        ("apfs", Some("APFS-UUID-OLD"), None, VolumeState::NeedsConfirmation, Some(VolumeConfirmReason::JournalInvalidated), true),
        // APFS 从未有过事件日志（上次与本次均无 UUID）-> 不误报日志重置，保持 Online 复用旧缓存
        ("apfs", None, None, VolumeState::Online, None, true),
    ];

    for (idx, (fstype, saved_uuid, live_uuid, expected_state, expected_reason, expected_persistent)) in
        cases.iter().enumerate()
    {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![disk_str.clone()];
        let snap = VolumeScopeSnapshot::from_config(&cfg, &disk_root, &disk_root);

        let identity = VolumeIdentity::LocalUuid {
            uuid: format!("MATRIX-{fstype}-{idx}"),
            subpath: String::new(),
        };
        let rec = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: format!("Vol{idx}"),
            kind: VolumeKind::LocalExternal,
            fstype: (*fstype).to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(fsevents::current_event_id()),
            journal_uuid: saved_uuid.map(str::to_string),
            entry_count: 1,
            scope_snapshot: Some(snap),
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
            mount_url: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &rec,
            vec![make_entry("cached.txt", &format!("{disk_str}/cached.txt"), false)],
        );
        let mut manifest = VolumeManifest::default();
        manifest.upsert(rec);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: (*fstype).to_string(),
            from_name: format!("/dev/disk9{idx}s1"),
            is_local: true,
            uuid: Some(format!("MATRIX-{fstype}-{idx}")),
            total_bytes: 1_000_000,
            volume_name: format!("Vol{idx}"),
        });
        let live_owned = live_uuid.map(str::to_string);
        let coord = VolumeCoordinator::with_mount_and_journal_provider(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts.clone()),
            Arc::new(move |_| live_owned.clone()),
        );

        coord.initialize(&cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

        let st = &coord.statuses()[0];
        assert_eq!(st.state, *expected_state, "case {idx} ({fstype})");
        assert_eq!(st.confirm_reason, *expected_reason, "case {idx} ({fstype})");
        assert_eq!(st.supports_persistent_journal, *expected_persistent);
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(st.entry_count, 1, "old cache must remain intact");
        if *fstype == "apfs" && saved_uuid.is_none() && live_uuid.is_none() {
            let slot_state = coord.inner.read();
            assert!(slot_state.slots[0].stream_unavailable, "从未有日志的卷标记为无实时事件流，交由定时重扫");
        }

        if *fstype == "exfat" && saved_uuid != live_uuid {
            let updated_manifest = VolumeManifest::load_from_dir(&volumes_dir);
            assert_eq!(
                updated_manifest.records[0].journal_uuid.as_deref(),
                *live_uuid,
                "ExFAT rotated UUID must be silently persisted"
            );
        }
    }
}

#[test]
fn poll_live_journal_uuid_waits_for_delayed_fseventsd_and_honors_cancel() {
    let attempts = Arc::new(AtomicU64::new(0));
    let attempts_cb = Arc::clone(&attempts);
    let provider: JournalUuidProvider = Arc::new(move |_| {
        let n = attempts_cb.fetch_add(1, Ordering::SeqCst);
        if n < 2 {
            None
        } else {
            Some("DELAYED-APFS-UUID".to_string())
        }
    });
    let cancel = AtomicBool::new(false);
    let got = poll_live_journal_uuid(
        &provider,
        Path::new("/Volumes/DelayedAPFS"),
        &cancel,
        Duration::from_secs(2),
    );
    assert_eq!(got.as_deref(), Some("DELAYED-APFS-UUID"));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    // Cancelled token must abort retry immediately without waiting full timeout.
    let never: JournalUuidProvider = Arc::new(|_| None);
    let cancelled = AtomicBool::new(true);
    let start = Instant::now();
    let none = poll_live_journal_uuid(
        &never,
        Path::new("/Volumes/CancelledAPFS"),
        &cancelled,
        Duration::from_secs(5),
    );
    assert_eq!(none, None);
    assert!(start.elapsed() < Duration::from_millis(200));
}
