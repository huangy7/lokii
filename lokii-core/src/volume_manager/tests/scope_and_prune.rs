use super::*;


#[test]
fn config_removal_and_clear_cache_delete_files_and_filter_change_marks_dirty() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");

    let rec_a = make_network_record(
        "/Volumes/VolA",
        "/Volumes/VolA",
        Some("/Volumes/VolA"),
        "",
        "VolA",
        "//nas/VolA",
        1,
        false,
    );
    let rec_b = make_network_record(
        "/Volumes/VolB",
        "/Volumes/VolB",
        Some("/Volumes/VolB"),
        "",
        "VolB",
        "//nas/VolB",
        1,
        false,
    );
    seed_volume_cache(
        &volumes_dir,
        &rec_a,
        vec![make_entry("a.txt", "/Volumes/VolA/a.txt", false)],
    );
    seed_volume_cache(
        &volumes_dir,
        &rec_b,
        vec![make_entry("b.txt", "/Volumes/VolB/b.txt", false)],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec_a.clone());
    manifest.upsert(rec_b.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec!["/Volumes/VolA".to_string(), "/Volumes/VolB".to_string()];

    let mounts = Arc::new(Mutex::new(base_mounts()));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );
    coord.initialize(&config, Arc::new(|| {}));

    // 1. Widen filter rule while offline -> pending_confirm_reason = Some(FilterWidened) in manifest
    let mut updated_filter_cfg = config.clone();
    updated_filter_cfg.index.include_hidden = true;
    coord.on_config_updated(&updated_filter_cfg);

    let m_after_filter = VolumeManifest::load_from_dir(&volumes_dir);
    assert!(m_after_filter
        .records
        .iter()
        .all(|r| r.pending_confirm_reason == Some(VolumeConfirmReason::FilterWidened)));

    // 2. Remove VolA from index_paths -> VolA .cache & manifest record removed
    let mut removed_cfg = updated_filter_cfg.clone();
    removed_cfg.index.index_paths = vec!["/Volumes/VolB".to_string()];
    coord.on_config_updated(&removed_cfg);

    assert!(!volumes_dir.join(format!("{}.cache", rec_a.volume_id)).exists());
    assert!(volumes_dir.join(format!("{}.cache", rec_b.volume_id)).exists());
    let m_after_remove = VolumeManifest::load_from_dir(&volumes_dir);
    assert_eq!(m_after_remove.records.len(), 1);
    assert_eq!(m_after_remove.records[0].volume_id, rec_b.volume_id);
    assert_eq!(coord.statuses().len(), 1);

    // 3. Explicit clear_volume_cache on VolB -> VolB .cache & manifest record removed
    assert_eq!(coord.clear_volume_cache("/Volumes/VolB"), Ok(true));
    assert!(!volumes_dir.join(format!("{}.cache", rec_b.volume_id)).exists());
    let m_after_clear = VolumeManifest::load_from_dir(&volumes_dir);
    assert!(m_after_clear.records.is_empty());
    assert!(coord.statuses().is_empty());
}

#[test]
fn dirty_offline_volume_rescans_with_new_filters_when_mounted() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    std::fs::write(disk_root.join("keep.txt"), "ok").unwrap();
    std::fs::create_dir_all(disk_root.join("secret")).unwrap();
    std::fs::write(disk_root.join("secret/hidden.txt"), "no").unwrap();

    let disk_str = disk_root.to_string_lossy().to_string();
    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-DIRTY-UUID".to_string(),
        subpath: String::new(),
    };
    let record = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: disk_str.clone(),
        active_configured_path: disk_str.clone(),
        active_mount_root: None,
        subpath: String::new(),
        display_name: "ExtDirty".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity: identity.clone(),
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(fsevents::current_event_id()),
        journal_uuid: fsevents::journal_uuid_for_path(&disk_root),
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
            make_entry("keep.txt", &format!("{disk_str}/keep.txt"), false),
            make_entry("hidden.txt", &format!("{disk_str}/secret/hidden.txt"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;

    let mounts = Arc::new(Mutex::new(base_mounts()));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
    );
    coord.initialize(&config, Arc::new(|| {}));

    // Add exclusion while offline -> PruneOnly evicts hidden.txt and advances snapshot
    let mut new_cfg = config.clone();
    new_cfg.index.exclude_paths.push(format!("{disk_str}/secret"));
    coord.on_config_updated(&new_cfg);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

    // Now plug disk in and notify -> directly Online without full rescan
    let mut online_mounts = base_mounts();
    online_mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk10s1".to_string(),
        is_local: true,
        uuid: Some("EXT-DIRTY-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtDirty".to_string(),
    });
    *mounts.lock() = online_mounts;
    coord.notify_volume_mounted(&disk_root);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert_eq!(coord.scans_dispatched(), 0);

    let primary = IndexStore::new();
    let (keep_hits, _, _, _) = coord.search(
        &primary,
        "keep.txt",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        true,
    );
    assert_eq!(keep_hits.len(), 1);
    let (secret_hits, _, _, _) = coord.search(
        &primary,
        "hidden.txt",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        true,
    );
    assert!(secret_hits.is_empty());

    let m_final = VolumeManifest::load_from_dir(&volumes_dir);
    assert_eq!(m_final.records[0].pending_confirm_reason, None);
    assert!(m_final.records[0].scope_snapshot.is_some());
}

#[test]
fn offline_config_and_fda_fingerprint_change_prunes_and_rescans_across_restart() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    std::fs::write(disk_root.join("keep.txt"), "ok").unwrap();
    std::fs::create_dir_all(disk_root.join("secret")).unwrap();
    std::fs::write(disk_root.join("secret/hidden.txt"), "no").unwrap();

    let disk_str = disk_root.to_string_lossy().to_string();
    let mounted = vec![MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk41s1".to_string(),
        is_local: true,
        uuid: Some("EXT-FP-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtFp".to_string(),
    }];

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;

    // 1. Initial launch with FDA=false while mounted: confirm scan completes and stores scope_snapshot.
    {
        let mut m = base_mounts();
        m.extend(mounted.clone());
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || m.clone()),
            Arc::new(|| false),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        coord.persist_all();
    }

    let manifest_after_scan = VolumeManifest::load_from_dir(&volumes_dir);
    assert_eq!(manifest_after_scan.records.len(), 1);
    assert!(manifest_after_scan.records[0].scope_snapshot.is_some());
    assert_eq!(manifest_after_scan.records[0].pending_confirm_reason, None);

    // 2. While quit and unplugged, user edits config.toml to exclude `secret/` (narrowing -> PruneOnly)
    // and flips FDA (completely isolated from external volumes).
    let mut offline_edited_config = config.clone();
    offline_edited_config
        .index
        .exclude_paths
        .push(format!("{disk_str}/secret"));
    let primary = IndexStore::new();
    let mounts_state = Arc::new(Mutex::new(base_mounts()));
    let mounts_read = Arc::clone(&mounts_state);
    {
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts_read.lock().clone()),
            Arc::new(|| true),
        );
        coord.initialize(&offline_edited_config, Arc::new(|| {}));
        assert!(
            coord.wait_for_workers_idle(Duration::from_secs(5)),
            "offline prune worker must finish in time"
        );
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        // Immediately upon offline relaunch, excluded entries must already be pruned.
        let (secret_hits, _, _, _) = coord.search(
            &primary,
            "hidden.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert!(
            secret_hits.is_empty(),
            "excluded secret/hidden.txt must be pruned immediately on offline relaunch"
        );
        let (keep_hits, _, _, _) = coord.search(
            &primary,
            "keep.txt",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            10,
            true,
        );
        assert_eq!(keep_hits.len(), 1);
        let m_after_prune = VolumeManifest::load_from_dir(&volumes_dir);
        assert_eq!(m_after_prune.records[0].pending_confirm_reason, None);
        assert!(m_after_prune.records[0]
            .scope_snapshot
            .as_ref()
            .unwrap()
            .exclude_subpaths
            .contains(&"secret".to_string()));

        // Replug after pure narrowing + FDA flip -> directly Online with ZERO full rescan!
        let mut replugged = base_mounts();
        replugged.extend(mounted);
        *mounts_state.lock() = replugged;
        coord.notify_volume_mounted(&disk_root);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert_eq!(coord.scans_dispatched(), 0);
    }
}

