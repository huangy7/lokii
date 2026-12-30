use super::*;
use crate::compact_index::CompactIndex;
use crate::indexer::{FileEntry, IndexStore};
use crate::volume_manager::VolumeCoordinator;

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
fn query_ranks_by_size_desc_ignores_dirs_zero_bytes_and_respects_threshold() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("small.bin", "/tmp/root", "bin", false, 512),
        make_entry("zero.bin", "/tmp/root", "bin", false, 0),
        make_entry("huge_dir", "/tmp/root", "", true, 999_999),
        make_entry("b.iso", "/tmp/root", "iso", false, 4096),
        make_entry("a.iso", "/tmp/root", "iso", false, 4096),
        make_entry("top.dmg", "/tmp/root", "dmg", false, 8192),
        make_entry("mid.mp4", "/tmp/root", "mp4", false, 2048),
    ]);

    let req = LargeFilesRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1024,
        category: None,
        max_results: 3,
    };

    let report = query_large_files_with_inputs(&primary, &[], &req).expect("query should succeed");
    assert_eq!(report.stats.matched_files, 4);
    assert_eq!(report.stats.matched_bytes, 8192 + 4096 + 4096 + 2048);
    assert_eq!(report.stats.truncated_count, 1);
    assert_eq!(report.items.len(), 3);
    assert_eq!(
        report.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        vec!["top.dmg", "a.iso", "b.iso"]
    );

    // max_results == 0 时不截断，返回全部匹配条目。
    let unlimited_req = LargeFilesRequest {
        max_results: 0,
        ..req
    };
    let unlimited = query_large_files_with_inputs(&primary, &[], &unlimited_req).unwrap();
    assert_eq!(unlimited.items.len(), 4);
    assert_eq!(unlimited.stats.truncated_count, 0);
}

#[test]
fn query_filters_by_category_preserves_byte_breakdown_and_rejects_folder() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("movie.MKV", "/tmp/media", "MKV", false, 9000),
        make_entry("track.FLAC", "/tmp/audio", "FLAC", false, 8000),
        make_entry("installer.dmg", "/tmp/dl", "dmg", false, 7000),
        make_entry("photo.png", "/tmp/pic", "png", false, 5000),
        make_entry("spec.pdf", "/tmp/doc", "pdf", false, 4000),
        make_entry("main.rs", "/tmp/src", "rs", false, 3000),
        make_entry("heap.hprof", "/tmp/misc", "hprof", false, 2000),
    ]);

    let base_req = LargeFilesRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: None,
        min_size_bytes: 1000,
        category: Some("archive".to_string()),
        max_results: 10,
    };

    let report = query_large_files_with_inputs(&primary, &[], &base_req).unwrap();
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].name, "installer.dmg");
    assert_eq!(report.stats.matched_files, 1);
    assert_eq!(report.stats.matched_bytes, 7000);

    // categories 始终反映同一范围与阈值下全部分类的数量与总字节数。
    let cats = &report.stats.categories;
    assert_eq!(cats.all.count, 7);
    assert_eq!(cats.all.bytes, 38_000);
    assert_eq!(cats.video, LargeFilesCategoryStat { count: 1, bytes: 9000 });
    assert_eq!(cats.audio, LargeFilesCategoryStat { count: 1, bytes: 8000 });
    assert_eq!(cats.archive, LargeFilesCategoryStat { count: 1, bytes: 7000 });
    assert_eq!(cats.image, LargeFilesCategoryStat { count: 1, bytes: 5000 });
    assert_eq!(cats.document, LargeFilesCategoryStat { count: 1, bytes: 4000 });
    assert_eq!(cats.code, LargeFilesCategoryStat { count: 1, bytes: 3000 });
    assert_eq!(cats.other, LargeFilesCategoryStat { count: 1, bytes: 2000 });
    assert_eq!(
        cats.all.bytes,
        cats.video.bytes
            + cats.audio.bytes
            + cats.archive.bytes
            + cats.image.bytes
            + cats.document.bytes
            + cats.code.bytes
            + cats.other.bytes
    );

    let video_report = query_large_files_with_inputs(
        &primary,
        &[],
        &LargeFilesRequest {
            category: Some("video".to_string()),
            ..base_req.clone()
        },
    )
    .unwrap();
    assert_eq!(video_report.items.len(), 1);
    assert_eq!(video_report.items[0].name, "movie.MKV");

    let audio_report = query_large_files_with_inputs(
        &primary,
        &[],
        &LargeFilesRequest {
            category: Some("audio".to_string()),
            ..base_req.clone()
        },
    )
    .unwrap();
    assert_eq!(audio_report.items.len(), 1);
    assert_eq!(audio_report.items[0].name, "track.FLAC");

    let media_report = query_large_files_with_inputs(
        &primary,
        &[],
        &LargeFilesRequest {
            category: Some("media".to_string()),
            ..base_req.clone()
        },
    )
    .unwrap();
    assert_eq!(media_report.items.len(), 2);

    let other_report = query_large_files_with_inputs(
        &primary,
        &[],
        &LargeFilesRequest {
            category: Some("other".to_string()),
            ..base_req.clone()
        },
    )
    .unwrap();
    assert_eq!(other_report.items.len(), 1);
    assert_eq!(other_report.items[0].name, "heap.hprof");

    let bad_req = LargeFilesRequest {
        category: Some("folder".to_string()),
        ..base_req.clone()
    };
    assert!(matches!(
        query_large_files_with_inputs(&primary, &[], &bad_req),
        Err(LargeFilesError::InvalidCategory(_))
    ));

    let unknown_req = LargeFilesRequest {
        category: Some("unknown".to_string()),
        ..base_req
    };
    assert!(matches!(
        query_large_files_with_inputs(&primary, &[], &unknown_req),
        Err(LargeFilesError::InvalidCategory(_))
    ));
}

