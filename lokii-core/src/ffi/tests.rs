use super::*;
use super::config_bridge::*;
use crate::compact_index::IndexError;
use crate::path_access::{check_volume_guard_with, ensure_path_accessible_with, VolumeGuard};
use crate::volumes::VolumeManifest;

#[test]
fn typed_config_update_keeps_unmodelled_fields_and_normalizes_rescan() {
    let mut base = AppConfig::default();
    base.shortcut.toggle_window = "cmd+shift+k".to_string();
    let mut edit = FfiAppConfig::from(base.clone());
    edit.general.dock_icon_mode = FfiDockIconMode::Never;
    edit.index.index_paths = vec!["/tmp/a".into()];
    edit.index.network_rescan_enabled = true;
    edit.index.network_rescan_minutes = 0;

    let applied = edit.applied_to(&base);
    assert_eq!(applied.shortcut.toggle_window, "cmd+shift+k", "前端未建模字段沿用当前值");
    assert_eq!(applied.general.dock_icon_mode, config::DockIconMode::Never);
    assert_eq!(applied.index.index_paths, vec!["/tmp/a".to_string()]);
    assert!(!applied.index.network_rescan_enabled, "0 分钟间隔规约为关闭");
    assert_eq!(
        applied.index.network_rescan_minutes,
        AppConfig::default().index.network_rescan_minutes
    );
    assert_eq!(FfiAppConfig::from(applied.clone()).applied_to(&applied), applied);
}

#[test]
fn filter_value_grammar_is_exported_from_the_core_parser() {
    assert_eq!(parse_filter_category(" IMG ".into()), Some(FfiFileType::Image));
    assert_eq!(parse_filter_category("zip".into()), Some(FfiFileType::Archive));
    assert_eq!(parse_filter_category("spreadsheet".into()), None);

    assert_eq!(parse_filter_size_bytes("10m".into()), Some(10_000_000));
    assert_eq!(parse_filter_size_bytes("1.5GB".into()), Some(1_500_000_000));
    assert_eq!(parse_filter_size_bytes("300bytes".into()), Some(300));
    assert_eq!(parse_filter_size_bytes("huge".into()), None);

    assert!(is_valid_modified_filter("<7d".into()));
    assert!(is_valid_modified_filter("2024-02-29".into()));
    assert!(!is_valid_modified_filter("2023-02-29".into()));
    assert!(!is_valid_modified_filter("soon".into()));
}

#[test]
fn preview_query_flags_matches_smart_case_and_regex_sugar_rules() {
    let auto = |q: &str| preview_query_flags(q.to_string(), FfiSearchMode::Auto);

    assert!(!auto("report").has_effective_uppercase);
    assert!(auto("Report").has_effective_uppercase);
    assert!(!auto("in:/Users/Downloads report").has_effective_uppercase);
    assert!(!auto("ext:PNG report").has_effective_uppercase);
    assert!(auto("ext:png Report").has_effective_uppercase);
    assert!(auto("type:pdf /path/to/File").has_effective_uppercase);
    assert!(!auto("type:pdf /path/to/file").has_effective_uppercase);
    assert!(!auto(".git report").has_effective_uppercase);
    assert!(auto(".GIT Report").has_effective_uppercase);
    assert!(!auto("!Test").has_effective_uppercase);
    assert!(!auto("!\"Test\"").has_effective_uppercase);
    assert!(auto("\"Test\"").has_effective_uppercase);
    assert!(!auto("main !Test").has_effective_uppercase);
    assert!(auto("Main !Test").has_effective_uppercase);
    assert!(auto("\"type:PDF\"").has_effective_uppercase);
    assert!(auto("\"in:Dir\"").has_effective_uppercase);
    assert!(auto("\"foo/Bar\"").has_effective_uppercase);
    assert!(!auto(r"regex:\D+ !Skip").has_effective_uppercase);
    assert!(auto("regex:^Main !skip").has_effective_uppercase);
    assert!(auto("foo | Bar").has_effective_uppercase);
    assert!(!auto("foo | bar").has_effective_uppercase);

    assert!(!auto("").has_regex_sugar);
    assert!(!auto("/").has_regex_sugar);
    assert!(!auto("//").has_regex_sugar);
    assert!(!auto("/pattern/").has_regex_sugar);
    assert!(auto("/pattern/i").has_regex_sugar);
    assert!(auto("/[a-z]+/").has_regex_sugar);
    assert!(auto("/[a-z]+/i").has_regex_sugar);
    assert!(auto("/[a-z]+/I").has_regex_sugar);
    assert!(!auto("/[A-Z]+/i").has_effective_uppercase);
    assert!(auto("/[A-Z]+/").has_effective_uppercase);
    assert!(auto("regex:foo").has_regex_sugar);
    assert!(!auto("\"regex:foo\"").has_regex_sugar);
    assert!(auto("  /[a-z]+/  ").has_regex_sugar);
    assert!(auto(r"/foo\/bar/").has_regex_sugar);
    assert!(auto(r"in:src /^test_.*\.rs/").has_regex_sugar);
    assert!(!auto(r"in:SRC /^test_.*\.rs/").has_effective_uppercase);
    assert!(!auto("/unclosed").has_regex_sugar);
    assert!(!auto(r"/escaped\/").has_regex_sugar);
    assert!(!auto("/usr/local/bin/").has_regex_sugar);
    assert!(!auto("plain text").has_regex_sugar);

    // 显式正则锁定下，反斜杠转义元字符不触发 Smart Case
    assert!(!preview_query_flags(r"\D+\S+".to_string(), FfiSearchMode::Regex).has_effective_uppercase);
    assert!(preview_query_flags(r"Main\d+".to_string(), FfiSearchMode::Regex).has_effective_uppercase);
}

#[test]
fn default_app_config_matches_app_config_default() {
    let ffi_cfg = default_app_config();
    let expected = AppConfig::default();
    assert_eq!(ffi_cfg.general.language, expected.general.language);
    assert_eq!(
        ffi_cfg.general.dock_icon_mode,
        FfiDockIconMode::from(expected.general.dock_icon_mode)
    );
    assert_eq!(ffi_cfg.general.terminal_bundle_id, expected.general.terminal_bundle_id);
    assert_eq!(ffi_cfg.general.hide_results_when_empty, expected.general.hide_results_when_empty);
    assert_eq!(ffi_cfg.index.index_paths, expected.index.index_paths);
    assert_eq!(ffi_cfg.index.index_apps, expected.index.index_apps);
    assert_eq!(ffi_cfg.index.exclude, expected.index.exclude);
    assert_eq!(ffi_cfg.index.exclude_paths, expected.index.exclude_paths);
    assert_eq!(ffi_cfg.index.include_hidden, expected.index.include_hidden);
    assert_eq!(ffi_cfg.index.exclude_sensitive, expected.index.exclude_sensitive);
    assert_eq!(ffi_cfg.index.sensitive_names, expected.index.sensitive_names);
    assert_eq!(ffi_cfg.index.max_results, expected.index.max_results as u64);
    assert_eq!(
        ffi_cfg.index.network_rescan_enabled,
        expected.index.network_rescan_enabled
    );
    assert_eq!(ffi_cfg.index.network_rescan_minutes, expected.index.network_rescan_minutes);
    assert_eq!(ffi_cfg.index.serial_scan_paths, expected.index.serial_scan_paths);
    assert_eq!(ffi_cfg.window.hide_on_blur, expected.window.hide_on_blur);
    assert_eq!(ffi_cfg.window.remember_position, expected.window.remember_position);
}

#[derive(Default)]
struct RecordingHandler {
    events: Mutex<Vec<String>>,
    volume_status_changes: std::sync::atomic::AtomicUsize,
}

impl EventHandler for RecordingHandler {
    fn on_index_progress(&self, phase: String, scanned_files: u64) {
        self.events
            .lock()
            .unwrap()
            .push(format!("{phase}:{scanned_files}"));
    }

    fn on_index_ready(&self, total: u64) {
        self.events.lock().unwrap().push(format!("ready:{total}"));
    }

    fn on_index_updated(&self, new_total: u64) {
        self.events
            .lock()
            .unwrap()
            .push(format!("updated:{new_total}"));
    }

    fn on_watcher_error(&self, msg: String) {
        self.events.lock().unwrap().push(msg);
    }

    fn on_config_reloaded(&self) {}

