use super::collect::{collect_size_buckets, CollectError};
use super::verify::{LstatProbe, LstatProbeResult, SystemLstatProbe};
use super::*;
use crate::compact_index::CompactIndex;
use crate::indexer::{FileEntry, IndexStore};
use crate::volume_manager::{DuplicateShardSnapshot, VolumeCoordinator};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn make_entry(name: &str, parent: &str, ext: &str, is_dir: bool, size: u64) -> FileEntry {
    FileEntry {
        name: name.to_string(),
        path: if parent == "/" {
            format!("/{name}")
        } else {
            format!("{parent}/{name}")
        },
        extension: ext.to_string(),
        is_dir,
        size,
        modified: 1_700_000_000,
        created_at: 1_690_000_000,
    }
}

#[test]
fn collect_buckets_by_size_and_ignores_singletons_and_dirs() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("a.bin", "/tmp/root", "bin", false, 2048),
        make_entry("b.bin", "/tmp/root", "bin", false, 2048),
        make_entry("unique.bin", "/tmp/root", "bin", false, 4096),
        make_entry("empty.bin", "/tmp/root", "bin", false, 0),
        make_entry("below_min.bin", "/tmp/root", "bin", false, 512),
        make_entry("below_min2.bin", "/tmp/root", "bin", false, 512),
        make_entry("folder", "/tmp/root", "", true, 2048),
    ]);

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1024,
        category: None,
        max_groups: 1000,
    };

    let collected = collect_size_buckets(&primary, &[], &req).expect("collect should succeed");
    assert_eq!(collected.buckets.len(), 1);
    assert_eq!(collected.buckets[&2048].len(), 2);
    assert_eq!(collected.total_candidates, 2);
}

#[test]
fn collect_rejects_scope_path_inside_offline_volume() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("x.bin", "/Volumes/ExtDisk2/Movies", "bin", false, 4096),
        make_entry("y.bin", "/Volumes/ExtDisk2/Movies", "bin", false, 4096),
        make_entry("p1.bin", "/Users/tester/Movies", "bin", false, 4096),
        make_entry("p2.bin", "/Users/tester/Movies", "bin", false, 4096),
    ]);
    let offline_store = IndexStore::new();
    let shards = vec![DuplicateShardSnapshot {
        store: offline_store,
        volume_id: "vid-ext".to_string(),
        display_name: "ExtDisk".to_string(),
        configured_path: "/Volumes/ExtDisk".to_string(),
        active_configured_path: "/Volumes/ExtDisk".to_string(),
        is_offline: true,
    }];

    let offline_req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: Some("/Volumes/ExtDisk/Movies".to_string()),
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let err = collect_size_buckets(&primary, &shards, &offline_req).unwrap_err();
    assert!(matches!(err, CollectError::ScopeVolumeOffline(_)));

    // 路径组件边界防护：`/Volumes/ExtDisk2/Movies` 不应被 `/Volumes/ExtDisk` 离线分片误判。
    let sibling_req = DuplicateScanRequest {
        scope_path: Some("/Volumes/ExtDisk2/Movies".to_string()),
        ..offline_req.clone()
    };
    let sibling_collected = collect_size_buckets(&primary, &shards, &sibling_req).unwrap();
    assert_eq!(sibling_collected.buckets[&4096].len(), 2);

    // 主索引子路径筛选不受离线外置卷影响，且按组件前缀过滤结果。
    let primary_sub_req = DuplicateScanRequest {
        scope_path: Some("/Users/tester/Movies".to_string()),
        ..offline_req
    };
    let primary_collected = collect_size_buckets(&primary, &shards, &primary_sub_req).unwrap();
    let paths: HashSet<String> = primary_collected.buckets[&4096]
        .iter()
        .map(|c| c.path.clone())
        .collect();
    assert_eq!(
        paths,
        HashSet::from([
            "/Users/tester/Movies/p1.bin".to_string(),
            "/Users/tester/Movies/p2.bin".to_string(),
        ])
    );
}

