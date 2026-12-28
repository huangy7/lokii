use lokii_core::indexer::{FileEntry, IndexStore};
use lokii_core::search::{
    execute_page, CaseSensitivity, EnumerateRequest, SearchMode, ShardHandle,
};

fn search(paths: &[&str], query: &str, limit: usize) -> Vec<String> {
    search_with_case(paths, query, limit, CaseSensitivity::Auto)
}

fn search_with_case(
    paths: &[&str],
    query: &str,
    limit: usize,
    case_sensitivity: CaseSensitivity,
) -> Vec<String> {
    let store = IndexStore::new();
    store.replace(
        paths
            .iter()
            .map(|p| {
                let path = std::path::Path::new(p);
                let is_dir = p.ends_with(".app");
                FileEntry {
                    name: path.file_name().unwrap().to_str().unwrap().to_owned(),
                    path: p.to_string(),
                    is_dir,
                    size: 0,
                    modified: 1,
                    created_at: 1,
                    extension: if is_dir {
                        String::new()
                    } else {
                        path.extension()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .to_ascii_lowercase()
                    },
                }
            })
            .collect(),
    );
    let shards = [ShardHandle::primary(store)];
    let mut req = EnumerateRequest {
        q: query.into(),
        mode: SearchMode::Auto,
        limit,
        case_sensitivity,
        include_offline: false,
        sort: None,
        match_path: false,
        scope: Some("/".into()),
        cursor: None,
        max_results: None,
    };
    let mut paths_out = vec![];
    for _ in 0..=paths.len() {
        let page = execute_page(&shards, &req);
        assert!(page.error.is_none());
        paths_out.extend(page.results.into_iter().map(|e| e.path));
        if !page.has_more {
            return paths_out;
        }
        req.cursor = Some(page.next_cursor.unwrap());
    }
    panic!("pagination did not finish");
}

#[test]
fn or_keeps_app_bundles() {
    let files = ["/Applications/Example.app", "/docs/a.pdf"];
    assert_eq!(search(&files, "*.app", 10).len(), 1);
    assert_eq!(search(&files, "*.app | *.pdf", 10).len(), 2);
    assert_eq!(search(&files, "*.app | *.app", 10), [files[0]]);
    assert_eq!(search(&files, "*.app | *.pdf", 1).len(), 2);
}

#[test]
fn or_respects_smart_case_on_extensions() {
    let files = ["/docs/a.TXT", "/docs/b.txt"];
    assert_eq!(search(&files, "*.TXT", 10).len(), 1);
    assert_eq!(search(&files, "*.TXT | *.TXT", 10), [files[0]]);
    assert_eq!(search(&files, "*.TXT | *.txt", 10).len(), 2);
    assert_eq!(
        search_with_case(&files, "*.txt | *.pdf", 10, CaseSensitivity::Sensitive),
        [files[1]]
    );
    assert_eq!(
        search_with_case(&files, "*.TXT | *.pdf", 10, CaseSensitivity::Insensitive).len(),
        2
    );
}

#[test]
fn pagination_keeps_files_with_the_same_name() {
    let files = [
        "/One/alpha.log",
        "/OneMore/alpha.log",
        "/One Space/alpha.log",
    ];
    let mut expected = files;
    expected.sort();
    for q in ["alpha", "alpha | beta", "*.log", "/^alpha/", "!backup"] {
        for limit in 1..=files.len() {
            assert_eq!(search(&files, q, limit), expected, "{q} limit={limit}");
        }
    }
}

#[test]
fn pagination_keeps_many_tied_same_name_files() {
    let paths: Vec<String> = (0..100)
        .map(|i| format!("/workspace/pkg-{i:03}/package.json"))
        .collect();
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let mut expected = paths.clone();
    expected.sort();
    for limit in [1, 7] {
        assert_eq!(
            search(&refs, "package.json", limit),
            expected,
            "limit={limit}"
        );
    }
}