    fn on_volume_statuses_changed(&self) {
        self.volume_status_changes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

struct TestCore {
    _dir: tempfile::TempDir,
    inner: LokiiCore,
}

impl std::ops::Deref for TestCore {
    type Target = LokiiCore;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

fn core() -> TestCore {
    let dir = tempfile::tempdir().unwrap();
    let inner = LokiiCore::for_test(
        dir.path().to_path_buf(),
        AppConfig::default(),
        Arc::new(Vec::new),
    );
    TestCore { _dir: dir, inner }
}

fn make_entry(name: &str, path: &str) -> crate::indexer::FileEntry {
    crate::indexer::FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir: false,
        size: 16,
        modified: 1_700_000_000,
        created_at: 1_700_000_000,
        extension: std::path::Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_string(),
    }
}

fn seed_volume_cache(
    volumes_dir: &std::path::Path,
    configured_path: &str,
    active_configured_path: &str,
    active_mount_root: Option<&str>,
    display_name: &str,
    kind: VolumeKind,
    entries: Vec<crate::indexer::FileEntry>,
) -> crate::volumes::VolumeRecord {
    use crate::compact_index::CompactIndex;
    use crate::volumes::{VolumeIdentity, VolumeManifest, VolumeRecord};

    let identity = match kind {
        VolumeKind::Network => VolumeIdentity::Network {
            fstype: "smbfs".to_string(),
            normalized_source: format!("//nas.local/{display_name}"),
            subpath: String::new(),
        },
        VolumeKind::LocalExternal => VolumeIdentity::LocalUuid {
            uuid: format!("UUID-{display_name}"),
            subpath: String::new(),
        },
    };
    let vid = identity.volume_id();
    let entry_count = entries.len() as u64;
    let compact = CompactIndex::from_entries(entries).unwrap();
    cache::save_compact(&compact, None, &volumes_dir.join(format!("{vid}.cache"))).unwrap();
    let record = VolumeRecord {
        volume_id: vid,
        configured_path: configured_path.to_string(),
        active_configured_path: active_configured_path.to_string(),
        active_mount_root: active_mount_root.map(str::to_string),
        subpath: String::new(),
        display_name: display_name.to_string(),
        kind,
        fstype: if kind == VolumeKind::Network {
            "smbfs".to_string()
        } else {
            "apfs".to_string()
        },
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: None,
        journal_uuid: None,
        entry_count,
        scope_snapshot: None,
        dirty_upper_bound: false,
        pending_confirm_reason: None,
        dirty_filter: false,
        filter_fingerprint: None,
    };
    let mut manifest = VolumeManifest::load_from_dir(volumes_dir);
    manifest.upsert(record.clone());
    manifest.save_atomic(volumes_dir).unwrap();
    record
}

#[test]
fn initialization_failure_returns_error_without_ready_or_verification() {
    for error in [IndexError::IdOverflow, IndexError::ReferenceOverflow] {
        let core = core();
        let handler = Arc::new(RecordingHandler::default());
        let result = core.finish_initialization(
            startup::StartupMode::Failed(error),
            None,
            handler.clone(),
        );
        let FfiStartupMode::Failed { message } = result else {
            panic!("failed initialization must not report a successful startup");
        };
        assert_eq!(message, format!("Index initialization failed: {error}"));
        assert!(handler.events.lock().unwrap().is_empty());
        assert!(core.resume.lock().unwrap().is_none());
        assert!(core.store.is_empty());
    }
}

#[test]
fn empty_cold_start_is_success_and_still_reports_ready() {
    let core = core();
    let handler = Arc::new(RecordingHandler::default());
    let result = core.finish_initialization(
        startup::StartupMode::ColdStart {
            scanned_count: 0,
            event_id: 7,
        },
        None,
        handler.clone(),
    );
    assert!(matches!(
        result,
        FfiStartupMode::ColdStart { scanned_count: 0 }
    ));
    assert_eq!(*handler.events.lock().unwrap(), ["ready:0"]);
    assert_eq!(
        *core.resume.lock().unwrap(),
        Some(watcher::Resume::from_id(7))
    );
}

/// 前端下发的配置只覆盖它建模过的字段，未建模字段必须原样保留，
/// 否则用户手改 config.toml 里的 exclude_paths 会在下次切换偏好设置时被静默重置
#[test]
fn config_patch_preserves_keys_the_frontend_does_not_model() {
    let mut base = AppConfig::default();
    base.index.exclude_paths = vec!["~/Library".to_string()];

    let patch = r#"{
        "general": { "language": "en", "show_in_dock": false },
        "index": {
            "index_paths": ["~"],
            "exclude": ["node_modules"],
            "include_hidden": false,
            "max_results": 100
        },
        "window": { "hide_on_blur": true, "remember_position": false }
    }"#;

    let merged = merge_config_patch(&base, patch).expect("patch should merge");

    assert_eq!(merged.general.language, "en");
    assert_eq!(merged.general.dock_icon_mode, config::DockIconMode::Never);
    assert_eq!(merged.general.terminal_bundle_id, "com.apple.Terminal");
    assert_eq!(merged.index.max_results, 100);
    assert_eq!(merged.index.exclude, vec!["node_modules".to_string()]);
    assert_eq!(
        merged.index.exclude_paths,
        vec!["~/Library".to_string()],
        "未建模的 exclude_paths 必须保留"
    );

    let patch_terminal = r#"{
        "general": { "terminal_bundle_id": "com.googlecode.iterm2" }
    }"#;
    let merged_terminal = merge_config_patch(&base, patch_terminal).expect("patch should merge");
    assert_eq!(merged_terminal.general.terminal_bundle_id, "com.googlecode.iterm2");
    assert_eq!(merged_terminal.general.language, "zh-Hans");
    assert_eq!(merged_terminal.general.dock_icon_mode, config::DockIconMode::WhenOpen);

    // 显式新字段优先于同补丁内遗留字段
    let patch_modern = r#"{
        "general": { "dock_icon_mode": "always", "show_in_dock": false }
    }"#;
    let merged_modern = merge_config_patch(&base, patch_modern).expect("modern patch should merge");
    assert_eq!(merged_modern.general.dock_icon_mode, config::DockIconMode::Always);
}