#[test]
fn collect_scope_ancestor_and_root_include_primary_and_online_shards_without_failing_offline() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("p1.bin", "/Users/tester/Docs", "bin", false, 4096),
        make_entry("p2.bin", "/Volumes/LocalMountNote", "bin", false, 4096),
    ]);

    let online_store = IndexStore::new();
    online_store.replace(vec![
        make_entry("e1.bin", "/Volumes/Fast/Media", "bin", false, 4096),
    ]);

    let offline_store = IndexStore::new();
    offline_store.replace(vec![
        make_entry("o1.bin", "/Volumes/Offline/Media", "bin", false, 4096),
        make_entry("o2.bin", "/Volumes/Offline/Media", "bin", false, 4096),
    ]);

    let shards = vec![
        DuplicateShardSnapshot {
            store: online_store,
            volume_id: "vid-fast".to_string(),
            display_name: "Fast".to_string(),
            configured_path: "/Volumes/Fast".to_string(),
            active_configured_path: "/Volumes/Fast".to_string(),
            is_offline: false,
        },
        DuplicateShardSnapshot {
            store: offline_store,
            volume_id: "vid-offline".to_string(),
            display_name: "Offline".to_string(),
            configured_path: "/Volumes/Offline".to_string(),
            active_configured_path: "/Volumes/Offline".to_string(),
            is_offline: true,
        },
    ];

    // `scope_path = "/"` 同时覆盖主索引、在线子卷与离线子卷：应正常完成且跳过离线子卷计数为 1。
    let root_req = DuplicateScanRequest {
        include_primary: false,
        volume_ids: vec![],
        scope_path: Some("/".to_string()),
        min_size_bytes: 1024,
        category: None,
        max_groups: 1000,
    };
    let root_res = collect_size_buckets(&primary, &shards, &root_req).unwrap();
    assert_eq!(root_res.skipped_offline_volumes, 1);
    let root_paths: HashSet<String> = root_res.buckets[&4096]
        .iter()
        .map(|c| c.path.clone())
        .collect();
    assert_eq!(
        root_paths,
        HashSet::from([
            "/Users/tester/Docs/p1.bin".to_string(),
            "/Volumes/LocalMountNote/p2.bin".to_string(),
            "/Volumes/Fast/Media/e1.bin".to_string(),
        ])
    );

    // 祖先目录 `/Volumes` 包含在线子卷、离线子卷与主索引同目录条目，不应被离线子卷阻断。
    let ancestor_req = DuplicateScanRequest {
        scope_path: Some("/Volumes/".to_string()),
        ..root_req
    };
    let ancestor_res = collect_size_buckets(&primary, &shards, &ancestor_req).unwrap();
    assert_eq!(ancestor_res.skipped_offline_volumes, 1);
    let ancestor_paths: HashSet<String> = ancestor_res.buckets[&4096]
        .iter()
        .map(|c| c.path.clone())
        .collect();
    assert_eq!(
        ancestor_paths,
        HashSet::from([
            "/Volumes/LocalMountNote/p2.bin".to_string(),
            "/Volumes/Fast/Media/e1.bin".to_string(),
        ])
    );
}

#[test]
fn collect_filters_by_category_and_rejects_folder_category() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("1.png", "/tmp/r", "png", false, 5000),
        make_entry("2.jpg", "/tmp/r", "jpg", false, 5000),
        make_entry("1.mp4", "/tmp/r", "mp4", false, 5000),
        make_entry("2.mov", "/tmp/r", "mov", false, 5000),
    ]);

    let mut req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1000,
        category: Some("image".to_string()),
        max_groups: 1000,
    };

    let collected = collect_size_buckets(&primary, &[], &req).unwrap();
    let paths: HashSet<String> = collected.buckets[&5000]
        .iter()
        .map(|c| c.path.clone())
        .collect();
    assert_eq!(
        paths,
        HashSet::from(["/tmp/r/1.png".to_string(), "/tmp/r/2.jpg".to_string()])
    );

    req.category = Some("folder".to_string());
    assert!(matches!(
        collect_size_buckets(&primary, &[], &req),
        Err(CollectError::InvalidCategory(_))
    ));
}

#[test]
fn collect_respects_volume_ids_and_counts_offline_volumes() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("p1.bin", "/Users/tester/data", "bin", false, 8192),
        make_entry("p2.bin", "/Users/tester/data", "bin", false, 8192),
    ]);

    let online_included = IndexStore::new();
    online_included.replace(vec![
        make_entry("e1.bin", "/Volumes/Fast/data", "bin", false, 8192),
        make_entry("e2.bin", "/Volumes/Fast/data", "bin", false, 8192),
    ]);

    let online_excluded = IndexStore::new();
    online_excluded.replace(vec![
        make_entry("u1.bin", "/Volumes/Other/data", "bin", false, 8192),
        make_entry("u2.bin", "/Volumes/Other/data", "bin", false, 8192),
    ]);

    let offline_shard = IndexStore::new();
    offline_shard.replace(vec![
        make_entry("o1.bin", "/Volumes/Offline/data", "bin", false, 8192),
        make_entry("o2.bin", "/Volumes/Offline/data", "bin", false, 8192),
    ]);

    let shards = vec![
        DuplicateShardSnapshot {
            store: online_included,
            volume_id: "vid-fast".to_string(),
            display_name: "Fast".to_string(),
            configured_path: "/Volumes/Fast".to_string(),
            active_configured_path: "/Volumes/Fast".to_string(),
            is_offline: false,
        },
        DuplicateShardSnapshot {
            store: online_excluded,
            volume_id: "vid-other".to_string(),
            display_name: "Other".to_string(),
            configured_path: "/Volumes/Other".to_string(),
            active_configured_path: "/Volumes/Other".to_string(),
            is_offline: false,
        },
        DuplicateShardSnapshot {
            store: offline_shard,
            volume_id: "vid-offline".to_string(),
            display_name: "Offline".to_string(),
            configured_path: "/Volumes/Offline".to_string(),
            active_configured_path: "/Volumes/Offline".to_string(),
            is_offline: true,
        },
    ];

    // 未选中离线卷时仅扫主索引，不应误报 skipped_offline_volumes。
    let req_primary_only = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1024,
        category: None,
        max_groups: 1000,
    };
    let res_primary_only = collect_size_buckets(&primary, &shards, &req_primary_only).unwrap();
    assert_eq!(res_primary_only.skipped_offline_volumes, 0);
    assert_eq!(res_primary_only.buckets[&8192].len(), 2);

    // include_primary = false: 仅收集在 volume_ids 中指定的在线卷，已请求的离线卷计入 skipped_offline_volumes。
    let req_no_primary = DuplicateScanRequest {
        include_primary: false,
        volume_ids: vec!["vid-fast".to_string(), "vid-offline".to_string()],
        scope_path: None,
        min_size_bytes: 1024,
        category: None,
        max_groups: 1000,
    };
    let res_no_primary = collect_size_buckets(&primary, &shards, &req_no_primary).unwrap();
    let paths_no_primary: HashSet<String> = res_no_primary.buckets[&8192]
        .iter()
        .map(|c| c.path.clone())
        .collect();
    assert_eq!(
        paths_no_primary,
        HashSet::from([
            "/Volumes/Fast/data/e1.bin".to_string(),
            "/Volumes/Fast/data/e2.bin".to_string(),
        ])
    );
    assert_eq!(res_no_primary.skipped_offline_volumes, 1);

    // include_primary = true: 主索引 + 指定的在线卷均被收集，未请求的在线卷不纳入。
    let req_with_primary = DuplicateScanRequest {
        include_primary: true,
        ..req_no_primary
    };
    let res_with_primary = collect_size_buckets(&primary, &shards, &req_with_primary).unwrap();
    let paths_with_primary: HashSet<String> = res_with_primary.buckets[&8192]
        .iter()
        .map(|c| c.path.clone())
        .collect();
    assert_eq!(
        paths_with_primary,
        HashSet::from([
            "/Users/tester/data/p1.bin".to_string(),
            "/Users/tester/data/p2.bin".to_string(),
            "/Volumes/Fast/data/e1.bin".to_string(),
            "/Volumes/Fast/data/e2.bin".to_string(),
        ])
    );
    assert_eq!(res_with_primary.skipped_offline_volumes, 1);
}

