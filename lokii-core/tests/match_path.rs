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