/// 显式下发的空数组表示清空，必须能覆盖基底，不能被合并逻辑吞掉
#[test]
fn config_patch_can_explicitly_clear_a_list() {
    let base = AppConfig::default();

    let merged = merge_config_patch(&base, r#"{ "index": { "exclude": [] } }"#)
        .expect("patch should merge");

    assert!(merged.index.exclude.is_empty(), "空数组应清空列表");
    assert!(
        !merged.index.exclude_paths.is_empty(),
        "同一节里未被提及的字段不受影响"
    );
}

#[test]
fn config_patch_preserves_and_normalizes_network_rescan_fields() {
    let mut base = AppConfig::default();
    base.index.network_rescan_enabled = true;
    base.index.network_rescan_minutes = 360;

    // 仅关闭开关时保留原有间隔
    let disabled = merge_config_patch(&base, r#"{ "index": { "network_rescan_enabled": false } }"#)
        .expect("disable patch should merge");
    assert!(!disabled.index.network_rescan_enabled);
    assert_eq!(disabled.index.network_rescan_minutes, 360);

    // 遗留补丁以 0 分钟表示关闭：统一关闭并回填默认 24 小时
    let legacy_zero = merge_config_patch(&base, r#"{ "index": { "network_rescan_minutes": 0 } }"#)
        .expect("legacy zero patch should merge");
    assert!(!legacy_zero.index.network_rescan_enabled);
    assert_eq!(legacy_zero.index.network_rescan_minutes, 1440);
}

/// 非法补丁必须被拒绝，而不是回退成一份默认配置覆盖用户设置
#[test]
fn malformed_config_patch_is_rejected() {
    assert!(merge_config_patch(&AppConfig::default(), "not json").is_none());
    assert!(merge_config_patch(&AppConfig::default(), r#"{ "index": 42 }"#).is_none());
    assert!(merge_config_patch(&AppConfig::default(), r#"{ "general": { "show_in_dock": 123 } }"#).is_none());
    assert!(merge_config_patch(&AppConfig::default(), r#"{ "general": { "dock_icon_mode": "invalid" } }"#).is_none());
}

#[test]
fn search_honors_case_sensitivity_and_reports_effective_flag() {
    let core = core();
    core.store.replace(vec![crate::indexer::FileEntry {
        name: "FooBar.txt".to_string(),
        path: "/path/FooBar.txt".to_string(),
        is_dir: false,
        size: 10,
        modified: 100,
        created_at: 100,
        extension: "txt".to_string(),
    }]);

    // Auto + lowercase -> Case-insensitive (is_case_sensitive: false)
    let res_auto_lower = core.search(
        "foo".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
    );
    assert_eq!(res_auto_lower.results.len(), 1);
    assert!(!res_auto_lower.is_case_sensitive);
    assert_eq!(res_auto_lower.effective_mode, FfiSearchMode::Substring);

    // Auto + uppercase -> Smart case triggers sensitive (is_case_sensitive: true)
    let res_auto_upper = core.search(
        "FOO".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
    );
    assert_eq!(res_auto_upper.results.len(), 0);
    assert!(res_auto_upper.is_case_sensitive);
    assert_eq!(res_auto_upper.effective_mode, FfiSearchMode::Substring);

    // Force Insensitive -> is_case_sensitive: false
    let res_insens = core.search(
        "FOO".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Insensitive,
    );
    assert_eq!(res_insens.results.len(), 1);
    assert!(!res_insens.is_case_sensitive);
    assert_eq!(res_insens.effective_mode, FfiSearchMode::Substring);

    // Force Sensitive -> is_case_sensitive: true
    let res_sens = core.search(
        "foo".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Sensitive,
    );
    assert_eq!(res_sens.results.len(), 0);
    assert!(res_sens.is_case_sensitive);
    assert_eq!(res_sens.effective_mode, FfiSearchMode::Substring);

    // Auto search mode with inline regex sugar /pattern/i
    let res_regex_sugar = core.search(
        "/foo/i".to_string(),
        FfiSearchMode::Auto,
        FfiCaseSensitivity::Sensitive,
    );
    assert_eq!(res_regex_sugar.results.len(), 1);
    assert_eq!(res_regex_sugar.effective_mode, FfiSearchMode::Regex);
    assert!(!res_regex_sugar.is_case_sensitive);

    // Explicit locked regex mode
    let res_regex_locked = core.search(
        "Foo.*".to_string(),
        FfiSearchMode::Regex,
        FfiCaseSensitivity::Sensitive,
    );
    assert_eq!(res_regex_locked.results.len(), 1);
    assert_eq!(res_regex_locked.effective_mode, FfiSearchMode::Regex);
    assert!(res_regex_locked.is_case_sensitive);
}

#[test]
fn offline_path_open_and_reveal_rejected_with_ffi_error() {
    let dir = tempfile::tempdir().unwrap();
    let volumes_dir = dir.path().join("volumes");
    seed_volume_cache(
        &volumes_dir,
        "/Volumes/OfflineNAS/Projects",
        "/Volumes/OfflineNAS/Projects",
        Some("/Volumes/OfflineNAS"),
        "OfflineNAS/Projects",
        VolumeKind::Network,
        vec![make_entry(
            "spec.md",
            "/Volumes/OfflineNAS/Projects/spec.md",
        )],
    );

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec!["/Volumes/OfflineNAS/Projects".to_string()];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(dir.path().to_path_buf(), cfg, Arc::new(Vec::new));
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler);

    // Configured offline slot must be rejected immediately with FfiError::IoError.
    let open_err = core
        .open_file("/Volumes/OfflineNAS/Projects/spec.md".to_string())
        .expect_err("offline slot open_file must return FfiError");
    assert!(matches!(open_err, FfiError::IoError { .. }));

    let reveal_err = core
        .reveal_in_finder("/Volumes/OfflineNAS/Projects/spec.md".to_string())
        .expect_err("offline slot reveal_in_finder must return FfiError");
    assert!(matches!(reveal_err, FfiError::IoError { .. }));

    // Unconfigured /Volumes/Disconnected/... must also be rejected immediately without invoking Finder.
    let disc_open = core
        .open_file("/Volumes/Disconnected/report.pdf".to_string())
        .expect_err("unmounted /Volumes path must return FfiError");
    assert!(matches!(disc_open, FfiError::IoError { .. }));

    let disc_reveal = core
        .reveal_in_finder("/Volumes/Disconnected/report.pdf".to_string())
        .expect_err("unmounted /Volumes path reveal_in_finder must return FfiError");
    assert!(matches!(disc_reveal, FfiError::IoError { .. }));
}

#[test]
fn peek_startup_is_cold_start_respects_volume_cache_and_primary_cache() {
    let dir = tempfile::tempdir().unwrap();
    let volumes_dir = dir.path().join("volumes");

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec!["/Volumes/Archive/Docs".to_string()];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(dir.path().to_path_buf(), cfg.clone(), Arc::new(Vec::new));
    assert!(
        core.peek_startup_is_cold_start(),
        "fresh cache dir with no primary or volume cache must report cold start"
    );

    // Seed only volumes/manifest.json + <volume_id>.cache (no index.cache).
    seed_volume_cache(
        &volumes_dir,
        "/Volumes/Archive/Docs",
        "/Volumes/Archive/Docs",
        Some("/Volumes/Archive"),
        "Archive/Docs",
        VolumeKind::Network,
        vec![make_entry("notes.txt", "/Volumes/Archive/Docs/notes.txt")],
    );
    assert!(
        !core.peek_startup_is_cold_start(),
        "existing configured volume cache must prevent cold start"
    );

    // Unconfigured manifest record does not satisfy current config.
    let mut other_cfg = cfg;
    other_cfg.index.index_paths = vec!["/Volumes/Other".to_string()];
    let core_other =
        LokiiCore::for_test(dir.path().to_path_buf(), other_cfg, Arc::new(Vec::new));
    assert!(core_other.peek_startup_is_cold_start());
}

#[test]
fn cold_and_warm_startup_with_coordinator_and_status_mapping() {
    let cache_dir = tempfile::tempdir().unwrap();
    let primary_dir = tempfile::tempdir().unwrap();
    // Use a non-hidden directory inside TempDir so default `include_hidden = false` scans it cleanly.
    let primary_root = primary_dir.path().join("workspace");
    std::fs::create_dir_all(&primary_root).unwrap();
    std::fs::write(primary_root.join("local_a.txt"), "a").unwrap();
    std::fs::write(primary_root.join("local_b.txt"), "b").unwrap();

    let volumes_dir = cache_dir.path().join("volumes");
    let rec = seed_volume_cache(
        &volumes_dir,
        "/Volumes/Share/Work",
        "/Volumes/Share-1/Work",
        Some("/Volumes/Share-1"),
        "Share/Work",
        VolumeKind::Network,
        vec![
            make_entry("vol_1.txt", "/Volumes/Share-1/Work/vol_1.txt"),
            make_entry("vol_2.txt", "/Volumes/Share-1/Work/vol_2.txt"),
            make_entry("vol_3.txt", "/Volumes/Share-1/Work/vol_3.txt"),
        ],
    );

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        primary_root.to_string_lossy().to_string(),
        "/Volumes/Share/Work".to_string(),
    ];
    cfg.index.exclude_paths = vec![];

    // Cold primary start + pre-existing offline volume cache (3 primary entries + 3 volume entries = 6).
    let cold_core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg.clone(),
        Arc::new(Vec::new),
    );
    let cold_handler = Arc::new(RecordingHandler::default());
    let cold_mode = cold_core.initialize(cold_handler.clone());
    let FfiStartupMode::ColdStart { scanned_count } = cold_mode else {
        panic!("expected ColdStart when index.cache is missing");
    };
    assert_eq!(scanned_count, 6);
    assert!(cold_handler
        .volume_status_changes
        .load(std::sync::atomic::Ordering::SeqCst)
        >= 1);
    assert!(cold_handler
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e == "ready:6"));

    let stats = cold_core.get_stats();
    assert_eq!(stats.total_count, 6);
    assert!(stats.is_ready);

    let statuses = cold_core.get_volume_statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].volume_id, rec.volume_id);
    assert_eq!(statuses[0].configured_path, "/Volumes/Share/Work");
    assert_eq!(statuses[0].active_path, None);
    assert_eq!(statuses[0].display_name, "Share/Work");
    assert_eq!(statuses[0].kind, "network");
    assert_eq!(statuses[0].state, FfiVolumeState::Offline);
    assert_eq!(statuses[0].entry_count, 3);
    assert_eq!(statuses[0].last_sync_at, Some(1_700_000_000));
    assert!(!statuses[0].is_remounted);

    // Subsequent launch with index.cache present must perform HotStart with combined count.
    let warm_core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg,
        Arc::new(Vec::new),
    );
    let warm_handler = Arc::new(RecordingHandler::default());
    let warm_mode = warm_core.initialize(warm_handler.clone());
    let FfiStartupMode::HotStart { cached_count } = warm_mode else {
        panic!("expected HotStart when index.cache exists");
    };
    assert_eq!(cached_count, 6);
    assert!(warm_handler
        .volume_status_changes
        .load(std::sync::atomic::Ordering::SeqCst)
        >= 1);
    assert!(warm_handler
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e == "ready:6"));
}

#[test]
fn search_maps_offline_metadata_and_honors_include_offline_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let volumes_dir = dir.path().join("volumes");
    seed_volume_cache(
        &volumes_dir,
        "/Volumes/Docs",
        "/Volumes/Docs",
        Some("/Volumes/Docs"),
        "Docs",
        VolumeKind::Network,
        vec![make_entry("nas_report.txt", "/Volumes/Docs/nas_report.txt")],
    );

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec!["/Volumes/Docs".to_string()];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(dir.path().to_path_buf(), cfg, Arc::new(Vec::new));
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler);
    core.store.replace(vec![make_entry(
        "local_report.txt",
        "/Users/me/local_report.txt",
    )]);

    let all = core.search(
        "report".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
    );
    assert_eq!(all.results.len(), 2);
    let local = all
        .results
        .iter()
        .find(|r| r.name == "local_report.txt")
        .expect("local result must exist");
    assert!(!local.is_offline);
    assert_eq!(local.volume_name, None);

    let offline = all
        .results
        .iter()
        .find(|r| r.name == "nas_report.txt")
        .expect("offline volume result must exist");
    assert!(offline.is_offline);
    assert_eq!(offline.volume_name.as_deref(), Some("Docs"));

    let online_only = core.search_with_options(
        "report".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
        false,
    );
    assert_eq!(online_only.results.len(), 1);
    assert_eq!(online_only.results[0].name, "local_report.txt");
}

