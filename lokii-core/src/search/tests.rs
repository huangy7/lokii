use super::*;
use super::dispatch::*;
use super::matching::*;
use super::multi::*;
use super::plan::*;

#[test]
fn test_detect_mode_wildcard_star() {
    assert_eq!(detect_mode("*.pdf"), SearchMode::Wildcard);
}

#[test]
fn test_detect_mode_wildcard_question() {
    assert_eq!(detect_mode("test??.rs"), SearchMode::Wildcard);
}

#[test]
fn test_detect_mode_regex() {
    assert_eq!(detect_mode("regex:^main"), SearchMode::Regex);
}

#[test]
fn test_detect_mode_auto() {
    assert_eq!(detect_mode("main"), SearchMode::Auto);
}

#[test]
fn test_detect_mode_empty() {
    assert_eq!(detect_mode(""), SearchMode::Auto);
}

#[test]
fn test_detect_mode_or_pipe_overrides_wildcard() {
    assert_eq!(detect_mode("*.png | *.jpg"), SearchMode::Auto);
}

#[test]
fn test_dispatch_substring_mode() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "main.rs".to_string(),
        path: "/src/main.rs".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "rs".to_string(),
    }]);
    let (results, error) = dispatch(&store, "main", SearchMode::Substring, 500);
    assert!(error.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "main.rs");
    assert_eq!(results[0].search_mode, SearchMode::Substring);
}

#[test]
fn test_dispatch_auto_mode_uses_substring() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "main.rs".to_string(),
        path: "/src/main.rs".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "rs".to_string(),
    }]);
    let (results, error) = dispatch(&store, "main", SearchMode::Auto, 500);
    assert!(error.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].search_mode, SearchMode::Substring);
}

#[test]
fn test_dispatch_fuzzy_mode_extends_auto() {
    let store = IndexStore::new();
    let entry = |name: &str| crate::indexer::FileEntry {
        name: name.to_string(),
        path: format!("/docs/{name}"),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: name.rsplit_once('.').map(|(_, e)| e.to_string()).unwrap_or_default(),
    };
    store.replace(vec![entry("z_u_o_y_e.md"), entry("作业.docx"), entry("zuoye.txt")]);
    let (results, error) = dispatch(&store, "zuoye", SearchMode::Fuzzy, 500);
    assert!(error.is_none());
    let names: Vec<_> = results.iter().map(|r| r.entry.name.as_str()).collect();
    assert_eq!(names.len(), 3, "no duplicates, nothing dropped: {names:?}");
    assert!(names[..2].contains(&"作业.docx"), "pinyin hit kept and ranked first: {names:?}");
    assert!(names[..2].contains(&"zuoye.txt"));
    assert_eq!(names[2], "z_u_o_y_e.md", "subsequence-only hit appended last");
}

#[test]
fn test_dispatch_auto_mode_dotfile_prefix() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: ".gitignore".to_string(),
            path: "/project/.gitignore".to_string(),
            is_dir: false,
            size: 100,
            modified: 1700000000,
            created_at: 0,
            extension: "".to_string(),
        },
        crate::indexer::FileEntry {
            name: "test.gitignore".to_string(),
            path: "/project/test.gitignore".to_string(),
            is_dir: false,
            size: 200,
            modified: 1700000000,
            created_at: 0,
            extension: "gitignore".to_string(),
        },
    ]);
    let (results, error) = dispatch(&store, ".giti", SearchMode::Auto, 500);
    assert!(error.is_none());
    let names: Vec<_> = results.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(names.contains(&".gitignore"));
    assert!(names.contains(&"test.gitignore"));
}

#[test]
fn test_multi_term_inferred_ext_fallback_to_query() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "main.rs".to_string(),
            path: "/project/main.rs".to_string(),
            is_dir: false,
            size: 1000,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "myproject.custom_hidden".to_string(),
            path: "/project/myproject.custom_hidden".to_string(),
            is_dir: false,
            size: 500,
            modified: 1700000000,
            created_at: 0,
            extension: "custom_hidden".to_string(),
        },
    ]);

    // 1. 已知合法扩展名：正常作为过滤修饰符
    let (results_known, err_known) = dispatch(&store, "main .rs", SearchMode::Auto, 500);
    assert!(err_known.is_none());
    assert_eq!(results_known.len(), 1);
    assert_eq!(results_known[0].entry.name, "main.rs");

    // 2. 独立推断的生僻/未知扩展名前缀（索引中查无此扩展名）：安全归还为普通检索词，避免误将搜索结果清空
    let (results_unknown, err_unknown) = dispatch(&store, "myproject .custom", SearchMode::Auto, 500);
    assert!(err_unknown.is_none());
    assert_eq!(results_unknown.len(), 1);
    assert_eq!(results_unknown[0].entry.name, "myproject.custom_hidden");

    // 3. 显式 ext: 语法：严格遵循显式强约束，查无该扩展名则正常返回空列表
    let (results_explicit, err_explicit) = dispatch(&store, "myproject ext:custom", SearchMode::Auto, 500);
    assert!(err_explicit.is_none());
    assert!(results_explicit.is_empty());
}