#[test]
fn runtime_exclude_evicts_offline_volume_cache_immediately() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let mounts_parent = TempDir::new().unwrap();
    let parent_canon = mounts_parent.path().canonicalize().unwrap();
    let orig_root = parent_canon.join("Drive");
    let drifted_root = parent_canon.join("Drive-1");
    std::fs::create_dir_all(drifted_root.join("private")).unwrap();
    std::fs::write(drifted_root.join("public.txt"), "ok").unwrap();
    std::fs::write(drifted_root.join("private/tax.pdf"), "secret").unwrap();

    let orig_str = orig_root.to_string_lossy().to_string();
    let drifted_str = drifted_root.to_string_lossy().to_string();
    let config_initial = {
        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![orig_str.clone()];
        cfg.index.include_hidden = true;
        cfg
    };
    let initial_snap =
        VolumeScopeSnapshot::from_config(&config_initial, &orig_root, &drifted_root);

    let identity = VolumeIdentity::LocalUuid {
        uuid: "OFFLINE-EVICT-UUID".to_string(),
        subpath: String::new(),
    };
    let record = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: orig_str.clone(),
        active_configured_path: drifted_str.clone(),
        active_mount_root: Some(drifted_str.clone()),
        subpath: String::new(),
        display_name: "Drive".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: None,
        journal_uuid: None,
        entry_count: 2,
        scope_snapshot: Some(initial_snap),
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
            make_entry("public.txt", &format!("{drifted_str}/public.txt"), false),
            make_entry("tax.pdf", &format!("{drifted_str}/private/tax.pdf"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mounts = Arc::new(Mutex::new(base_mounts()));
    let mounts_read = Arc::clone(&mounts);
    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
        Arc::new(|| true),
    );
    let notify_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let notify_hits_cb = Arc::clone(&notify_hits);
    coord.initialize(
        &config_initial,
        Arc::new(move || {
            notify_hits_cb.fetch_add(1, Ordering::SeqCst);
        }),
    );
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

    // Exclude using the configured path while the offline cache holds drifted paths.
    let mut updated = config_initial.clone();
    updated
        .index
        .exclude_paths
        .push(format!("{orig_str}/private"));
    let before_notify = notify_hits.load(Ordering::SeqCst);
    coord.on_config_updated(&updated);
    assert!(
        coord.wait_for_workers_idle(Duration::from_secs(5)),
        "runtime offline prune worker must finish in time"
    );
    assert!(
        notify_hits.load(Ordering::SeqCst) > before_notify,
        "evicting offline entries must emit status change notification"
    );

    let primary = IndexStore::new();
    let (tax_hits, _, _, _) = coord.search(
        &primary,
        "tax.pdf",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        true,
    );
    assert!(
        tax_hits.is_empty(),
        "newly excluded path on offline remounted drive must disappear from offline search immediately"
    );
    let (pub_hits, _, _, _) = coord.search(
        &primary,
        "public.txt",
        SearchMode::Auto,
        CaseSensitivity::Auto,
        10,
        true,
    );
    assert_eq!(pub_hits.len(), 1);
    assert_eq!(coord.statuses()[0].entry_count, 1);

    // Verify the pruned cache and advanced scope_snapshot were persisted to disk.
    let (persisted_compact, _) =
        cache::load_compact(&volumes_dir.join(format!("{}.cache", record.volume_id))).unwrap();
    assert_eq!(persisted_compact.len(), 1);
    let saved = VolumeManifest::load_from_dir(&volumes_dir);
    assert_eq!(saved.records[0].pending_confirm_reason, None);
    assert!(saved.records[0]
        .scope_snapshot
        .as_ref()
        .unwrap()
        .exclude_subpaths
        .contains(&"private".to_string()));
}

#[test]
fn fda_only_flip_does_not_rescan_external_volume() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    std::fs::write(disk_root.join("initial.txt"), "ok").unwrap();

    let disk_str = disk_root.to_string_lossy().to_string();
    let mounted = vec![MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk42s1".to_string(),
        is_local: true,
        uuid: Some("EXT-FDA-FLIP-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "ExtFdaFlip".to_string(),
    }];

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    config.index.include_hidden = true;

    {
        let mut m = base_mounts();
        m.extend(mounted.clone());
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || m.clone()),
            Arc::new(|| false),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.confirm_all_pending_volume_scans(), 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        coord.persist_all();
    }

    // Flip only has_fda false -> true while keeping config identical: zero rescan!
    let mut m = base_mounts();
    m.extend(mounted);
    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || m.clone()),
        Arc::new(|| true),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert_eq!(
        coord.scans_dispatched(),
        0,
        "FDA-only flip must NEVER trigger external volume rescan"
    );
    assert_eq!(
        VolumeManifest::load_from_dir(&volumes_dir).records[0].pending_confirm_reason,
        None
    );
}

#[test]
fn legacy_v5_zero_fingerprint_prunes_media_children_without_rescan() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let mounts_parent = TempDir::new().unwrap();
    let disk_root = mounts_parent.path().canonicalize().unwrap().join("LegacyVol");
    std::fs::create_dir_all(&disk_root).unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();

    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-LEGACY-ZERO-FP".to_string(),
        subpath: String::new(),
    };
    let record = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: disk_str.clone(),
        active_configured_path: disk_str.clone(),
        active_mount_root: None,
        subpath: String::new(),
        display_name: "LegacyVol".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(123),
        journal_uuid: None,
        entry_count: 3,
        scope_snapshot: None,
        dirty_upper_bound: false,
        pending_confirm_reason: None,
        dirty_filter: false,
        filter_fingerprint: None,
        mount_url: None,
    };
    let compact = CompactIndex::from_entries([
        make_entry(
            "legacy_file.txt",
            &format!("{disk_str}/legacy_file.txt"),
            false,
        ),
        make_entry(
            "Album.musiclibrary",
            &format!("{disk_str}/Album.musiclibrary"),
            true,
        ),
        make_entry(
            "legacy_track.aac",
            &format!("{disk_str}/Album.musiclibrary/legacy_track.aac"),
            false,
        ),
    ])
    .unwrap();
    let cache_path = volumes_dir.join(format!("{}.cache", record.volume_id));
    cache::save_encoded_compact(
        &cache::encode_compact(&compact),
        Some(cache::Checkpoint {
            event_id: 123,
            fingerprint: 0,
        }),
        &cache_path,
    )
    .unwrap();
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![disk_str.clone()];
    let expected_snap = VolumeScopeSnapshot::from_config(&config, &disk_root, &disk_root);

    for expected_prunes in [1, 0] {
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

        let primary = IndexStore::new();
        for (query, expected_hits) in [
            ("legacy_track.aac", 0),
            ("Album.musiclibrary", 1),
            ("legacy_file.txt", 1),
        ] {
            let (hits, _, _, _) = coord.search(
                &primary,
                query,
                SearchMode::Auto,
                CaseSensitivity::Auto,
                10,
                true,
            );
            assert_eq!(hits.len(), expected_hits, "offline search for {query}");
        }
        assert_eq!(coord.prunes_committed(), expected_prunes);
        let (persisted, checkpoint) = cache::load_compact(&cache_path).unwrap();
        assert_eq!(persisted.len(), 2);
        assert_eq!(checkpoint.unwrap().event_id, 123);
        let upgraded = VolumeManifest::load_from_dir(&volumes_dir);
        assert_eq!(upgraded.records[0].scope_snapshot.as_ref(), Some(&expected_snap));
        assert_eq!(upgraded.records[0].pending_confirm_reason, None);
    }
    // 新版 manifest.json 不再写出旧 dirty_filter / filter_fingerprint 字段
    let raw_json = std::fs::read_to_string(volumes_dir.join("manifest.json")).unwrap();
    assert!(!raw_json.contains("\"dirty_filter\""));
    assert!(!raw_json.contains("\"filter_fingerprint\""));
}

