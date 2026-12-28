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
