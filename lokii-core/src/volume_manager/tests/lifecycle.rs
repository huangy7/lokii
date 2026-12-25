use super::*;


#[test]
fn incremental_volume_cache_waits_for_threshold_but_exit_flushes() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let record = make_network_record(
        "/Volumes/Share",
        "/Volumes/Share",
        Some("/Volumes/Share"),
        "",
        "Share",
        "//nas.local/Share",
        1,
        false,
    );
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![make_entry("note.txt", "/Volumes/Share/note.txt", false)],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![record.configured_path.clone()];
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
    );
    assert_eq!(coord.initialize(&config, Arc::new(|| {})), 1);
    {
        coord.inner.write().slots[0].state = VolumeState::Online;
    }

    let mark_dirty = |event_id, events, time_since_save| {
        let mut inner = coord.inner.write();
        let slot = &mut inner.slots[0];
        slot.dirty_cache = true;
        slot.last_event_id = Some(event_id);
        slot.cache_seq += 1;
        slot.cache_persistence.applied_events += events;
        slot.cache_persistence.last_save = Instant::now() - time_since_save;
    };
    let path = volumes_dir.join(format!("{}.cache", record.volume_id));
    let checkpoint = || {
        cache::load_compact(&path)
            .unwrap()
            .1
            .map(|checkpoint| checkpoint.event_id)
    };
    let autosave = || persist_dirty_caches(&coord.inner, &coord.manifest_save_lock, &volumes_dir, &coord.worker_queue);

    mark_dirty(101, PERSIST_EVENTS - 1, Duration::ZERO);
    autosave();
    assert_eq!(checkpoint(), None);
    assert!(coord.inner.read().slots[0].dirty_cache);

    mark_dirty(102, 1, Duration::ZERO);
    autosave();
    assert_eq!(checkpoint(), Some(102));
    assert_eq!(coord.inner.read().slots[0].cache_persistence.saved_events, PERSIST_EVENTS);

    mark_dirty(103, 1, PERSIST_EVERY);
    autosave();
    assert_eq!(checkpoint(), Some(103));

    mark_dirty(104, 1, Duration::ZERO);
    autosave();
    assert_eq!(checkpoint(), Some(103));
    coord.persist_all();
    assert_eq!(checkpoint(), Some(104));
    assert!(!coord.inner.read().slots[0].dirty_cache);
}

#[test]
fn offline_cache_loads_on_init_and_remains_searchable() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");

    let record = make_network_record(
        "/Volumes/Share",
        "/Volumes/Share",
        Some("/Volumes/Share"),
        "",
        "Share",
        "//nas.local/Share",
        2,
        false,
    );
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![
            make_entry("Share", "/Volumes/Share", true),
            make_entry("offline_notes.txt", "/Volumes/Share/offline_notes.txt", false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec!["/Volumes/Share".to_string()];

    let mounts = Arc::new(Mutex::new(base_mounts()));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    assert!(coord.peek_has_any_cache(&config));
    let loaded = coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(loaded, 2);

    let statuses = coord.statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].state, VolumeState::Offline);
    assert_eq!(statuses[0].active_path, None);
    assert_eq!(statuses[0].entry_count, 2);
    assert!(!statuses[0].is_remounted);

    let primary = IndexStore::new();
    assert_eq!(coord.total_entry_count(&primary), 2);

    let (results_with_offline, _, err, _) = coord.search(
        &primary,
        "offline_notes",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        50,
        true,
    );
    assert!(err.is_none());
    assert_eq!(results_with_offline.len(), 1);
    assert!(results_with_offline[0].is_offline);
    assert_eq!(results_with_offline[0].volume_name.as_deref(), Some("Share"));

    let (results_online_only, _, _, _) = coord.search(
        &primary,
        "offline_notes",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        50,
        false,
    );
    assert!(results_online_only.is_empty());
}

#[test]
fn remount_dash_one_drift_rebases_in_place_without_rescan() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");

    let record = make_network_record(
        "/Volumes/Share/Projects",
        "/Volumes/Share/Projects",
        Some("/Volumes/Share"),
        "Projects",
        "Share/Projects",
        "//nas.local/share",
        2,
        false,
    );
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![
            make_entry("Projects", "/Volumes/Share/Projects", true),
            make_entry("spec.md", "/Volumes/Share/Projects/spec.md", false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec!["/Volumes/Share/Projects".to_string()];

    let mut initial_mounts = base_mounts();
    initial_mounts.push(MountedFsInfo {
        mount_point: "/Volumes/Share-1".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//bob:pass@NAS.LOCAL/share/".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 0,
        volume_name: "Share-1".to_string(),
    });
    let mounts = Arc::new(Mutex::new(initial_mounts));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    let loaded = coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(loaded, 2);

    let statuses = coord.statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].state, VolumeState::Online);
    assert!(statuses[0].is_remounted);
    assert_eq!(
        statuses[0].active_path.as_deref(),
        Some("/Volumes/Share-1/Projects")
    );
    assert_eq!(
        statuses[0].mount_url.as_deref(),
        Some("smb://bob@NAS.LOCAL/share")
    );

    let primary = IndexStore::new();
    let (hits, _, _, _) = coord.search(
        &primary,
        "in:/Volumes/Share spec.md",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        50,
        true,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].result.entry.path, "/Volumes/Share-1/Projects/spec.md");
    assert!(!hits[0].is_offline);

    // Cache on disk must reflect rebased paths
    let (reloaded_idx, _) =
        cache::load_compact(&volumes_dir.join(format!("{}.cache", record.volume_id))).unwrap();
    let reloaded_paths: Vec<String> = reloaded_idx
        .iter()
        .map(|(_, v)| v.materialize().path)
        .collect();
    assert!(reloaded_paths.contains(&"/Volumes/Share-1/Projects/spec.md".to_string()));

    // Now unmount -> Offline, then remount back at /Volumes/Share -> reverse rebase
    *mounts.lock() = base_mounts();
    coord.notify_volume_did_unmount(Path::new("/Volumes/Share-1"));
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);
    assert_eq!(
        coord.statuses()[0].mount_url.as_deref(),
        Some("smb://bob@NAS.LOCAL/share")
    );
    let manifest_raw = std::fs::read_to_string(volumes_dir.join("manifest.json")).unwrap();
    assert!(manifest_raw.contains("smb://bob@NAS.LOCAL/share"), "manifest={manifest_raw}");
    assert!(!manifest_raw.contains("bob:pass"), "manifest={manifest_raw}");
    let reloaded_manifest = VolumeManifest::load_from_dir(&volumes_dir);
    assert_eq!(
        reloaded_manifest.records[0].mount_url.as_deref(),
        Some("smb://bob@NAS.LOCAL/share")
    );

    let mut restored_mounts = base_mounts();
    restored_mounts.push(MountedFsInfo {
        mount_point: "/Volumes/Share".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/share".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 0,
        volume_name: "Share".to_string(),
    });
    *mounts.lock() = restored_mounts;
    coord.notify_volume_mounted(Path::new("/Volumes/Share"));

    let statuses = coord.statuses();
    assert_eq!(statuses[0].state, VolumeState::Online);
    assert!(!statuses[0].is_remounted);
    assert_eq!(
        statuses[0].active_path.as_deref(),
        Some("/Volumes/Share/Projects")
    );
    let (hits_back, _, _, _) = coord.search(
        &primary,
        "spec.md",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        50,
        true,
    );
    assert_eq!(hits_back[0].result.entry.path, "/Volumes/Share/Projects/spec.md");
}