#[test]
fn volume_lifecycle_notifications_rescan_and_clear_cache() {
    let cache_dir = tempfile::tempdir().unwrap();
    let vol_root = tempfile::tempdir().unwrap();
    let vol_path = vol_root.path().to_string_lossy().to_string();
    std::fs::write(vol_root.path().join("initial_file.txt"), "hello").unwrap();

    let volumes_dir = cache_dir.path().join("volumes");
    let seeded = seed_volume_cache(
        &volumes_dir,
        &vol_path,
        &vol_path,
        Some(&vol_path),
        "ExtDisk",
        VolumeKind::Network,
        vec![make_entry(
            "initial_file.txt",
            &format!("{vol_path}/initial_file.txt"),
        )],
    );

    let mounted_list = Arc::new(Mutex::new(vec![crate::volumes::MountedFsInfo {
        mount_point: vol_path.clone(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/ExtDisk".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 1_000_000,
        volume_name: "ExtDisk".to_string(),
    }]));
    let mount_reader = Arc::clone(&mounted_list);

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![vol_path.clone()];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg,
        Arc::new(move || mount_reader.lock().unwrap().clone()),
    );
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler.clone());

    // Wait for background scan to settle Online.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let st = core.get_volume_statuses();
        if st.len() == 1 && st[0].state == FfiVolumeState::Online {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let online_statuses = core.get_volume_statuses();
    assert_eq!(online_statuses.len(), 1);
    assert_eq!(online_statuses[0].state, FfiVolumeState::Online);
    assert_eq!(online_statuses[0].active_path.as_deref(), Some(vol_path.as_str()));

    // Add a new file and trigger rescan_volume -> new file becomes searchable.
    std::fs::write(vol_root.path().join("rescanned_asset.txt"), "new").unwrap();
    let before_rescan_events = handler
        .volume_status_changes
        .load(std::sync::atomic::Ordering::SeqCst);
    assert!(core.rescan_volume(vol_path.clone()).unwrap());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let st = core.get_volume_statuses();
        if st[0].state == FfiVolumeState::Online && st[0].entry_count >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        handler
            .volume_status_changes
            .load(std::sync::atomic::Ordering::SeqCst)
            > before_rescan_events
    );
    let hit = core.search(
        "rescanned_asset".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
    );
    assert_eq!(hit.results.len(), 1);
    assert!(!hit.results[0].is_offline);

    // Simulate willUnmount -> immediately goes Offline while keeping cached results searchable.
    mounted_list.lock().unwrap().clear();
    core.notify_volume_will_unmount(vol_path.clone());
    let offline_statuses = core.get_volume_statuses();
    assert_eq!(offline_statuses[0].state, FfiVolumeState::Offline);
    assert_eq!(offline_statuses[0].active_path, None);
    let offline_hit = core.search(
        "rescanned_asset".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
    );
    assert_eq!(offline_hit.results.len(), 1);
    assert!(offline_hit.results[0].is_offline);

    // Simulate didUnmount and remount -> transitions back online.
    core.notify_volume_did_unmount(vol_path.clone());
    *mounted_list.lock().unwrap() = vec![crate::volumes::MountedFsInfo {
        mount_point: vol_path.clone(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/ExtDisk".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 1_000_000,
        volume_name: "ExtDisk".to_string(),
    }];
    core.notify_volume_mounted(vol_path.clone());
    assert_ne!(core.get_volume_statuses()[0].state, FfiVolumeState::Offline);

    // Clear volume cache -> removes slot, deletes .cache, and updates manifest.
    let cache_file = volumes_dir.join(format!("{}.cache", seeded.volume_id));
    assert!(cache_file.exists());
    assert!(core.clear_volume_cache(seeded.volume_id.clone()).unwrap());
    assert!(core.get_volume_statuses().is_empty());
    assert!(!cache_file.exists());
    assert!(!core.clear_volume_cache(seeded.volume_id).unwrap());
}

#[test]
fn update_config_from_json_forwards_changes_to_volume_coordinator() {
    let cache_dir = tempfile::tempdir().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");

    let keep_rec = seed_volume_cache(
        &volumes_dir,
        "/Volumes/KeepVol",
        "/Volumes/KeepVol",
        Some("/Volumes/KeepVol"),
        "KeepVol",
        VolumeKind::Network,
        vec![make_entry("keep.txt", "/Volumes/KeepVol/keep.txt")],
    );
    let drop_rec = seed_volume_cache(
        &volumes_dir,
        "/Volumes/DropVol",
        "/Volumes/DropVol",
        Some("/Volumes/DropVol"),
        "DropVol",
        VolumeKind::Network,
        vec![make_entry("drop.txt", "/Volumes/DropVol/drop.txt")],
    );

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        "/Volumes/KeepVol".to_string(),
        "/Volumes/DropVol".to_string(),
    ];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(cache_dir.path().to_path_buf(), cfg, Arc::new(Vec::new));
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler);
    assert_eq!(core.get_volume_statuses().len(), 2);

    // Replace index_paths to drop DropVol and add AddedVol, plus append an exclude rule.
    let patch = r#"{
        "index": {
            "index_paths": ["/Volumes/KeepVol", "/Volumes/AddedVol"],
            "exclude": ["node_modules", "secret_folder"]
        }
    }"#;
    assert!(core.update_config_from_json(patch.to_string()));

    let statuses = core.get_volume_statuses();
    let paths: Vec<&str> = statuses
        .iter()
        .map(|s| s.configured_path.as_str())
        .collect();
    assert!(paths.contains(&"/Volumes/KeepVol"));
    assert!(paths.contains(&"/Volumes/AddedVol"));
    assert!(!paths.contains(&"/Volumes/DropVol"));

    assert!(!volumes_dir
        .join(format!("{}.cache", drop_rec.volume_id))
        .exists());
    let manifest = VolumeManifest::load_from_dir(&volumes_dir);
    let keep_manifest = manifest
        .find_by_path("/Volumes/KeepVol")
        .expect("KeepVol must remain in manifest");
    assert_eq!(keep_manifest.volume_id, keep_rec.volume_id);
    assert_eq!(
        keep_manifest.pending_confirm_reason,
        Some(VolumeConfirmReason::FilterWidened),
        "removing default exclusions while offline must mark KeepVol FilterWidened"
    );
}

#[test]
fn rebuild_index_rescans_primary_and_preserves_offline_volume_cache() {
    let cache_dir = tempfile::tempdir().unwrap();
    let primary_dir = tempfile::tempdir().unwrap();
    let primary_root = primary_dir.path().join("workspace");
    std::fs::create_dir_all(&primary_root).unwrap();
    std::fs::write(primary_root.join("alpha.txt"), "a").unwrap();

    let volumes_dir = cache_dir.path().join("volumes");
    let rec = seed_volume_cache(
        &volumes_dir,
        "/Volumes/OfflineVault",
        "/Volumes/OfflineVault",
        Some("/Volumes/OfflineVault"),
        "OfflineVault",
        VolumeKind::Network,
        vec![make_entry("vault_item.txt", "/Volumes/OfflineVault/vault_item.txt")],
    );

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        primary_root.to_string_lossy().to_string(),
        "/Volumes/OfflineVault".to_string(),
    ];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(cache_dir.path().to_path_buf(), cfg, Arc::new(Vec::new));
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler.clone());
    assert_eq!(core.get_stats().total_count, 3); // workspace + alpha.txt + vault_item.txt
    assert!(!core.is_scanning());

    std::fs::write(primary_root.join("beta.txt"), "b").unwrap();
    assert!(core.rebuild_index(handler.clone()));
    assert_eq!(core.get_stats().total_count, 4);
    assert!(!core.is_scanning());

    let hit_beta = core.search(
        "beta.txt".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
    );
    assert_eq!(hit_beta.results.len(), 1);
    assert!(!hit_beta.results[0].is_offline);

    let hit_vault = core.search(
        "vault_item.txt".to_string(),
        FfiSearchMode::Substring,
        FfiCaseSensitivity::Auto,
    );
    assert_eq!(hit_vault.results.len(), 1);
    assert!(hit_vault.results[0].is_offline);

    core.persist_index();
    assert!(volumes_dir.join(format!("{}.cache", rec.volume_id)).exists());
    assert!(cache_dir.path().join("index.cache").exists());
}

#[test]
fn dropping_core_releases_volume_coordinator_without_cycle() {
    let cache_dir = tempfile::tempdir().unwrap();
    let primary_dir = tempfile::tempdir().unwrap();
    let primary_root = primary_dir.path().join("workspace");
    std::fs::create_dir_all(&primary_root).unwrap();
    std::fs::write(primary_root.join("note.txt"), "hello").unwrap();

    let volumes_dir = cache_dir.path().join("volumes");
    seed_volume_cache(
        &volumes_dir,
        "/Volumes/OfflineShare",
        "/Volumes/OfflineShare",
        Some("/Volumes/OfflineShare"),
        "OfflineShare",
        VolumeKind::Network,
        vec![make_entry("doc.txt", "/Volumes/OfflineShare/doc.txt")],
    );

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        primary_root.to_string_lossy().to_string(),
        "/Volumes/OfflineShare".to_string(),
    ];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(cache_dir.path().to_path_buf(), cfg, Arc::new(Vec::new));
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler.clone());
    core.start_watcher(handler);

    let weak_volumes = Arc::downgrade(&core.volumes);
    assert!(
        weak_volumes.upgrade().is_some(),
        "VolumeCoordinator must be alive while LokiiCore owns it"
    );

    drop(core);
    assert!(
        weak_volumes.upgrade().is_none(),
        "Dropping LokiiCore must release VolumeCoordinator with no Arc cycle"
    );
}