#[test]
fn record_zones_keep_filter_and_sort_exact_across_mutations() {
    use lokii_core::search::execute_count;

    let mut entries: Vec<FileEntry> = (0..3_500)
        .map(|i| {
            let is_dir = (2_048..3_072).contains(&i);
            let is_big = i == 2_500 || i == 3_400;
            FileEntry {
                name: if is_dir {
                    format!("dir_{i}")
                } else {
                    format!("f_{i}.log")
                },
                path: if is_dir {
                    format!("/data/dir_{i}")
                } else {
                    format!("/data/f_{i}.log")
                },
                is_dir,
                size: if is_big && !is_dir { 20 * 1024 * 1024 } else { 64 },
                modified: if i == 3_333 { 9_999 } else { 100 + (i as u64 % 50) },
                created_at: 10 + (i as u64 % 20),
                extension: if is_dir {
                    String::new()
                } else {
                    "log".to_string()
                },
            }
        })
        .collect();
    entries.push(FileEntry {
        name: "huge.bin".to_string(),
        path: "/data/huge.bin".to_string(),
        is_dir: false,
        size: 50 * 1024 * 1024,
        modified: 500,
        created_at: 500,
        extension: "bin".to_string(),
    });

    let store = IndexStore::new();
    store.replace(entries);
    let shards = [ShardHandle::primary(store.clone())];

    let req_big = EnumerateRequest {
        q: "size:>10mb".into(),
        mode: SearchMode::Auto,
        limit: 10,
        case_sensitivity: CaseSensitivity::Auto,
        include_offline: false,
        sort: None,
        match_path: false,
        scope: None,
        cursor: None,
        max_results: None,
    };
    let big_page = execute_page(&shards, &req_big);
    assert_eq!(big_page.results.len(), 2);
    assert_eq!(big_page.results[0].path, "/data/huge.bin");
    assert_eq!(big_page.results[1].path, "/data/f_3400.log");
    assert_eq!(execute_count(&shards, &req_big).total_count, 2);

    let req_dirs = EnumerateRequest {
        q: "type:folder".into(),
        limit: 20,
        ..req_big.clone()
    };
    assert_eq!(execute_count(&shards, &req_dirs).total_count, 1_024);

    let req_star = EnumerateRequest {
        q: "*".into(),
        limit: 5,
        ..req_big.clone()
    };
    let star_page = execute_page(&shards, &req_star);
    assert_eq!(star_page.results[0].path, "/data/f_3333.log");

    // 增量追加后 zone_cache 必须失效重建，确保新极值被正确检索到。
    store.add_entries(vec![FileEntry {
        name: "newest.bin".to_string(),
        path: "/data/newest.bin".to_string(),
        is_dir: false,
        size: 100 * 1024 * 1024,
        modified: 99_999,
        created_at: 99_999,
        extension: "bin".to_string(),
    }]);
    let big_after = execute_page(&shards, &req_big);
    assert_eq!(big_after.results.len(), 3);
    assert_eq!(big_after.results[0].path, "/data/newest.bin");
    let star_after = execute_page(&shards, &req_star);
    assert_eq!(star_after.results[0].path, "/data/newest.bin");
}

#[test]
fn nested_same_name_target_dir_keeps_exact_match_ranking() {
    let entries = vec![
        FileEntry {
            name: "src".into(),
            path: "/proj/src".into(),
            is_dir: true,
            size: 0,
            modified: 1,
            created_at: 1,
            extension: String::new(),
        },
        FileEntry {
            name: "sub".into(),
            path: "/proj/src/sub".into(),
            is_dir: true,
            size: 0,
            modified: 1,
            created_at: 1,
            extension: String::new(),
        },
        FileEntry {
            name: "src".into(),
            path: "/proj/src/sub/src".into(),
            is_dir: true,
            size: 0,
            modified: 1,
            created_at: 1,
            extension: String::new(),
        },
        FileEntry {
            name: "z_child.rs".into(),
            path: "/proj/src/z_child.rs".into(),
            is_dir: false,
            size: 10,
            modified: 1,
            created_at: 1,
            extension: "rs".into(),
        },
    ];
    let store = IndexStore::new();
    store.replace(entries);
    let shards = [ShardHandle::primary(store)];
    let req = EnumerateRequest {
        q: "src/".into(),
        mode: SearchMode::Auto,
        limit: 10,
        case_sensitivity: CaseSensitivity::Auto,
        include_offline: false,
        sort: None,
        match_path: false,
        scope: None,
        cursor: None,
        max_results: None,
    };
    let paths: Vec<String> = execute_page(&shards, &req)
        .results
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert!(paths.contains(&"/proj/src".to_string()));
    assert!(paths.contains(&"/proj/src/sub/src".to_string()));
    let self_idx = paths.iter().position(|p| p == "/proj/src/sub/src").unwrap();
    let child_idx = paths.iter().position(|p| p == "/proj/src/z_child.rs").unwrap();
    assert!(self_idx < child_idx, "nested target dir should outrank sibling file: {paths:?}");
}