#[test]
fn will_unmount_sets_cancel_token_preserves_cache_and_goes_offline() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();

    // Populate a non-trivial tree so scanning takes non-zero time
    for d in 0..25 {
        let sub = disk_root.join(format!("dir_{d}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..20 {
            std::fs::write(sub.join(format!("item_{f}.txt")), "payload").unwrap();
        }
    }

    let disk_str = disk_root.to_string_lossy().to_string();
    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-CANCEL-UUID".to_string(),
        subpath: String::new(),
    };
    let record = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: disk_str.clone(),
        active_configured_path: disk_str.clone(),
        active_mount_root: Some(disk_str.clone()),
        subpath: String::new(),
        display_name: "ExtCancel".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity: identity.clone(),
        last_sync_at: Some(1_700_000_000),
        last_event_id: None,
        journal_uuid: None,
        entry_count: 1,
        scope_snapshot: None,
        dirty_upper_bound: false,
        pending_confirm_reason: Some(VolumeConfirmReason::FilterWidened),
        dirty_filter: false,
        filter_fingerprint: None,
        mount_url: None,
    };
    let sentinel_path = format!("{disk_str}/prior_snapshot.txt");
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![make_entry("prior_snapshot.txt", &sentinel_path, false)],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;

    let mut initial_mounts = base_mounts();
    initial_mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk9s1".to_string(),
        is_local: true,
        uuid: Some("EXT-CANCEL-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtCancel".to_string(),
    });
    let mounts = Arc::new(Mutex::new(initial_mounts));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    let loaded = coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(loaded, 1);
    assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
    assert_eq!(coord.confirm_volume_scan(&record.volume_id), Ok(true));

    // Grab cancel token before unmount
    let token = coord.slot_cancel_token(&record.volume_id).unwrap();

    // Immediately trigger willUnmount
    *mounts.lock() = base_mounts();
    coord.notify_volume_will_unmount(&disk_root);

    assert!(token.load(Ordering::SeqCst));
    let statuses = coord.statuses();
    assert_eq!(statuses[0].state, VolumeState::Offline);

    // Give worker thread time to observe cancellation and finish aborting
    std::thread::sleep(Duration::from_millis(200));

    // Prior cache on disk and in store must remain untouched (sentinel preserved)
    let primary = IndexStore::new();
    let (hits, _, _, _) = coord.search(
        &primary,
        "prior_snapshot",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        true,
    );
    assert_eq!(hits.len(), 1);
    assert!(hits[0].is_offline);

    let (disk_idx, _) =
        cache::load_compact(&volumes_dir.join(format!("{}.cache", record.volume_id))).unwrap();
    let disk_paths: Vec<String> = disk_idx.iter().map(|(_, v)| v.materialize().path).collect();
    assert_eq!(disk_paths, vec![sentinel_path]);
}

#[test]
fn missing_subpath_while_mounted_transitions_to_missing_and_rescan_recovers() {
    let cache_dir = TempDir::new().unwrap();
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let subpath_dir = disk_root.join("Projects");

    let disk_str = disk_root.to_string_lossy().to_string();
    let configured_str = subpath_dir.to_string_lossy().to_string();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![configured_str.clone()];
    config.index.include_hidden = true;

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk11s1".to_string(),
        is_local: true,
        uuid: Some("EXT-MISSING-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtMissing".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
    assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if coord.statuses()[0].state == VolumeState::Missing {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(coord.statuses()[0].state, VolumeState::Missing);

    // Now create the missing subpath on the mounted volume and trigger rescan
    std::fs::create_dir_all(&subpath_dir).unwrap();
    std::fs::write(subpath_dir.join("restored.md"), "ok").unwrap();
    assert_eq!(coord.rescan_volume(&configured_str), Ok(true));

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if coord.statuses()[0].state == VolumeState::Online {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);

    let primary = IndexStore::new();
    let (hits, _, _, _) = coord.search(
        &primary,
        "restored.md",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        false,
    );
    assert_eq!(hits.len(), 1);

    // Unmount -> rescan_volume returns Ok(false)
    *mounts_state.lock() = base_mounts();
    coord.notify_volume_did_unmount(&disk_root);
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);
    assert_eq!(coord.rescan_volume(&configured_str), Ok(false));
}

#[test]
fn volume_swap_at_same_configured_path_resets_old_cache_and_scans_new_volume() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();

    // Create Disk B's file BEFORE seeding Disk A's cache + event checkpoint so FSEvents
    // cannot synthesize beta_only.txt if Disk A's store fails to reset on swap.
    std::fs::write(disk_root.join("beta_only.txt"), "disk-b").unwrap();

    let id_a = VolumeIdentity::LocalUuid {
        uuid: "SWAP-DISK-A".to_string(),
        subpath: String::new(),
    };
    let rec_a = VolumeRecord {
        volume_id: id_a.volume_id(),
        configured_path: disk_str.clone(),
        active_configured_path: disk_str.clone(),
        active_mount_root: Some(disk_str.clone()),
        subpath: String::new(),
        display_name: "ExtDisk".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity: id_a,
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(fsevents::current_event_id()),
        journal_uuid: fsevents::journal_uuid_for_path(&disk_root),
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
        &rec_a,
        vec![make_entry(
            "alpha_only.txt",
            &format!("{disk_str}/alpha_only.txt"),
            false,
        )],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec_a);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;

    let mut mounts_a = base_mounts();
    mounts_a.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk20s1".to_string(),
        is_local: true,
        uuid: Some("SWAP-DISK-A".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtDisk".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts_a));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);

    let primary = IndexStore::new();
    let (alpha_hits, _, _, _) = coord.search(
        &primary,
        "alpha_only.txt",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        false,
    );
    assert_eq!(alpha_hits.len(), 1);

    // Unmount Disk A and mount a completely different Disk B at the same path
    *mounts_state.lock() = base_mounts();
    coord.notify_volume_did_unmount(&disk_root);
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

    let mut mounts_b = base_mounts();
    mounts_b.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk21s1".to_string(),
        is_local: true,
        uuid: Some("SWAP-DISK-B".to_string()),
        total_bytes: 800_000,
        volume_name: "ExtDisk".to_string(),
    });
    *mounts_state.lock() = mounts_b;
    coord.notify_volume_mounted(&disk_root);

    let expected_vid_b = VolumeIdentity::LocalUuid {
        uuid: "SWAP-DISK-B".to_string(),
        subpath: String::new(),
    }
    .volume_id();

    // Passive swap to uncached Disk B wipes Disk A and waits for confirmation
    assert_eq!(coord.statuses()[0].volume_id, expected_vid_b);
    assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
    assert_eq!(
        coord.statuses()[0].confirm_reason,
        Some(VolumeConfirmReason::InitialScan)
    );
    assert_eq!(coord.confirm_volume_scan(&expected_vid_b), Ok(true));

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let st = coord.statuses();
        if st[0].volume_id == expected_vid_b && st[0].state == VolumeState::Online {
            let (beta_hits, _, _, _) = coord.search(
                &primary,
                "beta_only.txt",
                SearchMode::Auto,
                CaseSensitivity::Auto,
                10,
                false,
            );
            if !beta_hits.is_empty() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }

    let st = coord.statuses();
    assert_eq!(st[0].volume_id, expected_vid_b);
    assert_eq!(st[0].state, VolumeState::Online);

    let (alpha_after, _, _, _) = coord.search(
        &primary,
        "alpha_only.txt",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        true,
    );
    assert!(
        alpha_after.is_empty(),
        "old Disk A entries must be wiped when Disk B mounts at the same path"
    );

    let (beta_after, _, _, _) = coord.search(
        &primary,
        "beta_only.txt",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        false,
    );
    assert_eq!(beta_after.len(), 1);
}

#[test]
fn monitor_notices_unannounced_unmount_even_if_its_last_observation_already_lacked_the_mount() {
    // 监控线程上次轮询时盘不在；随后经系统通知插回、又在下一次轮询前被直接拔掉（无通知）。
    // 挂载表与监控线程上次看到的一样，但协调器仍认为盘在线，必须据此对账
    let cache_dir = TempDir::new().unwrap();
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();
    std::fs::write(disk_root.join("bounce.txt"), "ok").unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    let config_store = ConfigStore::new(config.clone());
    let disk_mount = MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk25s1".to_string(),
        is_local: true,
        uuid: Some("EXT-BOUNCE-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtBounce".to_string(),
    };
    let mounts_state = Arc::new(Mutex::new([base_mounts(), vec![disk_mount.clone()]].concat()));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    coord.start_monitor(config_store, Arc::new(|| {}));

    // 正常推出，并让监控线程至少轮询一次、记住「盘不在」
    coord.notify_volume_will_unmount(&disk_root);
    *mounts_state.lock() = base_mounts();
    coord.notify_volume_did_unmount(&disk_root);
    std::thread::sleep(MONITOR_POLL_INTERVAL + Duration::from_millis(500));
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

    // 插回（有通知）后立刻无通知拔掉，两次动作落在同一轮询间隔内
    *mounts_state.lock() = [base_mounts(), vec![disk_mount]].concat();
    coord.notify_volume_mounted(&disk_root);
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    *mounts_state.lock() = base_mounts();

    let deadline = Instant::now() + MONITOR_POLL_INTERVAL * 3;
    while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Offline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline, "协调器认为在线的盘已不在挂载表中");
}