#[test]
fn offline_prune_applies_include_hidden_and_exclude_name_rules() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let root_str = "/Volumes/FilterRules";
    let mut config = AppConfig::default();
    config.index.index_paths = vec![root_str.to_string()];
    config.index.include_hidden = true;
    config.index.exclude.clear();

    let mut record = make_network_record(
        root_str,
        root_str,
        None,
        "",
        "FilterRules",
        "//nas.local/FilterRules",
        4,
        false,
    );
    record.scope_snapshot = Some(VolumeScopeSnapshot::from_config(
        &config,
        Path::new(root_str),
        Path::new(root_str),
    ));
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![
            make_entry("readme.md", &format!("{root_str}/readme.md"), false),
            make_entry(".env", &format!("{root_str}/.env"), false),
            make_entry(".hidden_dir", &format!("{root_str}/.hidden_dir"), true),
            make_entry("secret.txt", &format!("{root_str}/.hidden_dir/secret.txt"), false),
            make_entry("bundle.js", &format!("{root_str}/dist/bundle.js"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record);
    manifest.save_atomic(&volumes_dir).unwrap();

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert_eq!(coord.total_entry_count(&IndexStore::new()), 5);

    let mut updated = config.clone();
    updated.index.include_hidden = false;
    updated.index.exclude = vec!["dist".to_string()];
    coord.on_config_updated(&updated);
    assert!(
        coord.wait_for_workers_idle(Duration::from_secs(5)),
        "offline prune worker must finish in time"
    );

    let primary = IndexStore::new();
    assert_eq!(
        coord.search(&primary, "readme.md", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.len(),
        1
    );
    assert!(
        coord.search(&primary, ".env", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.is_empty()
    );
    assert!(
        coord.search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.is_empty()
    );
    assert!(
        coord.search(&primary, "bundle.js", SearchMode::Auto, CaseSensitivity::Auto, 10, true).0.is_empty()
    );
    assert_eq!(coord.statuses()[0].entry_count, 1);
}

#[test]
fn repeated_reconciles_do_not_reprune_and_mounted_confirm_scan_skips_prune() {
    // Part 1: Offline shard prunes once per scope_snapshot across repeated mount polls and restarts.
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let root_str = "/Volumes/NoReprune";
    let mut config = AppConfig::default();
    config.index.index_paths = vec![root_str.to_string()];
    config.index.include_hidden = true;

    let mut record = make_network_record(
        root_str,
        root_str,
        None,
        "",
        "NoReprune",
        "//nas.local/NoReprune",
        2,
        false,
    );
    record.scope_snapshot = Some(VolumeScopeSnapshot::from_config(
        &config,
        Path::new(root_str),
        Path::new(root_str),
    ));
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![
            make_entry("keep.txt", &format!("{root_str}/keep.txt"), false),
            make_entry("drop.txt", &format!("{root_str}/blocked/drop.txt"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut edited_cfg = config.clone();
    edited_cfg.index.exclude.push("blocked".to_string());
    let expected_snap = VolumeScopeSnapshot::from_config(
        &edited_cfg,
        Path::new(root_str),
        Path::new(root_str),
    );

    {
        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.initialize(&config, Arc::new(|| {}));
        assert_eq!(coord.prunes_committed(), 0);

        coord.on_config_updated(&edited_cfg);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.prunes_committed(), 1);
        assert_eq!(
            VolumeManifest::load_from_dir(&volumes_dir).records[0].scope_snapshot,
            Some(expected_snap)
        );

        // Repeated mount-table reconciles while still offline must NOT re-prune.
        let dummy_mounts = base_mounts();
        coord.execute_effects(apply_event(&coord.inner, &dummy_mounts, &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects);
        coord.execute_effects(apply_event(&coord.inner, &dummy_mounts, &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.prunes_committed(), 1);
    }

    // Restarting with the same edited config still skips pruning because scope_snapshot persisted.
    {
        let coord_restart = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord_restart.initialize(&edited_cfg, Arc::new(|| {}));
        assert!(coord_restart.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord_restart.prunes_committed(), 0);
    }

    // Part 2: Mounted FilterWidened slot enters NeedsConfirmation and skips pruning on confirm scan.
    let mounted_cache = TempDir::new().unwrap();
    let mounted_vols = mounted_cache.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();
    std::fs::write(disk_root.join("fresh.txt"), "ok").unwrap();

    let id_mounted = VolumeIdentity::LocalUuid {
        uuid: "EXT-MOUNTED-NO-PRUNE".to_string(),
        subpath: String::new(),
    };
    let mounted_record = VolumeRecord {
        volume_id: id_mounted.volume_id(),
        configured_path: disk_str.clone(),
        active_configured_path: disk_str.clone(),
        active_mount_root: Some(disk_str.clone()),
        subpath: String::new(),
        display_name: "MountedNoPrune".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity: id_mounted,
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(fsevents::current_event_id()),
        journal_uuid: Some("MOUNTED-NO-PRUNE-JUUID".to_string()),
        entry_count: 1,
        scope_snapshot: None,
        dirty_upper_bound: false,
        pending_confirm_reason: Some(VolumeConfirmReason::FilterWidened),
        dirty_filter: false,
        filter_fingerprint: None,
        mount_url: None,
    };
    seed_volume_cache(
        &mounted_vols,
        &mounted_record,
        vec![make_entry("old.txt", &format!("{disk_str}/blocked/old.txt"), false)],
    );
    let mut m2 = VolumeManifest::default();
    m2.upsert(mounted_record);
    m2.save_atomic(&mounted_vols).unwrap();

    let mut online_mounts = base_mounts();
    online_mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk44s1".to_string(),
        is_local: true,
        uuid: Some("EXT-MOUNTED-NO-PRUNE".to_string()),
        total_bytes: 500_000,
        volume_name: "MountedNoPrune".to_string(),
    });
    let mut mounted_cfg = AppConfig::default();
    mounted_cfg.index.index_paths = vec![disk_str];
    mounted_cfg.index.exclude.push("blocked".to_string());

    let coord_mounted = VolumeCoordinator::with_mount_and_journal_provider(
        mounted_cache.path().to_path_buf(),
        Arc::new(move || online_mounts.clone()),
        Arc::new(|_| Some("MOUNTED-NO-PRUNE-JUUID".to_string())),
    );
    coord_mounted.initialize(&mounted_cfg, Arc::new(|| {}));
    assert!(coord_mounted.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord_mounted.statuses()[0].state, VolumeState::NeedsConfirmation);
    assert_eq!(
        coord_mounted.statuses()[0].confirm_reason,
        Some(VolumeConfirmReason::FilterWidened)
    );
    assert_eq!(coord_mounted.prunes_committed(), 0);
    assert_eq!(coord_mounted.confirm_all_pending_volume_scans(), 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && coord_mounted.statuses()[0].state != VolumeState::Online {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(coord_mounted.statuses()[0].state, VolumeState::Online);
    assert_eq!(coord_mounted.prunes_committed(), 0);
}

#[test]
fn execute_prune_job_skips_when_active_configured_path_drifted() {
    let cache_dir = TempDir::new().unwrap();
    let orig_root = "/Volumes/Drive";
    let drifted_root = "/Volumes/Drive-1";

    let mut config = AppConfig::default();
    config.index.index_paths = vec![orig_root.to_string()];
    config.index.exclude.push("blocked".to_string());
    config.index.include_hidden = true;
    let target_snap = VolumeScopeSnapshot::from_config(
        &config,
        Path::new(orig_root),
        Path::new(orig_root),
    );

    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-DRIFT-PRUNE-GUARD".to_string(),
        subpath: String::new(),
    };
    let vid = identity.volume_id();
    let store = IndexStore::new();
    store.replace_compact(
        CompactIndex::from_entries(vec![
            make_entry("Drive", orig_root, true),
            make_entry("keep.txt", &format!("{orig_root}/keep.txt"), false),
            make_entry("secret.txt", &format!("{orig_root}/blocked/secret.txt"), false),
        ])
        .unwrap(),
    );

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    let stale_effects = {
        let mut inner = coord.inner.write();
        inner.config = config.clone();
        inner.slots.push(VolumeSlot {
            active_mount_root: None,
            display_name: "Drive".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk45s1".to_string(),
            state: VolumeState::Offline,
            entry_count: 3,
            last_sync_at: Some(1_700_000_000),
            has_cache: true,
            ..VolumeSlot::for_test(
                vid.clone(),
                orig_root.to_string(),
                VolumeKind::LocalExternal,
                identity,
                store.clone(),
            )
        });
        let mut effects = TransitionEffects::default();
        enqueue_prune_for_slot(&mut inner.slots[0], target_snap.clone(), true, false, &mut effects);

        // Simulate mount-root drift between enqueue and off-lock prune execution.
        store.write().rebase_mount_root(orig_root, drifted_root).unwrap();
        inner.slots[0].active_configured_path = drifted_root.to_string();
        inner.slots[0].in_flight_prune_snapshot = None;
        inner.slots[0].is_remounted = true;
        effects
    };

    coord.execute_effects(stale_effects);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    assert_eq!(coord.prunes_committed(), 0, "drifted job must be skipped");
    assert_eq!(store.len(), 3, "drifted store must not be wiped");
    assert_eq!(coord.inner.read().slots[0].scope_snapshot, None);

    // Fresh enqueue against the updated drifted_root prunes only excluded entries.
    let drifted_snap = VolumeScopeSnapshot::from_config(
        &config,
        Path::new(orig_root),
        Path::new(drifted_root),
    );
    let fresh_effects = {
        let mut inner = coord.inner.write();
        let mut effects = TransitionEffects::default();
        enqueue_prune_for_slot(&mut inner.slots[0], drifted_snap.clone(), true, false, &mut effects);
        effects
    };
    coord.execute_effects(fresh_effects);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    assert_eq!(coord.prunes_committed(), 1);
    assert_eq!(coord.inner.read().slots[0].scope_snapshot, Some(drifted_snap));
    let remaining_paths: Vec<String> = store
        .read()
        .iter()
        .map(|(_, v)| v.materialize().path)
        .collect();
    assert_eq!(remaining_paths.len(), 2);
    assert!(remaining_paths.contains(&format!("{drifted_root}/keep.txt")));
    assert!(!remaining_paths.iter().any(|p| p.ends_with("secret.txt")));
}

#[test]
fn execute_prune_job_skips_stale_target_snapshot_and_narrow_then_widen_flow() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let root_str = "/Volumes/FpGuard";

    let mut cfg_a = AppConfig::default();
    cfg_a.index.index_paths = vec![root_str.to_string()];
    cfg_a.index.include_hidden = true;
    cfg_a.index.exclude = vec!["alpha".to_string()];
    let snap_a = VolumeScopeSnapshot::from_config(&cfg_a, Path::new(root_str), Path::new(root_str));

    let mut cfg_b = cfg_a.clone();
    cfg_b.index.exclude.push("beta".to_string());
    let snap_b = VolumeScopeSnapshot::from_config(&cfg_b, Path::new(root_str), Path::new(root_str));
    assert_ne!(snap_a, snap_b);

    let mut record = make_network_record(
        root_str,
        root_str,
        None,
        "",
        "FpGuard",
        "//nas.local/FpGuard",
        3,
        false,
    );
    record.scope_snapshot = Some(snap_a.clone());
    seed_volume_cache(
        &volumes_dir,
        &record,
        vec![
            make_entry("keep.txt", &format!("{root_str}/keep.txt"), false),
            make_entry("beta.txt", &format!("{root_str}/beta/beta.txt"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    coord.initialize(&cfg_a, Arc::new(|| {}));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    // Enqueue a job with stale target_snapshot while inner.config has moved to cfg_b.
    let mut stale_snap = snap_a.clone();
    stale_snap.exclude.push("stale_only".to_string());
    let stale_effects = {
        let mut inner = coord.inner.write();
        inner.config = cfg_b.clone();
        let mut effects = TransitionEffects::default();
        enqueue_prune_for_slot(&mut inner.slots[0], stale_snap, true, false, &mut effects);
        effects
    };
    coord.execute_effects(stale_effects);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.prunes_committed(), 0, "stale target_snapshot job must be skipped");
    assert_eq!(coord.inner.read().slots[0].store.len(), 2);

    // Reset inner.config to cfg_a, then narrow cfg_a -> cfg_b (PruneOnly) and widen cfg_b -> cfg_a (FilterWidened).
    {
        let mut inner = coord.inner.write();
        inner.config = cfg_a.clone();
        inner.slots[0].in_flight_prune_snapshot = None;
    }
    coord.on_config_updated(&cfg_b);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.prunes_committed(), 1);
    assert_eq!(coord.inner.read().slots[0].scope_snapshot, Some(snap_b.clone()));
    assert_eq!(coord.inner.read().slots[0].store.len(), 1);

    // Removing "beta" from exclude widens relative to snap_b -> pending_confirm_reason = FilterWidened
    coord.on_config_updated(&cfg_a);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.prunes_committed(), 1);
    assert_eq!(
        VolumeManifest::load_from_dir(&volumes_dir).records[0].pending_confirm_reason,
        Some(VolumeConfirmReason::FilterWidened)
    );
    assert_eq!(
        VolumeManifest::load_from_dir(&volumes_dir).records[0].scope_snapshot,
        Some(snap_b)
    );
}

#[test]
fn failed_prune_cache_save_does_not_advance_scope_snapshot_until_persisted() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let root_a = "/Volumes/DirtyPruneA";
    let root_b = "/Volumes/DirtyPruneB";

    let mut config = AppConfig::default();
    config.index.index_paths = vec![root_b.to_string(), root_a.to_string()];
    config.index.include_hidden = true;
    let snap_a_initial =
        VolumeScopeSnapshot::from_config(&config, Path::new(root_a), Path::new(root_a));
    let snap_b_initial =
        VolumeScopeSnapshot::from_config(&config, Path::new(root_b), Path::new(root_b));

    let mut rec_a = make_network_record(
        root_a,
        root_a,
        None,
        "",
        "DirtyPruneA",
        "//nas.local/DirtyPruneA",
        2,
        false,
    );
    rec_a.scope_snapshot = Some(snap_a_initial.clone());
    let mut rec_b = make_network_record(
        root_b,
        root_b,
        None,
        "",
        "DirtyPruneB",
        "//nas.local/DirtyPruneB",
        1,
        false,
    );
    rec_b.scope_snapshot = Some(snap_b_initial);

    seed_volume_cache(
        &volumes_dir,
        &rec_a,
        vec![
            make_entry("keep.txt", &format!("{root_a}/keep.txt"), false),
            make_entry("drop.txt", &format!("{root_a}/blocked/drop.txt"), false),
        ],
    );
    seed_volume_cache(
        &volumes_dir,
        &rec_b,
        vec![make_entry("b.txt", &format!("{root_b}/b.txt"), false)],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec_a.clone());
    manifest.upsert(rec_b.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    coord.initialize(&config, Arc::new(|| {}));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    // Replace rec_a's .cache with a non-empty directory so rename() fails like a disk/IO error.
    let cache_a = volumes_dir.join(format!("{}.cache", rec_a.volume_id));
    std::fs::remove_file(&cache_a).unwrap();
    std::fs::create_dir_all(cache_a.join("blocker")).unwrap();

    let mut updated = config.clone();
    updated.index.exclude.push("blocked".to_string());
    let snap_a_updated =
        VolumeScopeSnapshot::from_config(&updated, Path::new(root_a), Path::new(root_a));
    coord.on_config_updated(&updated);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    // Slot A's cache flush failed -> scope_snapshot must NOT advance in memory or manifest.json!
    {
        let guard = coord.inner.read();
        let slot_a = guard
            .slots
            .iter()
            .find(|s| s.volume_id == rec_a.volume_id)
            .unwrap();
        assert!(slot_a.dirty_cache);
        assert_eq!(slot_a.scope_snapshot, Some(snap_a_initial.clone()));
    }
    let saved_manifest = VolumeManifest::load_from_dir(&volumes_dir);
    let saved_a = saved_manifest
        .records
        .iter()
        .find(|r| r.volume_id == rec_a.volume_id)
        .unwrap();
    assert_eq!(
        saved_a.scope_snapshot,
        Some(snap_a_initial),
        "manifest must not advance scope_snapshot while pruned shard failed to flush"
    );

    // Once the disk obstacle is cleared, persist_all flushes slot A and next reconcile cleanly advances scope_snapshot.
    std::fs::remove_dir_all(&cache_a).unwrap();
    coord.persist_all();
    let dummy_mounts = base_mounts();
    coord.execute_effects(apply_event(&coord.inner, &dummy_mounts, &volumes_dir, SlotEvent::MountsRefreshed, Instant::now()).effects);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    let flushed_manifest = VolumeManifest::load_from_dir(&volumes_dir);
    let flushed_a = flushed_manifest
        .records
        .iter()
        .find(|r| r.volume_id == rec_a.volume_id)
        .unwrap();
    assert_eq!(flushed_a.scope_snapshot, Some(snap_a_updated));
    let (reloaded_a, _) = cache::load_compact(&cache_a).unwrap();
    assert_eq!(reloaded_a.len(), 1);
}

#[test]
fn drifted_mount_rescan_keeps_configured_exclude_paths_excluded() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let mounts_parent = TempDir::new().unwrap();
    let parent_canon = mounts_parent.path().canonicalize().unwrap();
    let orig_root = parent_canon.join("Drive");
    let drifted_root = parent_canon.join("Drive-1");
    std::fs::create_dir_all(drifted_root.join("private")).unwrap();
    std::fs::write(drifted_root.join("public.txt"), "ok").unwrap();
    std::fs::write(drifted_root.join("fresh.txt"), "new").unwrap();
    std::fs::write(drifted_root.join("private/tax.pdf"), "secret").unwrap();

    let orig_str = orig_root.to_string_lossy().to_string();
    let drifted_str = drifted_root.to_string_lossy().to_string();
    let mut config = AppConfig::default();
    config.index.index_paths = vec![orig_str.clone()];
    config.index.include_hidden = true;
    let initial_snap = VolumeScopeSnapshot::from_config(&config, &orig_root, &drifted_root);

    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-DRIFT-SCAN-EXCLUDE".to_string(),
        subpath: String::new(),
    };
    let record = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: orig_str.clone(),
        active_configured_path: drifted_str.clone(),
        active_mount_root: Some(drifted_str.clone()),
        subpath: String::new(),
        display_name: "Drive".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(fsevents::current_event_id()),
        journal_uuid: fsevents::journal_uuid_for_path(&drifted_root),
        entry_count: 2,
        scope_snapshot: Some(initial_snap),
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
            make_entry("public.txt", &format!("{drifted_str}/public.txt"), false),
            make_entry("tax.pdf", &format!("{drifted_str}/private/tax.pdf"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(record);
    manifest.save_atomic(&volumes_dir).unwrap();

    let mounts_state = Arc::new(Mutex::new(base_mounts()));
    let mounts_read = Arc::clone(&mounts_state);
    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
        Arc::new(|| true),
    );
    let mut excluded_cfg = config.clone();
    excluded_cfg
        .index
        .exclude_paths
        .push(format!("{orig_str}/private"));
    coord.initialize(&excluded_cfg, Arc::new(|| {}));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    let primary = IndexStore::new();
    assert!(
        coord
            .search(&primary, "tax.pdf", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .is_empty(),
        "offline prune must remove configured exclude_paths under drifted mount"
    );

    // Replug at the drifted mount root (`Drive-1`) then run explicit rescan: must keep `private/tax.pdf` excluded.
    let mut replugged = base_mounts();
    replugged.push(MountedFsInfo {
        mount_point: drifted_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk72s1".to_string(),
        is_local: true,
        uuid: Some("EXT-DRIFT-SCAN-EXCLUDE".to_string()),
        total_bytes: 500_000,
        volume_name: "Drive-1".to_string(),
    });
    *mounts_state.lock() = replugged;
    coord.notify_volume_mounted(&drifted_root);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert_eq!(coord.scans_dispatched(), 0);

    assert_eq!(coord.rescan_volume(&orig_str), Ok(true));
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && coord.statuses()[0].state != VolumeState::Online {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));

    assert!(
        coord
            .search(&primary, "tax.pdf", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .is_empty(),
        "drifted mount rescan must not resurrect entries excluded under configured_path"
    );
    assert_eq!(
        coord
            .search(&primary, "fresh.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .len(),
        1
    );
}

#[test]
fn will_unmount_during_narrowing_rescan_prunes_offline_cache_immediately() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let root_str = "/Volumes/WillUnmountPrune";
    let mut old_cfg = AppConfig::default();
    old_cfg.index.index_paths = vec![root_str.to_string()];
    old_cfg.index.include_hidden = true;
    let old_snap =
        VolumeScopeSnapshot::from_config(&old_cfg, Path::new(root_str), Path::new(root_str));

    let mut cfg = old_cfg.clone();
    cfg.index.exclude.push("blocked".to_string());

    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-WILL-UNMOUNT-PRUNE".to_string(),
        subpath: String::new(),
    };
    let vid = identity.volume_id();
    let store = IndexStore::new();
    store.replace_compact(
        CompactIndex::from_entries(vec![
            make_entry("keep.txt", &format!("{root_str}/keep.txt"), false),
            make_entry("secret.txt", &format!("{root_str}/blocked/secret.txt"), false),
        ])
        .unwrap(),
    );
    let cache_path = volumes_dir.join(format!("{vid}.cache"));
    cache::save_compact(&store.read(), None, &cache_path).unwrap();

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
        Arc::new(|| true),
    );
    {
        let mut inner = coord.inner.write();
        inner.config = cfg;
        inner.slots.push(VolumeSlot {
            display_name: "WillUnmountPrune".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk73s1".to_string(),
            state: VolumeState::Syncing,
            entry_count: 2,
            last_sync_at: Some(1_700_000_000),
            scope_snapshot: Some(old_snap),
            has_cache: true,
            ..VolumeSlot::for_test(
                vid,
                root_str.to_string(),
                VolumeKind::LocalExternal,
                identity,
                store,
            )
        });
    }

    // Calling willUnmount alone (without didUnmount) must cancel the scan and prune immediately.
    coord.notify_volume_will_unmount(Path::new(root_str));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Offline);

    let primary = IndexStore::new();
    assert!(
        coord
            .search(&primary, "secret.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .is_empty(),
        "willUnmount interrupting a scan must prune excluded entries immediately"
    );
    assert_eq!(
        coord
            .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .len(),
        1
    );
}

#[test]
fn cross_volume_isolation_and_online_drifted_prune() {
    let cache_dir = TempDir::new().unwrap();
    let mounts_parent = TempDir::new().unwrap();
    let parent_canon = mounts_parent.path().canonicalize().unwrap();
    let orig_root = parent_canon.join("Work22T");
    let drifted_root = parent_canon.join("Work22T-1");
    let local_dir = TempDir::new().unwrap();
    std::fs::create_dir_all(drifted_root.join("Cache")).unwrap();
    std::fs::write(drifted_root.join("keep.txt"), "ok").unwrap();
    std::fs::write(drifted_root.join("Cache/junk.tmp"), "drop").unwrap();

    let orig_str = orig_root.to_string_lossy().to_string();
    let drifted_str = drifted_root.to_string_lossy().to_string();
    let local_str = local_dir.path().canonicalize().unwrap().to_string_lossy().to_string();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![local_str.clone(), orig_str.clone()];
    config.index.index_apps = false;
    config.index.include_hidden = false;

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: drifted_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk80s1".to_string(),
        is_local: true,
        uuid: Some("EXT-ISOLATION-UUID".to_string()),
        total_bytes: 22_000_000_000_000,
        volume_name: "Work22T-1".to_string(),
    });
    let mounts_arc = Arc::new(Mutex::new(mounts));
    let mounts_read = Arc::clone(&mounts_arc);
    let fda = Arc::new(AtomicBool::new(false));
    let fda_read = Arc::clone(&fda);

    let coord = VolumeCoordinator::with_mount_and_fda_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts_read.lock().clone()),
        Arc::new(move || fda_read.load(Ordering::SeqCst)),
    );

    // Seed cached slot on drifted mount and initialize -> Online with live stream
    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-ISOLATION-UUID".to_string(),
        subpath: String::new(),
    };
    let volumes_dir = cache_dir.path().join("volumes");
    let init_snap = VolumeScopeSnapshot::from_config(&config, &orig_root, &drifted_root);
    let rec = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: orig_str.clone(),
        active_configured_path: drifted_str.clone(),
        active_mount_root: Some(drifted_str.clone()),
        subpath: String::new(),
        display_name: "Work22T".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(fsevents::current_event_id()),
        journal_uuid: fsevents::journal_uuid_for_path(&drifted_root),
        entry_count: 2,
        scope_snapshot: Some(init_snap),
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
            make_entry("keep.txt", &format!("{drifted_str}/keep.txt"), false),
            make_entry("junk.tmp", &format!("{drifted_str}/Cache/junk.tmp"), false),
        ],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec);
    manifest.save_atomic(&volumes_dir).unwrap();

    coord.initialize(&config, Arc::new(|| {}));
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert_eq!(coord.scans_dispatched(), 0);
    let gen_before = coord.slot_generation(&orig_str).unwrap();
    assert!(coord.inner.read().slots[0].attached_stream.is_some());

    // 1. Mutate local index_paths, toggle index_apps, exclude a local path, flip has_fda:
    //    external volume MUST stay Online with no scan dispatched and untouched generation/stream!
    let mut cfg_local_edits = config.clone();
    cfg_local_edits.index.index_paths.push("/tmp".to_string());
    cfg_local_edits.index.index_apps = true;
    cfg_local_edits.index.exclude_paths.push(format!("{local_str}/local_skip"));
    fda.store(true, Ordering::SeqCst);
    coord.on_config_updated(&cfg_local_edits);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.scans_dispatched(), 0);
    assert_eq!(coord.prunes_committed(), 0);
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert_eq!(coord.slot_generation(&orig_str), Some(gen_before));
    assert!(coord.inner.read().slots[0].attached_stream.is_some());

    // 2. Add configured exclude path `/Volumes/Work22T/Cache` while online in `-1` drifted state:
    //    PruneOnly evicts Cache/junk.tmp, advances scope_snapshot, keeps Online, reattaches stream, no scan dispatched!
    let mut cfg_vol_exclude = cfg_local_edits.clone();
    cfg_vol_exclude.index.exclude_paths.push(format!("{orig_str}/Cache"));
    coord.on_config_updated(&cfg_vol_exclude);
    assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord.scans_dispatched(), 0);
    assert_eq!(coord.prunes_committed(), 1);
    assert_eq!(coord.statuses()[0].state, VolumeState::Online);
    assert!(coord.inner.read().slots[0].attached_stream.is_some());

    let primary = IndexStore::new();
    assert!(coord
        .search(&primary, "junk.tmp", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
        .0
        .is_empty());
    assert_eq!(
        coord
            .search(&primary, "keep.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .len(),
        1
    );
    let saved = VolumeManifest::load_from_dir(&volumes_dir);
    assert!(saved.records[0]
        .scope_snapshot
        .as_ref()
        .unwrap()
        .exclude_subpaths
        .contains(&"Cache".to_string()));
}

#[test]
fn needs_confirmation_priority_aba_rollback_and_lossless_cancel() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let disk_dir = TempDir::new().unwrap();
    let disk_root = disk_dir.path().canonicalize().unwrap();
    let disk_str = disk_root.to_string_lossy().to_string();
    std::fs::write(disk_root.join("base.txt"), "ok").unwrap();

    let mut base_cfg = AppConfig::default();
    base_cfg.index.index_paths = vec![disk_str.clone()];
    base_cfg.index.include_hidden = false;

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: disk_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk85s1".to_string(),
        is_local: true,
        uuid: Some("EXT-ABA-UUID".to_string()),
        total_bytes: 500_000,
        volume_name: "AbaDisk".to_string(),
    });
    let mounts_state = Arc::new(Mutex::new(mounts.clone()));
    let live_journal = Arc::new(Mutex::new(Some("JUUID-A".to_string())));

    // 1. Seed online APFS volume -> widen filter -> NeedsConfirmation(FilterWidened) + live stream + dirty_upper_bound
    let identity = VolumeIdentity::LocalUuid {
        uuid: "EXT-ABA-UUID".to_string(),
        subpath: String::new(),
    };
    let base_snap = VolumeScopeSnapshot::from_config(&base_cfg, &disk_root, &disk_root);
    let init_rec = VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: disk_str.clone(),
        active_configured_path: disk_str.clone(),
        active_mount_root: Some(disk_str.clone()),
        subpath: String::new(),
        display_name: "AbaDisk".to_string(),
        kind: VolumeKind::LocalExternal,
        fstype: "apfs".to_string(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: Some(fsevents::current_event_id()),
        journal_uuid: Some("JUUID-A".to_string()),
        entry_count: 1,
        scope_snapshot: Some(base_snap.clone()),
        dirty_upper_bound: false,
        pending_confirm_reason: None,
        dirty_filter: false,
        filter_fingerprint: None,
        mount_url: None,
    };
    seed_volume_cache(
        &volumes_dir,
        &init_rec,
        vec![make_entry("base.txt", &format!("{disk_str}/base.txt"), false)],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(init_rec.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut widened_cfg = base_cfg.clone();
    widened_cfg.index.include_hidden = true;

    let primary = IndexStore::new();
    {
        let m_read = Arc::clone(&mounts_state);
        let j_read = Arc::clone(&live_journal);
        let coord = VolumeCoordinator::with_mount_and_journal_provider(
            cache_dir.path().to_path_buf(),
            Arc::new(move || m_read.lock().clone()),
            Arc::new(move |_| j_read.lock().clone()),
        );
        coord.initialize(&base_cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);

        coord.on_config_updated(&widened_cfg);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::FilterWidened)
        );
        assert!(coord.inner.read().slots[0].dirty_upper_bound);
        assert!(coord.inner.read().slots[0].attached_stream.is_some());

        // Write a hidden file during deferral -> ingested via widened live stream!
        std::thread::sleep(Duration::from_millis(250));
        std::fs::write(disk_root.join(".deferred_hidden.txt"), "h").unwrap();
        let dl = Instant::now() + Duration::from_secs(8);
        let mut saw_hidden = false;
        while Instant::now() < dl {
            if !coord
                .search(&primary, ".deferred_hidden.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, false)
                .0
                .is_empty()
            {
                saw_hidden = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(saw_hidden, "live stream must ingest hidden file during FilterWidened deferral");
        coord.persist_all();
    }

    // 2. Restart with widened_cfg -> stays NeedsConfirmation(FilterWidened) with live stream
    {
        let m_read = Arc::clone(&mounts_state);
        let j_read = Arc::clone(&live_journal);
        let coord = VolumeCoordinator::with_mount_and_journal_provider(
            cache_dir.path().to_path_buf(),
            Arc::new(move || m_read.lock().clone()),
            Arc::new(move |_| j_read.lock().clone()),
        );
        coord.initialize(&widened_cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::FilterWidened)
        );
        assert!(coord.inner.read().slots[0].attached_stream.is_some());

        // Online ABA rollback back to base_cfg -> auto PruneJob evicts .deferred_hidden.txt & restores Online!
        coord.on_config_updated(&base_cfg);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.prunes_committed(), 1);
        assert_eq!(coord.statuses()[0].state, VolumeState::Online);
        assert!(!coord.inner.read().slots[0].dirty_upper_bound);
        assert!(coord
            .search(&primary, ".deferred_hidden.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, true)
            .0
            .is_empty());

        // Widen again, go offline, rotate journal UUID -> replug: JournalInvalidated overrides FilterWidened & no stream!
        coord.on_config_updated(&widened_cfg);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        *mounts_state.lock() = base_mounts();
        coord.notify_volume_will_unmount(&disk_root);
        let saved_ev_id = coord.inner.read().slots[0].last_event_id;
        *live_journal.lock() = Some("JUUID-ROTATED".to_string());
        *mounts_state.lock() = mounts.clone();
        coord.notify_volume_mounted(&disk_root);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::JournalInvalidated)
        );
        assert!(
            coord.inner.read().slots[0].attached_stream.is_none(),
            "JournalInvalidated must NOT attach live stream"
        );
        assert_eq!(coord.inner.read().slots[0].last_event_id, saved_ev_id);

        // Cancel flow 1: confirm scan on NeedsConfirmation then cancel immediately -> preserves old cache & returns to NeedsConfirmation
        {
            let mut inner = coord.inner.write();
            inner.slots[0].state = VolumeState::Syncing;
        }
        assert_eq!(coord.cancel_volume_scan(&init_rec.volume_id), Ok(true));
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::JournalInvalidated)
        );
        assert_eq!(
            coord
                .search(&primary, "base.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, false)
                .0
                .len(),
            1
        );
    }

    // 3. Cancel flow 2: actively adding an uncached mounted volume enters Syncing; cancel restores NeedsConfirmation(InitialScan)
    let cache_dir2 = TempDir::new().unwrap();
    let disk2 = TempDir::new().unwrap();
    let disk2_root = disk2.path().canonicalize().unwrap();
    let disk2_str = disk2_root.to_string_lossy().to_string();
    let mut mounts2 = base_mounts();
    mounts2.push(MountedFsInfo {
        mount_point: disk2_str.clone(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk86s1".to_string(),
        is_local: true,
        uuid: Some("EXT-ACTIVE-ADD-CANCEL".to_string()),
        total_bytes: 500_000,
        volume_name: "NewDisk".to_string(),
    });
    let gate = Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new()));
    let gate_cb = Arc::clone(&gate);
    let main_tid = std::thread::current().id();
    let coord2 = VolumeCoordinator::with_mount_lister(
        cache_dir2.path().to_path_buf(),
        Arc::new(move || {
            if std::thread::current().id() != main_tid {
                let (lock, cvar) = &*gate_cb;
                let mut hold = lock.lock().unwrap();
                while *hold {
                    hold = cvar.wait(hold).unwrap();
                }
            }
            mounts2.clone()
        }),
    );
    let mut cfg_before = AppConfig::default();
    cfg_before.index.index_paths = vec![];
    coord2.initialize(&cfg_before, Arc::new(|| {}));

    let mut cfg_after = cfg_before.clone();
    cfg_after.index.index_paths = vec![disk2_str.clone()];
    coord2.on_config_updated(&cfg_after);
    assert_eq!(coord2.statuses()[0].state, VolumeState::Syncing);
    assert_eq!(coord2.cancel_volume_scan(&disk2_str), Ok(true));
    {
        let (lock, cvar) = &*gate;
        *lock.lock().unwrap() = false;
        cvar.notify_all();
    }
    assert!(coord2.wait_for_workers_idle(Duration::from_secs(5)));
    assert_eq!(coord2.statuses()[0].state, VolumeState::NeedsConfirmation);
    assert_eq!(
        coord2.statuses()[0].confirm_reason,
        Some(VolumeConfirmReason::InitialScan)
    );
    assert!(!coord2.statuses()[0].has_cache);
}

