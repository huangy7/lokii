//! 跨版本无感升级回归测试：验证历史正式版缓存样本能够零拷贝热启动，且后台静默完成规则迁移与落盘。

use lokii_core::cache;
use lokii_core::config::AppConfig;
use lokii_core::indexer::{FileEntry, IndexStore};
use lokii_core::metrics::WatcherMetrics;
use lokii_core::permissions;
use lokii_core::scope_diff::{
    diff_primary_scope_runtime, PrimaryScopeAction, PrimaryScopeSnapshot, FILTER_RULES_VERSION,
};
use lokii_core::search::{search_store, SearchRequest};
use lokii_core::startup::{self, StartupMode};
use lokii_core::volumes::VolumeManifest;
use lokii_core::watcher::{self, Resume, WatcherOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn fixture_dir(version: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/compat")
        .join(version)
}

fn read_v7_snapshot_json(cache_path: &Path) -> String {
    let bytes = fs::read(cache_path).expect("read v7 cache");
    assert!(bytes.len() >= 64 + 8, "v7 cache too small");
    assert_eq!(&bytes[0..4], b"LOKI");
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    assert_eq!(version, 7);
    let sec_cnt = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
    for i in 0..sec_cnt {
        let base = 64 + i * 24;
        let tag = u32::from_le_bytes(bytes[base..base + 4].try_into().unwrap());
        let off = u64::from_le_bytes(bytes[base + 8..base + 16].try_into().unwrap()) as usize;
        let len = u64::from_le_bytes(bytes[base + 16..base + 24].try_into().unwrap()) as usize;
        if tag == 1 {
            return String::from_utf8(bytes[off..off + len].to_vec()).expect("utf8 snapshot");
        }
    }
    panic!("SEC_SCOPE_SNAPSHOT (tag=1) missing from v7 cache");
}

/// 将现行 `v7` 缓存头中的快照 JSON 替换为不含 `filter_rules_version` / `granted_protected_dirs` 的 `v0.2.5` 形态，
/// 同步重写 8 字节对齐后的段偏移、`total_file_size` 与 header/TOC FNV-1a 校验和。
fn rewrite_v7_snapshot_json(cache_path: &Path, new_snapshot_json: &[u8]) {
    let bytes = fs::read(cache_path).expect("read v7 cache");
    let mut header: [u8; 64] = bytes[0..64].try_into().unwrap();
    let sec_cnt = u32::from_le_bytes(header[24..28].try_into().unwrap()) as usize;
    let toc_end = 64 + sec_cnt * 24;
    let mut toc = bytes[64..toc_end].to_vec();

    let mut payload = Vec::new();
    let mut cursor = toc_end;
    for i in 0..sec_cnt {
        let base = i * 24;
        let tag = u32::from_le_bytes(toc[base..base + 4].try_into().unwrap());
        let orig_off = u64::from_le_bytes(toc[base + 8..base + 16].try_into().unwrap()) as usize;
        let orig_len = u64::from_le_bytes(toc[base + 16..base + 24].try_into().unwrap()) as usize;

        let pad = (8 - (cursor % 8)) % 8;
        payload.extend(std::iter::repeat_n(0u8, pad));
        cursor += pad;

        let data = if tag == 1 {
            new_snapshot_json
        } else {
            &bytes[orig_off..orig_off + orig_len]
        };
        toc[base + 8..base + 16].copy_from_slice(&(cursor as u64).to_le_bytes());
        toc[base + 16..base + 24].copy_from_slice(&(data.len() as u64).to_le_bytes());
        payload.extend_from_slice(data);
        cursor += data.len();
    }

    let total_size = cursor + 8;
    header[56..64].copy_from_slice(&(total_size as u64).to_le_bytes());

    let mut hash = 0x811c_9dc5u32;
    for &b in header.iter().chain(toc.iter()) {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(&header);
    out.extend_from_slice(&toc);
    out.extend_from_slice(&payload);
    out.extend_from_slice(b"LK7E");
    out.extend_from_slice(&hash.to_le_bytes());
    fs::write(cache_path, out).expect("write rewritten v7 cache");
}

#[test]
fn v0_2_5_golden_fixture_loads_as_hot_start_mmap_without_blocking_materialization() {
    let dir = fixture_dir("v0_2_5");
    let config_raw = fs::read_to_string(dir.join("config.toml")).expect("read v0.2.5 config.toml");
    let config: AppConfig = toml::from_str(&config_raw).expect("parse v0.2.5 config.toml");
    let manifest = VolumeManifest::load_from_dir(&dir.join("volumes"));
    assert!(manifest.records.is_empty());

    let fixture_cache = dir.join("index.cache");
    let raw_snap = read_v7_snapshot_json(&fixture_cache);
    assert!(
        !raw_snap.contains("filter_rules_version"),
        "v0.2.5 golden fixture must omit filter_rules_version"
    );
    assert!(
        !raw_snap.contains("granted_protected_dirs"),
        "v0.2.5 golden fixture must omit granted_protected_dirs"
    );

    let tmp = TempDir::new().unwrap();
    let cache_copy = tmp.path().join("index.cache");
    fs::copy(&fixture_cache, &cache_copy).unwrap();

    let primary_roots = vec![PathBuf::from("/lokii_compat_fixture/v0_2_5")];
    let store = IndexStore::new();
    let mut on_progress = |_: &str, _: u64| {};
    let mode = startup::initialize_primary_index(
        &store,
        &config,
        &primary_roots,
        &[],
        &mut on_progress,
        &cache_copy,
    )
    .expect("initialize from v0.2.5 fixture");

    match mode {
        StartupMode::HotStart {
            cached_count,
            checkpoint,
            saved_snapshot,
            ..
        } => {
            assert_eq!(cached_count, 6);
            assert!(checkpoint.is_some());
            assert_eq!(saved_snapshot.as_ref().unwrap().filter_rules_version, 0);
        }
        other => panic!("v0.2.5 fixture must HotStart, got {other:?}"),
    }
    assert!(
        store.is_mmap_v7(),
        "v0.2.5 -> current HotStart must remain zero-copy MmapV7"
    );

    // 验证显式 has_fda: true -> true 的规则升级判定为 PruneOnly（而非 FullRebuild）。
    let old_fda = PrimaryScopeSnapshot {
        has_fda: true,
        filter_rules_version: 0,
        ..PrimaryScopeSnapshot::from_inputs(&config, &primary_roots, &[], true)
    };
    let new_fda = PrimaryScopeSnapshot::from_inputs(&config, &primary_roots, &[], true);
    assert_eq!(
        diff_primary_scope_runtime(&old_fda, &new_fda),
        PrimaryScopeAction::PruneOnly
    );

    let report = search_store(&store, &SearchRequest::new("report.pdf", 10));
    assert!(report.results.iter().any(|r| r.entry.name == "report.pdf"));
}

#[test]
fn v0_2_5_live_tempdir_upgrade_runs_background_prune_stays_mmap_and_auto_persists() {
    let data_dir = TempDir::new().unwrap();
    let root = data_dir.path().canonicalize().unwrap();
    let lib_dir = root.join("Library.musiclibrary");
    fs::create_dir_all(&lib_dir).unwrap();
    fs::write(lib_dir.join("internal.txt"), "bundle internal").unwrap();
    fs::write(root.join("report.pdf"), "pdf").unwrap();
    std::thread::sleep(Duration::from_millis(120));

    let cache_dir = TempDir::new().unwrap();
    let cache_path = cache_dir.path().join("index.cache");

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![root.to_string_lossy().into_owned()];
    cfg.index.index_apps = false;
    cfg.index.exclude = vec!["node_modules".into(), ".git".into()];
    cfg.index.exclude_paths = vec![];
    cfg.index.include_hidden = true;

    let access = permissions::check_disk_access();
    let granted = access.granted_protected_dirs();
    let current_snap = PrimaryScopeSnapshot::from_inputs_with_granted(
        &cfg,
        std::slice::from_ref(&root),
        &[],
        access.has_fda,
        &granted,
    );
    let legacy_snap = PrimaryScopeSnapshot {
        filter_rules_version: 0,
        ..current_snap.clone()
    };

    let entries = vec![
        FileEntry {
            name: "report.pdf".into(),
            path: root.join("report.pdf").to_string_lossy().into_owned(),
            is_dir: false,
            size: 3,
            modified: 1_700_000_000,
            created_at: 1_700_000_000,
            extension: "pdf".into(),
        },
        FileEntry {
            name: "Library.musiclibrary".into(),
            path: lib_dir.to_string_lossy().into_owned(),
            is_dir: true,
            size: 0,
            modified: 1_700_000_000,
            created_at: 1_700_000_000,
            extension: "musiclibrary".into(),
        },
        FileEntry {
            name: "internal.txt".into(),
            path: lib_dir.join("internal.txt").to_string_lossy().into_owned(),
            is_dir: false,
            size: 15,
            modified: 1_700_000_000,
            created_at: 1_700_000_000,
            extension: "txt".into(),
        },
    ];
    let compact = lokii_core::compact_index::CompactIndex::from_entries(entries).unwrap();
    // 通过一次临时冷启动获取当前系统 FSEvents event_id，避免从过小 ID 回放无关历史。
    let probe_dir = TempDir::new().unwrap();
    let mut probe_progress = |_: &str, _: u64| {};
    let since = match startup::initialize_primary_index(
        &IndexStore::new(),
        &cfg,
        std::slice::from_ref(&root),
        &[],
        &mut probe_progress,
        &probe_dir.path().join("probe.cache"),
    )
    .unwrap()
    {
        StartupMode::ColdStart { event_id, .. } => event_id,
        other => panic!("expected ColdStart probe, got {other:?}"),
    };
    cache::save_compact_with_snapshot(
        &compact,
        cache::Checkpoint {
            event_id: since,
            fingerprint: legacy_snap.fingerprint_fnv1a(),
        },
        &legacy_snap,
        &cache_path,
    )
    .unwrap();

    // 模拟真实 v0.2.5 快照：剥离 filter_rules_version 字段。
    let mut legacy_json: serde_json::Value =
        serde_json::from_str(&read_v7_snapshot_json(&cache_path)).unwrap();
    legacy_json.as_object_mut().unwrap().remove("filter_rules_version");
    rewrite_v7_snapshot_json(&cache_path, serde_json::to_string(&legacy_json).unwrap().as_bytes());

    let store = IndexStore::new();
    let mut on_progress = |_: &str, _: u64| {};
    let mode = startup::initialize_primary_index(
        &store,
        &cfg,
        std::slice::from_ref(&root),
        &[],
        &mut on_progress,
        &cache_path,
    )
    .unwrap();

    let (cp, saved, upgrade_rescans, needs_persist) = match mode {
        StartupMode::HotStart {
            checkpoint,
            saved_snapshot,
            upgrade_rescans,
            needs_v6_persist,
            ..
        } => (checkpoint.unwrap(), saved_snapshot, upgrade_rescans, needs_v6_persist),
        other => panic!("expected HotStart, got {other:?}"),
    };
    assert!(store.is_mmap_v7());
    assert!(!needs_persist);
    assert_eq!(saved.as_ref().unwrap().filter_rules_version, 0);

    let handle = watcher::start_primary_watcher(
        store.clone(),
        lokii_core::config::ConfigStore::new(cfg.clone()),
        Arc::new(WatcherMetrics::default()),
        Resume::with_snapshot(cp.event_id, saved, upgrade_rescans, needs_persist),
        Arc::new(std::sync::Mutex::new(())),
        WatcherOptions {
            cache_dir: cache_dir.path().to_path_buf(),
            persist_v7_path: Some(cache_path.clone()),
            on_config_updated: None,
            on_reconcile_progress: None,
            on_reconcile_ready: None,
            on_reconcile_error: None,
            on_scope_applied: None,
        },
        |_| {},
        |_, _, _| {},
    );

    let expected_field = format!("\"filter_rules_version\":{FILTER_RULES_VERSION}");
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if read_v7_snapshot_json(&cache_path).contains(&expected_field) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        handle.current_applied_snapshot().filter_rules_version,
        FILTER_RULES_VERSION
    );
    assert!(store.is_mmap_v7());
    assert!(
        read_v7_snapshot_json(&cache_path).contains(&expected_field),
        "background PruneOnly must auto-persist updated v7 snapshot after HISTORY_DONE"
    );

    let mut paths: Vec<String> = store
        .read()
        .iter()
        .map(|(_, entry)| entry.materialize().path)
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            lib_dir.to_string_lossy().into_owned(),
            root.join("report.pdf").to_string_lossy().into_owned(),
        ]
    );
    drop(handle);

    // 二次冷启动加载新落盘缓存必须为 NoOp 且保持 MmapV7。
    let (_, _, reloaded_snap) = cache::load_compact_with_snapshot(&cache_path).unwrap();
    assert_eq!(
        diff_primary_scope_runtime(&reloaded_snap.unwrap(), &current_snap),
        PrimaryScopeAction::NoOp
    );
}