#[test]
fn will_unmount_grace_prevents_monitor_bounce_until_did_unmount_or_mount() {
    let cache_dir = TempDir::new().unwrap();
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();
    std::fs::write(disk_root.join("eject_test.txt"), "ok").unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;
    let config_store = ConfigStore::new(config.clone());

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk24s1".to_string(),
        is_local: true,
        uuid: Some("EXT-GRACE-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtGrace".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
    coord.start_monitor(config_store, Arc::new(|| {}));

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if coord.statuses()[0].state == VolumeState::Online {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);

    // Simulate macOS lag: willUnmount arrives while mount list still contains disk_root
    coord.notify_volume_will_unmount(&disk_root);
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

    // Wait past one 3-second monitor poll cycle while mount list still includes disk_root
    std::thread::sleep(Duration::from_millis(3400));
    assert_eq!(
        coord.statuses()[0].state,
        VolumeState::Offline,
        "monitor poll must not bounce volume back Online during unmount grace period"
    );

    // Remount notification explicitly clears the grace window
    coord.notify_volume_mounted(&disk_root);
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
}

#[test]
fn dirty_filter_missing_subpath_does_not_spin_rescan_across_monitor_polls() {
    let cache_dir = TempDir::new().unwrap();
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let missing_sub = disk_root.join("DoesNotExistYet");
    let configured_str = missing_sub.to_string_lossy().to_string();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![configured_str.clone()];
    config.index.include_hidden = true;
    let config_store = ConfigStore::new(config.clone());

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: disk_root.to_string_lossy().to_string(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk25s1".to_string(),
        is_local: true,
        uuid: Some("EXT-MISSING-DIRTY-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtMissingDirty".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.confirm_all_pending_volume_scans(), 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if coord.statuses()[0].state == VolumeState::Missing {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(coord.statuses()[0].state, VolumeState::Missing);

    // Trigger filter narrowing while subpath is Missing: stays Missing and never spins.
    let mut updated = config.clone();
    updated.index.exclude.push("tmp_ignored".to_string());
    config_store.update(updated.clone());
    coord.on_config_updated(&updated);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Missing);

    let gen_after_settle = coord.slot_generation(&configured_str).unwrap();
    coord.start_monitor(config_store, Arc::new(|| {}));
    std::thread::sleep(Duration::from_millis(3500));

    assert_eq!(coord.statuses()[0].state, VolumeState::Missing);
    assert_eq!(
        coord.slot_generation(&configured_str),
        Some(gen_after_settle),
        "monitor poll must not repeatedly re-trigger Syncing on Missing"
    );
}

#[test]
fn worker_queue_enqueue_enforces_generation_and_cancellation_monotonicity() {
    let queue = WorkerQueue::new();
    let active_cancel_2 = Arc::new(AtomicBool::new(false));
    let active_cancel_1 = Arc::new(AtomicBool::new(false));
    let cancelled_3 = Arc::new(AtomicBool::new(true));
    let snap = VolumeScopeSnapshot::from_config(
        &AppConfig::default(),
        Path::new("/Volumes/A"),
        Path::new("/Volumes/A"),
    );

    queue.enqueue(WorkerTask::Scan(ScanJob {
        volume_id: "vid-a".to_string(),
        generation: 2,
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        mount_root: PathBuf::from("/Volumes/A"),
        subpath: String::new(),
        root: PathBuf::from("/Volumes/A"),
        target_snapshot: snap.clone(),
        serial_scan_required: false,
        device_name: String::new(),
        network_live_watch: true,
        scanned_count: Arc::new(AtomicU64::new(0)),
        cancel: Arc::clone(&active_cancel_2),
    }));

    // Stale lower-generation task must not evict generation 2
    queue.enqueue(WorkerTask::AttachStream(AttachStreamJob {
        volume_id: "vid-a".to_string(),
        generation: 1,
        kind: VolumeKind::LocalExternal,
        mount_root: PathBuf::from("/Volumes/A"),
        subpath: String::new(),
        fstype: "apfs".to_string(),
        active_path: PathBuf::from("/Volumes/A"),
        since_event_id: Some(1),
        stored_journal_uuid: None,
        require_journal_verify: false,
        target_snapshot: snap.clone(),
        cancel: active_cancel_1,
        store: IndexStore::new(),
        network_capture: None,
    }));

    // Cancelled task (even with higher generation) must not enqueue or evict
    queue.enqueue(WorkerTask::AttachStream(AttachStreamJob {
        volume_id: "vid-a".to_string(),
        generation: 3,
        kind: VolumeKind::LocalExternal,
        mount_root: PathBuf::from("/Volumes/A"),
        subpath: String::new(),
        fstype: "apfs".to_string(),
        active_path: PathBuf::from("/Volumes/A"),
        since_event_id: Some(1),
        stored_journal_uuid: None,
        require_journal_verify: false,
        target_snapshot: snap.clone(),
        cancel: cancelled_3,
        store: IndexStore::new(),
        network_capture: None,
    }));

    // Unrelated volume coexists independently
    queue.enqueue(WorkerTask::Scan(ScanJob {
        volume_id: "vid-b".to_string(),
        generation: 1,
        kind: VolumeKind::Network,
        fstype: "smbfs".to_string(),
        mount_root: PathBuf::from("/Volumes/B"),
        subpath: String::new(),
        root: PathBuf::from("/Volumes/B"),
        target_snapshot: snap.clone(),
        serial_scan_required: true,
        device_name: String::new(),
        network_live_watch: true,
        scanned_count: Arc::new(AtomicU64::new(0)),
        cancel: Arc::new(AtomicBool::new(false)),
    }));

    let (first, running_a) = queue.pop_blocking().unwrap();
    assert_eq!(first.volume_id(), "vid-a");
    assert!(matches!(first, WorkerTask::Scan(ref j) if j.generation == 2));
    drop(running_a);

    let (second, _running_b) = queue.pop_blocking().unwrap();
    assert_eq!(second.volume_id(), "vid-b");

    // Newer non-cancelled task for same volume replaces older generation
    queue.enqueue(WorkerTask::Scan(ScanJob {
        volume_id: "vid-a".to_string(),
        generation: 2,
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        mount_root: PathBuf::from("/Volumes/A"),
        subpath: String::new(),
        root: PathBuf::from("/Volumes/A"),
        target_snapshot: snap.clone(),
        serial_scan_required: false,
        device_name: String::new(),
        network_live_watch: true,
        scanned_count: Arc::new(AtomicU64::new(0)),
        cancel: Arc::new(AtomicBool::new(false)),
    }));
    queue.enqueue(WorkerTask::Scan(ScanJob {
        volume_id: "vid-a".to_string(),
        generation: 4,
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        mount_root: PathBuf::from("/Volumes/A"),
        subpath: String::new(),
        root: PathBuf::from("/Volumes/A"),
        target_snapshot: snap,
        serial_scan_required: false,
        device_name: String::new(),
        network_live_watch: true,
        scanned_count: Arc::new(AtomicU64::new(0)),
        cancel: Arc::new(AtomicBool::new(false)),
    }));
    let newest = queue.pop_blocking().unwrap().0;
    assert!(matches!(newest, WorkerTask::Scan(ref j) if j.generation == 4));
}

#[test]
fn initialize_same_path_swap_counts_only_active_volume_preloaded_entries() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();

    // Seed cached manifest + 2 entries for old Disk A at disk_str
    let id_a = VolumeIdentity::LocalUuid {
        uuid: "COUNT-DISK-A".to_string(),
        subpath: String::new(),
    };
    let rec_a = VolumeRecord {
        volume_id: id_a.volume_id(),
        configured_path: disk_str.clone(),
        active_configured_path: disk_str.clone(),
        active_mount_root: Some(disk_str.clone()),
        subpath: String::new(),
        display_name: "DiskA".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity: id_a,
        last_sync_at: Some(1_700_000_000),
        last_event_id: None,
        journal_uuid: None,
        entry_count: 2,
        scope_snapshot: None,
        dirty_upper_bound: false,
        pending_confirm_reason: None,
        dirty_filter: false,
        filter_fingerprint: None,
        mount_url: None,
    };
    seed_volume_cache(
        &volumes_dir,
        &rec_a,
        vec![
            make_entry("a1.txt", &format!("{disk_str}/a1.txt"), false),
            make_entry("a2.txt", &format!("{disk_str}/a2.txt"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec_a);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;

    // Live mount at disk_str is uncached Disk B
    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk30s1".to_string(),
        is_local: true,
        uuid: Some("COUNT-DISK-B".to_string()),
        total_bytes: 500_000,
        volume_name: "DiskB".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    let loaded = coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(
        loaded, 0,
        "discarded manifest cache from old Disk A must not be counted in initialize return value"
    );
}

#[test]
fn reconcile_updates_display_name_and_fstype_without_swap() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");

    let record = make_network_record(
        "/Volumes/Share",
        "/Volumes/Share",
        Some("/Volumes/Share"),
        "",
        "OldLabel",
        "//nas.local/share",
        1,
        false,
    );
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![make_entry("doc.txt", "/Volumes/Share/doc.txt", false)],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec!["/Volumes/Share".to_string()];

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: "/Volumes/Share".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/share".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 0,
        volume_name: "RenamedShare".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.statuses()[0].display_name, "RenamedShare");
}

#[test]
fn scan_commit_after_cache_save_unlinks_orphan_and_never_reonlines_an_unmounted_volume() {
    // 情形 A：扫描结果写缓存期间卷被清除缓存（槽位与记录都已移除）-> 写盘后续动作发现无人认领，删除孤儿缓存
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let vid = VolumeIdentity::Network {
        fstype: "smbfs".to_string(),
        normalized_source: "//nas/orphan".to_string(),
        subpath: String::new(),
    }
    .volume_id();
    let cache_path = volumes_dir.join(format!("{vid}.cache"));
    let store = IndexStore::new();
    store.replace_compact(
        CompactIndex::from_entries(vec![make_entry(
            "orphan.txt",
            "/Volumes/Orphan/orphan.txt",
            false,
        )])
        .unwrap(),
    );

    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
    );
    {
        let mut inner = coord.inner.write();
        inner.slots.push(VolumeSlot {
            display_name: "Orphan".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//nas/orphan".to_string(),
            state: VolumeState::Syncing,
            entry_count: 1,
            last_sync_at: Some(1_700_000_000),
            has_cache: true,
            dirty_cache: true,
            cache_seq: 1,
            ..VolumeSlot::for_test(
                vid.clone(),
                "/Volumes/Orphan",
                VolumeKind::Network,
                VolumeIdentity::Network {
                    fstype: "smbfs".to_string(),
                    normalized_source: "//nas/orphan".to_string(),
                    subpath: String::new(),
                },
                store.clone(),
            )
        });
    }

    // 先清除缓存移除槽位，再模拟扫描结果的缓存写盘迟到完成
    assert_eq!(coord.clear_volume_cache(&vid), Ok(true));
    cache::save_compact(&store.read(), None, &cache_path).unwrap();
    assert!(cache_path.exists());

    complete(
        &coord.inner,
        &coord.manifest_save_lock,
        &volumes_dir,
        &coord.worker_queue,
        scan_commit_finished(&vid, 1, cache_path.clone(), &store),
    );
    assert!(
        !cache_path.exists(),
        "orphaned .cache written during clear_volume_cache race must be unlinked"
    );
    assert!(VolumeManifest::load_from_dir(&volumes_dir).records.is_empty());

    // 情形 B：扫描结果已换入内存、缓存尚未落盘时卷即将卸载 -> 即将卸载自行把新结果写入缓存，
    // 迟到的扫描写盘后续动作因代际已推进而放弃，卷保持离线
    let cache_dir2 = TempDir::new().unwrap();
    let volumes_dir2 = cache_dir2.path().join("volumes");
    let vid2 = VolumeIdentity::Network {
        fstype: "smbfs".to_string(),
        normalized_source: "//nas/race".to_string(),
        subpath: String::new(),
    }
    .volume_id();
    let cache_path2 = volumes_dir2.join(format!("{vid2}.cache"));
    let store2 = IndexStore::new();
    store2.replace_compact(
        CompactIndex::from_entries(vec![make_entry(
            "fresh_before_unmount.txt",
            "/Volumes/Race/fresh_before_unmount.txt",
            false,
        )])
        .unwrap(),
    );
    let coord2 = VolumeCoordinator::with_mount_lister(
        cache_dir2.path().to_path_buf(),
        Arc::new(base_mounts),
    );
    {
        let mut inner = coord2.inner.write();
        inner.slots.push(VolumeSlot {
            display_name: "Race".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//nas/race".to_string(),
            state: VolumeState::Syncing,
            entry_count: 1,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(77),
            has_cache: true,
            dirty_cache: true,
            cache_seq: 1,
            ..VolumeSlot::for_test(
                vid2.clone(),
                "/Volumes/Race",
                VolumeKind::Network,
                VolumeIdentity::Network {
                    fstype: "smbfs".to_string(),
                    normalized_source: "//nas/race".to_string(),
                    subpath: String::new(),
                },
                store2.clone(),
            )
        });
    }

    coord2.notify_volume_will_unmount(Path::new("/Volumes/Race"));
    assert_eq!(coord2.statuses()[0].state, VolumeState::Offline);

    // 扫描结果的缓存写盘晚于即将卸载才结束：代际已推进，不得把卷重新标为在线
    complete(
        &coord2.inner,
        &coord2.manifest_save_lock,
        &volumes_dir2,
        &coord2.worker_queue,
        scan_commit_finished(&vid2, 1, cache_path2.clone(), &store2),
    );
    assert_eq!(coord2.statuses()[0].state, VolumeState::Offline);
    assert!(cache_path2.exists(), "willUnmount must flush the freshly scanned store to .cache");
    let (reloaded, cp) = cache::load_compact(&cache_path2).unwrap();
    assert_eq!(reloaded.len(), 1);
    assert_eq!(cp.map(|c| c.event_id), Some(77));
}

#[test]
fn worker_queue_runs_volumes_in_parallel_but_serializes_the_same_volume() {
    let queue = WorkerQueue::new();
    queue.enqueue(attach_task("a", 1));
    let (first, running_a) = queue.pop_blocking().unwrap();
    assert_eq!(first.volume_id(), "a");

    // 同一卷正在执行时，后续任务必须排队；其他卷可以立即取走
    queue.enqueue(attach_task("a", 2));
    queue.enqueue(attach_task("b", 1));
    let (second, _running_b) = queue.pop_blocking().unwrap();
    assert_eq!(second.volume_id(), "b");

    drop(running_a);
    let (next, _running_a2) = queue.pop_blocking().unwrap();
    assert_eq!(next.volume_id(), "a");
    assert_eq!(next.generation(), 2);
}

#[test]
fn monitor_refresh_preserves_syncing_state_for_cached_volume_rescan() {
    let cache_dir = tempfile::tempdir().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let mount = MountedFsInfo {
        mount_point: "/Volumes/NasSync".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/NasSync".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 0,
        volume_name: "NasSync".to_string(),
    };
    let mounts = vec![mount.clone()];
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts.clone()),
    );
    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec!["/Volumes/NasSync".to_string()];

    let vid = VolumeIdentity::Network {
        fstype: "smbfs".to_string(),
        normalized_source: "//nas.local/NasSync".to_string(),
        subpath: String::new(),
    }
    .volume_id();

    let store = IndexStore::new();
    store.replace_compact(
        CompactIndex::from_entries(vec![make_entry(
            "existing.txt",
            "/Volumes/NasSync/existing.txt",
            false,
        )])
        .unwrap(),
    );

    {
        let mut inner = coord.inner.write();
        inner.config = cfg.clone();
        let snap = VolumeScopeSnapshot::from_config(
            &cfg,
            Path::new("/Volumes/NasSync"),
            Path::new("/Volumes/NasSync"),
        );
        inner.slots.push(VolumeSlot {
            display_name: "NasSync".to_string(),
            fstype: "smbfs".to_string(),
            from_name: "//nas.local/NasSync".to_string(),
            state: VolumeState::Syncing,
            entry_count: 1,
            last_sync_at: Some(1_700_000_000),
            scope_snapshot: Some(snap.clone()),
            in_flight_scan_snapshot: Some(snap),
            has_cache: true,
            generation: 2,
            last_rescan_triggered: Some(Instant::now()),
            ..VolumeSlot::for_test(
                vid,
                "/Volumes/NasSync",
                VolumeKind::Network,
                VolumeIdentity::Network {
                    fstype: "smbfs".to_string(),
                    normalized_source: "//nas.local/NasSync".to_string(),
                    subpath: String::new(),
                },
                store,
            )
        });
    }

    let effects = apply_event(&coord.inner, std::slice::from_ref(&mount), &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects;
    assert!(effects.tasks.is_empty(), "in-flight rescan must not be duplicated");
    assert!(effects.notify.is_none(), "unchanged Syncing state should not emit spurious status notifications");
    assert_eq!(coord.statuses()[0].state, VolumeState::Syncing);
}

#[test]
fn network_periodic_rescan_applies_adaptive_cooldown_for_slow_scans() {
    let now = Instant::now();
    let now_unix = current_unix_secs();
    let mut slot = VolumeSlot {
        display_name: "SlowNas".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/SlowNas".to_string(),
        entry_count: 100,
        last_sync_at: Some(now_unix.saturating_sub(120)),
        has_cache: true,
        // 上次扫描耗了 60 秒，自适应冷却至少 300 秒，即使配置了 60 秒基础间隔也不应立刻重扫
        last_scan_duration: Some(Duration::from_secs(60)),
        ..VolumeSlot::for_test(
            "slow-nas",
            "/Volumes/SlowNas",
            VolumeKind::Network,
            VolumeIdentity::Network {
                fstype: "smbfs".to_string(),
                normalized_source: "//nas.local/SlowNas".to_string(),
                subpath: String::new(),
            },
            IndexStore::new(),
        )
    };

    assert!(!network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));

    // 超过 300 秒冷却期后应触发周期重扫
    slot.last_sync_at = Some(now_unix.saturating_sub(305));
    assert!(network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));

    // 存在待确认原因或处于 NeedsConfirmation 时禁止周期重扫越权覆盖
    slot.pending_confirm_reason = Some(VolumeConfirmReason::FilterWidened);
    assert!(!network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));
    slot.state = VolumeState::NeedsConfirmation;
    assert!(!network_slot_rescan_due(&slot, Duration::from_secs(60), now, now_unix));

    // 开关关闭或间隔为 0 时一律不调度周期重扫；超大分钟数使用饱和乘法避免溢出
    assert_eq!(effective_network_rescan_interval(false, 1440), None);
    assert_eq!(effective_network_rescan_interval(true, 0), None);
    assert_eq!(
        effective_network_rescan_interval(true, 1440),
        Some(Duration::from_secs(24 * 3600))
    );
    assert_eq!(
        effective_network_rescan_interval(true, u64::MAX),
        Some(Duration::from_secs(u64::MAX))
    );
}