#[test]
fn test_dispatch_wildcard_mode() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "report.pdf".to_string(),
        path: "/report.pdf".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "pdf".to_string(),
    }]);
    let (results, error) = dispatch(&store, "*.pdf", SearchMode::Wildcard, 500);
    assert!(error.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "report.pdf");
    assert_eq!(results[0].search_mode, SearchMode::Wildcard);
}

#[test]
fn test_dispatch_regex_mode() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "main.rs".to_string(),
        path: "/src/main.rs".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "rs".to_string(),
    }]);
    let (results, error) = dispatch(&store, "regex:^main", SearchMode::Regex, 500);
    assert!(error.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "main.rs");
    assert_eq!(results[0].search_mode, SearchMode::Regex);
}

#[test]
fn test_dispatch_fuzzy_mode() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "main.rs".to_string(),
        path: "/src/main.rs".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "rs".to_string(),
    }]);
    let (results, error) = dispatch(&store, "mnrs", SearchMode::Fuzzy, 500);
    assert!(error.is_none());
    assert!(!results.is_empty(), "fuzzy should match mnrs to main.rs");
    assert_eq!(results[0].search_mode, SearchMode::Fuzzy);
}

#[test]
fn test_dispatch_auto_fallback_to_fuzzy() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "main.rs".to_string(),
        path: "/src/main.rs".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "rs".to_string(),
    }]);
    // "mnrs" won't match substring, in Auto mode it returns empty (no unexpected fuzzy fallback)
    let (results, error) = dispatch(&store, "mnrs", SearchMode::Auto, 500);
    assert!(error.is_none());
    assert!(results.is_empty(), "Auto mode should not silently fallback to fuzzy");

    // When explicit Fuzzy mode is selected, fuzzy matching works as expected
    let (fuzzy_results, fuzzy_error) = dispatch(&store, "mnrs", SearchMode::Fuzzy, 500);
    assert!(fuzzy_error.is_none());
    assert!(!fuzzy_results.is_empty(), "Explicit Fuzzy mode should match");
    assert_eq!(fuzzy_results[0].search_mode, SearchMode::Fuzzy);
}

#[test]
fn test_dispatch_auto_prefers_substring() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "main.rs".to_string(),
        path: "/src/main.rs".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "rs".to_string(),
    }]);
    // "main" matches substring, should NOT fallback to fuzzy
    let (results, error) = dispatch(&store, "main", SearchMode::Auto, 500);
    assert!(error.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].search_mode, SearchMode::Substring);
}

#[test]
fn test_advanced_search_result_serializes_camelcase() {
    let result = AdvancedSearchResult {
        entry: crate::indexer::FileEntry {
            name: "test.rs".to_string(),
            path: "/test.rs".to_string(),
            is_dir: false,
            size: 100,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        score: 0.75,
        match_positions: vec![(0, 4)],
        parent_match_positions: Vec::new(),
        search_mode: SearchMode::Substring,
    };
    let json = serde_json::to_string(&result).unwrap();
    assert!(
        json.contains("matchPositions"),
        "should have camelCase matchPositions"
    );
    assert!(
        json.contains("searchMode"),
        "should have camelCase searchMode"
    );
}

#[test]
fn test_dispatch_path_query_routes_to_path_search() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "main.rs".to_string(),
            path: "/project/src/main.rs".to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "main.rs".to_string(),
            path: "/other/pkg/main.rs".to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
    ]);

    let (results, err) = dispatch(&store, "src/main.rs", SearchMode::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.path, "/project/src/main.rs");
    assert!(!results[0].parent_match_positions.is_empty());
}

#[test]
fn test_dispatch_regex_preserves_slash() {
    let store = IndexStore::new();
    store.replace(vec![crate::indexer::FileEntry {
        name: "main.rs".to_string(),
        path: "/src/main.rs".to_string(),
        is_dir: false,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension: "rs".to_string(),
    }]);

    // regex: 模式即使含 / 也不被 path_search 拦截
    let (results, err) = dispatch(&store, "regex:main\\.rs", SearchMode::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
}

#[test]
fn test_search_with_file_type_filter() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "search_engine.rs".to_string(),
            path: "/src/search_engine.rs".to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "search_doc.md".to_string(),
            path: "/docs/search_doc.md".to_string(),
            is_dir: false,
            size: 2048,
            modified: 1700000000,
            created_at: 0,
            extension: "md".to_string(),
        },
    ]);

    let filter = QueryFilter {
        file_type: FileType::Code,
        custom_ext: None,
        ..Default::default()
    };
    let (results, _, err, _) =
        dispatch_with_filter(&store, "search", SearchMode::Auto, filter, CaseSensitivity::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "search_engine.rs");
}

