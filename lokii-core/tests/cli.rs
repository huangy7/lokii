//! `lokii` 命令行二进制的端到端行为；用临时 HOME 下的假 socket 代替真实 App。

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::process::{Command, Output};

use lokii_core::indexer::FileEntry;
use lokii_core::query_server::Response;

fn lokii_in(home: &std::path::Path, cwd: &std::path::Path, args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lokii"))
        .env("HOME", home)
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap()
}

fn lokii(home: &std::path::Path, args: &[&OsStr]) -> Output {
    lokii_in(home, home, args)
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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
                ..Default::default()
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

#[test]
fn help_and_conflict_flags_return_expected_exit_codes() {
    let home = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&["--help"][..], "lokii search"),
        (&["-h"][..], "lokii open"),
        (&["search", "--help"][..], "--in <dir>"),
        (&["search", "--help"][..], "--cursor <token>"),
        (&["search", "-h"][..], "--all"),
    ] {
        let os_args: Vec<_> = args.iter().map(OsStr::new).collect();
        let out = lokii(home.path(), &os_args);
        assert_eq!(out.status.code(), Some(0), "args={args:?}");
        assert!(out.stderr.is_empty());
        assert!(String::from_utf8_lossy(&out.stdout).contains(expected));
    }

    for bad in [
        &["search", "--all", "--cursor", "tok", "foo"][..],
        &["search", "--all", "--format", "envelope", "foo"][..],
        &["search", "--all", "--alfred", "foo"][..],
        &["search", "--count", "--output", "out.txt", "foo"][..],
        &["search", "--count", "--json", "foo"][..],
        &["search", "--print0", "--jsonl", "foo"][..],
        &["search", "--max-results", "10", "foo"][..],
        &["search", "--json", "--jsonl", "foo"][..],
        &["search", "--limit", "0", "foo"][..],
    ] {
        let os_args: Vec<_> = bad.iter().map(OsStr::new).collect();
        let out = lokii(home.path(), &os_args);
        assert_eq!(out.status.code(), Some(64), "expected 64 for {bad:?}");
    }
}

#[test]
fn in_flag_count_envelope_pagination_and_stream_export_end_to_end() {
    use lokii_core::config::{AppConfig, ConfigStore};
    use lokii_core::indexer::IndexStore;

    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().canonicalize().unwrap().join("workspace");
    let src_dir = workspace.join("src");
    let other_dir = home.path().canonicalize().unwrap().join("elsewhere");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();

    let listener = fake_app(home.path());
    let store = IndexStore::new();
    let mut entries = Vec::new();
    for i in 0..75usize {
        let name = format!("mod_{i:02}.rs");
        let path = src_dir.join(&name).to_string_lossy().into_owned();
        entries.push(FileEntry {
            name,
            path,
            is_dir: false,
            size: (i as u64 + 1) * 10,
            modified: 1_700_000_000 + i as u64,
            created_at: 1_700_000_000,
            extension: "rs".into(),
        });
    }
    entries.push(FileEntry {
        name: "Cargo.toml".into(),
        path: workspace.join("Cargo.toml").to_string_lossy().into_owned(),
        is_dir: false,
        size: 120,
        modified: 1_700_001_000,
        created_at: 1_700_000_000,
        extension: "toml".into(),
    });
    entries.push(FileEntry {
        name: "outside.rs".into(),
        path: other_dir.join("outside.rs").to_string_lossy().into_owned(),
        is_dir: false,
        size: 50,
        modified: 1_700_000_000,
        created_at: 1_700_000_000,
        extension: "rs".into(),
    });
    store.replace(entries);

    let mut app_cfg = AppConfig::default();
    app_cfg.index.max_results = 15; // 刻意设置低 GUI 默认上限，检验分页与独立上限解耦
    let cfg = ConfigStore::new(app_cfg);
    std::thread::spawn(move || {
        lokii_core::query_server::serve(listener, store, cfg, 16);
    });

    // 1. `--in . --count`：按 cwd 相对解析并省略 query 自动补 `*`
    let count_out = lokii_in(home.path(), &workspace, &["search", "--in", ".", "--count"].map(OsStr::new));
    assert_eq!(count_out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&count_out.stdout).trim(), "76");

    // 2. `--in ./src` 仅命中 src 下 `.rs`，且未加 --all 被截断时向 stderr 报提醒而不污染 stdout
    let trunc_out = lokii_in(
        home.path(),
        &workspace,
        &["search", "--in", "./src", "-n", "10", "--sort", "path_asc", "ext:rs"].map(OsStr::new),
    );
    assert_eq!(trunc_out.status.code(), Some(0));
    let trunc_lines: Vec<_> = std::str::from_utf8(&trunc_out.stdout).unwrap().lines().collect();
    assert_eq!(trunc_lines.len(), 10);
    assert!(trunc_lines.iter().all(|l| l.starts_with(src_dir.to_str().unwrap())));
    assert!(String::from_utf8_lossy(&trunc_out.stderr).contains("truncated"));

    // 3. `--format envelope --cursor` 翻遍 `./src` 全量 75 条结果无重无漏，突破 GUI limit=15
    let mut all_paged = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut arg_strings = vec![
            "search".to_string(),
            "--in".to_string(),
            "./src".to_string(),
            "-n".to_string(),
            "30".to_string(),
            "--sort".to_string(),
            "path_asc".to_string(),
            "--format".to_string(),
            "envelope".to_string(),
        ];
        if let Some(tok) = cursor.take() {
            arg_strings.push("--cursor".to_string());
            arg_strings.push(tok);
        }
        arg_strings.push("ext:rs".to_string());
        let os_refs: Vec<_> = arg_strings.iter().map(OsStr::new).collect();
        let page_out = lokii_in(home.path(), &workspace, &os_refs);
        assert_eq!(page_out.status.code(), Some(0));
        assert!(page_out.stderr.is_empty(), "envelope format should not duplicate warning to stderr");
        let env: serde_json::Value = serde_json::from_slice(&page_out.stdout).unwrap();
        let items = env["results"].as_array().unwrap();
        for item in items {
            all_paged.push(item["path"].as_str().unwrap().to_string());
        }
        if !env["hasMore"].as_bool().unwrap() {
            assert!(env["nextCursor"].is_null());
            break;
        }
        cursor = env["nextCursor"].as_str().map(str::to_string);
    }
    assert_eq!(all_paged.len(), 75);

    // 4. `--all --jsonl -o <file>`、`--all --json`、`--all -0` 端到端全量导出
    let out_file = home.path().join("export.jsonl");
    let export_out = lokii_in(
        home.path(),
        &workspace,
        &[
            OsStr::new("search"),
            OsStr::new("--in"),
            OsStr::new("."),
            OsStr::new("--all"),
            OsStr::new("--jsonl"),
            OsStr::new("-o"),
            out_file.as_os_str(),
        ],
    );
    assert_eq!(export_out.status.code(), Some(0));
    assert!(export_out.stdout.is_empty(), "--output must keep stdout clean");
    assert!(String::from_utf8_lossy(&export_out.stderr).contains("wrote 76 items"));
    let exported = std::fs::read_to_string(&out_file).unwrap();
    let jsonl_lines: Vec<_> = exported.lines().collect();
    assert_eq!(jsonl_lines.len(), 76);
    for line in &jsonl_lines {
        let obj: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(obj["path"].as_str().unwrap().starts_with(workspace.to_str().unwrap()));
    }

    let json_stream_out = lokii_in(
        home.path(),
        &workspace,
        &["search", "--in", "./src", "--all", "--json"].map(OsStr::new),
    );
    assert_eq!(json_stream_out.status.code(), Some(0));
    let arr: Vec<FileEntry> = serde_json::from_slice(&json_stream_out.stdout).unwrap();
    assert_eq!(arr.len(), 75);

    let nul_out = lokii_in(
        home.path(),
        &workspace,
        &["search", "--in", "./src", "--all", "-0"].map(OsStr::new),
    );
    assert_eq!(nul_out.status.code(), Some(0));
    let nul_paths: Vec<_> = nul_out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(nul_paths.len(), 75);

    // `--in .` 与 `|` 并集正交组合，仅命中 workspace 内 `.rs` 与 `.toml`
    let union_out = lokii_in(
        home.path(),
        &workspace,
        &["search", "--in", ".", "--all", "-p", "*.rs | *.toml"].map(OsStr::new),
    );
    assert_eq!(union_out.status.code(), Some(0));
    let union_paths: Vec<_> = std::str::from_utf8(&union_out.stdout).unwrap().lines().collect();
    assert_eq!(union_paths.len(), 76);
    assert!(!union_paths.iter().any(|p| p.contains("outside.rs")));
}