#[test]
fn collect_normalizes_raw_path_parents_trailing_slash_and_prefers_shard_metadata() {
    let mut compact = CompactIndex::new();
    // name 与 path 末尾不一致的条目在 CompactIndex 中会走 raw_path 存储分支。
    let raw_entry = FileEntry {
        name: "alias_leaf".to_string(),
        path: "/Volumes/Fast-1/Movies/actual.bin".to_string(),
        extension: "bin".to_string(),
        is_dir: false,
        size: 4096,
        modified: 1_700_000_000,
        created_at: 1_690_000_000,
    };
    compact
        .upsert_batch(
            vec![
                make_entry("root_file.bin", "/", "bin", false, 4096),
                raw_entry.clone(),
            ],
            |_| false,
        )
        .unwrap();

    let primary = IndexStore::new();
    primary.replace_compact(compact);

    let shard_store = IndexStore::new();
    shard_store.replace(vec![
        raw_entry,
        make_entry("other.bin", "/Volumes/Fast-1/Movies", "bin", false, 4096),
    ]);

    // 模拟已发生重挂载漂移的在线分片（active_configured_path 与 configured_path 不同）。
    let shards = vec![DuplicateShardSnapshot {
        store: shard_store,
        volume_id: "vid-fast".to_string(),
        display_name: "Fast".to_string(),
        configured_path: "/Volumes/Fast".to_string(),
        active_configured_path: "/Volumes/Fast-1".to_string(),
        is_offline: false,
    }];

    // 1. 核对根目录与 raw_path 条目的 parent 规范化，以及重名路径优先保留分片元数据。
    let full_req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec!["vid-fast".to_string()],
        scope_path: None,
        min_size_bytes: 1024,
        category: None,
        max_groups: 1000,
    };
    let full_res = collect_size_buckets(&primary, &shards, &full_req).unwrap();
    let by_path: HashMap<String, _> = full_res.buckets[&4096]
        .iter()
        .cloned()
        .map(|c| (c.path.clone(), c))
        .collect();
    assert_eq!(by_path.len(), 3);
    assert_eq!(by_path["/root_file.bin"].parent, "/");
    assert_eq!(by_path["/root_file.bin"].volume_id, None);
    assert_eq!(
        by_path["/Volumes/Fast-1/Movies/actual.bin"].parent,
        "/Volumes/Fast-1/Movies"
    );
    assert_eq!(
        by_path["/Volumes/Fast-1/Movies/actual.bin"]
            .volume_id
            .as_deref(),
        Some("vid-fast")
    );
    assert!(by_path["/Volumes/Fast-1/Movies/actual.bin"].is_external_or_network);

    // 2. scope_path 带末尾斜杠且指向漂移后的 active_configured_path 子目录时应命中该在线分片。
    let scoped_req = DuplicateScanRequest {
        include_primary: false,
        volume_ids: vec![],
        scope_path: Some("/Volumes/Fast-1/Movies/".to_string()),
        min_size_bytes: 1024,
        category: None,
        max_groups: 1000,
    };
    let scoped_res = collect_size_buckets(&primary, &shards, &scoped_req).unwrap();
    assert_eq!(scoped_res.buckets[&4096].len(), 2);
}