#[test]
fn progress_poller_and_cold_start_emit_scanning_progress() {
    let cache_dir = tempfile::tempdir().unwrap();
    let primary_dir = tempfile::tempdir().unwrap();
    let primary_root = primary_dir.path().join("workspace");
    std::fs::create_dir_all(&primary_root).unwrap();
    for i in 0..10 {
        std::fs::write(primary_root.join(format!("item_{i}.txt")), "x").unwrap();
    }

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![primary_root.to_string_lossy().to_string()];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(cache_dir.path().to_path_buf(), cfg, Arc::new(Vec::new));
    let handler = Arc::new(RecordingHandler::default());
    let mode = core.initialize(handler.clone());
    assert!(matches!(
        mode,
        FfiStartupMode::ColdStart { scanned_count: 11 }
    ));

    let events = handler.events.lock().unwrap();
    assert!(
        events.iter().any(|e| e.starts_with("scanning:")),
        "Cold start must emit scanning progress events, got: {:?}",
        *events
    );
    assert!(
        events.iter().any(|e| e == "scanned:11"),
        "Cold start must emit final scanned count, got: {:?}",
        *events
    );

    // Verify ProgressPoller observes live atomic increments while active.
    let poll_handler = Arc::new(RecordingHandler::default());
    let live_progress = Arc::new(AtomicUsize::new(7));
    let poller = ProgressPoller::start(
        "scanning",
        Arc::clone(&live_progress),
        poll_handler.clone(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if poll_handler
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "scanning:42")
        {
            break;
        }
        live_progress.store(42, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    drop(poller);
    assert!(poll_handler
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e == "scanning:42"));
}

#[cfg(unix)]
#[test]
fn ensure_path_accessible_guards_non_ascii_traversal_and_symlinks() {
    use std::os::unix::fs::symlink;

    let cache_dir = tempfile::tempdir().unwrap();
    let local_dir = tempfile::tempdir().unwrap();
    let local_workspace = local_dir.path().join("local_ws");
    std::fs::create_dir_all(&local_workspace).unwrap();
    let local_file = local_workspace.join("local.txt");
    std::fs::write(&local_file, "ok").unwrap();

    let volumes_dir = cache_dir.path().join("volumes");
    seed_volume_cache(
        &volumes_dir,
        "/Volumes/OfflineNAS/Projects",
        "/Volumes/OfflineNAS/Projects",
        Some("/Volumes/OfflineNAS"),
        "OfflineNAS/Projects",
        VolumeKind::Network,
        vec![make_entry(
            "spec.md",
            "/Volumes/OfflineNAS/Projects/spec.md",
        )],
    );

    let online_vol_root = tempfile::tempdir().unwrap();
    let _ = online_vol_root; // Only mocked as mounted non-ASCII share path
    let mounted_list = vec![crate::volumes::MountedFsInfo {
        mount_point: "/Volumes/共享盘".to_string(),
        fstype: "smbfs".to_string(),
        from_name: "//nas.local/共享盘".to_string(),
        is_local: false,
        uuid: None,
        total_bytes: 1_000_000,
        volume_name: "共享盘".to_string(),
    }];

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        local_workspace.to_string_lossy().to_string(),
        "/Volumes/OfflineNAS/Projects".to_string(),
    ];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg,
        Arc::new(move || mounted_list.clone()),
    );
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler);

    // Non-ASCII mounted volume passes; sibling prefix boundary fails.
    assert!(core
        .ensure_path_accessible("/Volumes/共享盘/项目/报告.pdf")
        .is_ok());
    assert!(matches!(
        core.ensure_path_accessible("/Volumes/共享盘2/报告.pdf"),
        Err(FfiError::IoError { .. })
    ));

    // Lexical `..` traversal into offline or unmounted volumes is rejected.
    assert!(matches!(
        core.ensure_path_accessible("/Volumes/共享盘/../OfflineNAS/Projects/spec.md"),
        Err(FfiError::IoError { .. })
    ));
    assert!(matches!(
        core.ensure_path_accessible("/Users/me/../../Volumes/OfflineNAS/Projects/spec.md"),
        Err(FfiError::IoError { .. })
    ));

    // Local symlink targeting offline volume (even non-existent subpath) is rejected.
    let offline_link = local_workspace.join("shortcut_offline");
    symlink("/Volumes/OfflineNAS/Projects", &offline_link).unwrap();
    let via_symlink = offline_link.join("missing_nested/spec.md");
    assert!(matches!(
        core.open_file(via_symlink.to_string_lossy().to_string()),
        Err(FfiError::IoError { .. })
    ));

    // Local symlink targeting online mounted non-ASCII volume passes.
    let online_link = local_workspace.join("shortcut_online");
    symlink("/Volumes/共享盘/项目", &online_link).unwrap();
    assert!(core
        .ensure_path_accessible(&online_link.join("报告.pdf").to_string_lossy())
        .is_ok());

    // Local symlink to ordinary local file passes.
    let local_link = local_workspace.join("shortcut_local.txt");
    symlink(&local_file, &local_link).unwrap();
    assert!(core
        .ensure_path_accessible(&local_link.to_string_lossy())
        .is_ok());

    // Cyclic symlink returns Err cleanly without hanging.
    let loop_a = local_workspace.join("loop_a");
    let loop_b = local_workspace.join("loop_b");
    symlink(&loop_b, &loop_a).unwrap();
    symlink(&loop_a, &loop_b).unwrap();
    assert!(matches!(
        core.ensure_path_accessible(&loop_a.join("file.txt").to_string_lossy()),
        Err(FfiError::IoError { .. })
    ));

    // Boot volume symlink `/Volumes/Macintosh HD -> /` passes for local paths and still
    // catches local symlinks pointing back to offline volumes.
    let statuses = core.volumes.statuses();
    let mounts = core.volumes.mounted_volumes();
    let boot_reader = |entry: &Path| {
        if entry == Path::new("/Volumes/Macintosh HD") {
            Some(PathBuf::from("/"))
        } else {
            None
        }
    };
    let via_boot_local = format!("/Volumes/Macintosh HD{}", local_file.to_string_lossy());
    assert!(ensure_path_accessible_with(
        &via_boot_local,
        &statuses,
        &mounts,
        &boot_reader
    )
    .is_ok());
    let via_boot_to_offline = format!(
        "/Volumes/Macintosh HD{}/spec.md",
        offline_link.to_string_lossy()
    );
    assert!(matches!(
        ensure_path_accessible_with(
            &via_boot_to_offline,
            &statuses,
            &mounts,
            &boot_reader
        ),
        Err(_)
    ));
}

#[test]
fn is_scanning_reports_true_while_volume_is_syncing() {
    let cache_dir = tempfile::tempdir().unwrap();
    let vol_root = tempfile::tempdir().unwrap();
    let vol_path = vol_root.path().to_string_lossy().to_string();
    std::fs::write(vol_root.path().join("asset.txt"), "data").unwrap();

    // Gate inside mount_lister lets the test hold a background rescan worker deterministically
    // without blocking foreground `rescan_volume` calls on the test thread.
    let main_thread = std::thread::current().id();
    let gate = Arc::new((Mutex::new((false, false)), std::sync::Condvar::new()));
    let gate_reader = Arc::clone(&gate);
    let vol_path_clone = vol_path.clone();

    let mount_lister: Arc<dyn Fn() -> Vec<crate::volumes::MountedFsInfo> + Send + Sync> =
        Arc::new(move || {
            if std::thread::current().id() != main_thread {
                let (lock, cvar) = &*gate_reader;
                let mut state = lock.lock().unwrap();
                if state.0 {
                    state.1 = true;
                    cvar.notify_all();
                    while state.0 {
                        state = cvar.wait(state).unwrap();
                    }
                }
            }
            vec![crate::volumes::MountedFsInfo {
                mount_point: vol_path_clone.clone(),
                fstype: "smbfs".to_string(),
                from_name: "//nas.local/HoldVol".to_string(),
                is_local: false,
                uuid: None,
                total_bytes: 1_000_000,
                volume_name: "HoldVol".to_string(),
            }]
        });

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![vol_path.clone()];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(cache_dir.path().to_path_buf(), cfg, mount_lister);
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler);
    assert_eq!(core.confirm_all_pending_volume_scans(), 1);

    // Wait for initial online scan to finish before arming gate.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !core.is_scanning()
            && core
                .get_volume_statuses()
                .first()
                .is_some_and(|s| s.state == FfiVolumeState::Online)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(!core.is_scanning());

    // Arm gate, trigger rescan_volume, wait for worker to pause inside Syncing scan.
    {
        let (lock, _cvar) = &*gate;
        let mut state = lock.lock().unwrap();
        state.0 = true;
        state.1 = false;
    }
    assert!(core.rescan_volume(vol_path).unwrap());

    {
        let (lock, cvar) = &*gate;
        let mut state = lock.lock().unwrap();
        while !state.1 {
            state = cvar.wait(state).unwrap();
        }
    }

    let statuses = core.get_volume_statuses();
    assert_eq!(statuses[0].state, FfiVolumeState::Syncing);
    assert!(
        core.is_scanning(),
        "is_scanning must return true while any volume is in Syncing state"
    );

    // Release gate and confirm is_scanning returns false once scan completes.
    {
        let (lock, cvar) = &*gate;
        let mut state = lock.lock().unwrap();
        state.0 = false;
        cvar.notify_all();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !core.is_scanning() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(!core.is_scanning());
}

#[test]
fn startup_config_error_is_delivered_once_on_initialize() {
    let cache_dir = tempfile::tempdir().unwrap();
    let primary_dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![primary_dir.path().to_string_lossy().to_string()];
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(cache_dir.path().to_path_buf(), cfg, Arc::new(Vec::new));
    *core.startup_config_error.lock().unwrap() =
        Some("Config parse error (backed up to config.toml.bak)".to_string());

    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler.clone());
    let events = handler.events.lock().unwrap().clone();
    assert!(
        events
            .iter()
            .any(|e| e == "Config parse error (backed up to config.toml.bak)"),
        "startup config parse error must be forwarded via on_watcher_error, got: {events:?}"
    );

    // 二次初始化不应重复消费已上报的启动错误
    let handler2 = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler2.clone());
    let events2 = handler2.events.lock().unwrap().clone();
    assert!(
        !events2
            .iter()
            .any(|e| e.contains("config.toml.bak")),
        "startup config error must only be delivered once"
    );
}