#[test]
fn legacy_manifest_upgrade_and_corrupt_manifest_boundary_cases() {
    // Case 1: d410c85 manifest with legacy fp(has_fda=false) claimed cleanly even when has_fda=true
    {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let root_str = "/Volumes/LegacyClaim";
        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![root_str.to_string()];
        let legacy_fp_no_fda = legacy_volume_filter_fingerprint(&cfg, false);

        let mut rec = make_network_record(
            root_str,
            root_str,
            None,
            "",
            "LegacyClaim",
            "//nas/LegacyClaim",
            1,
            false,
        );
        rec.filter_fingerprint = Some(legacy_fp_no_fda);
        seed_volume_cache(
            &volumes_dir,
            &rec,
            vec![make_entry("a.txt", "/Volumes/LegacyClaim/a.txt", false)],
        );
        // Serialize legacy JSON explicitly with dirty_filter and filter_fingerprint
        let legacy_json = serde_json::json!({
            "records": [{
                "volume_id": rec.volume_id,
                "configured_path": rec.configured_path,
                "active_configured_path": rec.active_configured_path,
                "active_mount_root": rec.active_mount_root,
                "subpath": rec.subpath,
                "display_name": rec.display_name,
                "kind": rec.kind,
                "fstype": rec.fstype,
                "identity": rec.identity,
                "last_sync_at": rec.last_sync_at,
                "last_event_id": rec.last_event_id,
                "journal_uuid": rec.journal_uuid,
                "entry_count": rec.entry_count,
                "dirty_filter": false,
                "filter_fingerprint": legacy_fp_no_fda,
                "pruned_for_fp": null
            }]
        });
        std::fs::write(
            volumes_dir.join("manifest.json"),
            serde_json::to_string_pretty(&legacy_json).unwrap(),
        )
        .unwrap();

        let coord = VolumeCoordinator::with_mount_and_fda_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(base_mounts),
            Arc::new(|| true),
        );
        coord.initialize(&cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.prunes_committed(), 1);
        let saved = VolumeManifest::load_from_dir(&volumes_dir);
        let expected_snap = VolumeScopeSnapshot::from_config(
            &cfg,
            Path::new(root_str),
            Path::new(root_str),
        );
        assert_eq!(saved.records[0].scope_snapshot.as_ref(), Some(&expected_snap));
        assert_eq!(saved.records[0].entry_count, 1);
        assert_eq!(saved.records[0].pending_confirm_reason, None);
        let raw = std::fs::read_to_string(volumes_dir.join("manifest.json")).unwrap();
        assert!(!raw.contains("\"dirty_filter\""));
        assert!(!raw.contains("\"filter_fingerprint\""));
    }

    // Case 2: dirty_filter == false but legacy filter_fingerprint mismatches (offline edit) ->
    // scope_snapshot == None, NeedsConfirmation(FilterWidened), modifying config does NOT trigger ABA rollback!
    {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![disk_str.clone()];
        let identity = VolumeIdentity::LocalUuid {
            uuid: "LEGACY-MISMATCH-UUID".to_string(),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        let rec = VolumeRecord {
            volume_id: vid.clone(),
            configured_path: disk_str.clone(),
            active_configured_path: disk_str.clone(),
            active_mount_root: Some(disk_str.clone()),
            subpath: String::new(),
            display_name: "LegacyMismatch".to_string(),
            kind: VolumeKind::LocalExternal,
            fstype: "exfat".to_string(),
            identity: identity.clone(),
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(10),
            journal_uuid: Some("EXFAT-J".to_string()),
            entry_count: 1,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: Some(0xDEAD_BEEF_1234_5678),
            mount_url: None,
        };
        seed_volume_cache(
            &volumes_dir,
            &rec,
            vec![make_entry("doc.txt", &format!("{disk_str}/doc.txt"), false)],
        );
        let legacy_json = serde_json::json!({
            "records": [{
                "volume_id": rec.volume_id,
                "configured_path": rec.configured_path,
                "active_configured_path": rec.active_configured_path,
                "active_mount_root": rec.active_mount_root,
                "subpath": rec.subpath,
                "display_name": rec.display_name,
                "kind": rec.kind,
                "fstype": rec.fstype,
                "identity": rec.identity,
                "last_sync_at": rec.last_sync_at,
                "last_event_id": rec.last_event_id,
                "journal_uuid": rec.journal_uuid,
                "entry_count": rec.entry_count,
                "dirty_filter": false,
                "filter_fingerprint": 0xDEAD_BEEF_1234_5678u64
            }]
        });
        std::fs::write(
            volumes_dir.join("manifest.json"),
            serde_json::to_string_pretty(&legacy_json).unwrap(),
        )
        .unwrap();

        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: "exfat".to_string(),
            from_name: "/dev/disk88s1".to_string(),
            is_local: true,
            uuid: Some("LEGACY-MISMATCH-UUID".to_string()),
            total_bytes: 500_000,
            volume_name: "LegacyMismatch".to_string(),
        });
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts.clone()),
        );
        coord.initialize(&cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::FilterWidened)
        );
        assert!(coord.inner.read().slots[0].scope_snapshot.is_none());

        // Modifying config while scope_snapshot == None must NOT trigger ABA rollback
        let mut next_cfg = cfg.clone();
        next_cfg.index.exclude.push("unrelated".to_string());
        coord.on_config_updated(&next_cfg);
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.prunes_committed(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
    }

    // Case 3: Corrupt manifest.json with surviving .cache on both APFS and ExFAT ->
    // directly NeedsConfirmation(JournalInvalidated), no live stream, old cache searchable
    for fstype in ["apfs", "exfat"] {
        let cache_dir = TempDir::new().unwrap();
        let volumes_dir = cache_dir.path().join("volumes");
        let disk_dir = TempDir::new().unwrap();
        let disk_root = disk_dir.path().canonicalize().unwrap();
        let disk_str = disk_root.to_string_lossy().to_string();

        let identity = VolumeIdentity::LocalUuid {
            uuid: format!("CORRUPT-MANIFEST-{fstype}"),
            subpath: String::new(),
        };
        let vid = identity.volume_id();
        std::fs::create_dir_all(&volumes_dir).unwrap();
        let compact = CompactIndex::from_entries(vec![make_entry(
            "survivor.txt",
            &format!("{disk_str}/survivor.txt"),
            false,
        )])
        .unwrap();
        cache::save_compact(
            &compact,
            Some(cache::Checkpoint {
                event_id: 99,
                fingerprint: 0,
            }),
            &volumes_dir.join(format!("{vid}.cache")),
        )
        .unwrap();
        // Write corrupted JSON as manifest.json
        std::fs::write(volumes_dir.join("manifest.json"), b"{corrupt json").unwrap();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![disk_str.clone()];
        let mut mounts = base_mounts();
        mounts.push(MountedFsInfo {
            mount_point: disk_str.clone(),
            fstype: fstype.to_string(),
            from_name: "/dev/disk89s1".to_string(),
            is_local: true,
            uuid: Some(format!("CORRUPT-MANIFEST-{fstype}")),
            total_bytes: 500_000,
            volume_name: "CorruptVol".to_string(),
        });
        let coord = VolumeCoordinator::with_mount_lister(
            cache_dir.path().to_path_buf(),
            Arc::new(move || mounts.clone()),
        );
        coord.initialize(&cfg, Arc::new(|| {}));
        assert!(coord.wait_for_workers_idle(Duration::from_secs(5)));
        assert_eq!(coord.scans_dispatched(), 0);
        assert_eq!(coord.statuses()[0].state, VolumeState::NeedsConfirmation);
        assert_eq!(
            coord.statuses()[0].confirm_reason,
            Some(VolumeConfirmReason::JournalInvalidated)
        );
        assert!(
            coord.inner.read().slots[0].attached_stream.is_none(),
            "corrupt manifest must not attach live stream even on {fstype}"
        );
        assert_eq!(coord.inner.read().slots[0].last_event_id, Some(99));
        let primary = IndexStore::new();
        assert_eq!(
            coord
                .search(&primary, "survivor.txt", SearchMode::Auto, CaseSensitivity::Auto, 10, false)
                .0
                .len(),
            1
        );
    }
}

