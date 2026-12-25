use std::collections::HashSet;

use lokii_core::cache::{load_compact, save_compact};
use lokii_core::compact_index::CompactIndex;
use lokii_core::indexer::{FileEntry, IndexStore};
use lokii_core::search::{
    preview_query_flags, search_store, AdvancedSearchResult, CaseSensitivity, FileType,
    QueryFilter, SearchMode, SearchRequest, SearchSort,
};

fn make_entry(
    name: &str,
    path: &str,
    is_dir: bool,
    size: u64,
    modified: u64,
    created_at: u64,
) -> FileEntry {
    let extension = if is_dir {
        String::new()
    } else {
        std::path::Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase()
    };
    FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size,
        modified,
        created_at,
        extension,
    }
}

fn sample_entries() -> Vec<FileEntry> {
    vec![
        make_entry("docs", "/Users/dev/docs", true, 0, 1_700_000_010, 1_600_000_010),
        make_entry("readme.md", "/Users/dev/docs/readme.md", false, 500, 1_700_000_020, 1_600_000_020),
        make_entry("2026", "/Users/dev/docs/2026", true, 0, 1_700_000_030, 1_600_000_030),
        make_entry("report.pdf", "/Users/dev/docs/2026/report.pdf", false, 9_000, 1_700_000_040, 1_600_000_040),
        make_entry("notes.txt", "/Users/dev/docs/2026/report/notes.txt", false, 100, 1_700_000_045, 1_600_000_045),
        make_entry("archive", "/Users/dev/docs/archive", true, 0, 1_700_000_050, 1_600_000_050),
        make_entry("old.md", "/Users/dev/docs/archive/old.md", false, 2_000, 1_700_000_060, 1_600_000_060),
        make_entry("docs_report.pdf", "/Users/dev/other/docs_report.pdf", false, 4_000, 1_700_000_070, 1_600_000_070),
        make_entry("docs_guide.txt", "/Users/dev/other/docs_guide.txt", false, 300, 1_700_000_080, 1_600_000_080),
        make_entry("secret.txt", "/Users/dev/.hidden/docs/secret.txt", false, 200, 1_700_000_090, 1_600_000_090),
        make_entry(".env", "/Users/dev/docs/.env", false, 50, 1_700_000_095, 1_600_000_095),
        make_entry("lokii", "/Users/dev/lokii", true, 0, 1_700_000_100, 1_600_000_100),
        make_entry("src", "/Users/dev/lokii/src", true, 0, 1_700_000_110, 1_600_000_110),
        make_entry("main.rs", "/Users/dev/lokii/src/main.rs", false, 3_200, 1_700_000_120, 1_600_000_120),
        make_entry("engine.rs", "/Users/dev/lokii/src/search/engine.rs", false, 6_400, 1_700_000_130, 1_600_000_130),
        make_entry("Cargo.toml", "/Users/dev/lokii/Cargo.toml", false, 800, 1_700_000_140, 1_600_000_140),
        make_entry("my_docs", "/Users/dev/my_docs", true, 0, 1_700_000_150, 1_600_000_150),
        make_entry("guide.md", "/Users/dev/my_docs/guide.md", false, 1_500, 1_700_000_160, 1_600_000_160),
        make_entry("nested.rs", "/Users/dev/docs/a/b/nested.rs", false, 7_500, 1_700_000_170, 1_600_000_170),
        make_entry("DocsUpper", "/Users/dev/DocsUpper", true, 0, 1_700_000_180, 1_600_000_180),
        make_entry("item.txt", "/Users/dev/DocsUpper/item.txt", false, 120, 1_700_000_190, 1_600_000_190),
        make_entry("design", "/Users/dev/design", true, 0, 1_700_000_200, 1_600_000_200),
        make_entry("spec.md", "/Users/dev/design/spec.md", false, 1_800, 1_700_000_210, 1_600_000_210),
        make_entry("開發文档", "/Users/dev/開發文档", true, 0, 1_700_000_220, 1_600_000_220),
        make_entry("方案.md", "/Users/dev/開發文档/方案.md", false, 2_500, 1_700_000_230, 1_600_000_230),
        make_entry("AppHelper.app", "/Users/dev/docs/AppHelper.app", true, 0, 1_700_000_240, 1_600_000_240),
    ]
}

fn build_store(entries: Vec<FileEntry>) -> IndexStore {
    let store = IndexStore::new();
    store.replace(entries);
    store.warm_query_index();
    store
}

fn run_query(
    store: &IndexStore,
    query: &str,
    mode: SearchMode,
    match_path: bool,
    case_sensitivity: CaseSensitivity,
    sort: SearchSort,
    max_results: usize,
) -> Vec<AdvancedSearchResult> {
    let req = SearchRequest {
        query,
        mode,
        filter: QueryFilter::default(),
        case_sensitivity,
        max_results,
        sort,
        match_path,
    };
    search_store(store, &req).results
}

fn run_search_outcome(
    store: &IndexStore,
    query: &str,
    mode: SearchMode,
    match_path: bool,
    max_results: usize,
) -> lokii_core::search::SearchOutcome<AdvancedSearchResult> {
    let req = SearchRequest {
        query,
        mode,
        filter: QueryFilter::default(),
        case_sensitivity: CaseSensitivity::Auto,
        max_results,
        sort: SearchSort::Relevance,
        match_path,
    };
    search_store(store, &req)
}

#[test]
fn regex_limits_are_identical_with_and_without_match_path() {
    let store = build_store(sample_entries());
    let long_pattern = format!("regex:{}", "a".repeat(1025));
    let off = run_search_outcome(&store, &long_pattern, SearchMode::Regex, false, 50);
    let on = run_search_outcome(&store, &long_pattern, SearchMode::Regex, true, 50);
    assert_eq!(
        off.error.as_deref(),
        Some("Regex pattern exceeds 1024 bytes limit")
    );
    assert_eq!(on.error, off.error);
    assert!(off.results.is_empty() && on.results.is_empty());

    let invalid = "regex:[invalid";
    let off_zero = run_search_outcome(&store, invalid, SearchMode::Regex, false, 0);
    let on_zero = run_search_outcome(&store, invalid, SearchMode::Regex, true, 0);
    assert!(off_zero
        .error
        .as_deref()
        .is_some_and(|e| e.starts_with("Invalid regex: ")));
    assert_eq!(on_zero.error, off_zero.error);
    assert!(on_zero.results.is_empty());
}

fn assert_valid_highlights(results: &[AdvancedSearchResult]) {
    for r in results {
        let name = &r.entry.name;
        for &(s, e) in &r.match_positions {
            assert!(
                s < e && e <= name.len() && name.is_char_boundary(s) && name.is_char_boundary(e),
                "invalid match_positions ({s}, {e}) for name={name:?}"
            );
        }
        let parent_disp = r
            .entry
            .path
            .rsplit_once('/')
            .map(|(p, _)| if p.is_empty() { "/" } else { p })
            .unwrap_or("");
        for &(s, e) in &r.parent_match_positions {
            assert!(
                s < e
                    && e <= parent_disp.len()
                    && parent_disp.is_char_boundary(s)
                    && parent_disp.is_char_boundary(e),
                "invalid parent_match_positions ({s}, {e}) for parent={parent_disp:?} path={:?}",
                r.entry.path
            );
        }
    }
}