#[test]
fn progress_reporter_emits_on_phase_change_and_after_throttle_window() {
    let mut emitted = Vec::new();
    let mut reporter = ProgressReporter::new(|p| emitted.push(p));

    reporter.report(DuplicateScanProgress {
        phase: DuplicateScanPhase::Collecting,
        processed_items: 1,
        total_items: 10,
        processed_bytes: 0,
        total_bytes: 0,
    });
    // 同阶段 80ms 内连续上报应被节流丢弃。
    reporter.report(DuplicateScanProgress {
        phase: DuplicateScanPhase::Collecting,
        processed_items: 5,
        total_items: 10,
        processed_bytes: 0,
        total_bytes: 0,
    });
    // 等待超过 80ms 节流窗口后同阶段上报应重新触发。
    std::thread::sleep(Duration::from_millis(85));
    reporter.report(DuplicateScanProgress {
        phase: DuplicateScanPhase::Collecting,
        processed_items: 9,
        total_items: 10,
        processed_bytes: 0,
        total_bytes: 0,
    });
    // 阶段切换应立即穿透节流窗口发送。
    reporter.report(DuplicateScanProgress {
        phase: DuplicateScanPhase::Sampling,
        processed_items: 0,
        total_items: 10,
        processed_bytes: 0,
        total_bytes: 1024,
    });

    assert_eq!(emitted.len(), 3);
    assert_eq!(emitted[0].phase, DuplicateScanPhase::Collecting);
    assert_eq!(emitted[0].processed_items, 1);
    assert_eq!(emitted[1].phase, DuplicateScanPhase::Collecting);
    assert_eq!(emitted[1].processed_items, 9);
    assert_eq!(emitted[2].phase, DuplicateScanPhase::Sampling);
}

fn write_pattern_file(path: &Path, len: usize, fill: u8) -> std::path::PathBuf {
    let data = vec![fill; len];
    fs::write(path, &data).expect("write test file");
    path.to_path_buf()
}

fn entry_from_disk(path: &Path, size: u64) -> FileEntry {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    FileEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        extension: ext,
        is_dir: false,
        size,
        modified: 1_700_000_000,
        created_at: 1_690_000_000,
    }
}

#[test]
fn verify_distinguishes_large_files_with_identical_ends_and_different_middle() {
    let dir = tempfile::tempdir().unwrap();
    let size = 300 * 1024usize;
    let mut base = vec![0xAAu8; size];
    for (i, byte) in base.iter_mut().enumerate() {
        *byte = (i % 251) as u8;
    }

    let dup_a = dir.path().join("dup_a.bin");
    let dup_b = dir.path().join("dup_b.bin");
    let diff_mid = dir.path().join("diff_mid.bin");
    let diff_quarter = dir.path().join("diff_quarter.bin");

    fs::write(&dup_a, &base).unwrap();
    fs::write(&dup_b, &base).unwrap();

    // 首尾 64 KiB 相同，仅正中采样窗口内（offset = size/2）有 1 字节差异 -> 应在 Stage 2 抽样阶段淘汰。
    let mut mid_changed = base.clone();
    mid_changed[size / 2] ^= 0xFF;
    fs::write(&diff_mid, &mid_changed).unwrap();

    // 首、中、尾 3 个 64 KiB 采样窗口均完全一致，仅在头部之后、中段之前的 72 KiB 处有 1 字节差异 -> 应在 Stage 3 全量哈希阶段区分。
    let mut quarter_changed = base.clone();
    quarter_changed[72 * 1024] ^= 0xFF;
    fs::write(&diff_quarter, &quarter_changed).unwrap();

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&dup_a, size as u64),
        entry_from_disk(&dup_b, size as u64),
        entry_from_disk(&diff_mid, size as u64),
        entry_from_disk(&diff_quarter, size as u64),
    ]);

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let mut phases = Vec::new();
    let outcome = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &cancel,
        &SystemLstatProbe,
        |p| phases.push(p.phase),
    )
    .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].file_size, size as u64);
    assert_eq!(report.groups[0].reclaimable_bytes, size as u64);
    assert_eq!(
        report.groups[0].content_hash,
        blake3::hash(&base).to_hex().to_string()
    );
    let item_paths: Vec<&str> = report.groups[0]
        .items
        .iter()
        .map(|i| i.path.as_str())
        .collect();
    assert_eq!(
        item_paths,
        vec![dup_a.to_str().unwrap(), dup_b.to_str().unwrap()]
    );
    assert_eq!(report.stats.bucketed_candidates, 4);
    assert_eq!(report.stats.sampling_eliminated, 1);
    assert_eq!(report.stats.verified_groups, 1);
    assert!(phases.contains(&DuplicateScanPhase::Collecting));
    assert!(phases.contains(&DuplicateScanPhase::Sampling));
    assert!(phases.contains(&DuplicateScanPhase::Hashing));
}

#[test]
fn verify_small_files_under_direct_limit_skip_stage3_hashing() {
    let dir = tempfile::tempdir().unwrap();
    let small_a = write_pattern_file(&dir.path().join("small_a.bin"), 128 * 1024, 0x11);
    let small_b = write_pattern_file(&dir.path().join("small_b.bin"), 128 * 1024, 0x11);
    let small_diff = write_pattern_file(&dir.path().join("small_diff.bin"), 128 * 1024, 0x22);

    // 精确等于 192 KiB 阈值的文件也应走 Stage 2 直接全量读取，不进入 Stage 3。
    let exact_a = write_pattern_file(&dir.path().join("exact_a.bin"), 192 * 1024, 0x33);
    let exact_b = write_pattern_file(&dir.path().join("exact_b.bin"), 192 * 1024, 0x33);

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&small_a, 128 * 1024),
        entry_from_disk(&small_b, 128 * 1024),
        entry_from_disk(&small_diff, 128 * 1024),
        entry_from_disk(&exact_a, 192 * 1024),
        entry_from_disk(&exact_b, 192 * 1024),
    ]);

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let mut phases = Vec::new();
    let outcome = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &cancel,
        &SystemLstatProbe,
        |p| phases.push(p.phase),
    )
    .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert!(!phases.contains(&DuplicateScanPhase::Hashing));
    assert_eq!(report.groups.len(), 2);
    assert_eq!(report.stats.sampling_eliminated, 1);
    assert_eq!(report.stats.verified_groups, 2);
}