#[test]
fn aborted_prune_job_clears_in_flight_prune_snapshot_for_re_enqueue() {
    let cache_dir = TempDir::new().unwrap();
    let disk_str = "/Volumes/OfflinePruneAbort".to_string();
    let mut cfg_s0 = AppConfig::default();
    cfg_s0.index.index_paths = vec![disk_str.clone()];
    cfg_s0.index.exclude = vec![];
    cfg_s0.index.include_hidden = true;

    let snap_s0 =
        VolumeScopeSnapshot::from_config(&cfg_s0, Path::new(&disk_str), Path::new(&disk_str));
    let mut cfg_s1 = cfg_s0.clone();
    cfg_s1.index.exclude = vec!["dropme".to_string()];
    let snap_s1 =
        VolumeScopeSnapshot::from_config(&cfg_s1, Path::new(&disk_str), Path::new(&disk_str));
    let mut cfg_s2 = cfg_s0.clone();
    cfg_s2.index.exclude = vec!["other".to_string()];

    let store = IndexStore::new();
    let compact = crate::compact_index::CompactIndex::from_entries(vec![
        make_entry("keep.txt", &format!("{disk_str}/keep.txt"), false),
        make_entry("drop.txt", &format!("{disk_str}/dropme/drop.txt"), false),
    ])
    .unwrap();
    store.replace_compact(compact);

    let identity = VolumeIdentity::LocalUuid {
        uuid: "ABORT-PRUNE-UUID".to_string(),
        subpath: String::new(),
    };
    let vid = identity.volume_id();
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
    );
    {
        let mut guard = coord.inner.write();
        guard.config = cfg_s1.clone();
        guard.slots.push(VolumeSlot {
            active_mount_root: None,
            display_name: "OfflinePruneAbort".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk91s1".to_string(),
            state: VolumeState::Offline,
            entry_count: 2,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(10),
            journal_uuid: Some("ABORT-JUUID".to_string()),
            scope_snapshot: Some(snap_s0),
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

    // 1. 入队 S1 裁剪任务
    let mut eff1 = TransitionEffects::default();
    {
        let mut guard = coord.inner.write();
        reconcile_offline_slot_scope(&mut guard.slots[0], &cfg_s1, &mut eff1);
        assert!(guard.slots[0].in_flight_prune_snapshot.is_some());
    }
    let job_s1 = match eff1.tasks.pop() {
        Some(WorkerTask::Prune(job)) => job,
        other => panic!("expected PruneJob, got {:?}", other.is_some()),
    };

    // 2. 在 job_s1 执行前配置改为 S2（live_target != S1），令其命中 !should_prune 早退
    coord.inner.write().config = cfg_s2;
    execute_prune_job(&coord.inner, &coord.manifest_save_lock, &coord.worker_queue, &coord.volumes_dir(), job_s1);
    assert!(
        coord.inner.read().slots[0]
            .in_flight_prune_snapshot
            .is_none(),
        "aborted prune job must clear in_flight_prune_snapshot so future identical prunes are not deadlocked"
    );

    // 3. 切回 S1 后必须允许重新入队并成功完成裁剪
    let mut eff2 = TransitionEffects::default();
    {
        let mut guard = coord.inner.write();
        guard.config = cfg_s1.clone();
        reconcile_offline_slot_scope(&mut guard.slots[0], &cfg_s1, &mut eff2);
    }
    let job_s1_retry = match eff2.tasks.pop() {
        Some(WorkerTask::Prune(job)) => job,
        _ => panic!("re-enqueue after aborted prune must produce a fresh PruneJob"),
    };
    execute_prune_job(&coord.inner, &coord.manifest_save_lock, &coord.worker_queue, &coord.volumes_dir(), job_s1_retry);
    let guard = coord.inner.read();
    assert_eq!(guard.slots[0].scope_snapshot.as_ref(), Some(&snap_s1));
    assert!(guard.slots[0].in_flight_prune_snapshot.is_none());
    assert_eq!(store.len(), 1);
}

#[test]
fn subpath_root_move_evicts_subtree_while_whole_volume_root_keeps_cache() {
    let cache_dir = TempDir::new().unwrap();
    let disk_dir = TempDir::new().unwrap();
    let mount_root = disk_dir.path().canonicalize().unwrap();
    let subpath_root = mount_root.join("Work");
    let moved_dest = mount_root.join("WorkMoved");
    std::fs::create_dir_all(&subpath_root).unwrap();
    let file = subpath_root.join("doc.txt");
    std::fs::write(&file, "x").unwrap();

    let cfg = AppConfig::default();
    let snap = VolumeScopeSnapshot::from_config(&cfg, &subpath_root, &subpath_root);
    let store = IndexStore::new();
    let compact = crate::compact_index::CompactIndex::from_entries(vec![
        make_entry("Work", &subpath_root.to_string_lossy(), true),
        make_entry("doc.txt", &file.to_string_lossy(), false),
    ])
    .unwrap();
    store.replace_compact(compact);

    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
    );
    // 移走卷内子路径，卷挂载点仍存在 -> 收到根路径 ITEM_RENAMED 后清理子树
    std::fs::rename(&subpath_root, &moved_dest).unwrap();
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_loop = Arc::clone(&stop);
    let store_loop = store.clone();
    let filter = CompiledFilter::for_volume_snapshot(&snap, &subpath_root);
    let volumes_dir = cache_dir.path().join("volumes");
    let handle = std::thread::spawn(move || {
        run_volume_stream_loop(
            rx,
            Arc::new(Mutex::new(None)),
            stop_loop,
            VolumeStreamTask {
                target: VolumeStreamTarget {
                    inner: Arc::downgrade(&coord.inner),
                    queue: Arc::downgrade(&coord.worker_queue),
                    manifest_save_lock: Arc::clone(&coord.manifest_save_lock),
                    volumes_dir,
                    volume_id: "subpath-vid".to_string(),
                    generation: 1,
                },
                scope: VolumeStreamScope {
                    mount_root,
                    active_root: subpath_root,
                    filter,
                    include_hidden: true,
                },
                store: store_loop,
                initial_seen: 100,
                gap_quiet: Duration::from_millis(20),
            },
                            |_| None,
        );
    });
    tx.send(vec![fsevents::Event {
        path: moved_dest.with_file_name("Work"),
        flags: fsevents::ITEM_RENAMED,
        id: 101,
        inode: None,
    }])
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !store.is_empty() {
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.store(true, Ordering::SeqCst);
    drop(tx);
    let _ = handle.join();
    assert!(
        store.is_empty(),
        "moved volume subpath root must evict stale subtree entries"
    );
}

#[test]
fn prune_reverted_mid_flight_after_removing_entries_marks_filter_widened_instead_of_losing_files()
{
    let cache_dir = TempDir::new().unwrap();
    let disk_str = "/Volumes/MidFlightPruneRevert".to_string();
    let mut cfg_o = AppConfig::default();
    cfg_o.index.index_paths = vec![disk_str.clone()];
    cfg_o.index.exclude = vec![];
    cfg_o.index.include_hidden = true;
    let snap_o =
        VolumeScopeSnapshot::from_config(&cfg_o, Path::new(&disk_str), Path::new(&disk_str));

    let mut cfg_a = cfg_o.clone();
    cfg_a.index.exclude = vec!["dropme".to_string()];
    let snap_a =
        VolumeScopeSnapshot::from_config(&cfg_a, Path::new(&disk_str), Path::new(&disk_str));

    let store = IndexStore::new();
    let compact = crate::compact_index::CompactIndex::from_entries(vec![
        make_entry("keep.txt", &format!("{disk_str}/keep.txt"), false),
        make_entry("drop.txt", &format!("{disk_str}/dropme/drop.txt"), false),
    ])
    .unwrap();
    store.replace_compact(compact);

    let identity = VolumeIdentity::LocalUuid {
        uuid: "MID-FLIGHT-PRUNE-UUID".to_string(),
        subpath: String::new(),
    };
    let vid = identity.volume_id();
    let coord = Arc::new(VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(base_mounts),
    ));
    {
        let mut guard = coord.inner.write();
        guard.config = cfg_a.clone();
        guard.slots.push(VolumeSlot {
            active_mount_root: None,
            display_name: "MidFlightPruneRevert".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk92s1".to_string(),
            state: VolumeState::Offline,
            entry_count: 2,
            last_sync_at: Some(1_700_000_000),
            last_event_id: Some(10),
            journal_uuid: Some("MID-FLIGHT-JUUID".to_string()),
            scope_snapshot: Some(snap_o),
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

    let mut eff = TransitionEffects::default();
    {
        let mut guard = coord.inner.write();
        reconcile_offline_slot_scope(&mut guard.slots[0], &cfg_a, &mut eff);
    }
    let job_a = match eff.tasks.pop() {
        Some(WorkerTask::Prune(job)) => job,
        _ => panic!("expected PruneJob"),
    };

    // 持住 store 读锁让 execute_prune_job 通过 should_prune 后停在 retain_paths 写锁前，
    // 期间并发把配置改回原值 O，再释放读锁令其执行完裁剪并进入复核阶段。
    let hold_read = store.read();
    let coord_worker = Arc::clone(&coord);
    let worker = std::thread::spawn(move || {
        execute_prune_job(
            &coord_worker.inner,
            &coord_worker.manifest_save_lock,
            &coord_worker.worker_queue,
            &coord_worker.volumes_dir(),
            job_a,
        );
    });
    std::thread::sleep(Duration::from_millis(60));
    coord.inner.write().config = cfg_o;
    drop(hold_read);
    worker.join().unwrap();

    let guard = coord.inner.read();
    assert_eq!(store.len(), 1);
    assert_eq!(guard.slots[0].entry_count, 1);
    assert_eq!(
        guard.slots[0].scope_snapshot.as_ref(),
        Some(&snap_a),
        "pruned cache must advance scope_snapshot to match RAM and disk"
    );
    assert_eq!(
        guard.slots[0].pending_confirm_reason,
        Some(VolumeConfirmReason::FilterWidened),
        "reverting config back to wider O mid-prune must raise FilterWidened instead of silently losing entries"
    );
    assert!(guard.slots[0].in_flight_prune_snapshot.is_none());
}

#[test]
fn test_search_scoped_volume_drift_and_offline_override() {
    let cache_dir = TempDir::new().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");

    let rec_a = make_network_record(
        "/Volumes/Home2",
        "/Volumes/Home2-1",
        Some("/Volumes/Home2-1"),
        "",
        "Home2",
        "//nas/home2",
        2,
        false,
    );
    let rec_b = make_network_record(
        "/Volumes/ColdDisk",
        "/Volumes/ColdDisk",
        Some("/Volumes/ColdDisk"),
        "",
        "ColdDisk",
        "//nas/colddisk",
        1,
        false,
    );
    seed_volume_cache(
        &volumes_dir,
        &rec_a,
        vec![
            make_entry("target.pdf", "/Volumes/Home2-1/video/target.pdf", false),
            make_entry("other.pdf", "/Volumes/Home2-1/docs/other.pdf", false),
        ],
    );
    seed_volume_cache(
        &volumes_dir,
        &rec_b,
        vec![make_entry(
            "cached.pdf",
            "/Volumes/ColdDisk/Archive/cached.pdf",
            false,
        )],
    );
    let mut manifest = VolumeManifest::default();
    manifest.upsert(rec_a.clone());
    manifest.upsert(rec_b.clone());
    manifest.save_atomic(&volumes_dir).unwrap();

    let mut config = AppConfig::default();
    config.index.index_paths = vec![
        "/Volumes/Home2".to_string(),
        "/Volumes/ColdDisk".to_string(),
    ];

    let mut mounts = base_mounts();
    mounts.push(MountedFsInfo {
        mount_point: "/Volumes/Home2-1".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas/home2".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 0,
        volume_name: "Home2-1".to_string(),
    });
    let coord = VolumeCoordinator::with_mount_lister(
        cache_dir.path().to_path_buf(),
        Arc::new(move || mounts.clone()),
    );
    coord.initialize(&config, Arc::new(|| {}));

    let statuses = coord.statuses();
    let vol_a_status = statuses
        .iter()
        .find(|s| s.volume_id == rec_a.volume_id)
        .unwrap();
    let vol_b_status = statuses
        .iter()
        .find(|s| s.volume_id == rec_b.volume_id)
        .unwrap();
    assert_eq!(vol_a_status.state, VolumeState::Online);
    assert_eq!(vol_a_status.active_path.as_deref(), Some("/Volumes/Home2-1"));
    assert_eq!(vol_b_status.state, VolumeState::Offline);

    let primary = IndexStore::new();
    primary.replace(vec![make_entry("local.pdf", "/Users/me/local.pdf", false)]);

    let pdf_req = search::SearchRequest {
        mode: SearchMode::Auto,
        case_sensitivity: CaseSensitivity::Auto,
        ..search::SearchRequest::new("*.pdf", 20)
    };
    let local_out = coord.search_scoped(&primary, &pdf_req, true, ShardScope::LocalOnly);
    assert_eq!(local_out.results.len(), 1);
    assert_eq!(local_out.results[0].result.entry.name, "local.pdf");

    let mut drift_req = pdf_req.clone();
    drift_req.filter.scope_dir = Some("/Volumes/Home2/video".to_string());
    let vol_a_out = coord.search_scoped(
        &primary,
        &drift_req,
        true,
        ShardScope::VolumeId(&rec_a.volume_id),
    );
    assert_eq!(vol_a_out.results.len(), 1);
    assert_eq!(vol_a_out.results[0].result.entry.name, "target.pdf");

    let vol_b_out = coord.search_scoped(
        &primary,
        &pdf_req,
        false,
        ShardScope::VolumeId(&rec_b.volume_id),
    );
    assert_eq!(vol_b_out.results.len(), 1);
    assert_eq!(vol_b_out.results[0].result.entry.name, "cached.pdf");
    assert!(vol_b_out.results[0].is_offline);

    let bad_regex_req = search::SearchRequest {
        mode: SearchMode::Regex,
        case_sensitivity: CaseSensitivity::Auto,
        ..search::SearchRequest::new("regex:[", 20)
    };
    let missing_out = coord.search_scoped(
        &primary,
        &bad_regex_req,
        true,
        ShardScope::VolumeId("nonexistent"),
    );
    assert!(missing_out.results.is_empty());
    assert!(missing_out.error.is_some());
}
