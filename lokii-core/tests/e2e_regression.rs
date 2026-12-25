//! 全场景端到端回归测试套件：串联扫描、v7 落盘、冷重启 mmap、声明式查询矩阵、实时 FSEvents 与 CLI 检索。

use lokii_core::config::{AppConfig, ConfigStore};
use lokii_core::indexer::IndexStore;
use lokii_core::metrics::WatcherMetrics;
use lokii_core::query_server;
use lokii_core::search::filter::sanitize_diagnostic_input;
use lokii_core::search::{
    search_store, CaseSensitivity, SearchMode, SearchRequest, SearchSort,
};
use lokii_core::startup::{self, StartupMode};
use lokii_core::watcher::{self, Resume, WatcherOptions};
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct QueryCase {
    label: &'static str,
    query: &'static str,
    mode: SearchMode,
    case_sensitivity: CaseSensitivity,
    sort: SearchSort,
    match_path: bool,
    must_contain: &'static [&'static str],
    must_not_contain: &'static [&'static str],
}

fn names_for(store: &IndexStore, case: &QueryCase) -> Vec<String> {
    let outcome = search_store(
        store,
        &SearchRequest {
            query: case.query,
            mode: case.mode,
            filter: Default::default(),
            case_sensitivity: case.case_sensitivity,
            max_results: 50,
            sort: case.sort,
            match_path: case.match_path,
        },
    );
    assert!(
        outcome.error.is_none(),
        "[{}] unexpected query error: {:?}",
        case.label,
        outcome.error
    );
    outcome.results.into_iter().map(|r| r.entry.name).collect()
}