#[test]
fn network_rescan_tick_starts_due_network_slots_only_and_respects_recent_trigger() {
    let now = Instant::now();
    let now_unix = current_unix_secs();
    let network = |id: &str, path: &str| VolumeSlot {
        last_sync_at: Some(now_unix.saturating_sub(3600)),
        has_cache: true,
        ..VolumeSlot::for_test(
            id,
            path,
            VolumeKind::Network,
            VolumeIdentity::Network {
                fstype: "smbfs".to_string(),
                normalized_source: format!("//nas{path}"),
                subpath: String::new(),
            },
            IndexStore::new(),
        )
    };
    let local = VolumeSlot {
        last_sync_at: Some(now_unix.saturating_sub(3600)),
        ..VolumeSlot::for_test(
            "local",
            "/Volumes/Disk",
            VolumeKind::LocalExternal,
            VolumeIdentity::PendingPath {
                normalized_path: "/Volumes/Disk".to_string(),
            },
            IndexStore::new(),
        )
    };
    let mut inner = CoordinatorInner {
        config: AppConfig::default(),
        manifest: VolumeManifest::default(),
        slots: vec![network("nas-a", "/Volumes/A"), local, network("nas-b", "/Volumes/B")],
        streams: HashMap::new(),
        on_status_change: None,
        activity: TestActivity::default(),
    };
    inner.slots[2].last_sync_at = Some(now_unix);
    inner.config.index.network_rescan_enabled = true;
    inner.config.index.network_rescan_minutes = 1;

    let effects = network_rescan_tick(&mut inner, now, now_unix);
    let scanned: Vec<_> = effects
        .tasks
        .iter()
        .filter_map(|task| match task {
            WorkerTask::Scan(job) => Some(job.volume_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(scanned, ["nas-a"], "仅到期的在线网络卷发起重扫");
    assert_eq!(inner.slots[0].state, VolumeState::Syncing);
    assert_eq!(inner.slots[0].last_rescan_triggered, Some(now));
    assert!(effects.tasks.iter().all(|task| matches!(task, WorkerTask::Scan(job) if job.serial_scan_required)));

    inner.slots[0].state = VolumeState::Online;
    let again = network_rescan_tick(&mut inner, now + Duration::from_secs(1), now_unix);
    assert!(again.tasks.is_empty(), "刚触发过的槽位在冷却期内不重复发起");
}

#[test]
fn on_config_updated_skips_redundant_reconcile_and_warms_loaded_shards() {
    let cache_dir = tempfile::tempdir().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let rec = make_network_record(
        "/Volumes/Archive",
        "/Volumes/Archive",
        Some("/Volumes/Archive"),
        "",
        "Archive",
        "//nas.local/archive",
        1,
        false,
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec.clone());
    manifest.save_atomic(&volumes_dir).unwrap();
    seed_volume_cache(
        &volumes_dir,
        &rec,
        vec![make_entry(
            "quarterly_report.pdf",
            "/Volumes/Archive/quarterly_report.pdf",
            false,
        )],
    );

    let mut config = AppConfig::default();
    config.index.index_paths = vec!["/Volumes/Archive".to_string()];
    config.index.exclude_paths = vec![];

    let mount_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mount_calls_ref = Arc::clone(&mount_calls);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || {
            mount_calls_ref.fetch_add(1, Ordering::SeqCst);
            base_mounts()
        }),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(mount_calls.load(Ordering::SeqCst), 1);

    // 传入与当前 index 完全一致的配置应直接短路，不触发重复挂载表探测
    coord.on_config_updated(&config);
    assert_eq!(
        mount_calls.load(Ordering::SeqCst),
        1,
        "unchanged IndexConfig must short-circuit without calling mount_lister"
    );

    // 真正修改 index 配置时应触发一次对账，再次重复传入则继续短路
    let mut next = config.clone();
    next.index.exclude.push("cache_tmp".to_string());
    coord.on_config_updated(&next);
    assert_eq!(mount_calls.load(Ordering::SeqCst), 2);
    coord.on_config_updated(&next);
    assert_eq!(mount_calls.load(Ordering::SeqCst), 2);

    // 后台预热应覆盖已加载的离线卷分片并保证立即可搜
    let stores = coord.loaded_stores();
    assert_eq!(stores.len(), 1);
    coord.warm_query_indexes();
    let primary = IndexStore::new();
    let (hits, _, err, _) = coord.search(
        &primary,
        "quarterly_report",
        SearchMode::Substring,
        CaseSensitivity::Auto,
        10,
        true,
    );
    assert!(err.is_none());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].result.entry.name, "quarterly_report.pdf");
}