#[test]
fn stream_error_and_premature_eof_fail_with_nonzero_exit_code() {
    use lokii_core::query_server::StreamFrame;

    // 1. Done 帧带 error -> 返回非 0
    let home = tempfile::tempdir().unwrap();
    let listener = fake_app(home.path());
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut req = String::new();
        BufReader::new(&stream).read_line(&mut req).unwrap();
        let done = StreamFrame::Done {
            emitted: 0,
            truncated: false,
            has_more: false,
            next_cursor: None,
            is_case_sensitive: None,
            effective_mode: None,
            effective_sort: None,
            hint: None,
            error: Some("bad regex".to_string()),
        };
        (&stream)
            .write_all(format!("{}\n", serde_json::to_string(&done).unwrap()).as_bytes())
            .unwrap();
    });
    let err_out = lokii(home.path(), &["search", "--all", "--jsonl", "foo"].map(OsStr::new));
    assert_eq!(err_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&err_out.stderr).contains("bad regex"));

    // 2. 服务端发了一批后意外断连（未发 Done 帧）-> 必须返回非 0 防止脚本误以为完整
    let home2 = tempfile::tempdir().unwrap();
    let listener2 = fake_app(home2.path());
    std::thread::spawn(move || {
        let (stream, _) = listener2.accept().unwrap();
        let mut req = String::new();
        BufReader::new(&stream).read_line(&mut req).unwrap();
        let batch = StreamFrame::Batch {
            results: vec![FileEntry {
                name: "partial.rs".into(),
                path: "/src/partial.rs".into(),
                is_dir: false,
                size: 1,
                modified: 0,
                created_at: 0,
                extension: "rs".into(),
            }],
            offline_indices: vec![],
            display_names: Default::default(),
        };
        (&stream)
            .write_all(format!("{}\n", serde_json::to_string(&batch).unwrap()).as_bytes())
            .unwrap();
    });
    let eof_out = lokii(home2.path(), &["search", "--all", "--jsonl", "foo"].map(OsStr::new));
    assert_eq!(eof_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&eof_out.stderr).contains("unexpected"));
}