#[test]
fn test_dispatch_type_doc_syntax() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "architecture.rs".to_string(),
            path: "/src/architecture.rs".to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "architecture.md".to_string(),
            path: "/docs/architecture.md".to_string(),
            is_dir: false,
            size: 2048,
            modified: 1700000000,
            created_at: 0,
            extension: "md".to_string(),
        },
    ]);

    let (results, err) = dispatch(&store, "architecture type:doc", SearchMode::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "architecture.md");
}

#[test]
fn test_fuzzy_with_file_type_filter() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "render_view.rs".to_string(),
            path: "/src/render_view.rs".to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "render_spec.md".to_string(),
            path: "/docs/render_spec.md".to_string(),
            is_dir: false,
            size: 2048,
            modified: 1700000000,
            created_at: 0,
            extension: "md".to_string(),
        },
    ]);

    // 检索 "rndrvw"，仅在 FileType::Code 下命中 render_view.rs
    let filter = QueryFilter {
        file_type: FileType::Code,
        custom_ext: None,
        ..Default::default()
    };
    let (results, _, err, _) =
        dispatch_with_filter(&store, "rndrvw", SearchMode::Fuzzy, filter, CaseSensitivity::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "render_view.rs");
}

#[test]
fn test_path_search_with_file_type_filter() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "component.rs".to_string(),
            path: "/workspace/src/component.rs".to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "component.md".to_string(),
            path: "/workspace/src/component.md".to_string(),
            is_dir: false,
            size: 2048,
            modified: 1700000000,
            created_at: 0,
            extension: "md".to_string(),
        },
    ]);

    let filter = QueryFilter {
        file_type: FileType::Code,
        custom_ext: None,
        ..Default::default()
    };
    let (results, _, err, _) =
        dispatch_with_filter(&store, "src/component", SearchMode::Auto, filter, CaseSensitivity::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "component.rs");
}

#[test]
fn test_inline_filter_overrides_passed_filter() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "pipeline.rs".to_string(),
            path: "/src/pipeline.rs".to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "pipeline.md".to_string(),
            path: "/docs/pipeline.md".to_string(),
            is_dir: false,
            size: 2048,
            modified: 1700000000,
            created_at: 0,
            extension: "md".to_string(),
        },
    ]);

    // 外部传入 Code，但查询字符串内联指定了 type:doc，应以查询内联指定为最高优先级
    let filter = QueryFilter {
        file_type: FileType::Code,
        custom_ext: None,
        ..Default::default()
    };
    let (results, _, err, _) =
        dispatch_with_filter(&store, "pipeline type:doc", SearchMode::Auto, filter, CaseSensitivity::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "pipeline.md");
}

#[test]
fn test_dispatch_with_size_filter() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "small.rs".to_string(),
            path: "/src/small.rs".to_string(),
            is_dir: false,
            size: 500,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
        crate::indexer::FileEntry {
            name: "large.rs".to_string(),
            path: "/src/large.rs".to_string(),
            is_dir: false,
            size: 50_000_000,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        },
    ]);

    let filter = QueryFilter {
        size_filter: SizeFilter {
            min_bytes: Some(10_000_000),
            max_bytes: None,
        },
        ..Default::default()
    };
    let (results, _, err, _) = dispatch_with_filter(&store, "rs", SearchMode::Auto, filter, CaseSensitivity::Auto, 10);
    assert!(err.is_none());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "large.rs");
}

#[test]
fn test_substring_mode_treats_metachars_literally() {
    let store = IndexStore::new();
    store.replace(vec![
        crate::indexer::FileEntry {
            name: "a|b.txt".to_string(),
            path: "/docs/a|b.txt".to_string(),
            is_dir: false,
            size: 100,
            modified: 1700000000,
            created_at: 0,
            extension: "txt".to_string(),
        },
        crate::indexer::FileEntry {
            name: "alpha.txt".to_string(),
            path: "/docs/alpha.txt".to_string(),
            is_dir: false,
            size: 100,
            modified: 1700000000,
            created_at: 0,
            extension: "txt".to_string(),
        },
    ]);

    // 在 Substring（纯字面量）模式下，"a|b" 仅匹配真正包含字面量 "a|b" 的文件名，不展开为并集查询
    let (results, _, err, effective_mode) = dispatch_with_filter(
        &store,
        "a|b",
        SearchMode::Substring,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    assert!(err.is_none());
    assert_eq!(effective_mode, SearchMode::Substring);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.name, "a|b.txt");
}