#[test]
fn local_fallback_matches_replugged_device_and_drifted_mount_without_collision() {
    let identity = VolumeIdentity::LocalFallback {
        fstype: "msdos".into(),
        source: "/dev/disk4s1".into(),
        total_bytes: 32_000_000_000,
        volume_name: "MyUSB".into(),
        subpath: String::new(),
        exact_name_key: false,
    };
    let drifted_mount = MountedFsInfo {
        mount_point: "/Volumes/MyUSB-1".into(),
        fstype: "msdos".into(),
        from_name: "/dev/disk5s1".into(),
        is_local: true,
        uuid: None,
        total_bytes: 32_000_000_000,
        volume_name: "MyUSB-1".into(),
    };
    let exact_other = MountedFsInfo {
        mount_point: "/Volumes/Photos-2025".into(),
        fstype: "msdos".into(),
        from_name: "/dev/disk6s1".into(),
        is_local: true,
        uuid: None,
        total_bytes: 32_000_000_000,
        volume_name: "Photos-2025".into(),
    };
    assert_eq!(
        match_mount_for_identity(&identity, &[exact_other.clone(), drifted_mount.clone()])
            .map(|m| m.mount_point.as_str()),
        Some("/Volumes/MyUSB-1")
    );

    let photos_id = VolumeIdentity::LocalFallback {
        fstype: "msdos".into(),
        source: "/dev/disk6s1".into(),
        total_bytes: 32_000_000_000,
        volume_name: "Photos".into(),
        subpath: String::new(),
        exact_name_key: false,
    };
    assert!(match_mount_for_identity(&photos_id, &[exact_other]).is_none());

    // 两张同容量同卷名无 UUID 盘在线时，精确卷名与原设备节点优先
    let same_name_other_dev = MountedFsInfo {
        mount_point: "/Volumes/MyUSB".into(),
        fstype: "msdos".into(),
        from_name: "/dev/disk7s1".into(),
        is_local: true,
        uuid: None,
        total_bytes: 32_000_000_000,
        volume_name: "MyUSB".into(),
    };
    let same_name_orig_dev = MountedFsInfo {
        mount_point: "/Volumes/MyUSB-orig".into(),
        fstype: "msdos".into(),
        from_name: "/dev/disk4s1".into(),
        is_local: true,
        uuid: None,
        total_bytes: 32_000_000_000,
        volume_name: "MyUSB".into(),
    };
    assert_eq!(
        match_mount_for_identity(&identity, &[same_name_other_dev, same_name_orig_dev, drifted_mount])
            .map(|m| m.from_name.as_str()),
        Some("/dev/disk4s1")
    );

    // 带有效 UUID 的同规格同名卷绝不能被无 UUID 的 LocalFallback 身份误匹配劫持
    let uuid_bearing_mount = MountedFsInfo {
        mount_point: "/Volumes/MyUSB".into(),
        fstype: "msdos".into(),
        from_name: "/dev/disk8s1".into(),
        is_local: true,
        uuid: Some("REAL-EXFAT-UUID-1234".into()),
        total_bytes: 32_000_000_000,
        volume_name: "MyUSB".into(),
    };
    assert!(
        match_mount_for_identity(&identity, &[uuid_bearing_mount]).is_none(),
        "LocalFallback must never hijack a local mount that carries a valid UUID"
    );
}

