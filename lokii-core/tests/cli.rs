//! `lokii` 命令行二进制的端到端行为；用临时 HOME 下的假 socket 代替真实 App。

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::process::{Command, Output};

use lokii_core::indexer::FileEntry;
use lokii_core::query_server::Response;

fn lokii(home: &std::path::Path, args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lokii"))
        .env("HOME", home)
        .args(args)
        .output()
        .unwrap()
}

fn fake_app(home: &std::path::Path) -> UnixListener {
    let dir = home.join(".config/lokii");
    std::fs::create_dir_all(&dir).unwrap();
    UnixListener::bind(dir.join("query.sock")).unwrap()
}

#[test]
fn rejects_unknown_options_and_missing_query() {
    let home = tempfile::tempdir().unwrap();
    for args in [&["search", "--limt", "5", "foo"][..], &["search"], &["search", "--json=true", "foo"]] {
        let args: Vec<_> = args.iter().map(OsStr::new).collect();
        assert_eq!(lokii(home.path(), &args).status.code(), Some(64), "{args:?}");
    }
}

#[test]
fn non_utf8_argument_does_not_panic() {
    let home = tempfile::tempdir().unwrap();
    let bad = OsStr::from_bytes(b"\xff\xfe");
    let out = lokii(home.path(), &[OsStr::new("search"), OsStr::new("--"), bad]);
    assert_eq!(out.status.code(), Some(2)); // 没有 App 在监听 → 连不上，而不是 101 panic
}

#[test]
fn double_dash_allows_queries_starting_with_dash_and_alfred_gets_match() {
    let home = tempfile::tempdir().unwrap();
    let listener = fake_app(home.path());
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        let entry = FileEntry {
            name: "query_server.rs".into(),
            path: "/src/query_server.rs".into(),
            is_dir: false,
            size: 1,
            modified: 0,
            created_at: 0,
            extension: "rs".into(),
        };
        let response = Response {
            results: vec![entry],
            error: None,
            is_case_sensitive: None,
            offline_indices: vec![],
            hint: None,
            display_names: Default::default(),
        };
        (&stream).write_all(format!("{}\n", serde_json::to_string(&response).unwrap()).as_bytes()).unwrap();
        request
    });

    let out = lokii(home.path(), &["search", "--alfred", "--", "-src/query"].map(OsStr::new));
    assert_eq!(out.status.code(), Some(0));
    assert!(server.join().unwrap().contains(r#""q":"-src/query""#));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["items"][0]["match"], "-src/query");
}

#[test]
fn times_out_when_app_never_replies() {
    let home = tempfile::tempdir().unwrap();
    let listener = fake_app(home.path());
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(8));
        drop(stream);
    });
    let started = std::time::Instant::now();
    let out = lokii(home.path(), &["search", "foo"].map(OsStr::new));
    assert_eq!(out.status.code(), Some(2));
    assert!(started.elapsed() < std::time::Duration::from_secs(7));
}

#[test]
fn online_only_flag_sends_include_offline_false() {
    let home = tempfile::tempdir().unwrap();
    let listener = fake_app(home.path());
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        let response = Response {
            results: vec![],
            error: None,
            is_case_sensitive: Some(false),
            offline_indices: vec![],
            hint: None,
            display_names: Default::default(),
        };
        (&stream)
            .write_all(format!("{}\n", serde_json::to_string(&response).unwrap()).as_bytes())
            .unwrap();
        request
    });

    let out = lokii(home.path(), &["search", "--online-only", "foo"].map(OsStr::new));
    assert_eq!(out.status.code(), Some(0));
    let req_json: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
    assert_eq!(req_json["include_offline"], false);
}

#[test]
fn alfred_format_omits_icon_and_prefixes_offline_subtitle_for_offline_indices() {
    let home = tempfile::tempdir().unwrap();
    let listener = fake_app(home.path());
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        let online_entry = FileEntry {
            name: "online.txt".into(),
            path: "/Users/me/online.txt".into(),
            is_dir: false,
            size: 1,
            modified: 0,
            created_at: 0,
            extension: "txt".into(),
        };
        let offline_entry = FileEntry {
            name: "offline.txt".into(),
            path: "/Volumes/NAS/offline.txt".into(),
            is_dir: false,
            size: 1,
            modified: 0,
            created_at: 0,
            extension: "txt".into(),
        };
        let response = Response {
            results: vec![online_entry, offline_entry],
            error: None,
            is_case_sensitive: Some(false),
            offline_indices: vec![1],
            hint: None,
            display_names: std::collections::HashMap::from([(0usize, "本地展示".to_string())]),
        };
        (&stream)
            .write_all(format!("{}\n", serde_json::to_string(&response).unwrap()).as_bytes())
            .unwrap();
    });

    let out = lokii(home.path(), &["search", "--alfred", "txt"].map(OsStr::new));
    assert_eq!(out.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["title"], "本地展示 (online.txt)");
    assert_eq!(items[0]["subtitle"], "/Users/me/online.txt");
    assert!(items[0].get("icon").is_some());
    assert_eq!(items[1]["subtitle"], "[Offline] /Volumes/NAS/offline.txt");
    assert!(
        items[1].get("icon").is_none(),
        "offline Alfred item must omit icon so Alfred skips stat on unmounted volumes"
    );
}