#[test]
fn test_map_norm_span_to_orig_grapheme_clusters() {
    // ASCII 快速路径
    assert_eq!(map_norm_span_to_orig("hello.txt", "hello.txt", 0, 5), Some((0, 5)));

    // 土耳其语 'İ' (0..2) -> "i\u{0307}" (0..3)
    let orig_tr = "İstanbul.txt";
    let norm_tr = crate::cjk::fold_str(orig_tr);
    assert_eq!(map_norm_span_to_orig(orig_tr, &norm_tr, 0, 3), Some((0, 2)));
    assert_eq!(map_norm_span_to_orig(orig_tr, &norm_tr, 0, 1), Some((0, 2)));
    assert_eq!(map_norm_span_to_orig(orig_tr, &norm_tr, 3, 10), Some((2, 9)));

    // NFD 拉丁组合重音 -> NFC
    let orig_nfd = "Cafe\u{0301}.txt";
    let norm_nfc = crate::cjk::normalize_and_simplify_cow(orig_nfd);
    assert_eq!(map_norm_span_to_orig(orig_nfd, &norm_nfc, 0, 5), Some((0, 6)));
    assert!(find_positions(orig_nfd, &crate::cjk::fold_str(orig_nfd), &[("Cafe", "cafe")]).is_empty());

    // NFD 韩文字母组合 -> NFC 音节块
    let orig_jamo = "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}.txt";
    let norm_hangul = crate::cjk::fold_str(orig_jamo);
    assert_eq!(map_norm_span_to_orig(orig_jamo, &norm_hangul, 0, 6), Some((0, 18)));
}