#[test]
fn twin_local_fallback_drives_do_not_collide_or_steal_slots() {
    let cache_dir = TempDir::new().unwrap();
    let mounts_parent = TempDir::new().unwrap();
    let parent_canon = mounts_parent.path().canonicalize().unwrap();
    let drive1_root = parent_canon.join("Backup-1");
    let drive2_root = parent_canon.join("Backup-2");
    std::fs::create_dir_all(&drive1_root).unwrap();
    std::fs::create_dir_all(&drive2_root).unwrap();
    std::fs::write(drive1_root.join("alpha.txt"), "one").unwrap();
    std::fs::write(drive2_root.join("beta.txt"), "two").unwrap();

    let drive1_str = drive1_root.to_string_lossy().to_string();
    let drive2_str = drive2_root.to_string_lossy().to_string();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![drive1_str.clone(), drive2_str.clone()];
    config.index.include_hidden = true;

    let mut twin_mounts = base_mounts();
    twin_mounts.push(MountedFsInfo {
        mount_point: drive1_str.clone(),
        fstype: "exfat".into(),
        from_name: "/dev/disk4s1".into(),
        is_local: true,
        uuid: None,
        total_bytes: 64_000_000_000,
        volume_name: "Backup-1".into(),
    });
    twin_mounts.push(MountedFsInfo {
        mount_point: drive2_str.clone(),
        fstype: "exfat".into(),
        from_name: "/dev/disk5s1".into(),
        is_local: true,
        uuid: None,
        total_bytes: 64_000_000_000,
        volume_name: "Backup-2".into(),
    });
    let mounts = Arc::new(Mutex::new(twin_mounts));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    coord.initialize(&config, Arc::new(|| {}));
    let statuses = coord.statuses();
    assert_eq!(statuses.len(), 2, "两张同容量编号无 UUID 外置盘必须各自保留独立槽位");
    assert_ne!(
        statuses[0].volume_id, statuses[1].volume_id,
        "两张并发配置的编号无 UUID 外置盘必须拥有互不冲突的 volume_id"
    );
    let active_paths: HashSet<String> = statuses
        .iter()
        .filter_map(|s| s.active_path.clone())
        .collect();
    assert!(active_paths.contains(&drive1_str));
    assert!(active_paths.contains(&drive2_str));
}

#[test]
fn local_fallback_replug_drift_rebases_cached_slot_without_rescan() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let mounts_parent = TempDir::new().unwrap();
    let parent_canon = mounts_parent.path().canonicalize().unwrap();
    let orig_root = parent_canon.join("MyUSB");
    let drifted_root = parent_canon.join("MyUSB-1");
    std::fs::create_dir_all(&drifted_root).unwrap();

    let orig_str = orig_root.to_string_lossy().to_string();
    let drifted_str = drifted_root.to_string_lossy().to_string();
    let live_journal = fsevents::journal_uuid_for_path(&drifted_root);
    let live_event_id = fsevents::current_event_id();

    let identity = VolumeIdentity::LocalFallback {
        fstype: "exfat".into(),
        source: "/dev/disk4s1".into(),
        total_bytes: 64_000_000_000,
        volume_name: "MyUSB".into(),
        subpath: String::new(),
        exact_name_key: false,
    };
    let record = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: orig_str.clone(),
        active_configured_path: orig_str.clone(),
        active_mount_root: Some(orig_str.clone()),
        subpath: String::new(),
        display_name: "MyUSB".into(),
        kind: VolumeKind::LocalExternal,
        fstype: "exfat".into(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(live_event_id),
        journal_uuid: live_journal,
        entry_count: 2,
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
        vec![
            make_entry("MyUSB", &orig_str, true),
            make_entry("invoice.pdf", &format!("{orig_str}/invoice.pdf"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![orig_str.clone()];

    let mut replugged_mounts = base_mounts();
    replugged_mounts.push(MountedFsInfo {
        mount_point: drifted_str.clone(),
        fstype: "exfat".into(),
        from_name: "/dev/disk5s1".into(),
        is_local: true,
        uuid: None,
        total_bytes: 64_000_000_000,
        volume_name: "MyUSB-1".into(),
    });
    let mounts = Arc::new(Mutex::new(replugged_mounts));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    let loaded = coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(loaded, 2);

    let statuses = coord.statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].state, VolumeState::Online);
    assert!(statuses[0].is_remounted);
    assert_eq!(statuses[0].active_path.as_deref(), Some(drifted_str.as_str()));

    let primary = IndexStore::new();
    let (hits, _, err, _) = coord.search(
        &primary,
        "invoice.pdf",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        20,
        true,
    );
    assert!(err.is_none());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].result.entry.path, format!("{drifted_str}/invoice.pdf"));
    assert!(!hits[0].is_offline);
}