#[test]
fn ts_extension_is_classified_as_code_and_item_category_matches_stats() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("index.ts", "/tmp/src", "ts", false, 4096),
        make_entry("clip.m4v", "/tmp/vid", "m4v", false, 8192),
        make_entry("song.wma", "/tmp/aud", "wma", false, 2048),
    ]);
    let report = query_large_files_with_inputs(
        &primary,
        &[],
        &LargeFilesRequest {
            include_primary: true,
            volume_ids: vec![],
            scope_path: None,
            min_size_bytes: 1024,
            category: None,
            max_results: 10,
        },
    )
    .unwrap();
    assert_eq!(report.stats.categories.code, LargeFilesCategoryStat { count: 1, bytes: 4096 });
    assert_eq!(report.stats.categories.video, LargeFilesCategoryStat { count: 1, bytes: 8192 });
    assert_eq!(report.stats.categories.audio, LargeFilesCategoryStat { count: 1, bytes: 2048 });
    assert_eq!(
        report.items.iter().find(|i| i.name == "index.ts").unwrap().category,
        ConcreteFileCategory::Code
    );
    assert_eq!(
        report.items.iter().find(|i| i.name == "clip.m4v").unwrap().category,
        ConcreteFileCategory::Video
    );
    assert_eq!(
        report.items.iter().find(|i| i.name == "song.wma").unwrap().category,
        ConcreteFileCategory::Audio
    );
}

#[test]
fn query_rejects_offline_scope_and_guards_sibling_path_boundary() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("x.bin", "/Volumes/ExtDisk2/Movies", "bin", false, 4096),
        make_entry("p1.bin", "/Users/tester/Movies", "bin", false, 8192),
    ]);
    let offline_store = IndexStore::new();
    let shards = vec![VolumeShardSnapshot {
        store: offline_store,
        volume_id: "vid-ext".to_string(),
        display_name: "ExtDisk".to_string(),
        configured_path: "/Volumes/ExtDisk".to_string(),
        active_configured_path: "/Volumes/ExtDisk".to_string(),
        is_offline: true,
    }];

    let offline_req = LargeFilesRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: Some("/Volumes/ExtDisk/Movies".to_string()),
        min_size_bytes: 1,
        category: None,
        max_results: 100,
    };
    let err = query_large_files_with_inputs(&primary, &shards, &offline_req).unwrap_err();
    assert!(matches!(err, LargeFilesError::ScopeVolumeOffline(_)));

    let sibling_req = LargeFilesRequest {
        scope_path: Some("/Volumes/ExtDisk2/Movies".to_string()),
        ..offline_req.clone()
    };
    let sibling_report = query_large_files_with_inputs(&primary, &shards, &sibling_req).unwrap();
    assert_eq!(sibling_report.items.len(), 1);
    assert_eq!(sibling_report.items[0].name, "x.bin");

    let primary_sub_req = LargeFilesRequest {
        scope_path: Some("/Users/tester/Movies".to_string()),
        ..offline_req
    };
    let primary_report =
        query_large_files_with_inputs(&primary, &shards, &primary_sub_req).unwrap();
    assert_eq!(primary_report.items.len(), 1);
    assert_eq!(primary_report.items[0].path, "/Users/tester/Movies/p1.bin");
}