#[test]
fn verify_skips_hardlink_aliases_and_symlinks_without_false_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let solo = write_pattern_file(&dir.path().join("solo.bin"), 4096, 0x55);
    let solo_hardlink = dir.path().join("solo_hardlink.bin");
    fs::hard_link(&solo, &solo_hardlink).unwrap();
    let solo_symlink = dir.path().join("solo_symlink.bin");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&solo, &solo_symlink).unwrap();

    let pair1 = write_pattern_file(&dir.path().join("pair1.bin"), 8192, 0x66);
    let pair2 = write_pattern_file(&dir.path().join("pair2.bin"), 8192, 0x66);
    let pair1_link = dir.path().join("pair1_link.bin");
    fs::hard_link(&pair1, &pair1_link).unwrap();

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&solo, 4096),
        entry_from_disk(&solo_hardlink, 4096),
        entry_from_disk(&solo_symlink, 4096),
        entry_from_disk(&pair1, 8192),
        entry_from_disk(&pair2, 8192),
        entry_from_disk(&pair1_link, 8192),
    ]);

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let outcome = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &cancel,
        &SystemLstatProbe,
        |_| {},
    )
    .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].file_size, 8192);
    assert_eq!(report.groups[0].items.len(), 2);
    let paths: Vec<&str> = report.groups[0]
        .items
        .iter()
        .map(|i| i.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![pair1.to_str().unwrap(), pair2.to_str().unwrap()]
    );
    assert_eq!(report.stats.skipped_symlinks, 1);
    assert_eq!(report.stats.skipped_hardlink_aliases, 2);
}

struct MockLstatProbe {
    entries: HashMap<String, LstatProbeResult>,
}

impl LstatProbe for MockLstatProbe {
    fn probe(&self, path: &Path) -> LstatProbeResult {
        self.entries
            .get(&path.to_string_lossy().into_owned())
            .cloned()
            .unwrap_or(LstatProbeResult::MissingOrNotRegular)
    }
}

#[test]
fn verify_dataless_files_are_skipped_without_opening_or_reading() {
    // 这两条路径在磁盘上并不存在；若流程误尝试打开它们，必然触发 skipped_missing_or_changed 增量。
    let cloud1 = Path::new("/tmp/lokii_nonexistent_dataless_1.bin");
    let cloud2 = Path::new("/tmp/lokii_nonexistent_dataless_2.bin");
    let denied = Path::new("/tmp/lokii_nonexistent_denied.bin");

    let dir = tempfile::tempdir().unwrap();
    let real1 = write_pattern_file(&dir.path().join("real1.bin"), 4096, 0x77);
    let real2 = write_pattern_file(&dir.path().join("real2.bin"), 4096, 0x77);

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(cloud1, 4096),
        entry_from_disk(cloud2, 4096),
        entry_from_disk(denied, 4096),
        entry_from_disk(&real1, 4096),
        entry_from_disk(&real2, 4096),
    ]);

    let mut mock_map = HashMap::new();
    mock_map.insert(
        cloud1.to_string_lossy().into_owned(),
        LstatProbeResult::Regular {
            dev: 1,
            ino: 101,
            size: 4096,
            is_dataless: true,
        },
    );
    mock_map.insert(
        cloud2.to_string_lossy().into_owned(),
        LstatProbeResult::Regular {
            dev: 1,
            ino: 102,
            size: 4096,
            is_dataless: true,
        },
    );
    mock_map.insert(
        denied.to_string_lossy().into_owned(),
        LstatProbeResult::PermissionDenied,
    );
    let real_probe = SystemLstatProbe;
    mock_map.insert(
        real1.to_string_lossy().into_owned(),
        real_probe.probe(&real1),
    );
    mock_map.insert(
        real2.to_string_lossy().into_owned(),
        real_probe.probe(&real2),
    );
    let probe = MockLstatProbe { entries: mock_map };

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let outcome = scan_duplicates_with_inputs(&primary, &[], &req, &cancel, &probe, |_| {})
        .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(report.stats.skipped_dataless_files, 2);
    assert_eq!(report.stats.skipped_unreadable_files, 1);
    assert_eq!(report.stats.skipped_missing_or_changed, 0);
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].items.len(), 2);
}