#[test]
fn update_config_from_json_writes_atomically_and_rolls_back_on_failure() {
    let cache_dir = tempfile::tempdir().unwrap();
    let cfg = AppConfig::default();
    let core = LokiiCore::for_test(cache_dir.path().to_path_buf(), cfg.clone(), Arc::new(Vec::new));

    assert!(core.update_config_from_json(r#"{"index":{"max_results":250}}"#.to_string()));
    assert_eq!(core.config_store.read().index.max_results, 250);
    let parsed =
        AppConfig::from_toml(&std::fs::read_to_string(cache_dir.path().join("config.toml")).unwrap())
            .unwrap();
    assert_eq!(parsed.index.max_results, 250);

    // Replace config.toml with a directory so atomic rename fails, verifying no
    // concurrent reader ever observes the uncommitted patch value.
    let config_path = cache_dir.path().join("config.toml");
    std::fs::remove_file(&config_path).unwrap();
    std::fs::create_dir(&config_path).unwrap();

    let core = Arc::new(core);
    let stop_reader = Arc::new(AtomicBool::new(false));
    let saw_dirty = Arc::new(AtomicBool::new(false));
    let core_reader = Arc::clone(&core);
    let stop_flag = Arc::clone(&stop_reader);
    let dirty_flag = Arc::clone(&saw_dirty);
    let reader_handle = std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            if core_reader.config_store.read().index.max_results == 777 {
                dirty_flag.store(true, Ordering::SeqCst);
            }
        }
    });
    for _ in 0..20 {
        assert!(!core.update_config_from_json(r#"{"index":{"max_results":777}}"#.to_string()));
    }
    stop_reader.store(true, Ordering::Relaxed);
    reader_handle.join().unwrap();
    assert!(
        !saw_dirty.load(Ordering::SeqCst),
        "concurrent ConfigStore reader must never observe uncommitted config on write failure"
    );
    assert_eq!(core.config_store.read().index.max_results, 250);
    let leftovers: Vec<_> = std::fs::read_dir(cache_dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files after failure: {leftovers:?}");
}

#[test]
fn concurrent_update_config_from_json_serializes_without_lost_updates() {
    let cache_dir = tempfile::tempdir().unwrap();
    let core = Arc::new(LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        AppConfig::default(),
        Arc::new(Vec::new),
    ));

    let patches = [
        r#"{"general":{"language":"en"}}"#,
        r#"{"general":{"show_in_dock":false}}"#,
        r#"{"window":{"remember_position":true}}"#,
        r#"{"index":{"max_results":321}}"#,
    ];

    std::thread::scope(|scope| {
        for patch in patches {
            let c = Arc::clone(&core);
            scope.spawn(move || {
                assert!(c.update_config_from_json(patch.to_string()));
            });
        }
    });

    let in_mem = core.config_store.read().clone();
    let on_disk = AppConfig::from_toml(
        &std::fs::read_to_string(cache_dir.path().join("config.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(in_mem, on_disk);
    assert_eq!(in_mem.general.language, "en");
    assert_eq!(in_mem.general.dock_icon_mode, config::DockIconMode::Never);
    assert!(in_mem.window.remember_position);
    assert_eq!(in_mem.index.max_results, 321);
}

#[test]
fn preview_primary_scope_action_classifies_all_four_actions() {
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let root_a = ws.path().canonicalize().unwrap().join("root_a");
    let root_b = ws.path().canonicalize().unwrap().join("root_b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    let a_str = root_a.to_string_lossy().to_string();
    let b_str = root_b.to_string_lossy().to_string();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![a_str.clone()];
    cfg.index.index_apps = false;
    cfg.index.include_hidden = false;
    cfg.index.exclude_paths = vec![];

    let mounts = vec![crate::volumes::MountedFsInfo {
        mount_point: "/".to_string(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk3s1s1".to_string(),
        is_local: true,
        uuid: Some("SYS-UUID".to_string()),
        total_bytes: 1_000_000,
        volume_name: "Macintosh HD".to_string(),
    }];
    let core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg,
        Arc::new(move || mounts.clone()),
    );

    // 1. NoOp
    assert_eq!(
        core.preview_primary_scope_action(r#"{"general":{"language":"en"}}"#.to_string())
            .unwrap(),
        FfiPrimaryScopeAction::NoOp
    );
    // 2. PruneOnly (add exclude_path)
    let exclude_patch = serde_json::json!({
        "index": { "exclude_paths": [format!("{a_str}/skip")] }
    })
    .to_string();
    assert_eq!(
        core.preview_primary_scope_action(exclude_patch).unwrap(),
        FfiPrimaryScopeAction::PruneOnly
    );
    // 3. IncrementalUpdate (add existing local root_b)
    let add_root_patch = serde_json::json!({
        "index": { "index_paths": [a_str, b_str] }
    })
    .to_string();
    assert_eq!(
        core.preview_primary_scope_action(add_root_patch).unwrap(),
        FfiPrimaryScopeAction::IncrementalUpdate
    );
    // 4. FullRebuild (widen include_hidden false -> true)
    assert_eq!(
        core.preview_primary_scope_action(r#"{"index":{"include_hidden":true}}"#.to_string())
            .unwrap(),
        FfiPrimaryScopeAction::FullRebuild
    );
}

#[test]
fn widening_save_triggers_single_watcher_reconcile_and_narrowing_pre_prunes_without_blocking() {
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let sub_excl = root.join("excluded_dir");
    let sub_keep = sub_excl.join("penetrating");
    std::fs::create_dir_all(&sub_keep).unwrap();
    std::fs::write(root.join("visible.txt"), "ok").unwrap();
    std::fs::write(root.join(".hidden_item.txt"), "h").unwrap();
    std::fs::write(sub_excl.join("drop_me.txt"), "d").unwrap();
    std::fs::write(sub_keep.join("stay_me.txt"), "k").unwrap();

    let root_str = root.to_string_lossy().to_string();
    let excl_str = sub_excl.to_string_lossy().to_string();
    let keep_str = sub_keep.to_string_lossy().to_string();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![root_str.clone(), keep_str.clone()];
    cfg.index.index_apps = false;
    cfg.index.include_hidden = false;
    cfg.index.exclude_paths = vec![];

    let mounts = vec![crate::volumes::MountedFsInfo {
        mount_point: "/".to_string(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk3s1s1".to_string(),
        is_local: true,
        uuid: Some("SYS-UUID".to_string()),
        total_bytes: 1_000_000,
        volume_name: "Macintosh HD".to_string(),
    }];
    let core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg,
        Arc::new(move || mounts.clone()),
    );

    // Before start_watcher: update_config_from_json must return immediately without blocking
    let t0 = std::time::Instant::now();
    assert!(core.update_config_from_json(r#"{"index":{"max_results":120}}"#.to_string()));
    assert!(t0.elapsed() < std::time::Duration::from_secs(1));

    let init_handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(init_handler);
    let watcher_handler = Arc::new(RecordingHandler::default());
    core.start_watcher(watcher_handler.clone());

    // Narrowing exclude: watcher wakes immediately off-thread and evicts drop_me.txt while preserving penetrating stay_me.txt
    let narrow_patch = serde_json::json!({
        "index": { "exclude_paths": [excl_str] }
    })
    .to_string();
    assert!(core.update_config_from_json(narrow_patch));
    let prune_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < prune_deadline {
        if core
            .search("drop_me.txt".to_string(), FfiSearchMode::Substring, FfiCaseSensitivity::Auto)
            .results
            .is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(
        core.search("drop_me.txt".to_string(), FfiSearchMode::Substring, FfiCaseSensitivity::Auto)
            .results
            .is_empty(),
        "watcher refresh must evict newly excluded entries promptly"
    );
    assert_eq!(
        core.search("stay_me.txt".to_string(), FfiSearchMode::Substring, FfiCaseSensitivity::Auto)
            .results
            .len(),
        1,
        "prune must preserve penetrating child root behind excluded ancestor"
    );

    // Widening save: watcher executes a single reconcile_all emitting ready event and indexing .hidden_item.txt
    watcher_handler.events.lock().unwrap().clear();
    assert!(core.update_config_from_json(r#"{"index":{"include_hidden":true}}"#.to_string()));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let mut ready_count = 0usize;
    while std::time::Instant::now() < deadline {
        let events = watcher_handler.events.lock().unwrap().clone();
        ready_count = events.iter().filter(|e| e.starts_with("ready:")).count();
        if ready_count >= 1
            && !core
                .search(".hidden_item.txt".to_string(), FfiSearchMode::Substring, FfiCaseSensitivity::Auto)
                .results
                .is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    assert_eq!(ready_count, 1, "widening save must trigger exactly one watcher rebuild");
    assert_eq!(
        core.search(".hidden_item.txt".to_string(), FfiSearchMode::Substring, FfiCaseSensitivity::Auto)
            .results
            .len(),
        1
    );
}

#[test]
fn rebuild_primary_index_leaves_external_volumes_untouched_and_needs_confirmation_allows_access()
{
    let cache_dir = tempfile::tempdir().unwrap();
    let volumes_dir = cache_dir.path().join("volumes");
    let primary_dir = tempfile::tempdir().unwrap();
    let primary_root = primary_dir.path().canonicalize().unwrap();
    std::fs::write(primary_root.join("local.txt"), "ok").unwrap();

    let ext_dir = tempfile::tempdir().unwrap();
    let ext_root = ext_dir.path().canonicalize().unwrap();
    let ext_str = ext_root.to_string_lossy().to_string();
    std::fs::write(ext_root.join("ext_new_unindexed.txt"), "ext").unwrap();

    let rec = seed_volume_cache(
        &volumes_dir,
        &ext_str,
        &ext_str,
        Some(&ext_str),
        "ExtKeep",
        VolumeKind::Network,
        vec![make_entry("ext_cached.txt", &format!("{ext_str}/ext_cached.txt"))],
    );
    let mounts = vec![
        crate::volumes::MountedFsInfo {
            mount_point: "/".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk3s1s1".to_string(),
            is_local: true,
            uuid: Some("SYS-UUID".to_string()),
            total_bytes: 1_000_000,
            volume_name: "Macintosh HD".to_string(),
        },
        crate::volumes::MountedFsInfo {
            mount_point: ext_str.clone(),
            fstype: "smbfs".to_string(),
            from_name: "//nas.local/ExtKeep".to_string(),
            is_local: false,
            uuid: None,
            total_bytes: 1_000_000,
            volume_name: "ExtKeep".to_string(),
        },
    ];

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![primary_root.to_string_lossy().to_string(), ext_str.clone()];
    cfg.index.index_apps = false;
    cfg.index.exclude_paths = vec![];

    let core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg,
        Arc::new(move || mounts.clone()),
    );
    let handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(handler.clone());
    assert_eq!(core.get_volume_statuses()[0].state, FfiVolumeState::Online);
    assert_eq!(core.volumes.scans_dispatched(), 0);

    // rebuild_primary_index MUST NOT rescan the online external volume
    assert!(core.rebuild_primary_index(handler));
    assert_eq!(core.volumes.scans_dispatched(), 0);
    assert_eq!(core.get_volume_statuses()[0].state, FfiVolumeState::Online);
    assert!(core
        .search("ext_new_unindexed.txt".to_string(), FfiSearchMode::Substring, FfiCaseSensitivity::Auto)
        .results
        .is_empty());

    // NeedsConfirmation must be treated as accessible by check_volume_guard_with
    let status_nc = VolumeStatusInfo {
        volume_id: rec.volume_id,
        configured_path: "/Volumes/PendingDisk".to_string(),
        active_path: Some("/Volumes/PendingDisk".to_string()),
        display_name: "PendingDisk".to_string(),
        kind: VolumeKind::LocalExternal,
        state: VolumeState::NeedsConfirmation,
        entry_count: 10,
        last_sync_at: Some(1_700_000_000),
        is_remounted: false,
        has_cache: true,
        confirm_reason: Some(VolumeConfirmReason::FilterWidened),
        scanned_count: 0,
        supports_persistent_journal: true,
        update_mode: crate::volume_manager::VolumeUpdateMode::Live,
    };
    assert!(matches!(
        check_volume_guard_with(
            Path::new("/Volumes/PendingDisk/report.pdf"),
            &[status_nc],
            &[],
            &|_| None,
        ),
        VolumeGuard::Allow
    ));
}

#[test]
fn rapid_aba_config_update_never_loses_primary_entries() {
    let cache_dir = tempfile::TempDir::new().unwrap();
    let data_dir = tempfile::TempDir::new().unwrap();
    let root_a = data_dir.path().join("A");
    let root_b = data_dir.path().join("B");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    let root_a = root_a.canonicalize().unwrap();
    let root_b = root_b.canonicalize().unwrap();
    std::fs::write(root_a.join("aba_keep_a.txt"), "a").unwrap();
    std::fs::write(root_b.join("aba_keep_b.txt"), "b").unwrap();
    let a_str = root_a.to_string_lossy().to_string();
    let b_str = root_b.to_string_lossy().to_string();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![a_str.clone(), b_str.clone()];
    cfg.index.index_apps = false;
    cfg.index.exclude_paths = vec![];
    cfg.index.exclude = vec![];
    cfg.index.include_hidden = true;

    let mounts = vec![crate::volumes::MountedFsInfo {
        mount_point: "/".to_string(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk3s1s1".to_string(),
        is_local: true,
        uuid: Some("SYS-UUID".to_string()),
        total_bytes: 1_000_000,
        volume_name: "Macintosh HD".to_string(),
    }];
    let core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        cfg,
        Arc::new(move || mounts.clone()),
    );
    let init_handler = Arc::new(RecordingHandler::default());
    let _ = core.initialize(init_handler);
    let watcher_handler = Arc::new(RecordingHandler::default());
    core.start_watcher(watcher_handler);

    // Rapid ABA: [A, B] -> [A] -> [A, B] with zero delay between saves
    let only_a = serde_json::json!({ "index": { "index_paths": [&a_str] } }).to_string();
    let both_ab =
        serde_json::json!({ "index": { "index_paths": [&a_str, &b_str] } }).to_string();
    assert!(core.update_config_from_json(only_a));
    assert!(core.update_config_from_json(both_ab));

    // Wait for watcher to converge and become persist-safe
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let safe = core
            .watcher
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|w| w.is_persist_safe());
        let has_b = !core
            .search(
                "aba_keep_b.txt".to_string(),
                FfiSearchMode::Substring,
                FfiCaseSensitivity::Auto,
            )
            .results
            .is_empty();
        if safe && has_b {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    assert_eq!(
        core.search(
            "aba_keep_a.txt".to_string(),
            FfiSearchMode::Substring,
            FfiCaseSensitivity::Auto,
        )
        .results
        .len(),
        1
    );
    assert_eq!(
        core.search(
            "aba_keep_b.txt".to_string(),
            FfiSearchMode::Substring,
            FfiCaseSensitivity::Auto,
        )
        .results
        .len(),
        1,
        "rapid [A,B]->[A]->[A,B] save must never permanently lose B"
    );
}

#[test]
fn diagnose_path_evaluates_draft_and_piercing() {
    let cache_dir = tempfile::TempDir::new().unwrap();
    let core = LokiiCore::for_test(
        cache_dir.path().to_path_buf(),
        AppConfig::default(),
        Arc::new(Vec::new),
    );

    let cloud_file = "~/Library/CloudStorage/SynologyDrive-Office/Specs/plan.pdf".to_string();
    let default_diag = core
        .diagnose_path(cloud_file.clone(), "{}".to_string())
        .expect("diagnose_path with empty patch should succeed");
    assert_eq!(
        default_diag.status,
        FfiPathDiagnosisStatus::ExcludedByPathPrefix
    );
    assert_eq!(default_diag.matched_rule.as_deref(), Some("~/Library"));
    assert!(default_diag.is_preset_rule);
    assert_eq!(
        default_diag.suggested_index_path.as_deref(),
        Some("~/Library/CloudStorage/SynologyDrive-Office")
    );

    let draft_patch = serde_json::json!({
        "index": {
            "index_paths": ["~", "~/Library/CloudStorage/SynologyDrive-Office"]
        }
    })
    .to_string();
    let pierced_diag = core
        .diagnose_path(cloud_file, draft_patch)
        .expect("diagnose_path with draft piercing root should succeed");
    assert_eq!(pierced_diag.status, FfiPathDiagnosisStatus::Indexed);
    assert_eq!(
        pierced_diag.matched_root.as_deref(),
        Some("~/Library/CloudStorage/SynologyDrive-Office")
    );
    assert_eq!(
        pierced_diag.pierced_exclude_path.as_deref(),
        Some("~/Library")
    );
}

#[derive(Default)]
struct RecordingDuplicateCallback {
    state: Mutex<DuplicateCallbackState>,
    cv: std::sync::Condvar,
    pause_on_first_progress: AtomicBool,
    first_progress_hit: AtomicBool,
}

#[derive(Default)]
struct DuplicateCallbackState {
    progress: Vec<FfiDuplicateScanProgress>,
    completed: Vec<FfiDuplicateScanReport>,
    cancelled: Vec<u64>,
    errors: Vec<(u64, String)>,
}

impl RecordingDuplicateCallback {
    fn paused() -> Self {
        Self {
            pause_on_first_progress: AtomicBool::new(true),
            ..Self::default()
        }
    }

    fn wait_first_progress(&self, timeout: std::time::Duration) -> bool {
        let mut guard = self.state.lock().unwrap();
        let deadline = std::time::Instant::now() + timeout;
        while !self.first_progress_hit.load(Ordering::Acquire) {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (next, res) = self.cv.wait_timeout(guard, remaining).unwrap();
            guard = next;
            if res.timed_out() && !self.first_progress_hit.load(Ordering::Acquire) {
                return false;
            }
        }
        true
    }

    fn resume_paused_progress(&self) {
        let _guard = self.state.lock().unwrap();
        self.pause_on_first_progress.store(false, Ordering::Release);
        self.cv.notify_all();
    }

    fn wait_finished(&self, expected_terminal_count: usize, timeout: std::time::Duration) -> bool {
        let mut guard = self.state.lock().unwrap();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let terminal = guard.completed.len() + guard.cancelled.len() + guard.errors.len();
            if terminal >= expected_terminal_count {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (next, res) = self.cv.wait_timeout(guard, remaining).unwrap();
            guard = next;
            if res.timed_out() {
                let terminal = guard.completed.len() + guard.cancelled.len() + guard.errors.len();
                return terminal >= expected_terminal_count;
            }
        }
    }
}

impl DuplicateScanCallback for RecordingDuplicateCallback {
    fn on_progress(&self, progress: FfiDuplicateScanProgress) {
        let mut guard = self.state.lock().unwrap();
        guard.progress.push(progress);
        self.first_progress_hit.store(true, Ordering::Release);
        self.cv.notify_all();
        while self.pause_on_first_progress.load(Ordering::Acquire) {
            guard = self.cv.wait(guard).unwrap();
        }
    }

    fn on_completed(&self, report: FfiDuplicateScanReport) {
        let mut guard = self.state.lock().unwrap();
        guard.completed.push(report);
        self.cv.notify_all();
    }

    fn on_cancelled(&self, task_id: u64) {
        let mut guard = self.state.lock().unwrap();
        guard.cancelled.push(task_id);
        self.cv.notify_all();
    }

    fn on_error(&self, task_id: u64, message: String) {
        let mut guard = self.state.lock().unwrap();
        guard.errors.push((task_id, message));
        self.cv.notify_all();
    }
}

fn seed_duplicate_file(dir: &std::path::Path, name: &str, bytes: &[u8]) -> crate::indexer::FileEntry {
    let file_path = dir.join(name);
    std::fs::write(&file_path, bytes).unwrap();
    let canonical = file_path.canonicalize().unwrap();
    crate::indexer::FileEntry {
        name: name.to_string(),
        path: canonical.to_string_lossy().to_string(),
        is_dir: false,
        size: bytes.len() as u64,
        modified: 1_700_000_000,
        created_at: 1_700_000_000,
        extension: canonical
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_string(),
    }
}

#[test]
fn ffi_duplicate_scan_completes_and_reports_progress_and_groups() {
    let core = core();
    let data_dir = tempfile::tempdir().unwrap();
    let root = data_dir.path().canonicalize().unwrap();
    let payload = vec![0x5Au8; 210 * 1024];
    let entry_a = seed_duplicate_file(&root, "dup_a.bin", &payload);
    let entry_b = seed_duplicate_file(&root, "dup_b.bin", &payload);
    let unique = seed_duplicate_file(&root, "unique.bin", &[0x11u8; 4096]);
    core.store.replace(vec![entry_a.clone(), entry_b.clone(), unique]);

    let callback = Arc::new(RecordingDuplicateCallback::default());
    let task_id = core.start_duplicate_scan(
        FfiDuplicateScanRequest {
            include_primary: true,
            volume_ids: vec![],
            scope_path: Some(root.to_string_lossy().to_string()),
            min_size_bytes: 1,
            category: None,
            max_groups: 50,
        },
        callback.clone(),
    );
    assert!(task_id >= 1);
    assert!(
        callback.wait_finished(1, std::time::Duration::from_secs(5)),
        "duplicate scan should complete within timeout"
    );

    let state = callback.state.lock().unwrap();
    assert!(state.cancelled.is_empty());
    assert!(state.errors.is_empty());
    assert_eq!(state.completed.len(), 1);

    let report = &state.completed[0];
    assert_eq!(report.task_id, task_id);
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.stats.verified_groups, 1);
    assert_eq!(report.stats.total_reclaimable_bytes, payload.len() as u64);

    let group = &report.groups[0];
    assert!(!group.content_hash.is_empty());
    assert_eq!(group.file_size, payload.len() as u64);
    assert_eq!(group.reclaimable_bytes, payload.len() as u64);
    assert_eq!(group.items.len(), 2);
    let item_paths: Vec<&str> = group.items.iter().map(|i| i.path.as_str()).collect();
    assert!(item_paths.contains(&entry_a.path.as_str()));
    assert!(item_paths.contains(&entry_b.path.as_str()));
    assert!(group.items.iter().all(|i| i.volume_id.is_none() && i.volume_name.is_none()));

    assert!(!state.progress.is_empty());
    assert!(state.progress.iter().all(|p| p.task_id == task_id));
    assert!(state
        .progress
        .iter()
        .any(|p| p.phase == FfiDuplicateScanPhase::Collecting));
    assert!(state
        .progress
        .iter()
        .any(|p| p.phase == FfiDuplicateScanPhase::Sampling));
    assert!(state
        .progress
        .iter()
        .any(|p| p.phase == FfiDuplicateScanPhase::Hashing));

    // Invalid category surfaces via on_error with matching task_id.
    drop(state);
    let err_cb = Arc::new(RecordingDuplicateCallback::default());
    let err_task_id = core.start_duplicate_scan(
        FfiDuplicateScanRequest {
            include_primary: true,
            volume_ids: vec![],
            scope_path: Some(root.to_string_lossy().to_string()),
            min_size_bytes: 0,
            category: Some("folder".to_string()),
            max_groups: 50,
        },
        err_cb.clone(),
    );
    assert!(err_task_id > task_id);
    assert!(err_cb.wait_finished(1, std::time::Duration::from_secs(5)));
    let err_state = err_cb.state.lock().unwrap();
    assert_eq!(err_state.errors.len(), 1);
    assert_eq!(err_state.errors[0].0, err_task_id);
    assert!(!err_state.errors[0].1.is_empty());
}

#[test]
fn ffi_duplicate_scan_cancel_and_preemption_mark_previous_task_cancelled() {
    let data_dir = tempfile::tempdir().unwrap();
    let root = data_dir.path().canonicalize().unwrap();
    let payload = vec![0xA5u8; 4096];
    let entry_a = seed_duplicate_file(&root, "c1.bin", &payload);
    let entry_b = seed_duplicate_file(&root, "c2.bin", &payload);

    let make_req = || FfiDuplicateScanRequest {
        include_primary: true,
        volume_ids: vec![],
        scope_path: Some(root.to_string_lossy().to_string()),
        min_size_bytes: 1,
        category: None,
        max_groups: 50,
    };

    // 1. Preemption: starting a second scan cancels the first without clearing the second slot.
    {
        let core = core();
        core.store.replace(vec![entry_a.clone(), entry_b.clone()]);
        let cb1 = Arc::new(RecordingDuplicateCallback::paused());
        let task1 = core.start_duplicate_scan(make_req(), cb1.clone());
        assert!(cb1.wait_first_progress(std::time::Duration::from_secs(5)));

        let cb2 = Arc::new(RecordingDuplicateCallback::default());
        let task2 = core.start_duplicate_scan(make_req(), cb2.clone());
        assert!(task2 > task1);

        cb1.resume_paused_progress();
        assert!(cb1.wait_finished(1, std::time::Duration::from_secs(5)));
        assert!(cb2.wait_finished(1, std::time::Duration::from_secs(5)));

        let s1 = cb1.state.lock().unwrap();
        assert_eq!(s1.cancelled, vec![task1]);
        assert!(s1.completed.is_empty());

        let s2 = cb2.state.lock().unwrap();
        assert_eq!(s2.completed.len(), 1);
        assert_eq!(s2.completed[0].task_id, task2);
        assert!(s2.cancelled.is_empty());
    }

    // 2. Mismatched task_id does not cancel; task_id == 0 cancels active scan.
    {
        let core = core();
        core.store.replace(vec![entry_a.clone(), entry_b.clone()]);
        let cb = Arc::new(RecordingDuplicateCallback::paused());
        let task_id = core.start_duplicate_scan(make_req(), cb.clone());
        assert!(cb.wait_first_progress(std::time::Duration::from_secs(5)));

        let active_cancel = {
            let slot = core.active_duplicate_scan.lock().unwrap();
            let (active_id, cancel) = slot.as_ref().expect("active duplicate scan slot should be occupied");
            assert_eq!(*active_id, task_id);
            Arc::clone(cancel)
        };

        core.cancel_duplicate_scan(task_id + 999);
        assert!(
            !active_cancel.load(Ordering::Acquire),
            "mismatched task_id must not set the active task's cancel flag"
        );
        assert_eq!(
            core.active_duplicate_scan
                .lock()
                .unwrap()
                .as_ref()
                .map(|(id, _)| *id),
            Some(task_id),
            "mismatched cancel must leave the active scan slot intact"
        );

        core.cancel_duplicate_scan(0);
        assert!(
            active_cancel.load(Ordering::Acquire),
            "task_id == 0 must set the active task's cancel flag"
        );
        cb.resume_paused_progress();
        assert!(cb.wait_finished(1, std::time::Duration::from_secs(5)));

        let s = cb.state.lock().unwrap();
        assert_eq!(s.cancelled, vec![task_id]);
        assert!(s.completed.is_empty());
    }

    // 3. Explicit task_id cancels active scan.
    {
        let core = core();
        core.store.replace(vec![entry_a.clone(), entry_b.clone()]);
        let cb = Arc::new(RecordingDuplicateCallback::paused());
        let task_id = core.start_duplicate_scan(make_req(), cb.clone());
        assert!(cb.wait_first_progress(std::time::Duration::from_secs(5)));

        core.cancel_duplicate_scan(task_id);
        cb.resume_paused_progress();
        assert!(cb.wait_finished(1, std::time::Duration::from_secs(5)));

        let s = cb.state.lock().unwrap();
        assert_eq!(s.cancelled, vec![task_id]);
        assert!(s.completed.is_empty());
    }

    // 4. Dropping LokiiCore cancels any active duplicate scan.
    {
        let core = core();
        core.store.replace(vec![entry_a, entry_b]);
        let cb = Arc::new(RecordingDuplicateCallback::paused());
        let task_id = core.start_duplicate_scan(make_req(), cb.clone());
        assert!(cb.wait_first_progress(std::time::Duration::from_secs(5)));

        drop(core);
        cb.resume_paused_progress();
        assert!(cb.wait_finished(1, std::time::Duration::from_secs(5)));

        let s = cb.state.lock().unwrap();
        assert_eq!(s.cancelled, vec![task_id]);
        assert!(s.completed.is_empty());
    }
}