fn build_fixture_tree(root: &Path) {
    fs::create_dir_all(root.join("Downloads")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::create_dir_all(root.join("src/auth")).unwrap();
    fs::create_dir_all(root.join("src/api")).unwrap();
    fs::create_dir_all(root.join("Photos.photoslibrary")).unwrap();
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();

    fs::write(root.join("Downloads/q4_report.pdf"), vec![b'a'; 2048]).unwrap();
    fs::write(root.join("docs/中文报告.pdf"), "cjk").unwrap();
    fs::write(root.join("docs/設計稿.sketch"), "traditional").unwrap();
    fs::write(root.join("docs/项目计划.docx"), "pinyin").unwrap();
    fs::write(root.join("docs/Cafe\u{0301}.txt"), "nfd").unwrap();
    fs::write(root.join(".env"), "SECRET=1").unwrap();
    fs::write(root.join("src/auth/login.rs"), "fn login() {}").unwrap();
    fs::write(root.join("src/api/handler.rs"), "fn handle() {}").unwrap();
    fs::write(root.join("Photos.photoslibrary/database.sqlite"), "bundle-inner").unwrap();
    fs::write(root.join("node_modules/pkg/index.js"), "module.exports = {}").unwrap();
    fs::write(root.join("live_delete.txt"), "bye").unwrap();
    fs::write(root.join("rename_src.txt"), "move").unwrap();
}

#[test]
fn full_lifecycle_scan_mmap_query_matrix_fsevents_and_cli() {
    let data_dir = TempDir::new().unwrap();
    let root = data_dir.path().canonicalize().unwrap();
    build_fixture_tree(&root);
    std::thread::sleep(Duration::from_millis(120));

    let home_dir = TempDir::new().unwrap();
    let cache_dir = home_dir.path().join(".config/lokii");
    fs::create_dir_all(&cache_dir).unwrap();
    let cache_path = cache_dir.join("index.cache");

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![root.to_string_lossy().into_owned()];
    cfg.index.index_apps = false;
    cfg.index.exclude = vec!["node_modules".into(), ".git".into(), ".DS_Store".into()];
    cfg.index.exclude_paths = vec![];
    cfg.index.include_hidden = true;

    // 1. 冷启动扫描并原子落盘 v7。
    let cold_store = IndexStore::new();
    let mut on_progress = |_: &str, _: u64| {};
    let cold_mode = startup::initialize_primary_index(
        &cold_store,
        &cfg,
        std::slice::from_ref(&root),
        &[],
        &mut on_progress,
        &cache_path,
    )
    .expect("cold start");
    assert!(matches!(cold_mode, StartupMode::ColdStart { .. }));
    assert!(cache_path.exists());

    // 2. 冷重启加载 v7，确认零拷贝 HotStart + MmapV7。
    let store = IndexStore::new();
    let hot_mode = startup::initialize_primary_index(
        &store,
        &cfg,
        std::slice::from_ref(&root),
        &[],
        &mut on_progress,
        &cache_path,
    )
    .expect("hot start");
    let (cp, saved, upgrade_rescans, needs_persist) = match hot_mode {
        StartupMode::HotStart {
            checkpoint,
            saved_snapshot,
            upgrade_rescans,
            needs_v6_persist,
            ..
        } => (checkpoint.unwrap(), saved_snapshot, upgrade_rescans, needs_v6_persist),
        other => panic!("expected HotStart, got {other:?}"),
    };
    assert!(store.is_mmap_v7(), "reloaded v7 index must stay MmapV7");

    // 3. 声明式全语法查询矩阵。
    let cases: &[QueryCase] = &[
        QueryCase {
            label: "media bundle kept, child & node_modules excluded",
            query: "Photos.photoslibrary",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["Photos.photoslibrary"],
            must_not_contain: &["database.sqlite", "index.js"],
        },
        QueryCase {
            label: "excluded child absent",
            query: "database.sqlite",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &[],
            must_not_contain: &["database.sqlite"],
        },
        QueryCase {
            label: "substring ascii",
            query: "q4_report",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["q4_report.pdf"],
            must_not_contain: &["中文报告.pdf"],
        },
        QueryCase {
            label: "cjk exact",
            query: "中文报告",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["中文报告.pdf"],
            must_not_contain: &["q4_report.pdf"],
        },
        QueryCase {
            label: "simplified matches traditional",
            query: "设计稿",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["設計稿.sketch"],
            must_not_contain: &[],
        },
        QueryCase {
            label: "pinyin initials match",
            query: "xmjh",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["项目计划.docx"],
            must_not_contain: &[],
        },
        QueryCase {
            label: "nfc query matches nfd filename",
            query: "Café.txt",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["Cafe\u{0301}.txt"],
            must_not_contain: &[],
        },
        QueryCase {
            label: "hidden dotfile",
            query: ".env",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &[".env"],
            must_not_contain: &[],
        },
        QueryCase {
            label: "smart case uppercase misses lowercase",
            query: "Q4_Report",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &[],
            must_not_contain: &["q4_report.pdf"],
        },
        QueryCase {
            label: "fuzzy filename",
            query: "lgn",
            mode: SearchMode::Fuzzy,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["login.rs"],
            must_not_contain: &[],
        },
        QueryCase {
            label: "fuzzy pure in: scope lists folder",
            query: "in:Downloads",
            mode: SearchMode::Fuzzy,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["q4_report.pdf"],
            must_not_contain: &["login.rs"],
        },
        QueryCase {
            label: "wildcard extension",
            query: "*.rs",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["login.rs", "handler.rs"],
            must_not_contain: &["q4_report.pdf"],
        },
        QueryCase {
            label: "regex anchored",
            query: r"regex:^login\.rs$",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["login.rs"],
            must_not_contain: &["handler.rs"],
        },
        QueryCase {
            label: "regex leading whitespace before prefix",
            query: "  regex:handler",
            mode: SearchMode::Regex,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["handler.rs"],
            must_not_contain: &["login.rs"],
        },
        QueryCase {
            label: "inline regex sugar case-insensitive",
            query: "/Q4_REPORT/i",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["q4_report.pdf"],
            must_not_contain: &[],
        },
        QueryCase {
            label: "or disjunction",
            query: "login.rs | handler.rs",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["login.rs", "handler.rs"],
            must_not_contain: &["q4_report.pdf"],
        },
        QueryCase {
            label: "match path multi token",
            query: "src auth login",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: true,
            must_contain: &["login.rs"],
            must_not_contain: &["handler.rs"],
        },
        QueryCase {
            label: "ext filter",
            query: "ext:pdf",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["q4_report.pdf", "中文报告.pdf"],
            must_not_contain: &["login.rs"],
        },
        QueryCase {
            label: "type:code filter",
            query: "type:code",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::Relevance,
            match_path: false,
            must_contain: &["login.rs", "handler.rs"],
            must_not_contain: &["q4_report.pdf"],
        },
        QueryCase {
            label: "size filter",
            query: "size:>1000b",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::SizeDesc,
            match_path: false,
            must_contain: &["q4_report.pdf"],
            must_not_contain: &["login.rs"],
        },
        QueryCase {
            label: "negation filter",
            query: "*.rs !handler",
            mode: SearchMode::Auto,
            case_sensitivity: CaseSensitivity::Auto,
            sort: SearchSort::SizeAsc,
            match_path: false,
            must_contain: &["login.rs"],
            must_not_contain: &["handler.rs"],
        },
    ];

    for case in cases {
        let hits = names_for(&store, case);
        for expected in case.must_contain {
            assert!(
                hits.iter().any(|h| h == expected),
                "[{}] query={:?} expected {:?} in {hits:?}",
                case.label,
                case.query,
                expected
            );
        }
        for forbidden in case.must_not_contain {
            assert!(
                !hits.iter().any(|h| h == forbidden),
                "[{}] query={:?} unexpected {:?} in {hits:?}",
                case.label,
                case.query,
                forbidden
            );
        }
    }

    // 排序校验：按大小降序时 q4_report.pdf (2048B) 必须排在 .rs 小文件前面。
    let sorted = search_store(
        &store,
        &SearchRequest {
            query: "ext:pdf,rs",
            mode: SearchMode::Auto,
            filter: Default::default(),
            case_sensitivity: CaseSensitivity::Auto,
            max_results: 20,
            sort: SearchSort::SizeDesc,
            match_path: false,
        },
    );
    assert_eq!(sorted.results[0].entry.name, "q4_report.pdf");

    // 诊断归一化回归校验。
    assert_eq!(sanitize_diagnostic_input("\"node_modules\""), "node_modules");
    assert_eq!(
        sanitize_diagnostic_input("file://Users/alice/doc.pdf"),
        "/Users/alice/doc.pdf"
    );
    assert_eq!(sanitize_diagnostic_input("file://"), "");

    // 4. 真实 FSEvents 实时增删改名同步。
    let handle = watcher::start_primary_watcher(
        store.clone(),
        ConfigStore::new(cfg.clone()),
        Arc::new(WatcherMetrics::default()),
        Resume::with_snapshot(cp.event_id, saved, upgrade_rescans, needs_persist),
        Arc::new(std::sync::Mutex::new(())),
        WatcherOptions {
            cache_dir: cache_dir.clone(),
            persist_v7_path: Some(cache_path),
            on_config_updated: None,
            on_reconcile_progress: None,
            on_reconcile_ready: None,
            on_reconcile_error: None,
            on_scope_applied: None,
        },
        |_| {},
        |_, _, _| {},
    );

    fs::write(root.join("live_created.txt"), "hi").unwrap();
    fs::rename(root.join("rename_src.txt"), root.join("rename_dst.txt")).unwrap();
    fs::remove_file(root.join("live_delete.txt")).unwrap();

    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let created_ok = !search_store(&store, &SearchRequest::new("live_created.txt", 5))
            .results
            .is_empty();
        let renamed_ok = !search_store(&store, &SearchRequest::new("rename_dst.txt", 5))
            .results
            .is_empty()
            && search_store(&store, &SearchRequest::new("rename_src.txt", 5))
                .results
                .is_empty();
        let deleted_ok = search_store(&store, &SearchRequest::new("live_delete.txt", 5))
            .results
            .is_empty();
        if created_ok && renamed_ok && deleted_ok {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "FSEvents sync timed out: created={created_ok}, renamed={renamed_ok}, deleted={deleted_ok}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // 5. 真实 lokii CLI 子进程经 query.sock 端到端检索校验。
    let sock_path = cache_dir.join("query.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind query.sock");
    let srv_store = store.clone();
    let srv_cfg = ConfigStore::new(cfg);
    std::thread::spawn(move || {
        query_server::serve(listener, srv_store, srv_cfg, 8);
    });

    for (args, expected) in [
        (&["search", "--json", "q4_report"][..], "q4_report.pdf"),
        (
            &["search", "--match-path", "--json", "src auth login"][..],
            "login.rs",
        ),
        (
            &["search", "--mode", "fuzzy", "--json", "in:Downloads"][..],
            "q4_report.pdf",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_lokii"))
            .env("HOME", home_dir.path())
            .env("LOKII_CONFIG_DIR", &cache_dir)
            .args(args)
            .output()
            .expect("run lokii cli");
        assert_eq!(
            out.status.code(),
            Some(0),
            "cli {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("valid json from lokii cli");
        let hits = parsed
            .as_array()
            .or_else(|| parsed.get("results").and_then(|v| v.as_array()))
            .expect("json array or results field");
        assert!(
            hits.iter()
                .any(|item| item.get("name").and_then(|v| v.as_str()) == Some(expected)),
            "cli {args:?} expected {expected} in {parsed}"
        );
    }

    drop(handle);
}