#[test]
fn verify_sorts_by_reclaimable_bytes_and_truncates_with_accurate_totals() {
    let dir = tempfile::tempdir().unwrap();
    // Group A: 2 * 1000 -> reclaimable = 1000
    let a1 = write_pattern_file(&dir.path().join("a1.bin"), 1000, 0x01);
    let a2 = write_pattern_file(&dir.path().join("a2.bin"), 1000, 0x01);
    // Group B: 2 * 1500 -> reclaimable = 1500
    let b1 = write_pattern_file(&dir.path().join("b1.bin"), 1500, 0x02);
    let b2 = write_pattern_file(&dir.path().join("b2.bin"), 1500, 0x02);
    // Group C: 3 * 1200 -> reclaimable = 2400, file_size = 1200
    let c1 = write_pattern_file(&dir.path().join("c1.bin"), 1200, 0x03);
    let c2 = write_pattern_file(&dir.path().join("c2.bin"), 1200, 0x03);
    let c3 = write_pattern_file(&dir.path().join("c3.bin"), 1200, 0x03);
    // Group D: 2 * 2400 -> reclaimable = 2400, file_size = 2400 (同可释放空间下按 file_size 降序排在 Group C 前)
    let d1 = write_pattern_file(&dir.path().join("d1.bin"), 2400, 0x04);
    let d2 = write_pattern_file(&dir.path().join("d2.bin"), 2400, 0x04);

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&a2, 1000),
        entry_from_disk(&a1, 1000),
        entry_from_disk(&b1, 1500),
        entry_from_disk(&b2, 1500),
        entry_from_disk(&c3, 1200),
        entry_from_disk(&c1, 1200),
        entry_from_disk(&c2, 1200),
        entry_from_disk(&d2, 2400),
        entry_from_disk(&d1, 2400),
    ]);

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 2,
    };
    let cancel = AtomicBool::new(false);
    let outcome = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &cancel,
        &SystemLstatProbe,
        |_| {},
    )
    .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(report.stats.verified_groups, 4);
    assert_eq!(report.stats.truncated_group_count, 2);
    assert_eq!(report.stats.total_reclaimable_bytes, 1000 + 1500 + 2400 + 2400);
    assert_eq!(report.groups.len(), 2);
    assert_eq!(report.groups[0].reclaimable_bytes, 2400);
    assert_eq!(report.groups[0].file_size, 2400);
    assert_eq!(report.groups[1].reclaimable_bytes, 2400);
    assert_eq!(report.groups[1].file_size, 1200);
    assert_eq!(
        report.groups[1]
            .items
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>(),
        vec!["c1.bin", "c2.bin", "c3.bin"]
    );
}