#[test]
fn stale_generation_save_does_not_overwrite_newer_cache_and_already_saved_reports_saved() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let root_str = "/Volumes/StaleGenSave";
    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-STALE-GEN-SAVE".to_string(),
        subpath: String::new(),
    };
    let vid = identity.volume_id();
    let cache_path = volumes_dir.join(format!("{vid}.cache"));

    let old_store = IndexStore::new();
    old_store.replace_compact(
        CompactIndex::from_entries(vec![make_entry(
            "old.txt",
            &format!("{root_str}/old.txt"),
            false,
        )])
        .unwrap(),
    );
    let new_store = IndexStore::new();
    new_store.replace_compact(
        CompactIndex::from_entries(vec![
            make_entry("fresh1.txt", &format!("{root_str}/fresh1.txt"), false),
            make_entry("fresh2.txt", &format!("{root_str}/fresh2.txt"), false),
        ])
        .unwrap(),
    );

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    {
        let mut inner = coord.inner.write();
        inner.slots.push(VolumeSlot {
            display_name: "StaleGenSave".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk50s1".to_string(),
            entry_count: 2,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(200),
            has_cache: true,
            dirty_cache: true,
            cache_seq: 3,
            saved_cache_seq: 2,
            generation: 2,
            ..VolumeSlot::for_test(
                vid.clone(),
                root_str.to_string(),
                VolumeKind::LocalExternal,
                identity,
                new_store.clone(),
            )
        });
    }

    // First persist the current generation (gen=2) snapshot.
    // 写盘并把结果交回转移，返回缓存是否确实在盘上
    let settle = |save: CacheSave| {
        let finished = save_caches(&coord.inner, vec![save]).pop().unwrap();
        let on_disk = finished.outcome.on_disk();
        let _ = on_completion(
            &mut coord.inner.write(),
            WorkerEvent::CacheSaveFinished(Box::new(finished)),
            &volumes_dir,
            Instant::now(),
        );
        on_disk
    };
    let fresh_save = coord.inner.read().slots[0].cache_save(&volumes_dir);
    let redundant_save = coord.inner.read().slots[0].cache_save(&volumes_dir);
    assert!(settle(fresh_save));
    assert!(!coord.inner.read().slots[0].dirty_cache, "写盘成功后缓存标记为干净");

    // A stale generation (gen=1) save arriving late must be ignored and must not overwrite disk.
    let stale_save = CacheSave {
        volume_id: vid.clone(),
        generation: 1,
        cache_seq: 1,
        applied_events: 0,
        cache_path: cache_path.clone(),
        store: old_store,
        checkpoint: Some(cache::Checkpoint {
            event_id: 10,
            fingerprint: 1,
        }),
        then: AfterSave::MarkSaved,
    };
    assert!(!settle(stale_save), "stale generation save must not report saved");
    let (reloaded, cp) = cache::load_compact(&cache_path).unwrap();
    assert_eq!(reloaded.len(), 2, "newer generation cache must remain intact");
    assert_eq!(cp.unwrap().event_id, 200);

    // A redundant same-generation save after another saver already persisted seq=3
    // skips disk I/O while still reporting the volume as safely saved.
    assert!(
        settle(redundant_save),
        "already-persisted snapshot must report saved so persist_all updates manifest"
    );
}

#[test]
fn failed_scan_fallback_to_missing_and_offline_prunes_dirty_cache() {
    // Case 1: RootUnavailable fallback to Missing prunes excluded entries.
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let mount_dir = TempDir::new().unwrap();
    let mount_root = mount_dir.path().canonicalize().unwrap();
    let missing_sub = mount_root.join("vanished_subdir");
    let missing_sub_str = missing_sub.to_string_lossy().to_string();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![missing_sub_str.clone()];
    cfg.index.include_hidden = true;
    let old_snap = VolumeScopeSnapshot::from_config(&cfg, &missing_sub, &missing_sub);

    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-SCAN-FAIL-MISSING".to_string(),
        subpath: "vanished_subdir".to_string(),
    };
    let rec = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: missing_sub_str.clone(),
        active_configured_path: missing_sub_str.clone(),
        active_mount_root: Some(mount_root.to_string_lossy().to_string()),
        subpath: "vanished_subdir".to_string(),
        display_name: "MissingFallback".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: None,
        journal_uuid: None,
        entry_count: 2,
        scope_snapshot: Some(old_snap),
        dirty_upper_bound: false,
        pending_confirm_reason: None,
        dirty_filter: false,
        filter_fingerprint: None,
        mount_url: None,
    };
    seed_volume_cache(
        &volumes_dir,
        &rec,
        vec![
            make_entry("keep.txt", &format!("{missing_sub_str}/keep.txt"), false),
            make_entry("secret.txt", &format!("{missing_sub_str}/blocked/secret.txt"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: mount_root.to_string_lossy().to_string(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk61s1".to_string(),
        is_local: true,
        uuid: Some("EXT-SCAN-FAIL-MISSING".to_string()),
        total_bytes: 500_000,
        volume_name: "MissingFallback".to_string(),
    });

    let mut edited = cfg.clone();
    edited.index.exclude.push("blocked".to_string());

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts.clone()),
        Arc::new(|| true),
    );
    coord.initialize(&edited, Arc::new(|| {}));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    // Explicitly trigger rescan against vanished subpath -> falls back to Missing while keeping pruned cache
    assert_eq!(coord.rescan_volume(&missing_sub_str), Ok(true));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Missing);
    let primary = IndexStore::new();
    assert!(
        coord
            .search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .is_empty(),
        "RootUnavailable scan fallback to Missing must preserve pruned exclusions"
    );
    assert_eq!(
        coord
            .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .len(),
        1
    );

    // Case 2: Disconnected scan fallback to Offline prunes excluded entries.
    let cache_dir2 = TempDir::new().unwrap();
    let volumes_dir2 = cache_dir2.path().join("volumes");
    let disk_dir2 = TempDir::new().unwrap();
    let disk_root2 = disk_dir2.path().canonicalize().unwrap();
    std::fs::create_dir_all(disk_root2.join("blocked")).unwrap();
    std::fs::write(disk_root2.join("keep.txt"), "ok").unwrap();
    std::fs::write(disk_root2.join("blocked/secret.txt"), "no").unwrap();
    let disk_str2 = disk_root2.to_string_lossy().to_string();

    let mut cfg2 = AppConfig::default();
    cfg2.index.index_paths = vec![disk_str2.clone()];
    cfg2.index.include_hidden = true;
    let snap_old2 = VolumeScopeSnapshot::from_config(&cfg2, &disk_root2, &disk_root2);

    let mut rec2 = make_network_record(
        &disk_str2,
        &disk_str2,
        Some(&disk_str2),
        "",
        "DisconnFallback",
        "//nas.local/DisconnFallback",
        2,
        false,
    );
    rec2.scope_snapshot = Some(snap_old2);
    seed_volume_cache(
        &volumes_dir2,
        &rec2,
        vec![
            make_entry("keep.txt", &format!("{disk_str2}/keep.txt"), false),
            make_entry("secret.txt", &format!("{disk_str2}/blocked/secret.txt"), false),
        ],
    );
    let mut manifest2 = VolumeManifest::default();
    manifest2.upsert(rec2);
    manifest2.save_atomic(&volumes_dir2).unwrap();

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let disk_str2_clone = disk_str2.clone();
    // First two mount_lister calls (initialize + rescan_volume) see the share mounted;
    // subsequent call inside scan_volume_compact_atomic's is_mounted check reports disconnected.
    let coord2 = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir2.path().to_path_buf(),
        Arc::new(move || {
            let mut m = base_mounts();
            if calls_ref.fetch_add(1, Ordering::SeqCst) < 2 {
                m.push(MountedFsInfo {
                    mount_point: disk_str2_clone.clone(),
                    fstype: "smbfs".to_string(),
                    from_name: "//nas.local/DisconnFallback".to_string(),
                    is_local: false,
                    uuid: None,
                    total_bytes: 500_000,
                    volume_name: "DisconnFallback".to_string(),
                });
            }
            m
        }),
        Arc::new(|| true),
    );
    let mut edited2 = cfg2.clone();
    edited2.index.exclude.push("blocked".to_string());
    coord2.initialize(&edited2, Arc::new(|| {}));
    assert!(coord2.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord2.rescan_volume(&disk_str2), Ok(true));
    assert!(coord2.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord2.statuses()[0].state, VolumeState::Offline);
    assert!(
        coord2
            .search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .is_empty(),
        "Disconnected scan fallback to Offline must keep newly excluded entries pruned"
    );
    assert_eq!(
        coord2
            .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .len(),
        1
    );
}