#[test]
fn empty_results_print_exclusion_hint_to_stderr() {
    let home = tempfile::tempdir().unwrap();
    let listener = fake_app(home.path());
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        let response = Response {
            results: vec![],
            error: None,
            is_case_sensitive: None,
            offline_indices: vec![],
            hint: Some("node_modules".into()),
            display_names: Default::default(),
        };
        (&stream).write_all(format!("{}\n", serde_json::to_string(&response).unwrap()).as_bytes()).unwrap();
    });
    let out = lokii(home.path(), &["search", "foo"].map(OsStr::new));
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty(), "提示不得混入可被管道消费的标准输出");
    assert!(String::from_utf8_lossy(&out.stderr).contains("node_modules"));
}

#[test]
fn match_path_flags_send_match_path_true_and_expand_descendants_end_to_end() {
    use lokii_core::config::{AppConfig, ConfigStore};
    use lokii_core::indexer::IndexStore;

    // 1. 验证 `--match-path` 与 `-p` 均发送 `"match_path": true`，默认不传（null）
    for (args, expected) in [
        (&["search", "--match-path", "docs"][..], serde_json::json!(true)),
        (&["search", "-p", "docs"][..], serde_json::json!(true)),
        (&["search", "docs"][..], serde_json::Value::Null),
    ] {
        let home = tempfile::tempdir().unwrap();
        let listener = fake_app(home.path());
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            let response = Response {
                results: vec![],
                error: None,
                is_case_sensitive: Some(false),
                offline_indices: vec![],
                hint: None,
                display_names: Default::default(),
            };
            (&stream)
                .write_all(format!("{}\n", serde_json::to_string(&response).unwrap()).as_bytes())
                .unwrap();
            request
        });

        let os_args: Vec<_> = args.iter().map(OsStr::new).collect();
        let out = lokii(home.path(), &os_args);
        assert_eq!(out.status.code(), Some(0), "args={args:?}");
        let req_json: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
        assert_eq!(req_json["match_path"], expected, "args={args:?}");
    }

    // 2. 端到端对接真实 query_server::serve：默认仅返回目录名命中，`-p` 返回目录后代
    let home = tempfile::tempdir().unwrap();
    let listener = fake_app(home.path());
    let store = IndexStore::new();
    store.replace(vec![
        FileEntry {
            name: "docs".into(),
            path: "/Users/dev/docs".into(),
            is_dir: true,
            size: 0,
            modified: 100,
            created_at: 100,
            extension: String::new(),
        },
        FileEntry {
            name: "readme.md".into(),
            path: "/Users/dev/docs/readme.md".into(),
            is_dir: false,
            size: 42,
            modified: 200,
            created_at: 200,
            extension: "md".into(),
        },
    ]);
    let cfg = ConfigStore::new(AppConfig::default());
    std::thread::spawn(move || {
        lokii_core::query_server::serve(listener, store, cfg, 4);
    });

    let off = lokii(home.path(), &["search", "docs"].map(OsStr::new));
    assert_eq!(off.status.code(), Some(0));
    let off_lines: Vec<&str> = std::str::from_utf8(&off.stdout).unwrap().lines().collect();
    assert_eq!(off_lines, vec!["/Users/dev/docs"]);

    let on = lokii(home.path(), &["search", "-p", "docs"].map(OsStr::new));
    assert_eq!(on.status.code(), Some(0));
    let on_lines: Vec<&str> = std::str::from_utf8(&on.stdout).unwrap().lines().collect();
    assert!(on_lines.contains(&"/Users/dev/docs"));
    assert!(on_lines.contains(&"/Users/dev/docs/readme.md"));
}

#[test]
fn help_flags_print_usage_and_exit_zero() {
    let home = tempfile::tempdir().unwrap();
    for (args, expected_fragment) in [
        (&["--help"][..], "lokii open"),
        (&["-h"][..], "lokii search"),
        (&["search", "--help"][..], "usage: lokii search"),
        (&["open", "--help"][..], "usage: lokii open"),
    ] {
        let os_args: Vec<_> = args.iter().map(OsStr::new).collect();
        let out = lokii(home.path(), &os_args);
        assert_eq!(out.status.code(), Some(0), "args={args:?}");
        assert!(
            out.stderr.is_empty(),
            "help output must go cleanly to stdout, got stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(expected_fragment),
            "expected '{expected_fragment}' in stdout: {stdout}"
        );
    }
}