#[test]
fn verify_cancellation_returns_cancelled_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = write_pattern_file(&dir.path().join("f1.bin"), 256 * 1024, 0x88);
    let f2 = write_pattern_file(&dir.path().join("f2.bin"), 256 * 1024, 0x88);

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&f1, 256 * 1024),
        entry_from_disk(&f2, 256 * 1024),
    ]);

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };

    // 1. 启动前即已取消。
    let pre_cancel = AtomicBool::new(true);
    let pre_res = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &pre_cancel,
        &SystemLstatProbe,
        |_| {},
    )
    .expect("cancelled scan should return Ok");
    assert_eq!(pre_res, DuplicateScanOutcome::Cancelled);

    // 2. 在阶段进度回调中触发取消，Stage 2/Stage 3 应立即中断并返回 Cancelled。
    let mid_cancel = AtomicBool::new(false);
    let mid_res = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &mid_cancel,
        &SystemLstatProbe,
        |p| {
            if p.phase == DuplicateScanPhase::Sampling {
                mid_cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .expect("mid-cancelled scan should return Ok");
    assert_eq!(mid_res, DuplicateScanOutcome::Cancelled);

    // 3. 在 Stage 3 全量哈希阶段触发取消，也应立即中断并返回 Cancelled。
    let stage3_cancel = AtomicBool::new(false);
    let stage3_res = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &stage3_cancel,
        &SystemLstatProbe,
        |p| {
            if p.phase == DuplicateScanPhase::Hashing {
                stage3_cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .expect("stage3-cancelled scan should return Ok");
    assert_eq!(stage3_res, DuplicateScanOutcome::Cancelled);
}

#[test]
fn verify_external_shards_and_stale_size_and_public_scan_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ext_a = write_pattern_file(&dir.path().join("ext_a.bin"), 300 * 1024, 0x9A);
    let ext_b = write_pattern_file(&dir.path().join("ext_b.bin"), 300 * 1024, 0x9A);
    let stale_file = write_pattern_file(&dir.path().join("stale.bin"), 100 * 1024, 0xBC);

    let primary = IndexStore::new();
    // 索引中记录了过时的文件尺寸（300 KiB，实际磁盘上仅 100 KiB），应在 Stage 2 lstat 时被识别为变更并跳过。
    primary.replace(vec![entry_from_disk(&stale_file, 300 * 1024)]);

    let shard_store = IndexStore::new();
    shard_store.replace(vec![
        entry_from_disk(&ext_a, 300 * 1024),
        entry_from_disk(&ext_b, 300 * 1024),
    ]);
    let shards = vec![DuplicateShardSnapshot {
        store: shard_store,
        volume_id: "vid-nas".to_string(),
        display_name: "HomeNAS".to_string(),
        configured_path: dir.path().to_string_lossy().into_owned(),
        active_configured_path: dir.path().to_string_lossy().into_owned(),
        is_offline: false,
    }];

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec!["vid-nas".to_string()],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let outcome = scan_duplicates_with_inputs(
        &primary,
        &shards,
        &req,
        &cancel,
        &SystemLstatProbe,
        |_| {},
    )
    .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.stats.skipped_missing_or_changed, 1);
    assert_eq!(
        report.groups[0].items[0].volume_id.as_deref(),
        Some("vid-nas")
    );
    assert_eq!(
        report.groups[0].items[0].volume_name.as_deref(),
        Some("HomeNAS")
    );

    // 验证公开入口 `scan_duplicates` 可直接配合 `VolumeCoordinator` 正常运行。
    let primary_only_store = IndexStore::new();
    primary_only_store.replace(vec![
        entry_from_disk(&ext_a, 300 * 1024),
        entry_from_disk(&ext_b, 300 * 1024),
    ]);
    let volumes = VolumeCoordinator::new(cache_dir.path().to_path_buf());
    let pub_req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let pub_outcome =
        scan_duplicates(&primary_only_store, &volumes, &pub_req, &cancel, |_| {})
            .expect("public scan_duplicates should succeed");
    let DuplicateScanOutcome::Completed(pub_report) = pub_outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(pub_report.groups.len(), 1);
}

#[test]
fn verify_mid_read_size_change_skips_corrupted_files_in_stage2_and_stage3() {
    let dir = tempfile::tempdir().unwrap();

    // Stage 2 小文件组（预期 4096 字节）：两个正常文件 + 一个截断（2048）+ 一个膨胀（8192）。
    let small_ok1 = write_pattern_file(&dir.path().join("small_ok1.bin"), 4096, 0x1A);
    let small_ok2 = write_pattern_file(&dir.path().join("small_ok2.bin"), 4096, 0x1A);
    let small_shrunk = write_pattern_file(&dir.path().join("small_shrunk.bin"), 2048, 0x1A);
    let small_grown = write_pattern_file(&dir.path().join("small_grown.bin"), 8192, 0x1A);

    // Stage 3 大文件组（预期 220 KiB）：两个正常文件 + 一个通过三段采样但在 Stage 3 读到尾部发现膨胀为 240 KiB 的文件 + 一个进入 Stage 3 后被截断的文件。
    let large_size = 220 * 1024usize;
    let mut large_data = vec![0u8; large_size];
    for (i, b) in large_data.iter_mut().enumerate() {
        *b = (i % 239) as u8;
    }
    let large_ok1 = dir.path().join("large_ok1.bin");
    let large_ok2 = dir.path().join("large_ok2.bin");
    let large_grown = dir.path().join("large_grown.bin");
    let large_shrunk_stage3 = dir.path().join("large_shrunk_stage3.bin");
    fs::write(&large_ok1, &large_data).unwrap();
    fs::write(&large_ok2, &large_data).unwrap();
    fs::write(&large_shrunk_stage3, &large_data).unwrap();

    let mut grown_data = large_data.clone();
    grown_data.resize(240 * 1024, 0xFE);
    fs::write(&large_grown, &grown_data).unwrap();

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&small_ok1, 4096),
        entry_from_disk(&small_ok2, 4096),
        entry_from_disk(&small_shrunk, 4096),
        entry_from_disk(&small_grown, 4096),
        entry_from_disk(&large_ok1, large_size as u64),
        entry_from_disk(&large_ok2, large_size as u64),
        entry_from_disk(&large_grown, large_size as u64),
        entry_from_disk(&large_shrunk_stage3, large_size as u64),
    ]);

    let real_probe = SystemLstatProbe;
    let mut entries = HashMap::new();
    for p in [
        &small_ok1,
        &small_ok2,
        &large_ok1,
        &large_ok2,
        &large_shrunk_stage3,
    ] {
        entries.insert(p.to_string_lossy().into_owned(), real_probe.probe(p));
    }
    entries.insert(
        small_shrunk.to_string_lossy().into_owned(),
        LstatProbeResult::Regular {
            dev: 1,
            ino: 9001,
            size: 4096,
            is_dataless: false,
        },
    );
    entries.insert(
        small_grown.to_string_lossy().into_owned(),
        LstatProbeResult::Regular {
            dev: 1,
            ino: 9002,
            size: 4096,
            is_dataless: false,
        },
    );
    entries.insert(
        large_grown.to_string_lossy().into_owned(),
        LstatProbeResult::Regular {
            dev: 1,
            ino: 9003,
            size: large_size as u64,
            is_dataless: false,
        },
    );
    let probe = MockLstatProbe { entries };

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let mut truncated_once = false;
    let outcome = scan_duplicates_with_inputs(&primary, &[], &req, &cancel, &probe, |p| {
        // Stage 2 抽样完成后进入 Hashing 初始上报（工作线程启动前），确定性截断文件以覆盖 Stage 3 EOF 变短分支。
        if p.phase == DuplicateScanPhase::Hashing && !truncated_once {
            truncated_once = true;
            let f = fs::OpenOptions::new()
                .write(true)
                .open(&large_shrunk_stage3)
                .unwrap();
            f.set_len(128 * 1024).unwrap();
        }
    })
    .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert!(truncated_once);
    assert_eq!(report.stats.skipped_missing_or_changed, 4);
    assert_eq!(report.groups.len(), 2);
    assert_eq!(report.groups[0].file_size, large_size as u64);
    assert_eq!(report.groups[0].items.len(), 2);
    assert_eq!(report.groups[1].file_size, 4096);
    assert_eq!(report.groups[1].items.len(), 2);
}