#[test]
fn scan_whose_volume_left_the_mount_table_keeps_the_previous_cache() {
    // 强制卸载会让内核把目录读取截断成「正常读完」：扫描报告成功但结果残缺。
    // 模拟方式：扫描开始前卷都在挂载表中，扫描结束时的复核看到它已经消失
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    std::fs::write(disk_root.join("survivor.txt"), "ok").unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![disk_str.clone()];
    let mut rec = make_network_record(
        &disk_str,
        &disk_str,
        Some(&disk_str),
        "",
        "Truncated",
        "//nas.local/Truncated",
        2,
        false,
    );
    rec.scope_snapshot = Some(VolumeScopeSnapshot::from_config(&cfg, &disk_root, &disk_root));
    seed_volume_cache(
        &volumes_dir,
        &rec,
        vec![
            make_entry("survivor.txt", &format!("{disk_str}/survivor.txt"), false),
            make_entry("only_in_cache.txt", &format!("{disk_str}/only_in_cache.txt"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec);
    manifest.save_atomic(&volumes_dir).unwrap();

    // 初始化、重新扫描与扫描器开头的挂载检查共三次看到卷在线，之后卷已脱落
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let mount_point = disk_str.clone();
    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || {
            let mut mounts = base_mounts();
            if calls_ref.fetch_add(1, Ordering::SeqCst) < 3 {
                mounts.push(MountedFsInfo {
                    mount_point: mount_point.clone(),
                    fstype: "smbfs".to_string(),
                    from_name: "//nas.local/Truncated".to_string(),
                    is_local: false,
                    uuid: None,
                    total_bytes: 500_000,
                    volume_name: "Truncated".to_string(),
                });
            }
            mounts
        }),
        Arc::new(|| true),
    );
    coord.initialize(&cfg, Arc::new(|| {}));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.rescan_volume(&disk_str), Ok(true));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    assert_eq!(coord.statuses()[0].state, VolumeState::Offline, "按断连处理");
    let primary = IndexStore::new();
    assert_eq!(
        coord
            .search(&primary, "only_in_cache.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .len(),
        1,
        "残缺的扫描结果不得覆盖已有缓存"
    );
}

#[test]
fn orphan_unlink_skips_volume_reclaimed_by_slot_or_manifest() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    std::fs::create_dir_all(&volumes_dir).unwrap();
    let rec = make_network_record(
        "/Volumes/Reclaimed",
        "/Volumes/Reclaimed",
        None,
        "",
        "Reclaimed",
        "//nas.local/Reclaimed",
        1,
        false,
    );
    let vid = rec.volume_id.clone();
    let cache_path = volumes_dir.join(format!("{vid}.cache"));
    std::fs::write(&cache_path, b"LOKI-NEW").unwrap();

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    coord.inner.write().manifest.upsert(rec);

    // Must preserve cache file when manifest already contains the re-added volume.
    unlink_orphan_cache_if_still_absent(&coord.inner, &vid, &cache_path);
    assert!(cache_path.exists(), "reclaimed volume cache must not be unlinked");

    // Once absent from both slots and manifest, orphan file is unlinked cleanly.
    coord.inner.write().manifest.remove_by_path_or_id(&vid);
    unlink_orphan_cache_if_still_absent(&coord.inner, &vid, &cache_path);
    assert!(!cache_path.exists(), "true orphan cache file must be unlinked");
}

#[test]
fn transition_effects_delete_skips_reclaimed_volume_cache() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    std::fs::create_dir_all(&volumes_dir).unwrap();
    let rec = make_network_record(
        "/Volumes/ReclaimedEffects",
        "/Volumes/ReclaimedEffects",
        None,
        "",
        "ReclaimedEffects",
        "//nas.local/ReclaimedEffects",
        1,
        false,
    );
    let vid = rec.volume_id.clone();
    let cache_path = volumes_dir.join(format!("{vid}.cache"));
    std::fs::write(&cache_path, b"LOKI-FRESH").unwrap();

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    coord.inner.write().manifest.upsert(rec);

    let mut stale_effects = TransitionEffects::default();
    stale_effects.push_cache_delete(vid.clone(), cache_path.clone());
    stale_effects.push_cache_delete(vid.clone(), cache_path.clone());
    assert_eq!(stale_effects.files_to_delete.len(), 1);
    coord.execute_effects(stale_effects);
    assert!(
        cache_path.exists(),
        "TransitionEffects::execute must not unlink cache reclaimed by manifest/slots"
    );

    coord.inner.write().manifest.remove_by_path_or_id(&vid);
    let mut final_effects = TransitionEffects::default();
    final_effects.push_cache_delete(vid, cache_path.clone());
    coord.execute_effects(final_effects);
    assert!(
        !cache_path.exists(),
        "TransitionEffects::execute must unlink cache once absent from slots and manifest"
    );
}

#[test]
fn legacy_manifest_backfills_mount_url_on_online_noop_and_preserves_offline() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    std::fs::create_dir_all(&volumes_dir).unwrap();

    let nas_dir = TempDir::new().unwrap();
    let nas_root = nas_dir.path().to_path_buf();
    let nas_str = nas_root.to_string_lossy().to_string();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![nas_str.clone()];
    config.index.include_hidden = true;

    let mut rec = make_network_record(
        &nas_str,
        &nas_str,
        None,
        "",
        "LegacyNAS",
        "//nas.local/Share",
        1,
        false,
    );
    rec.mount_url = None;
    rec.scope_snapshot = Some(VolumeScopeSnapshot::from_config(
        &config,
        Path::new(&nas_str),
        Path::new(&nas_str),
    ));
    seed_volume_cache(
        &volumes_dir,
        &rec,
        vec![make_entry("report.pdf", &format!("{nas_str}/report.pdf"), false)],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut mounts_online = base_mounts();
    mounts_online.push(MountedFsInfo {
        mount_point: nas_str.clone(),
        fstype: "smbfs".to_string(),
        from_name: "//bob:secret@nas.local/Share/".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 1_000_000,
        volume_name: "LegacyNAS".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts_online));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );

    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert_eq!(
        coord.statuses()[0].mount_url.as_deref(),
        Some("smb://bob@nas.local/Share")
    );

    let loaded_online = VolumeManifest::load_from_dir(&volumes_dir);
    assert_eq!(
        loaded_online.records[0].mount_url.as_deref(),
        Some("smb://bob@nas.local/Share")
    );
    let raw_online = std::fs::read_to_string(volumes_dir.join("manifest.json")).unwrap();
    assert!(!raw_online.contains("bob:secret"));

    *mounts_state.lock() = base_mounts();
    coord.notify_volume_did_unmount(&nas_root);
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);
    assert_eq!(
        coord.statuses()[0].mount_url.as_deref(),
        Some("smb://bob@nas.local/Share")
    );

    let loaded_offline = VolumeManifest::load_from_dir(&volumes_dir);
    assert_eq!(
        loaded_offline.records[0].mount_url.as_deref(),
        Some("smb://bob@nas.local/Share")
    );
}