#[test]
fn single_keyword_expands_directory_descendants_and_ranks_name_above_path() {
    let store = build_store(sample_entries());

    // 关闭 match_path 时仅命中文件名包含 `docs` 的条目
    let off = run_query(
        &store,
        "docs",
        SearchMode::Auto,
        false,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let off_paths: HashSet<&str> = off.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(off_paths.contains("/Users/dev/docs"));
    assert!(off_paths.contains("/Users/dev/other/docs_guide.txt"));
    assert!(!off_paths.contains("/Users/dev/docs/readme.md"));
    assert!(!off_paths.contains("/Users/dev/docs/2026/report.pdf"));

    // 开启 match_path 后展开目录下全部后代，并严格维持层级顺序
    let on = run_query(
        &store,
        "docs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&on);
    let idx_of = |p: &str| {
        on.iter()
            .position(|r| r.entry.path == p)
            .unwrap_or_else(|| panic!("expected path {p} in results"))
    };

    let idx_exact_dir = idx_of("/Users/dev/docs");
    let idx_name_hit = idx_of("/Users/dev/other/docs_guide.txt");
    let idx_direct_app = idx_of("/Users/dev/docs/AppHelper.app");
    let idx_direct_file = idx_of("/Users/dev/docs/readme.md");
    let idx_deep_file = idx_of("/Users/dev/docs/2026/report.pdf");
    let idx_hidden_file = idx_of("/Users/dev/.hidden/docs/secret.txt");

    assert!(idx_exact_dir < idx_name_hit, "exact folder must rank above prefix filename");
    assert!(idx_name_hit < idx_direct_app, "filename hit must rank above pure parent expansion");
    assert!(idx_direct_app < idx_direct_file, "direct .app child must rank above direct regular file");
    assert!(idx_direct_file < idx_deep_file, "direct child must rank above deeper descendant");
    assert!(idx_deep_file < idx_hidden_file, "visible descendant must rank above hidden ancestor descendant");

    // 纯父路径命中的条目应当只高亮父路径、不高亮无关文件名
    let readme = &on[idx_direct_file];
    assert!(readme.match_positions.is_empty());
    assert!(!readme.parent_match_positions.is_empty());
}

#[test]
fn multi_word_cross_parent_and_name_ranks_between_all_in_name_and_pure_parent() {
    let store = build_store(sample_entries());

    let on = run_query(
        &store,
        "docs report",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&on);
    let idx_of = |p: &str| {
        on.iter()
            .position(|r| r.entry.path == p)
            .unwrap_or_else(|| panic!("expected path {p} in results: {:?}", on.iter().map(|r| &r.entry.path).collect::<Vec<_>>()))
    };

    let idx_all_in_name = idx_of("/Users/dev/other/docs_report.pdf");
    let idx_cross_hybrid = idx_of("/Users/dev/docs/2026/report.pdf");
    let idx_pure_parent = idx_of("/Users/dev/docs/2026/report/notes.txt");

    assert!(idx_all_in_name < idx_cross_hybrid);
    assert!(idx_cross_hybrid < idx_pure_parent);

    // 跨路径+文件名命中应同时高亮父路径中的 `docs` 与文件名中的 `report`
    let cross = &on[idx_cross_hybrid];
    assert!(!cross.match_positions.is_empty());
    assert!(!cross.parent_match_positions.is_empty());
}

#[test]
fn slash_token_expands_both_target_dir_and_descendants() {
    let store = build_store(sample_entries());

    let on = run_query(
        &store,
        "lokii/src",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&on);
    let paths: Vec<&str> = on.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(paths.contains(&"/Users/dev/lokii/src"), "must hit target folder itself: {paths:?}");
    assert!(paths.contains(&"/Users/dev/lokii/src/main.rs"), "must hit direct child: {paths:?}");
    assert!(paths.contains(&"/Users/dev/lokii/src/search/engine.rs"), "must hit deeper descendant: {paths:?}");
    assert!(!paths.contains(&"/Users/dev/lokii/Cargo.toml"));

    // 文件夹自身应同时具有父路径尾部（`lokii`）与文件名（`src`）高亮
    let src_dir = on.iter().find(|r| r.entry.path == "/Users/dev/lokii/src").unwrap();
    assert!(!src_dir.match_positions.is_empty());
    assert!(!src_dir.parent_match_positions.is_empty());

    // 尾随斜杠 `lokii/src/` 仅命中其下级后代
    let trailing = run_query(
        &store,
        "lokii/src/",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let trailing_paths: HashSet<&str> = trailing.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(trailing_paths.contains("/Users/dev/lokii/src/main.rs"));
    assert!(trailing_paths.contains("/Users/dev/lokii/src/search/engine.rs"));
    assert!(!trailing_paths.contains("/Users/dev/lokii/src"));
}

#[test]
fn wildcard_modes_support_full_path_matching() {
    let store = build_store(sample_entries());

    // 纯后缀 `*.rs` 走快速通道仍可精确命中全部 `.rs`
    let ext_wc = run_query(
        &store,
        "*.rs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let ext_paths: HashSet<&str> = ext_wc.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(ext_paths.contains("/Users/dev/lokii/src/main.rs"));
    assert!(ext_paths.contains("/Users/dev/docs/a/b/nested.rs"));
    assert!(!ext_paths.contains("/Users/dev/docs/readme.md"));

    // `*docs*` 命中父路径目录段含 `docs` 的所有后代
    let seg_wc = run_query(
        &store,
        "*docs*",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&seg_wc);
    let seg_paths: HashSet<&str> = seg_wc.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(seg_paths.contains("/Users/dev/docs/readme.md"));
    assert!(seg_paths.contains("/Users/dev/my_docs/guide.md"));

    // `*docs*/*.md` 跨目录与文件名联合 glob
    let slash_wc = run_query(
        &store,
        "*docs*/*.md",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&slash_wc);
    let slash_paths: HashSet<&str> = slash_wc.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(slash_paths.contains("/Users/dev/docs/readme.md"));
    assert!(slash_paths.contains("/Users/dev/my_docs/guide.md"));
    assert!(!slash_paths.contains("/Users/dev/docs/2026/report.pdf"));

    // `**/docs/**/*.rs` 跨多层 glob
    let deep_wc = run_query(
        &store,
        "**/docs/**/*.rs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let deep_paths: HashSet<&str> = deep_wc.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(deep_paths.contains("/Users/dev/docs/a/b/nested.rs"));
    assert!(!deep_paths.contains("/Users/dev/lokii/src/main.rs"));
}

#[test]
fn regex_and_disjunction_support_full_path_while_fuzzy_stays_filename_only() {
    let store = build_store(sample_entries());

    // 无 `/` 正则通过 DFS 展开目录后代
    let re_simple = run_query(
        &store,
        "regex:design",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&re_simple);
    let re_simple_paths: HashSet<&str> = re_simple.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(re_simple_paths.contains("/Users/dev/design"));
    assert!(re_simple_paths.contains("/Users/dev/design/spec.md"));

    // 含 `/` 跨边界正则（行内语法糖与显式前缀）
    let re_slash = run_query(
        &store,
        r"regex:docs/.*\.md$",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&re_slash);
    let re_slash_paths: HashSet<&str> = re_slash.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(re_slash_paths.contains("/Users/dev/docs/readme.md"));
    assert!(re_slash_paths.contains("/Users/dev/docs/archive/old.md"));
    assert!(re_slash_paths.contains("/Users/dev/my_docs/guide.md"));
    assert!(!re_slash_paths.contains("/Users/dev/docs/2026/report.pdf"));
    let readme = re_slash.iter().find(|r| r.entry.path == "/Users/dev/docs/readme.md").unwrap();
    assert!(!readme.match_positions.is_empty());
    assert!(!readme.parent_match_positions.is_empty());

    // OR 析取展开两个目录的后代
    let or_res = run_query(
        &store,
        "design | lokii/src",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&or_res);
    let or_paths: HashSet<&str> = or_res.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(or_paths.contains("/Users/dev/design/spec.md"));
    assert!(or_paths.contains("/Users/dev/lokii/src/main.rs"));

    // 显式锁定 Fuzzy 时，即使 match_path = true 也保持纯文件名匹配，避免噪音泛滥
    let fuzzy_res = run_query(
        &store,
        "docs",
        SearchMode::Fuzzy,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let fuzzy_paths: HashSet<&str> = fuzzy_res.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(fuzzy_paths.contains("/Users/dev/docs"));
    assert!(!fuzzy_paths.contains("/Users/dev/docs/readme.md"));
}

#[test]
fn orthogonal_filters_case_cjk_and_explicit_sorts() {
    let store = build_store(sample_entries());

    // `in:` 作用域与 `!exclude` 全路径排除正交叠加
    let scoped = run_query(
        &store,
        "in:/Users/dev/docs docs !archive",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let scoped_paths: HashSet<&str> = scoped.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(scoped_paths.contains("/Users/dev/docs/readme.md"));
    assert!(scoped_paths.contains("/Users/dev/docs/2026/report.pdf"));
    assert!(!scoped_paths.contains("/Users/dev/docs/archive/old.md"));
    assert!(!scoped_paths.contains("/Users/dev/other/docs_guide.txt"));

    // 结构化过滤（FileType::Code）正交叠加
    let req_code = SearchRequest {
        query: "docs",
        mode: SearchMode::Auto,
        filter: QueryFilter {
            file_type: FileType::Code,
            ..Default::default()
        },
        case_sensitivity: CaseSensitivity::Auto,
        max_results: 50,
        sort: SearchSort::Relevance,
        match_path: true,
    };
    let code_paths: HashSet<String> = search_store(&store, &req_code)
        .results
        .into_iter()
        .map(|r| r.entry.path)
        .collect();
    assert!(code_paths.contains("/Users/dev/docs/a/b/nested.rs"));
    assert!(!code_paths.contains("/Users/dev/docs/2026/report.pdf"));

    // 大小写敏感：锁定 Sensitive 时 `DocsUpper` 不命中 `docs`
    let sens = run_query(
        &store,
        "DocsUpper",
        SearchMode::Auto,
        true,
        CaseSensitivity::Sensitive,
        SearchSort::Relevance,
        50,
    );
    let sens_paths: HashSet<&str> = sens.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(sens_paths.contains("/Users/dev/DocsUpper/item.txt"));
    assert!(!sens_paths.contains("/Users/dev/docs/readme.md"));

    // CJK 繁简折叠在父路径生效且 UTF-8 高亮不裂字
    let cjk = run_query(
        &store,
        "开发",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&cjk);
    let cjk_paths: HashSet<&str> = cjk.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(cjk_paths.contains("/Users/dev/開發文档"));
    assert!(cjk_paths.contains("/Users/dev/開發文档/方案.md"));

    // 显式排序 SizeDesc 下最大文件排在最前
    let by_size = run_query(
        &store,
        "docs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::SizeDesc,
        10,
    );
    assert!(!by_size.is_empty());
    assert_eq!(by_size[0].entry.path, "/Users/dev/docs/2026/report.pdf");
    for w in by_size.windows(2) {
        assert!(w[0].entry.size >= w[1].entry.size);
    }
}

#[test]
fn preview_query_flags_reports_path_syntax_accurately() {
    assert!(!preview_query_flags("report", SearchMode::Auto).has_path_syntax);
    assert!(preview_query_flags("src/main", SearchMode::Auto).has_path_syntax);
    assert!(preview_query_flags("in:docs report", SearchMode::Auto).has_path_syntax);
    assert!(!preview_query_flags(r"/docs\/readme/", SearchMode::Auto).has_path_syntax);
    assert!(preview_query_flags("foo | docs/bar", SearchMode::Auto).has_path_syntax);
}

#[test]
fn heap_vs_mmap_v7_and_delta_layer_parity_in_match_path_mode() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("match_path_v7.cache");
    let entries = sample_entries();

    let mut heap_idx = CompactIndex::from_entries(entries).unwrap();
    save_compact(&heap_idx, None, &v7_path).unwrap();
    let (mut mmap_idx, _) = load_compact(&v7_path).unwrap();
    assert!(mmap_idx.v7_section_sizes().is_some());

    // 在 MmapV7 DeltaLayer 与 HeapIndex 上施加相同的新增、重命名与删除操作
    let creates = vec![
        make_entry("fresh_dir", "/Users/dev/docs/fresh_dir", true, 0, 1_800_000_010, 1_800_000_010),
        make_entry("fresh.rs", "/Users/dev/docs/fresh_dir/fresh.rs", false, 8_888, 1_800_000_020, 1_800_000_020),
    ];
    let renames = vec![(
        "/Users/dev/docs/readme.md".to_string(),
        "/Users/dev/docs/README_moved.md".to_string(),
    )];
    let removes = vec!["/Users/dev/docs/archive/old.md".to_string()];

    heap_idx
        .apply_event_batch(&renames, &[], &removes, creates.clone())
        .unwrap();
    mmap_idx
        .apply_event_batch(&renames, &[], &removes, creates)
        .unwrap();
    assert!(
        mmap_idx.v7_section_sizes().is_some(),
        "small delta batch must stay on MmapV7"
    );

    let heap_store = IndexStore::new();
    heap_store.replace_compact(heap_idx);
    heap_store.warm_query_index();

    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(mmap_idx);
    mmap_store.warm_query_index();

    let cases: &[(&str, SearchMode, CaseSensitivity, SearchSort)] = &[
        ("docs", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("docs report", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("lokii/src", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("docs/fresh_dir", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("*docs*/*.md", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("**/docs/**/*.rs", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        (r"regex:docs/.*\.rs$", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("regex:design", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("docs | design", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("docs !fresh_dir", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
        ("docs", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::SizeDesc),
        ("docs", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::ModifiedDesc),
        ("开发", SearchMode::Auto, CaseSensitivity::Auto, SearchSort::Relevance),
    ];

    for &(query, mode, cs, sort) in cases {
        for &limit in &[3usize, 10, 50] {
            let h = run_query(&heap_store, query, mode, true, cs, sort, limit);
            let m = run_query(&mmap_store, query, mode, true, cs, sort, limit);
            assert_valid_highlights(&h);
            assert_valid_highlights(&m);
            let sig = |v: &[AdvancedSearchResult]| {
                v.iter()
                    .map(|r| {
                        (
                            r.entry.path.clone(),
                            r.score.to_bits(),
                            r.match_positions.clone(),
                            r.parent_match_positions.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                sig(&m),
                sig(&h),
                "MmapV7 parity mismatch for q={query:?} mode={mode:?} sort={sort:?} lim={limit}"
            );
        }
    }
}

#[test]
fn off_mode_eliminates_parent_noise_and_on_mode_ranks_visible_descendants_above_hidden_names() {
    // 复现真实多词目录展开与隐藏目录越级回归场景
    let store = build_store(vec![
        make_entry("ThinkPad T23", "/Volumes/Recovery Discs/ThinkPad/ThinkPad T23", true, 0, 100, 100),
        make_entry(
            "WIN2K - GR - (2001-07) custom rebuild",
            "/Volumes/Recovery Discs/ThinkPad/ThinkPad T23/WIN2K - GR - (2001-07) custom rebuild",
            true,
            0,
            100,
            100,
        ),
        make_entry(
            "WIN2K - US (2001-07)",
            "/Volumes/Recovery Discs/ThinkPad/ThinkPad T23/WIN2K - US (2001-07)",
            true,
            0,
            100,
            100,
        ),
        make_entry(
            "T23W2KGR1.iso",
            "/Volumes/Recovery Discs/ThinkPad/ThinkPad T23/WIN2K - GR - (2001-07) custom rebuild/T23W2KGR1.iso",
            false,
            638_400_000,
            100,
            100,
        ),
        make_entry(
            "modified packages.txt",
            "/Volumes/Recovery Discs/ThinkPad/ThinkPad T23/WIN2K - GR - (2001-07) custom rebuild/modified packages.txt",
            false,
            120,
            100,
            100,
        ),
        make_entry(
            "32P7176 - 01.iso",
            "/Volumes/Recovery Discs/ThinkPad/ThinkPad T23/WIN2K - US (2001-07)/32P7176 - 01.iso",
            false,
            500_000_000,
            100,
            100,
        ),
        make_entry(
            ".DS_Store",
            "/Volumes/Recovery Discs/ThinkPad/ThinkPad T23/.DS_Store",
            false,
            6_148,
            100,
            100,
        ),
        // 隐藏祖先目录中存在词边界文件名命中，验证开启 match_path 后绝不越级排在可见直属子目录前面
        make_entry("lokii-learn", "/Users/dev/lokii-learn", true, 0, 200, 200),
        make_entry("burrow", "/Users/dev/lokii-learn/burrow", true, 0, 200, 200),
        make_entry("README.md", "/Users/dev/lokii-learn/burrow/README.md", false, 500, 200, 200),
        make_entry(
            "-Users-dev-lokii-learn-cache",
            "/Users/dev/.claude/projects/-Users-dev-lokii-learn-cache",
            true,
            0,
            200,
            200,
        ),
    ]);

    // 1. match_path = false：严格纯文件名匹配，搜 `thinkpad t23` 只命中 `ThinkPad T23`，无 `.iso` 父路径杂音
    let off = run_query(
        &store,
        "thinkpad t23",
        SearchMode::Auto,
        false,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let off_paths: Vec<&str> = off.iter().map(|r| r.entry.path.as_str()).collect();
    assert_eq!(off_paths, vec!["/Volumes/Recovery Discs/ThinkPad/ThinkPad T23"]);

    // 2. match_path = true：顺序无关 AND，展开目录下全部 7 项，且严格维持
    //    精确目录 > 含 T23 文件名混合命中 > 可见直属子目录 > 深层纯父路径文件 > 隐藏文件
    for q in ["thinkpad t23", "t23 thinkpad"] {
        let on = run_query(
            &store,
            q,
            SearchMode::Auto,
            true,
            CaseSensitivity::Auto,
            SearchSort::Relevance,
            50,
        );
        assert_valid_highlights(&on);
        assert_eq!(on.len(), 7, "query={q:?} should expand all 7 entries");
        let pos = |suffix: &str| {
            on.iter()
                .position(|r| r.entry.path.ends_with(suffix))
                .unwrap_or_else(|| panic!("missing {suffix}"))
        };
        assert!(pos("/ThinkPad T23") < pos("/T23W2KGR1.iso"));
        assert!(pos("/T23W2KGR1.iso") < pos("/WIN2K - US (2001-07)"));
        assert!(pos("/WIN2K - US (2001-07)") < pos("/32P7176 - 01.iso"));
        assert!(pos("/32P7176 - 01.iso") < pos("/.DS_Store"));
    }

    // 3. 隐藏祖先目录里的词边界文件名命中不得排在可见直属子目录与可见后代前面
    let learn_on = run_query(
        &store,
        "lokii-learn",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&learn_on);
    let pos_l = |p: &str| learn_on.iter().position(|r| r.entry.path == p).unwrap();
    assert!(pos_l("/Users/dev/lokii-learn") < pos_l("/Users/dev/lokii-learn/burrow"));
    assert!(
        pos_l("/Users/dev/lokii-learn/burrow")
            < pos_l("/Users/dev/.claude/projects/-Users-dev-lokii-learn-cache"),
        "visible direct child must rank above hidden-ancestor filename hit: {:?}",
        learn_on
            .iter()
            .map(|r| (&r.entry.path, r.score))
            .collect::<Vec<_>>()
    );
    assert!(
        pos_l("/Users/dev/lokii-learn/burrow/README.md")
            < pos_l("/Users/dev/.claude/projects/-Users-dev-lokii-learn-cache"),
        "visible descendant must rank above hidden-ancestor filename hit"
    );
}

#[test]
fn path_variants_tilde_slashes_aliases_root_anchoring_and_apfs_parent_case() {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/Users/dev".to_string());
    let home_trim = home.trim_end_matches('/');

    let mut entries = vec![
        make_entry("Projects", &format!("{home_trim}/Projects"), true, 0, 100, 100),
        make_entry(
            "main.rs",
            &format!("{home_trim}/Projects/lokii/main.rs"),
            false,
            100,
            100,
            100,
        ),
        make_entry("Desktop", "/Users/dev/Desktop", true, 0, 100, 100),
        make_entry(
            "report.pdf",
            "/Users/dev/Desktop/report.pdf",
            false,
            200,
            100,
            100,
        ),
        make_entry("Downloads", "/Users/dev/Downloads", true, 0, 100, 100),
        make_entry(
            "archive.zip",
            "/Users/dev/Downloads/archive.zip",
            false,
            300,
            100,
            100,
        ),
        make_entry("alice", "/Users/alice", true, 0, 100, 100),
        make_entry(
            "notes.txt",
            "/Users/alice/notes.txt",
            false,
            400,
            100,
            100,
        ),
        make_entry(
            "backup_notes.txt",
            "/Volumes/Backup/Users/alice/notes.txt",
            false,
            400,
            100,
            100,
        ),
        // APFS 大小写不敏感父目录：父路径为小写 `desktop`，文件名为大写 `README.md`
        make_entry("desktop_lower", "/Users/apfs/desktop", true, 0, 100, 100),
        make_entry(
            "README.md",
            "/Users/apfs/desktop/README.md",
            false,
            500,
            100,
            100,
        ),
    ];
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let store = build_store(entries);

    // 1. `~` 展开 + `///` 多斜杠归一
    let tilde_res = run_query(
        &store,
        "~///Projects/lokii",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert_valid_highlights(&tilde_res);
    assert!(
        tilde_res
            .iter()
            .any(|r| r.entry.path == format!("{home_trim}/Projects/lokii/main.rs")),
        "~/Projects/lokii must expand home and collapse ///: {:?}",
        tilde_res.iter().map(|r| &r.entry.path).collect::<Vec<_>>()
    );

    // 2. 中英系统目录别名 (`桌面/report` / `下载/`)
    let alias_desktop = run_query(
        &store,
        "桌面/report",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert!(
        alias_desktop
            .iter()
            .any(|r| r.entry.path == "/Users/dev/Desktop/report.pdf"),
        "桌面/report must match Desktop/report.pdf"
    );

    let alias_dl = run_query(
        &store,
        "下载/",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert!(
        alias_dl
            .iter()
            .any(|r| r.entry.path == "/Users/dev/Downloads/archive.zip"),
        "下载/ must match Downloads/*"
    );

    // 3. 前导 `/` 根路径绝对锚定，绝不匹配 `/Volumes/Backup/Users/alice/...`
    let abs_res = run_query(
        &store,
        "/Users/alice",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    let abs_paths: HashSet<&str> = abs_res.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(abs_paths.contains("/Users/alice/notes.txt"));
    assert!(
        !abs_paths.contains("/Volumes/Backup/Users/alice/notes.txt"),
        "leading / must anchor to filesystem root"
    );

    // 4. Auto 模式（非显式锁定）下含大写路径段 `Desktop/README` 可容错匹配小写 APFS 父目录 `/Users/apfs/desktop/README.md`，
    //    而显式锁定 CaseSensitivity::Sensitive 时严格拒绝小写父目录。
    let apfs_auto = run_query(
        &store,
        "Desktop/README",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert!(
        apfs_auto
            .iter()
            .any(|r| r.entry.path == "/Users/apfs/desktop/README.md"),
        "Auto mode must tolerate APFS parent case difference for Desktop/README"
    );

    let apfs_locked = run_query(
        &store,
        "Desktop/README",
        SearchMode::Auto,
        true,
        CaseSensitivity::Sensitive,
        SearchSort::Relevance,
        20,
    );
    assert!(
        !apfs_locked
            .iter()
            .any(|r| r.entry.path == "/Users/apfs/desktop/README.md"),
        "Explicitly locked Sensitive mode must reject lowercase parent desktop/"
    );
}

#[test]
fn shard_drift_posix_colon_and_live_read_dir_fallback_under_match_path() {
    use lokii_core::search::{search_shards, SearchShard};

    // 1. search_shards 卷名漂移改写（配置路径 /Volumes/Share -> 实际挂载路径 /Volumes/Share-1）
    let drifted_idx = CompactIndex::from_entries(vec![
        make_entry(
            "Projects",
            "/Volumes/Share-1/Projects",
            true,
            0,
            100,
            100,
        ),
        make_entry(
            "doc.txt",
            "/Volumes/Share-1/Projects/doc.txt",
            false,
            128,
            100,
            100,
        ),
    ])
    .unwrap();
    let shards = vec![SearchShard {
        index: &drifted_idx,
        configured_path: Some("/Volumes/Share"),
        active_path: Some("/Volumes/Share-1"),
        volume_name: Some("Share"),
        is_offline: false,
    }];
    let drift_req = SearchRequest {
        query: "/Volumes/Share/Projects/doc.txt",
        mode: SearchMode::Auto,
        filter: QueryFilter::default(),
        case_sensitivity: CaseSensitivity::Auto,
        max_results: 10,
        sort: SearchSort::Relevance,
        match_path: true,
    };
    let drift_out = search_shards(&shards, &drift_req, false);
    assert_eq!(drift_out.results.len(), 1);
    assert_eq!(
        drift_out.results[0].result.entry.path,
        "/Volumes/Share-1/Projects/doc.txt"
    );

    // 2. POSIX 冒号转义回退（索引中文件名为 `AC:DC_live.mp3`，查询 `AC/DC`）
    let colon_store = build_store(vec![make_entry(
        "AC:DC_live.mp3",
        "/Users/music/AC:DC_live.mp3",
        false,
        256,
        100,
        100,
    )]);
    let colon_res = run_query(
        &colon_store,
        "AC/DC",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        10,
    );
    assert_eq!(colon_res.len(), 1);
    assert_eq!(colon_res[0].entry.name, "AC:DC_live.mp3");

    // 3. 未索引绝对路径目录的 fallback_read_dir 兜底列举
    let tmp = tempfile::tempdir().unwrap();
    let unindexed_file = tmp.path().join("unindexed_marker.txt");
    std::fs::write(&unindexed_file, b"ok").unwrap();
    let dir_str = tmp.path().to_str().unwrap();
    let empty_store = build_store(Vec::new());
    let live_query = format!("{dir_str}/");
    let live_res = run_query(
        &empty_store,
        &live_query,
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert!(
        live_res.iter().any(|r| r.entry.name == "unindexed_marker.txt"),
        "fallback_read_dir must list unindexed directory under match_path=true: {live_res:?}"
    );
}

#[test]
fn cross_boundary_regex_and_anchors_in_match_path_mode() {
    let store = build_store(sample_entries());

    // 1. 不含字面 `/` 但跨目录/字符类/锚点的正则必须扫描完整路径且通道 1 不误放行锚点
    for (q, must_hit, must_miss) in [
        ("regex:docs.*report", "/Users/dev/docs/2026/report.pdf", "/Users/dev/design/spec.md"),
        ("regex:docs.+pdf", "/Users/dev/docs/2026/report.pdf", "/Users/dev/docs/readme.md"),
        (r"regex:src\S+main", "/Users/dev/lokii/src/main.rs", "/Users/dev/docs/readme.md"),
        // `\W` 在非字面 `/` 下亦可匹配目录分隔符 `/`（跨 `docs` 与 `2026` 目录段）
        (r"regex:docs\W2026", "/Users/dev/docs/2026", "/Users/dev/design/spec.md"),
        // `regex:^docs` 锚定整个路径起始（以 `/` 开头），`/Users/dev/other/docs_guide.txt` 绝不能命中
        ("regex:^docs", "/Users/dev/other/docs_guide.txt", "/Users/dev/other/docs_guide.txt"),
    ] {
        let res = run_query(
            &store,
            q,
            SearchMode::Regex,
            true,
            CaseSensitivity::Auto,
            SearchSort::Relevance,
            50,
        );
        assert_valid_highlights(&res);
        let paths: HashSet<&str> = res.iter().map(|r| r.entry.path.as_str()).collect();
        if q != "regex:^docs" {
            assert!(paths.contains(must_hit), "query {q} missing {must_hit}: {paths:?}");
        } else {
            assert!(
                paths.is_empty(),
                "start-anchored ^docs must match full path start and return empty here: {paths:?}"
            );
        }
        assert!(!paths.contains(must_miss), "query {q} should not match {must_miss}");
    }
}

#[test]
fn root_wildcard_parallel_glob_and_raw_path_in_wildcard_regex() {
    let mut entries = sample_entries();
    entries.push(make_entry("RootGuide.md", "/RootGuide.md", false, 512, 100, 100));
    entries.push(make_entry("Applications", "/Applications", true, 0, 100, 100));
    // name 与 basename(path) 不同的 raw_path 别名记录
    entries.push(make_entry("AppAlias", "/System/RealBundle.app", true, 0, 200, 200));

    // 生成 MmapV7 并测试根级单斜杠通配符、`**/docs/**/*.rs` 并行通配符、raw_path 通配符与正则
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("root_wild_v7.cache");
    let heap_idx = CompactIndex::from_entries(entries).unwrap();
    save_compact(&heap_idx, None, &v7_path).unwrap();
    let (mmap_idx, _) = load_compact(&v7_path).unwrap();

    let heap_store = IndexStore::new();
    heap_store.replace_compact(heap_idx);
    heap_store.warm_query_index();

    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(mmap_idx);
    mmap_store.warm_query_index();

    for (q, mode, expected) in [
        ("/*.md", SearchMode::Wildcard, "/RootGuide.md"),
        ("/App*", SearchMode::Wildcard, "/Applications"),
        ("**/docs/**/*.rs", SearchMode::Wildcard, "/Users/dev/docs/a/b/nested.rs"),
        ("*AppAlias*", SearchMode::Wildcard, "/System/RealBundle.app"),
        ("regex:Real.*\\.app", SearchMode::Regex, "/System/RealBundle.app"),
        ("regex:AppAlias", SearchMode::Regex, "/System/RealBundle.app"),
    ] {
        let h = run_query(&heap_store, q, mode, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
        let m = run_query(&mmap_store, q, mode, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
        assert_valid_highlights(&h);
        assert_valid_highlights(&m);
        let h_paths: Vec<&str> = h.iter().map(|r| r.entry.path.as_str()).collect();
        let m_paths: Vec<&str> = m.iter().map(|r| r.entry.path.as_str()).collect();
        assert_eq!(h_paths, m_paths, "Heap vs MmapV7 mismatch for {q}");
        assert!(h_paths.contains(&expected), "query {q} expected {expected}, got {h_paths:?}");
    }

    // `/*.md` 不得匹配深层目录 `/Users/dev/docs/readme.md`
    let root_md = run_query(&heap_store, "/*.md", SearchMode::Wildcard, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    assert_eq!(
        root_md.iter().map(|r| r.entry.path.as_str()).collect::<Vec<_>>(),
        vec!["/RootGuide.md"]
    );
}

#[test]
fn disjunction_and_strict_hidden_demotion_across_channels() {
    let mut entries = sample_entries();
    entries.push(make_entry("docs_report.tar.gz", "/Users/dev/other/docs_report.tar.gz", false, 5_000, 100, 100));
    entries.push(make_entry("hidden_pkg.tar.gz", "/Users/dev/.hidden/hidden_pkg.tar.gz", false, 6_000, 100, 100));
    entries.push(make_entry("visible_child.rs", "/Users/dev/docs/visible_child.rs", false, 200, 100, 100));
    entries.push(make_entry("hidden.rs", "/Users/dev/.hidden/hidden.rs", false, 9_000, 100, 100));
    entries.push(make_entry("rs", "/Users/dev/.cache/rs", false, 10, 100, 100));
    entries.push(make_entry(".foobar", "/Users/dev/docs/.foobar", false, 10, 100, 100));
    entries.push(make_entry("hidden_src", "/Users/dev/.hidden/lokii/src", true, 0, 100, 100));
    let store = build_store(entries);

    // 1. OR 中未命中已知扩展名表的点前缀词（`.foobar`）绝不能被当成“空扩展名”丢弃，避免整条子句退化为纯 `docs`
    let dot_or = run_query(
        &store,
        "docs .foobar | design",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let dot_or_paths: HashSet<&str> = dot_or.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(dot_or_paths.contains("/Users/dev/docs/.foobar"));
    assert!(dot_or_paths.contains("/Users/dev/design/spec.md"));
    assert!(
        !dot_or_paths.contains("/Users/dev/docs/readme.md"),
        "unresolved .foobar must stay in docs AND clause rather than expanding all of docs"
    );

    // 2. `.rs | docs` 与 `rs | docs`：隐藏 `.hidden/hidden.rs` 与隐藏 FullExact `.cache/rs` 均严格低于可见 `docs/readme.md`
    let ext_or = run_query(
        &store,
        ".rs | docs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let pos_eo = |p: &str| ext_or.iter().position(|r| r.entry.path == p).unwrap();
    assert!(
        pos_eo("/Users/dev/docs/readme.md") < pos_eo("/Users/dev/.hidden/hidden.rs"),
        "visible docs child must outrank hidden .rs in OR disjunction"
    );

    let kw_or = run_query(
        &store,
        "rs | docs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let pos_ko = |p: &str| kw_or.iter().position(|r| r.entry.path == p).unwrap();
    assert!(
        pos_ko("/Users/dev/docs/readme.md") < pos_ko("/Users/dev/.cache/rs"),
        "visible docs child must outrank hidden FullExact `rs` in OR disjunction"
    );

    // 3. `in:docs | in:design` 的 scope 高亮填充到 parent_match_positions
    let scope_or = run_query(
        &store,
        "in:docs | in:design",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&scope_or);
    let spec = scope_or.iter().find(|r| r.entry.path == "/Users/dev/design/spec.md").unwrap();
    assert!(
        !spec.parent_match_positions.is_empty(),
        "in:design in OR disjunction must highlight scope in parent_match_positions"
    );

    // 4. `.rs` 与复合扩展名 `.tar.gz` 均维持严格隐藏降权（可见项排在隐藏项之前）
    for (q, vis, hid) in [
        (".rs", "/Users/dev/docs/visible_child.rs", "/Users/dev/.hidden/hidden.rs"),
        (".tar.gz", "/Users/dev/other/docs_report.tar.gz", "/Users/dev/.hidden/hidden_pkg.tar.gz"),
    ] {
        let res = run_query(
            &store,
            q,
            SearchMode::Auto,
            true,
            CaseSensitivity::Auto,
            SearchSort::Relevance,
            20,
        );
        let p = |path: &str| res.iter().position(|r| r.entry.path == path).unwrap();
        assert!(p(vis) < p(hid), "{q}: visible {vis} must outrank hidden {hid}");
    }

    // 5. 通道 1（仅名称匹配）也必须在 match_path = true 下对隐藏 FullExact 严格降权，不能挤掉可见 Substring
    let rs_word = run_query(
        &store,
        "rs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let pos_rs = |p: &str| rs_word.iter().position(|r| r.entry.path == p).unwrap();
    assert!(
        pos_rs("/Users/dev/lokii/src/main.rs") < pos_rs("/Users/dev/.cache/rs"),
        "visible filename hit must outrank hidden FullExact `.cache/rs` when match_path=true"
    );

    // 6. 通道 2 单斜杠隐藏目录命中 `.hidden/lokii/src` 严格排在可见 `/Users/dev/lokii/src/main.rs` 之后
    let slash_hid = run_query(
        &store,
        "lokii/src",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let pos_sh = |p: &str| slash_hid.iter().position(|r| r.entry.path == p).unwrap();
    assert!(
        pos_sh("/Users/dev/lokii/src/main.rs") < pos_sh("/Users/dev/.hidden/lokii/src"),
        "visible /Users/dev/lokii/src/main.rs must outrank hidden .hidden/lokii/src"
    );
}

#[test]
fn large_scale_adaptive_name_first_and_parallel_sort_parity() {
    // 构造 > 12,000 条 `/Users/...` 下的条目以越过 ADAPTIVE_NAME_FIRST_THRESHOLD (8_192)
    let mut entries = Vec::with_capacity(12_050);
    entries.push(make_entry("Users", "/Users", true, 0, 100, 100));
    for g in 0..24 {
        let dir_path = format!("/Users/group_{g:02}");
        entries.push(make_entry(&format!("group_{g:02}"), &dir_path, true, 0, 100, 100));
        for i in 0..500 {
            let is_target = g == 12 && i == 250;
            let name = if is_target {
                "annual_report_2026.pdf".to_string()
            } else {
                format!("asset_{g:02}_{i:04}.dat")
            };
            let path = format!("{dir_path}/{name}");
            let size = ((g * 500 + i) as u64) * 10 + if is_target { 999_999 } else { 1 };
            entries.push(make_entry(&name, &path, false, size, 1_700_000_000 + i as u64, 1_600_000_000));
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("large_match_path_v7.cache");
    let heap_idx = CompactIndex::from_entries(entries).unwrap();
    save_compact(&heap_idx, None, &v7_path).unwrap();
    let (mmap_idx, _) = load_compact(&v7_path).unwrap();

    let heap_store = IndexStore::new();
    heap_store.replace_compact(heap_idx);
    heap_store.warm_query_index();

    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(mmap_idx);
    mmap_store.warm_query_index();

    // 1. 宽泛前缀 + 稀缺词：`Users report`（触发 Channel 2a 列式名表优先路径）
    let h_hit = run_query(&heap_store, "Users report", SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::Relevance, 10);
    let m_hit = run_query(&mmap_store, "Users report", SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::Relevance, 10);
    assert_eq!(h_hit.len(), 1);
    assert_eq!(h_hit[0].entry.path, "/Users/group_12/annual_report_2026.pdf");
    assert_eq!(m_hit.len(), 1);
    assert_eq!(m_hit[0].entry.path, h_hit[0].entry.path);
    assert_valid_highlights(&m_hit);

    // 2. 宽泛前缀 + 不存在词：`Users nonexistent_xyz` 快速归零
    let none_res = run_query(&mmap_store, "Users nonexistent_xyz", SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::Relevance, 10);
    assert!(none_res.is_empty());

    // 3. 大规模 Channel 2b SizeDesc 并行 Top-K：Heap 与 MmapV7 严格一致
    let h_size = run_query(&heap_store, "Users", SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::SizeDesc, 15);
    let m_size = run_query(&mmap_store, "Users", SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::SizeDesc, 15);
    assert_eq!(h_size.len(), 15);
    assert_eq!(h_size[0].entry.path, "/Users/group_12/annual_report_2026.pdf");
    let h_paths: Vec<&str> = h_size.iter().map(|r| r.entry.path.as_str()).collect();
    let m_paths: Vec<&str> = m_size.iter().map(|r| r.entry.path.as_str()).collect();
    assert_eq!(h_paths, m_paths);
}

#[test]
fn scoped_in_subtree_and_anchored_regex_pruning_preserve_exact_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let v7_path = dir.path().join("scoped_regex_v7.cache");
    let entries = sample_entries();

    let heap_idx = CompactIndex::from_entries(entries).unwrap();
    save_compact(&heap_idx, None, &v7_path).unwrap();
    let (mmap_idx, _) = load_compact(&v7_path).unwrap();

    let heap_store = IndexStore::new();
    heap_store.replace_compact(heap_idx);
    heap_store.warm_query_index();

    let mmap_store = IndexStore::new();
    mmap_store.replace_compact(mmap_idx);
    mmap_store.warm_query_index();

    // 1. 纯作用域 `in:/Users/dev/docs`（空正词元）仅命中子树并带 scope 高亮，且 Heap/MmapV7 严格一致
    let h_scope_only = run_query(
        &heap_store,
        "in:/Users/dev/docs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    let m_scope_only = run_query(
        &mmap_store,
        "in:/Users/dev/docs",
        SearchMode::Auto,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        50,
    );
    assert_valid_highlights(&h_scope_only);
    assert_valid_highlights(&m_scope_only);
    let scope_paths: HashSet<&str> = h_scope_only.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(scope_paths.contains("/Users/dev/docs/readme.md"));
    assert!(scope_paths.contains("/Users/dev/docs/2026/report.pdf"));
    assert!(!scope_paths.contains("/Users/dev/design/spec.md"));
    assert_eq!(
        h_scope_only.iter().map(|r| (&r.entry.path, r.score.to_bits(), &r.parent_match_positions)).collect::<Vec<_>>(),
        m_scope_only.iter().map(|r| (&r.entry.path, r.score.to_bits(), &r.parent_match_positions)).collect::<Vec<_>>(),
    );
    assert!(!h_scope_only[0].parent_match_positions.is_empty());

    // 2. `in:/Users/dev/docs report` 与 `in:/Users/dev/docs readme`：子树内通道 1 与通道 2 协同且 Heap/MmapV7 一致
    for q in ["in:/Users/dev/docs report", "in:/Users/dev/docs readme"] {
        let h = run_query(&heap_store, q, SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
        let m = run_query(&mmap_store, q, SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
        assert_valid_highlights(&h);
        assert_valid_highlights(&m);
        assert_eq!(
            h.iter().map(|r| (&r.entry.path, r.score.to_bits(), &r.match_positions, &r.parent_match_positions)).collect::<Vec<_>>(),
            m.iter().map(|r| (&r.entry.path, r.score.to_bits(), &r.match_positions, &r.parent_match_positions)).collect::<Vec<_>>(),
        );
    }
    let scoped_rep = run_query(&mmap_store, "in:/Users/dev/docs report", SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    assert_eq!(scoped_rep[0].entry.path, "/Users/dev/docs/2026/report.pdf");

    // 3. 起始锚定正则前缀剪枝与边界守卫：
    //    - `regex:^/Users/dev/docs/.*\.md$` 命中 docs 下的 `.md`
    let anchored_abs = run_query(
        &mmap_store,
        r"regex:^/Users/dev/docs/.*\.md$",
        SearchMode::Regex,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert_valid_highlights(&anchored_abs);
    let abs_paths: HashSet<&str> = anchored_abs.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(abs_paths.contains("/Users/dev/docs/readme.md"));
    assert!(abs_paths.contains("/Users/dev/docs/archive/old.md"));
    assert!(!abs_paths.contains("/Users/dev/design/spec.md"));

    //    - `regex:^file_00` 不含 `/` 且起始锚定，全 `/...` 索引下不得误命中
    let anchored_miss = run_query(
        &mmap_store,
        "regex:^docs",
        SearchMode::Regex,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert!(anchored_miss.is_empty());

    //    - `regex:^docs|^/Users/dev/design` 含顶层 `|`，绝不可按首个分支过度剪枝导致遗漏第二个分支
    let anchored_alt = run_query(
        &mmap_store,
        "regex:^docs|^/Users/dev/design",
        SearchMode::Regex,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    let alt_paths: HashSet<&str> = anchored_alt.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(alt_paths.contains("/Users/dev/design/spec.md"));

    //    - `regex:^x?/` 首个字符可选（`?`），绝不可按 `x` 剪枝导致漏掉 `/`
    let anchored_opt = run_query(
        &mmap_store,
        "regex:^x?/Users/dev/design/spec\\.md$",
        SearchMode::Regex,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        20,
    );
    assert_eq!(
        anchored_opt.iter().map(|r| r.entry.path.as_str()).collect::<Vec<_>>(),
        vec!["/Users/dev/design/spec.md"]
    );
}

#[test]
fn full_path_audit_regressions_nfd_regex_wildcards_case_and_preview() {
    let mut entries = sample_entries();
    entries.push(make_entry("Cafe.txt", "/Users/Dev/Cafe\u{0301}Dir/notes.txt", false, 100, 100, 100));
    entries.push(make_entry("sub.rs", "/Users/dev/repo/src/nested/sub.rs", false, 100, 100, 100));
    entries.push(make_entry("top.rs", "/Users/dev/repo/src/top.rs", false, 100, 100, 100));
    entries.push(make_entry("TopApp.rs", "/Users/dev/repo/src/TopApp.rs", false, 100, 100, 100));
    entries.push(make_entry("topapp.rs", "/Users/dev/repo/src/topapp.rs", false, 100, 100, 100));
    entries.push(make_entry("SubApp.rs", "/Users/dev/repo/src/nested/SubApp.rs", false, 100, 100, 100));
    entries.push(make_entry("config", "/Users/dev/repo/.git/config", false, 100, 100, 100));
    entries.push(make_entry("Report.txt", "/Users/dev/UpperDir/Report.txt", false, 100, 100, 100));
    let store = build_store(entries);

    // 1. preview_query_flags mirrors dispatch disjunction routing even with `/foo/ | bar`.
    let flags = preview_query_flags("docs/readme | design/spec", SearchMode::Auto);
    assert!(flags.has_path_syntax);
    let slash_disj_flags = preview_query_flags("/foo/ | bar", SearchMode::Auto);
    assert!(!slash_disj_flags.has_regex_sugar);
    assert!(slash_disj_flags.has_path_syntax);

    // 2. Wildcard slash glob: `repo/src/*.rs` matches direct child only, `repo/src/**/*.rs` matches nested too.
    let single_lvl = run_query(&store, "repo/src/*.rs", SearchMode::Wildcard, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    let single_paths: HashSet<_> = single_lvl.iter().map(|r| r.entry.path.as_str()).collect();
    assert_eq!(
        single_paths,
        HashSet::from([
            "/Users/dev/repo/src/top.rs",
            "/Users/dev/repo/src/TopApp.rs",
            "/Users/dev/repo/src/topapp.rs",
        ])
    );

    let multi_lvl = run_query(&store, "repo/src/**/*.rs", SearchMode::Wildcard, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    let multi_paths: HashSet<_> = multi_lvl.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(multi_paths.contains("/Users/dev/repo/src/top.rs"));
    assert!(multi_paths.contains("/Users/dev/repo/src/nested/sub.rs"));

    // Smart Case `**/` glob (lowercase dir, uppercase name) must match both 0 and 1+ subdir levels while enforcing name case.
    let smart_app = run_query(&store, "repo/src/**/*App.rs", SearchMode::Wildcard, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    let smart_app_paths: HashSet<_> = smart_app.iter().map(|r| r.entry.path.as_str()).collect();
    assert_eq!(
        smart_app_paths,
        HashSet::from([
            "/Users/dev/repo/src/TopApp.rs",
            "/Users/dev/repo/src/nested/SubApp.rs",
        ])
    );
    let smart_top = run_query(&store, "repo/src/**/Top*.rs", SearchMode::Wildcard, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    let smart_top_paths: Vec<_> = smart_top.iter().map(|r| r.entry.path.as_str()).collect();
    assert_eq!(smart_top_paths, vec!["/Users/dev/repo/src/TopApp.rs"]);

    // 3. NFD parent path matched by NFC regex and projected safely to original UTF-8 spans.
    let nfd_res = run_query(&store, "regex:CaféDir/notes", SearchMode::Regex, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    assert_eq!(nfd_res.len(), 1);
    assert_eq!(nfd_res[0].entry.path, "/Users/Dev/Cafe\u{0301}Dir/notes.txt");
    assert_valid_highlights(&nfd_res);

    // 4. Case-sensitive slash query respects upper-case directory segment.
    let cs_hit = run_query(&store, "UpperDir/Report.txt", SearchMode::Auto, true, CaseSensitivity::Sensitive, SearchSort::Relevance, 20);
    assert_eq!(cs_hit.len(), 1);
    let cs_miss = run_query(&store, "upperdir/Report.txt", SearchMode::Auto, true, CaseSensitivity::Sensitive, SearchSort::Relevance, 20);
    assert!(cs_miss.is_empty());

    // 5. Hidden `in:.git` scope targets hidden entries without false penalty.
    let git_res = run_query(&store, "in:.git config", SearchMode::Auto, true, CaseSensitivity::Auto, SearchSort::Relevance, 20);
    assert!(git_res.iter().any(|r| r.entry.path == "/Users/dev/repo/.git/config"));
}

#[test]
fn match_path_regex_highlights_explicit_capture_groups() {
    let entries = vec![
        make_entry("prefix_42_suffix.txt", "/Users/dev/run_7/prefix_42_suffix.txt", false, 128, 100, 100),
        make_entry("other_99.txt", "/Users/dev/docs/other_99.txt", false, 64, 90, 90),
    ];
    let store = build_store(entries);

    let name_res = run_query(
        &store,
        r"regex:prefix_(\d+)_suffix",
        SearchMode::Regex,
        false,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        10,
    );
    let path_res = run_query(
        &store,
        r"regex:prefix_(\d+)_suffix",
        SearchMode::Regex,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        10,
    );
    assert_eq!(name_res.len(), 1);
    assert_eq!(path_res.len(), 1);
    assert_eq!(name_res[0].match_positions, vec![(7, 9)]);
    assert_eq!(path_res[0].match_positions, vec![(7, 9)]);

    let cross_res = run_query(
        &store,
        r"regex:run_(\d+)/prefix_(\d+)_suffix",
        SearchMode::Regex,
        true,
        CaseSensitivity::Auto,
        SearchSort::Relevance,
        10,
    );
    assert_eq!(cross_res.len(), 1);
    assert_valid_highlights(&cross_res);
    let item = &cross_res[0];
    let parent = item.entry.path.rsplit_once('/').unwrap().0;
    let parent_hl: Vec<&str> = item
        .parent_match_positions
        .iter()
        .map(|&(s, e)| &parent[s..e])
        .collect();
    let name_hl: Vec<&str> = item
        .match_positions
        .iter()
        .map(|&(s, e)| &item.entry.name[s..e])
        .collect();
    assert_eq!(parent_hl, vec!["7"]);
    assert_eq!(name_hl, vec!["42"]);
}