#[test]
fn verify_small_limit_plus_one_transitions_to_stage3_hashing() {
    let dir = tempfile::tempdir().unwrap();
    let boundary_plus_one = 192 * 1024 + 1;
    let a = write_pattern_file(&dir.path().join("edge_a.bin"), boundary_plus_one, 0x4D);
    let b = write_pattern_file(&dir.path().join("edge_b.bin"), boundary_plus_one, 0x4D);

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&a, boundary_plus_one as u64),
        entry_from_disk(&b, boundary_plus_one as u64),
    ]);

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let mut phases = Vec::new();
    let outcome = scan_duplicates_with_inputs(
        &primary,
        &[],
        &req,
        &cancel,
        &SystemLstatProbe,
        |p| phases.push(p.phase),
    )
    .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert!(phases.contains(&DuplicateScanPhase::Hashing));
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].file_size, boundary_plus_one as u64);
}

#[test]
fn verify_combined_external_batches_and_internal_items_drain_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let int_a = write_pattern_file(&dir.path().join("int_a.bin"), 240 * 1024, 0xA1);
    let int_b = write_pattern_file(&dir.path().join("int_b.bin"), 240 * 1024, 0xA1);

    let ext1_a = write_pattern_file(&dir.path().join("ext1_a.bin"), 250 * 1024, 0xB2);
    let ext1_b = write_pattern_file(&dir.path().join("ext1_b.bin"), 250 * 1024, 0xB2);

    let ext2_a = write_pattern_file(&dir.path().join("ext2_a.bin"), 260 * 1024, 0xC3);
    let ext2_b = write_pattern_file(&dir.path().join("ext2_b.bin"), 260 * 1024, 0xC3);

    let cross_int = write_pattern_file(&dir.path().join("cross_int.bin"), 270 * 1024, 0xD4);
    let cross_ext = write_pattern_file(&dir.path().join("cross_ext.bin"), 270 * 1024, 0xD4);

    let primary = IndexStore::new();
    primary.replace(vec![
        entry_from_disk(&int_a, 240 * 1024),
        entry_from_disk(&int_b, 240 * 1024),
        entry_from_disk(&cross_int, 270 * 1024),
    ]);

    let usb1_store = IndexStore::new();
    usb1_store.replace(vec![
        entry_from_disk(&ext1_a, 250 * 1024),
        entry_from_disk(&ext1_b, 250 * 1024),
        entry_from_disk(&cross_ext, 270 * 1024),
    ]);

    let usb2_store = IndexStore::new();
    usb2_store.replace(vec![
        entry_from_disk(&ext2_a, 260 * 1024),
        entry_from_disk(&ext2_b, 260 * 1024),
    ]);

    let shards = vec![
        DuplicateShardSnapshot {
            store: usb1_store,
            volume_id: "vid-usb1".to_string(),
            display_name: "USB1".to_string(),
            configured_path: "/Volumes/USB1".to_string(),
            active_configured_path: "/Volumes/USB1".to_string(),
            is_offline: false,
        },
        DuplicateShardSnapshot {
            store: usb2_store,
            volume_id: "vid-usb2".to_string(),
            display_name: "USB2".to_string(),
            configured_path: "/Volumes/USB2".to_string(),
            active_configured_path: "/Volumes/USB2".to_string(),
            is_offline: false,
        },
    ];

    // 为内置盘与两个外置卷分配独立 dev 编号，确保 Stage 3 同时触发多路 external_batches 与 internal_items。
    let mut entries = HashMap::new();
    for (ino, (p, dev, size)) in [
        (&int_a, 10u64, 240 * 1024u64),
        (&int_b, 10, 240 * 1024),
        (&cross_int, 10, 270 * 1024),
        (&ext1_a, 20, 250 * 1024),
        (&ext1_b, 20, 250 * 1024),
        (&cross_ext, 20, 270 * 1024),
        (&ext2_a, 30, 260 * 1024),
        (&ext2_b, 30, 260 * 1024),
    ]
    .into_iter()
    .enumerate()
    {
        entries.insert(
            p.to_string_lossy().into_owned(),
            LstatProbeResult::Regular {
                dev,
                ino: ino as u64 + 1,
                size,
                is_dataless: false,
            },
        );
    }
    let probe = MockLstatProbe { entries };

    let req = DuplicateScanRequest {
        include_primary: true,
        volume_ids: vec!["vid-usb1".to_string(), "vid-usb2".to_string()],
        scope_path: None,
        min_size_bytes: 1,
        category: None,
        max_groups: 1000,
    };
    let cancel = AtomicBool::new(false);
    let outcome = scan_duplicates_with_inputs(&primary, &shards, &req, &cancel, &probe, |_| {})
        .expect("scan should succeed");

    let DuplicateScanOutcome::Completed(report) = outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(report.stats.verified_groups, 4);
    assert_eq!(
        report.stats.total_reclaimable_bytes,
        (240 + 250 + 260 + 270) * 1024
    );
    assert_eq!(report.groups.len(), 4);

    // 最大组为 270 KiB 跨卷重复组，应包含主索引与 USB1 各自保留的元数据。
    let cross_group = &report.groups[0];
    assert_eq!(cross_group.file_size, 270 * 1024);
    let vol_ids: HashSet<Option<String>> = cross_group
        .items
        .iter()
        .map(|i| i.volume_id.clone())
        .collect();
    assert_eq!(
        vol_ids,
        HashSet::from([None, Some("vid-usb1".to_string())])
    );
}