#[test]
fn query_scope_ancestor_and_root_include_primary_and_online_shards() {
    let primary = IndexStore::new();
    primary.replace(vec![
        make_entry("p1.bin", "/Users/tester/Docs", "bin", false, 4096),
        make_entry("p2.bin", "/Volumes/LocalMountNote", "bin", false, 8192),
    ]);

    let online_store = IndexStore::new();
    online_store.replace(vec![make_entry(
        "e1.bin",
        "/Volumes/Fast/Media",
        "bin",
        false,
        16_384,
    )]);

    let offline_store = IndexStore::new();
    offline_store.replace(vec![make_entry(
        "o1.bin",
        "/Volumes/Offline/Media",
        "bin",
        false,
        32_768,
    )]);

    let shards = vec![
        VolumeShardSnapshot {
            store: online_store,
            volume_id: "vid-fast".to_string(),
            display_name: "Fast".to_string(),
            configured_path: "/Volumes/Fast".to_string(),
            active_configured_path: "/Volumes/Fast".to_string(),
            is_offline: false,
        },
        VolumeShardSnapshot {
            store: offline_store,
            volume_id: "vid-offline".to_string(),
            display_name: "Offline".to_string(),
            configured_path: "/Volumes/Offline".to_string(),
            active_configured_path: "/Volumes/Offline".to_string(),
            is_offline: true,
        },
    ];

    let root_req = LargeFilesRequest {
        include_primary: false,
        volume_ids: vec![],
        scope_path: Some("/".to_string()),
        min_size_bytes: 1024,
        category: None,
        max_results: 100,
    };
    let root_report = query_large_files_with_inputs(&primary, &shards, &root_req).unwrap();
    assert_eq!(root_report.stats.skipped_offline_volumes, 1);
    assert_eq!(
        root_report
            .items
            .iter()
            .map(|i| i.path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "/Volumes/Fast/Media/e1.bin",
            "/Volumes/LocalMountNote/p2.bin",
            "/Users/tester/Docs/p1.bin",
        ]
    );

    let ancestor_req = LargeFilesRequest {
        scope_path: Some("/Volumes/".to_string()),
        ..root_req
    };
    let ancestor_report = query_large_files_with_inputs(&primary, &shards, &ancestor_req).unwrap();
    assert_eq!(ancestor_report.stats.skipped_offline_volumes, 1);
    assert_eq!(
        ancestor_report
            .items
            .iter()
            .map(|i| i.path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "/Volumes/Fast/Media/e1.bin",
            "/Volumes/LocalMountNote/p2.bin",
        ]
    );
}

#[test]
fn query_normalizes_raw_path_parents_and_deduplicates_primary_under_online_shard() {
    let mut compact = CompactIndex::new();
    let raw_entry = FileEntry {
        name: "alias_leaf".to_string(),
        path: "/Volumes/Fast-1/Movies/actual.mov".to_string(),
        extension: "mov".to_string(),
        is_dir: false,
        size: 10_000,
        modified: 1_700_000_000,
        created_at: 1_690_000_000,
    };
    compact
        .upsert_batch(
            vec![
                make_entry("root_file.bin", "/", "bin", false, 8_000),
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
        make_entry("other.bin", "/Volumes/Fast-1/Movies", "bin", false, 6_000),
    ]);

    let shards = vec![VolumeShardSnapshot {
        store: shard_store,
        volume_id: "vid-fast".to_string(),
        display_name: "Fast".to_string(),
        configured_path: "/Volumes/Fast".to_string(),
        active_configured_path: "/Volumes/Fast-1".to_string(),
        is_offline: false,
    }];

    let req = LargeFilesRequest {
        include_primary: true,
        volume_ids: vec!["vid-fast".to_string()],
        scope_path: None,
        min_size_bytes: 1024,
        category: None,
        max_results: 100,
    };
    let report = query_large_files_with_inputs(&primary, &shards, &req).unwrap();
    // 主索引重叠条目应被去重，不重复计入 matched_files / matched_bytes，并保留分片元数据。
    assert_eq!(report.stats.matched_files, 3);
    assert_eq!(report.stats.matched_bytes, 10_000 + 8_000 + 6_000);
    assert_eq!(report.items[0].parent, "/Volumes/Fast-1/Movies");
    assert_eq!(report.items[0].volume_id.as_deref(), Some("vid-fast"));
    assert_eq!(report.items[0].volume_name.as_deref(), Some("Fast"));
    assert_eq!(report.items[1].parent, "/");
    assert_eq!(report.items[1].volume_id, None);

    // 公开入口 `query_large_files` 可直接配合 `VolumeCoordinator` 正常运行。
    let cache_dir = tempfile::tempdir().unwrap();
    let volumes = VolumeCoordinator::new(cache_dir.path().to_path_buf());
    let pub_report = query_large_files(&primary, &volumes, &req).unwrap();
    assert_eq!(pub_report.items.len(), 2);
}