#[test]
fn test_quoted_phrase_and_literal_mode_suppression() {
    let store = IndexStore::new();
    let make = |name: &str, path: &str, is_dir: bool, ext: &str| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size: 100,
        modified: 1700000000,
        created_at: 0,
        extension: ext.to_string(),
    };
    store.replace(vec![
        make("my hello world.txt", "/docs/my hello world.txt", false, "txt"),
        make("world hello.txt", "/docs/world hello.txt", false, "txt"),
        make("star*file.txt", "/docs/star*file.txt", false, "txt"),
        make("what?file.txt", "/docs/what?file.txt", false, "txt"),
        make("type:doc.txt", "/docs/type:doc.txt", false, "txt"),
        make("in:dir.txt", "/docs/in:dir.txt", false, "txt"),
        make("report.pdf.bak", "/docs/report.pdf.bak", false, "bak"),
        make("notes.pdf", "/docs/notes.pdf", false, "pdf"),
        make("README's guide.md", "/docs/README's guide.md", false, "md"),
    ]);

    // Contiguous phrase inside double quotes matches only "my hello world.txt"
    let (phrase_res, _, _, _) = dispatch_with_filter(
        &store,
        r#""hello world""#,
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    assert_eq!(phrase_res.len(), 1);
    assert_eq!(phrase_res[0].entry.name, "my hello world.txt");

    // Quoted "*", "?", "type:doc", "in:dir", ".pdf" stay literal Substring queries
    assert_eq!(detect_mode(r#""*""#), SearchMode::Auto);
    assert_eq!(detect_mode(r#""?""#), SearchMode::Auto);
    assert_eq!(detect_mode(r#""foo/bar""#), SearchMode::Auto);

    let (star_res, _, _, _) = dispatch_with_filter(
        &store,
        r#""*""#,
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    assert_eq!(star_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["star*file.txt"]);

    let (q_res, _, _, _) = dispatch_with_filter(
        &store,
        r#""?""#,
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    assert_eq!(q_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["what?file.txt"]);

    let (type_lit, _, _, _) = dispatch_with_filter(
        &store,
        r#""type:doc""#,
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    assert_eq!(type_lit.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["type:doc.txt"]);

    let (in_lit, _, _, _) = dispatch_with_filter(
        &store,
        r#""in:dir""#,
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    assert_eq!(in_lit.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["in:dir.txt"]);

    let (dot_lit, _, _, _) = dispatch_with_filter(
        &store,
        r#"".pdf""#,
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    let dot_names: Vec<_> = dot_lit.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(dot_names.contains(&"report.pdf.bak"));

    // Single quote stays literal
    let (apos_res, _, _, _) = dispatch_with_filter(
        &store,
        "README's",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
    );
    assert_eq!(apos_res.len(), 1);
}

#[test]
fn test_negation_across_all_search_modes_and_hidden_targeting() {
    let store = IndexStore::new();
    let make = |name: &str, path: &str, is_dir: bool, ext: &str| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size: 100,
        modified: 1700000000,
        created_at: 0,
        extension: ext.to_string(),
    };
    store.replace(vec![
        make("main.rs", "/src/main.rs", false, "rs"),
        make("main_test.rs", "/src/main_test.rs", false, "rs"),
        make("helper.py", "/src/helper.py", false, "py"),
        make("main_12.rs", "/src/main_12.rs", false, "rs"),
        make("main.tmp.rs", "/src/tmp/main.tmp.rs", false, "rs"),
        make("keep.pdf", "/my dir/keep.pdf", false, "pdf"),
        make("sub.rs", "/src/test/sub.rs", false, "rs"),
        make("pkg.js", "/node_modules/pkg/pkg.js", false, "js"),
        make(".gitignore", "/.gitignore", false, ""),
        make(".hidden_readme.txt", "/.hidden_readme.txt", false, "txt"),
        make("readme.txt", "/docs/readme.txt", false, "txt"),
        make(".a_note", "/docs/.a_note", false, ""),
        make("a_note_much_longer.txt", "/docs/a_note_much_longer.txt", false, "txt"),
    ]);

    // Pure negative queries must return empty
    assert!(dispatch_with_options(&store, "!test", SearchMode::Auto, CaseSensitivity::Auto, 10).0.is_empty());
    assert!(dispatch_with_options(&store, "!.pdf", SearchMode::Auto, CaseSensitivity::Auto, 10).0.is_empty());

    // type:code !.py and type:all !test work
    let (code_res, _, _) = dispatch_with_options(&store, "type:code !.py", SearchMode::Auto, CaseSensitivity::Auto, 20);
    let code_names: Vec<_> = code_res.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(code_names.contains(&"main.rs"));
    assert!(!code_names.contains(&"helper.py"));

    let (all_res, _, _) = dispatch_with_options(&store, "type:all !test", SearchMode::Auto, CaseSensitivity::Auto, 20);
    let all_names: Vec<_> = all_res.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(all_names.contains(&"main.rs"));
    assert!(!all_names.contains(&"main_test.rs"));
    assert!(!all_names.contains(&"sub.rs"));

    // Wildcard * !test and *.rs !test
    let (wc_all, _, _) = dispatch_with_options(&store, "* !test !node_modules/ !\"my dir/\"", SearchMode::Auto, CaseSensitivity::Auto, 20);
    let wc_names: Vec<_> = wc_all.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(wc_names.contains(&"main.rs"));
    assert!(!wc_names.contains(&"main_test.rs"));
    assert!(!wc_names.contains(&"pkg.js"));
    assert!(!wc_names.contains(&"keep.pdf"));

    let (wc_rs, _, _) = dispatch_with_options(&store, "*.rs !test !src/test", SearchMode::Auto, CaseSensitivity::Auto, 20);
    let rs_names: Vec<_> = wc_rs.iter().map(|r| r.entry.name.as_str()).collect();
    assert!(rs_names.contains(&"main.rs"));
    assert!(!rs_names.contains(&"main_test.rs"));
    assert!(!rs_names.contains(&"sub.rs"));

    // Regex preserves escapes and honors !test
    let (rx_res, _, err) = dispatch_with_options(&store, r"regex:^main_\d+\.rs !test", SearchMode::Auto, CaseSensitivity::Auto, 10);
    assert!(err.is_none());
    assert_eq!(rx_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["main_12.rs"]);

    let (rx_excl, _, _) = dispatch_with_options(&store, "regex:^main !test", SearchMode::Auto, CaseSensitivity::Auto, 10);
    assert!(!rx_excl.iter().any(|r| r.entry.name == "main_test.rs"));
    assert!(rx_excl.iter().any(|r| r.entry.name == "main.rs"));

    // Path search honors !tmp
    let (path_res, _, _) = dispatch_with_options(&store, "in:/src !tmp", SearchMode::Auto, CaseSensitivity::Auto, 20);
    assert!(path_res.iter().any(|r| r.entry.name == "main.rs"));
    assert!(!path_res.iter().any(|r| r.entry.name == "main.tmp.rs"));

    // Fuzzy honors !test
    let (fuzzy_res, _, _) = dispatch_with_options(&store, "mn !test", SearchMode::Fuzzy, CaseSensitivity::Auto, 10);
    assert!(fuzzy_res.iter().any(|r| r.entry.name == "main.rs"));
    assert!(!fuzzy_res.iter().any(|r| r.entry.name == "main_test.rs"));

    // !.hidden must NOT unpenalize dotfiles
    let (hidden_rank_res, _, _) = dispatch_with_options(&store, "readme !.hidden", SearchMode::Auto, CaseSensitivity::Auto, 10);
    assert_eq!(hidden_rank_res.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(), vec!["readme.txt"]);

    let (hidden_rank_res2, _, _) = dispatch_with_options(&store, "note !.dotfile", SearchMode::Auto, CaseSensitivity::Auto, 10);
    assert_eq!(hidden_rank_res2.len(), 2);
    assert_eq!(hidden_rank_res2[0].entry.name, "a_note_much_longer.txt");
}

#[test]
fn test_dispatch_utf8_and_slash_path_self_exclusions() {
    let store = IndexStore::new();
    let make = |name: &str, path: &str, is_dir: bool, ext: &str| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size: 100,
        modified: 1700000000,
        created_at: 0,
        extension: ext.to_string(),
    };
    store.replace(vec![
        make("file.txt", "/a中文/file.txt", false, "txt"),
        make("file.txt", "/a/中文/file.txt", false, "txt"),
        make("test", "/proj/src/test", false, ""),
        make("test", "/proj/src/test", true, ""),
        make("sub.rs", "/proj/src/test/sub.rs", false, "rs"),
        make("test", "/proj/other/test", false, ""),
        make("test", "/test", true, ""),
        make("sub.rs", "/test/sub.rs", false, "rs"),
    ]);

    // Multi-byte UTF-8 relative path exclusion: partial miss /a中文/file.txt stays, exact /a/中文/file.txt excluded
    let (utf8_res1, _, _, _) = dispatch_with_filter(
        &store,
        "file !中文/",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        20,
    );
    let utf8_paths1: Vec<_> = utf8_res1.iter().map(|r| r.entry.path.as_str()).collect();
    assert_eq!(utf8_paths1, vec!["/a中文/file.txt"]);

    let (utf8_res2, _, _, _) = dispatch_with_filter(
        &store,
        "file !a/中文",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        20,
    );
    let utf8_paths2: Vec<_> = utf8_res2.iter().map(|r| r.entry.path.as_str()).collect();
    assert_eq!(utf8_paths2, vec!["/a中文/file.txt"]);

    // Self-exclusion of both regular file & directory /proj/src/test under !src/test and !/proj/src/test
    let (rel_self, _, _, _) = dispatch_with_filter(
        &store,
        "* !src/test",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        20,
    );
    let rel_paths: Vec<_> = rel_self.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(!rel_paths.contains(&"/proj/src/test"));
    assert!(!rel_paths.contains(&"/proj/src/test/sub.rs"));
    assert!(rel_paths.contains(&"/proj/other/test"));
    assert!(rel_paths.contains(&"/test"));

    let (abs_self, _, _, _) = dispatch_with_filter(
        &store,
        "test !/proj/src/test",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        20,
    );
    let abs_paths: Vec<_> = abs_self.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(!abs_paths.contains(&"/proj/src/test"));
    assert!(abs_paths.contains(&"/proj/other/test"));
    assert!(abs_paths.contains(&"/test"));

    // Root child exclusion !/test
    let (root_self, _, _, _) = dispatch_with_filter(
        &store,
        "* !/test",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        20,
    );
    let root_paths: Vec<_> = root_self.iter().map(|r| r.entry.path.as_str()).collect();
    assert!(!root_paths.contains(&"/test"));
    assert!(!root_paths.contains(&"/test/sub.rs"));
    assert!(root_paths.contains(&"/proj/src/test"));
    assert!(root_paths.contains(&"/proj/other/test"));
}

#[test]
fn test_pure_size_query_top_k_eliminates_depth_truncation() {
    let store = IndexStore::new();
    let mut entries = Vec::with_capacity(600);
    for i in 0..599u64 {
        entries.push(FileEntry {
            name: format!("shallow_{i}.bin"),
            path: format!("/root/shallow_{i}.bin"),
            is_dir: false,
            size: 1_000 + i,
            modified: 1_000 + i,
            created_at: 1_000 + i,
            extension: "bin".to_string(),
        });
    }
    entries.push(FileEntry {
        name: "giant_movie.mkv".to_string(),
        path: "/a/b/c/d/e/f/g/giant_movie.mkv".to_string(),
        is_dir: false,
        size: 9_000_000_000,
        modified: 500,
        created_at: 500,
        extension: "mkv".to_string(),
    });
    store.replace(entries);

    let (res, _, _, _) = dispatch_with_filter_and_sort(
        &store,
        "size:>100",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        50,
        SearchSort::Relevance,
    );
    assert_eq!(res.len(), 50);
    assert_eq!(res[0].entry.path, "/a/b/c/d/e/f/g/giant_movie.mkv");
    assert!(res.windows(2).all(|w| w[0].entry.size >= w[1].entry.size));
}

#[test]
fn test_server_sort_top_k_across_engines_and_multi_shard() {
    let make = |name: &str, path: &str, size: u64, modified: u64, created_at: u64, ext: &str| FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir: false,
        size,
        modified,
        created_at,
        extension: ext.to_string(),
    };

    let store = IndexStore::new();
    store.replace(vec![
        make("alpha_1.mp4", "/proj/sub/alpha_1.mp4", 100, 9_000, 4_000, "mp4"),
        make("alpha_2.mp4", "/proj/sub/deep/alpha_2.mp4", 5_000, 1_000, 500, "mp4"),
        make("alpha_3.mp4", "/other/alpha_3.mp4", 3_000, 5_000, 2_000, "mp4"),
        make("beta_alpha_4.mp4", "/proj/sub/beta_alpha_4.mp4", 2_000, 7_000, 1_000, "mp4"),
        make("beta_5.mkv", "/proj/sub/beta_5.mkv", 8_000, 3_000, 3_000, "mkv"),
    ]);

    let cases = [
        ("alpha", SearchMode::Auto),
        (".mp4", SearchMode::Auto),
        ("*.mp4", SearchMode::Auto),
        ("proj/alpha", SearchMode::Auto),
        ("*", SearchMode::Wildcard),
        ("*alpha*", SearchMode::Wildcard),
        ("alpha_[0-9]+", SearchMode::Regex),
        ("alph", SearchMode::Fuzzy),
        ("in:/proj/sub", SearchMode::Auto),
        ("/proj/sub/alpha", SearchMode::Auto),
        ("alpha | beta", SearchMode::Auto),
    ];

    for (query, mode) in cases {
        for sort in [
            SearchSort::SizeDesc,
            SearchSort::SizeAsc,
            SearchSort::ModifiedDesc,
            SearchSort::ModifiedAsc,
            SearchSort::CreatedDesc,
            SearchSort::CreatedAsc,
        ] {
            let (full, _, err, _) = dispatch_with_filter_and_sort(
                &store,
                query,
                mode,
                QueryFilter::default(),
                CaseSensitivity::Auto,
                10,
                sort,
            );
            assert!(err.is_none(), "unexpected error for {query}: {err:?}");
            assert!(full.len() >= 3, "expected >= 3 hits for {query}");

            let (top2, _, _, _) = dispatch_with_filter_and_sort(
                &store,
                query,
                mode,
                QueryFilter::default(),
                CaseSensitivity::Auto,
                2,
                sort,
            );
            assert_eq!(top2.len(), 2, "expected top 2 hits for {query}");
            let top2_paths: Vec<_> = top2.iter().map(|r| r.entry.path.as_str()).collect();
            let full_prefix: Vec<_> = full.iter().take(2).map(|r| r.entry.path.as_str()).collect();
            assert_eq!(top2_paths, full_prefix, "Top-2 mismatch for query={query}, sort={sort:?}");
        }
    }

    // 多分片全局归并 Top-K
    let idx1 = CompactIndex::from_entries(vec![
        make("clip_a.mov", "/s1/clip_a.mov", 1_200, 500, 900, "mov"),
        make("clip_b.mov", "/s1/clip_b.mov", 9_500, 100, 200, "mov"),
    ])
    .unwrap();
    let idx2 = CompactIndex::from_entries(vec![
        make("clip_c.mov", "/s2/clip_c.mov", 4_800, 800, 100, "mov"),
        make("clip_d.mov", "/s2/clip_d.mov", 7_200, 300, 600, "mov"),
    ])
    .unwrap();
    let shards = [
        SearchShard {
            index: &idx1,
            configured_path: Some("/s1"),
            active_path: Some("/s1"),
            volume_name: None,
            is_offline: false,
        },
        SearchShard {
            index: &idx2,
            configured_path: Some("/s2"),
            active_path: Some("/s2"),
            volume_name: None,
            is_offline: false,
        },
    ];

    let (multi_size_desc, _, _, _) = dispatch_multi_with_sort(
        &shards,
        "clip",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        3,
        true,
        SearchSort::SizeDesc,
    );
    assert_eq!(
        multi_size_desc.iter().map(|r| r.result.entry.name.as_str()).collect::<Vec<_>>(),
        vec!["clip_b.mov", "clip_d.mov", "clip_c.mov"]
    );

    let (multi_created_asc, _, _, _) = dispatch_multi_with_sort(
        &shards,
        "clip",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        3,
        true,
        SearchSort::CreatedAsc,
    );
    assert_eq!(
        multi_created_asc.iter().map(|r| r.result.entry.name.as_str()).collect::<Vec<_>>(),
        vec!["clip_c.mov", "clip_b.mov", "clip_d.mov"]
    );

    // Relevance 自动推断排序策略：纯 mtime 按修改时间降序；size 与 mtime/in: 组合优先按 size 降序
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let store_auto = IndexStore::new();
    store_auto.replace(vec![
        make(
            "older_huge.bin",
            "/proj/older_huge.bin",
            50_000,
            now_secs.saturating_sub(300 * 86_400),
            100,
            "bin",
        ),
        make(
            "newer_small.bin",
            "/proj/newer_small.bin",
            500,
            now_secs.saturating_sub(200 * 86_400),
            200,
            "bin",
        ),
        make(
            "outside.bin",
            "/other/outside.bin",
            90_000,
            now_secs.saturating_sub(250 * 86_400),
            300,
            "bin",
        ),
    ]);

    let (mtime_only, _, _, _) = dispatch_with_filter_and_sort(
        &store_auto,
        "mtime:>180d",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
        SearchSort::Relevance,
    );
    assert_eq!(
        mtime_only.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(),
        vec!["newer_small.bin", "outside.bin", "older_huge.bin"]
    );

    let (size_and_mtime, _, _, _) = dispatch_with_filter_and_sort(
        &store_auto,
        "size:>100 mtime:>180d",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
        SearchSort::Relevance,
    );
    assert_eq!(
        size_and_mtime.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(),
        vec!["outside.bin", "older_huge.bin", "newer_small.bin"]
    );

    let (size_and_in, _, _, _) = dispatch_with_filter_and_sort(
        &store_auto,
        "size:>100 in:/proj",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        10,
        SearchSort::Relevance,
    );
    assert_eq!(
        size_and_in.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(),
        vec!["older_huge.bin", "newer_small.bin"]
    );

    // 3 词及以上跨父路径+文件名查询在完整路径模式下的自定义排序 Top-K 淘汰，以及关闭路径匹配时的纯文件名隔离
    let multi_plan_store = IndexStore::new();
    multi_plan_store.replace(vec![
        make("alpha_gamma.bin", "/alpha/beta/alpha_gamma.bin", 1_000, 100, 100, "bin"),
        make("beta_gamma.bin", "/alpha/beta/beta_gamma.bin", 9_000, 200, 200, "bin"),
        make("gamma.bin", "/alpha/beta/gamma.bin", 5_000, 300, 300, "bin"),
        make("delta.bin", "/alpha/beta/delta.bin", 20_000, 400, 400, "bin"),
    ]);
    let (off_multi, _, _, _) = dispatch_with_filter_and_sort(
        &multi_plan_store,
        "alpha beta gamma",
        SearchMode::Auto,
        QueryFilter::default(),
        CaseSensitivity::Auto,
        2,
        SearchSort::SizeDesc,
    );
    assert!(
        off_multi.is_empty(),
        "关闭 match_path 时不得把父目录段拼入多词文件名匹配"
    );
    let on_req = SearchRequest {
        query: "alpha beta gamma",
        mode: SearchMode::Auto,
        filter: QueryFilter::default(),
        case_sensitivity: CaseSensitivity::Auto,
        max_results: 2,
        sort: SearchSort::SizeDesc,
        match_path: true,
    };
    let on_multi = search_store(&multi_plan_store, &on_req).results;
    assert_eq!(
        on_multi.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>(),
        vec!["beta_gamma.bin", "gamma.bin"]
    );
}

#[test]
fn test_find_positions_exact_first_semantics() {
    let mixed = "Foo foo";
    let mixed_folded = crate::cjk::fold_str(mixed);
    assert_eq!(
        find_positions(mixed, mixed_folded.as_ref(), &[("foo", "foo")]),
        vec![(4, 7)],
        "名字模式先找原始大小写命中，再回退折叠形式；不能换成全量折叠区间"
    );

    let readme = "README.md";
    let readme_folded = crate::cjk::fold_str(readme);
    assert_eq!(
        find_positions(readme, readme_folded.as_ref(), &[("readme", "readme")]),
        vec![(0, 6)]
    );
}

#[test]
fn test_find_positions_cjk_span_and_pinyin_fallback() {
    let text = "開發指南";
    let folded = crate::cjk::fold_str(text);
    assert_eq!(
        find_positions(text, folded.as_ref(), &[("开发", "开发")]),
        vec![(0, 6)]
    );

    let pinyin_text = "作业.docx";
    let pinyin_folded = crate::cjk::fold_str(pinyin_text);
    let spans = find_positions(pinyin_text, pinyin_folded.as_ref(), &[("zuoye", "zuoye")]);
    assert!(!spans.is_empty(), "非 ASCII 名字无字面命中时走拼音回退");
    for &(s, e) in &spans {
        assert!(s < e && e <= pinyin_text.len());
        assert!(pinyin_text.is_char_boundary(s) && pinyin_text.is_char_boundary(e));
    }
}
