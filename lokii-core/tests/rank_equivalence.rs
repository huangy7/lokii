use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

use lokii_core::cjk::{fold_str, normalize_and_simplify_cow, normalize_nfc_cow};
use lokii_core::compact_index::CompactIndex;
use lokii_core::indexer::{FileEntry, IndexStore};
use lokii_core::search::ranking::{
    keywords_target_hidden, score_name_rank, score_record, BaseNameScore, MatchTier,
    RecordRankContext,
};
use lokii_core::search::{
    has_effective_uppercase, search_store, AdvancedSearchResult, CaseSensitivity, FileType,
    QueryFilter, SearchMode, SearchRequest, SearchSort, SizeFilter,
};

type ResultSig = (
    String,
    String,
    bool,
    u64,
    Vec<(usize, usize)>,
    Vec<(usize, usize)>,
    String,
);

fn snapshot_sig(r: &AdvancedSearchResult) -> ResultSig {
    (
        r.entry.path.clone(),
        r.entry.name.clone(),
        r.entry.is_dir,
        r.score.to_bits(),
        r.match_positions.clone(),
        r.parent_match_positions.clone(),
        format!("{:?}", r.search_mode),
    )
}

struct Xorshift64(u64);

impl Xorshift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next() as usize) % upper
    }
}

fn infer_ext(name: &str, is_dir: bool) -> String {
    if is_dir {
        return String::new();
    }
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .unwrap_or_default()
}

fn make_entry(name: &str, path: &str, is_dir: bool, size: u64, modified: u64) -> FileEntry {
    FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size,
        modified,
        created_at: 1_600_000_000 + (modified % 10_000),
        extension: infer_ext(name, is_dir),
    }
}

fn parent_slice(entry: &FileEntry) -> &str {
    match entry.path.strip_suffix(&entry.name) {
        Some(p) if p.is_empty() || p.ends_with('/') => p,
        _ => entry.path.rfind('/').map_or("", |idx| &entry.path[..=idx]),
    }
}

fn build_adversarial_corpus() -> Vec<FileEntry> {
    let mut entries = Vec::with_capacity(6_200);
    let mut rng = Xorshift64(0x9E37_79B9_7F4A_7C15);

    // 关键边界样例与特殊字符集
    entries.push(make_entry("Demo.app", "/Demo.app", false, 64, 1_700_000_001));
    entries.push(make_entry("Demo.app", "/a/b/c/d/Demo.app", true, 0, 1_700_000_002));
    entries.push(make_entry("Demo.app", "/Apps/Demo.app", true, 0, 1_700_000_003));
    entries.push(make_entry(".env", "/.git/a/.env", false, 32, 1_700_000_004));
    entries.push(make_entry(".env", "/visible/deep/a/b/.env", false, 48, 1_700_000_005));
    entries.push(make_entry(".env", "/visible/.env", false, 16, 1_700_000_006));
    entries.push(make_entry(".gitignore", "/repo/.gitignore", false, 128, 1_700_000_007));
    entries.push(make_entry(".mysecret", "/visible/.mysecret", false, 200, 1_700_000_008));
    entries.push(make_entry("env_config.toml", "/visible/env_config.toml", false, 512, 1_700_000_009));

    entries.push(make_entry("_user_config.json", "/cfg/_user_config.json", false, 300, 1_700_000_010));
    entries.push(make_entry("user_config_helper.json", "/cfg/user_config_helper.json", false, 310, 1_700_000_011));
    entries.push(make_entry("my_user_config_v2.json", "/cfg/my_user_config_v2.json", false, 320, 1_700_000_012));
    entries.push(make_entry("foo_bar_file.rs", "/src/foo_bar_file.rs", false, 400, 1_700_000_013));

    entries.push(make_entry("UPPER.RS", "/b/UPPER.RS", false, 700, 1_700_000_014));
    entries.push(make_entry("archive.tar.gz", "/dist/archive.tar.gz", false, 8192, 1_700_000_015));
    entries.push(make_entry("not_tar.gz", "/dist/not_tar.gz", false, 4096, 1_700_000_016));
    entries.push(make_entry("foo.", "/misc/foo.", false, 12, 1_700_000_017));
    entries.push(make_entry("Makefile", "/Makefile", false, 1024, 1_700_000_018));

    entries.push(make_entry("說明.文档", "/docs/說明.文档", false, 600, 1_700_000_019));
    entries.push(make_entry("開發文档.md", "/docs/開發文档.md", false, 650, 1_700_000_020));
    entries.push(make_entry("檔案.txt", "/docs/檔案.txt", false, 750, 1_700_000_021));
    entries.push(make_entry("J\u{030C}est.txt", "/uni/J\u{030C}est.txt", false, 111, 1_700_000_022));
    entries.push(make_entry("Cafe\u{0301}.txt", "/uni/Cafe\u{0301}.txt", false, 222, 1_700_000_023));
    entries.push(make_entry("İstanbul.txt", "/uni/İstanbul.txt", false, 333, 1_700_000_024));
    entries.push(make_entry("ſample.txt", "/uni/ſample.txt", false, 444, 1_700_000_025));

    entries.push(make_entry("EmptyDir", "/Users/u/EmptyDir", true, 0, 1_700_000_026));
    entries.push(make_entry("Desktop", "/Users/u/Desktop", true, 0, 1_700_000_027));
    entries.push(make_entry("Desktop", "/Users/u/Desktop/Desktop", true, 0, 1_700_000_028));
    entries.push(make_entry("desktop_note.txt", "/Users/u/Desktop/desktop_note.txt", false, 99, 1_700_000_029));
    entries.push(FileEntry {
        name: "alias_target".into(),
        path: "/Users/u/Desktop/actual_target.rs".into(),
        is_dir: false,
        size: 9_999,
        modified: 1_900_000_000,
        created_at: 1_650_000_000,
        extension: "rs".into(),
    });

    // 超大重名桶（>280 条 "main.rs" 与 "file.txt" 跨越深浅路径与隐藏祖先）
    for i in 0..280 {
        let depth = (i % 35) + 1;
        let hidden_prefix = if i % 5 == 0 { "/.cache" } else { "" };
        let mut parent = format!("{hidden_prefix}/src");
        for d in 0..depth {
            parent.push_str(&format!("/d{}", (d + i) % 9));
        }
        let mtime = 1_700_000_100 + (i as u64) * 17;
        let size = ((i * 73) % 50_000) as u64;
        entries.push(make_entry("main.rs", &format!("{parent}/main.rs"), false, size, mtime));
        entries.push(make_entry("file.txt", &format!("{parent}/file.txt"), false, size + 5, mtime + 1));
    }

    // 随机化填充至 ~6,000 条（含多扩展名、大小写混杂、子目录）
    let exts = ["rs", "md", "txt", "json", "toml", "py", "文档"];
    let prefixes = ["alpha", "beta", "gamma", "file", "File", "mod", "user", "test", "doc"];
    for i in 0..5_500 {
        let pfx = prefixes[rng.gen_range(prefixes.len())];
        let ext = exts[rng.gen_range(exts.len())];
        let hidden_seg = if i % 11 == 0 { "/.hidden" } else { "" };
        let mid_seg = match i % 4 {
            0 => "/src",
            1 => "/tests",
            2 => "/Users/u/Desktop/sub",
            _ => "/pkg",
        };
        let depth_extra = rng.gen_range(4);
        let mut parent = format!("{hidden_seg}{mid_seg}/b{}", i % 97);
        for d in 0..depth_extra {
            parent.push_str(&format!("/s{}", (d + i) % 13));
        }
        let is_dir = i % 23 == 0;
        let name = if is_dir {
            format!("{pfx}_dir_{i:04}")
        } else if i % 37 == 0 {
            format!("{pfx}_001_{i:04}.{ext}")
        } else {
            format!("{pfx}_{i:04}.{ext}")
        };
        let size = (rng.next() % 1_000_000) + 1;
        let modified = 1_700_001_000 + (rng.next() % 1_000_000);
        entries.push(make_entry(&name, &format!("{parent}/{name}"), is_dir, size, modified));
    }

    entries
}

fn resolve_cs(query: &str, cs: CaseSensitivity) -> (bool, bool) {
    match cs {
        CaseSensitivity::Sensitive => (true, true),
        CaseSensitivity::Insensitive => (false, false),
        CaseSensitivity::Auto => (has_effective_uppercase(query, false), false),
    }
}

fn oracle_substring(
    entries: &[FileEntry],
    query: &str,
    cs_mode: CaseSensitivity,
    limit: usize,
) -> Vec<(String, u64)> {
    let (case_sensitive, explicit_lock) = resolve_cs(query, cs_mode);
    let keywords: Vec<String> = query
        .split_whitespace()
        .map(|s| {
            if case_sensitive {
                normalize_and_simplify_cow(s).into_owned()
            } else {
                fold_str(s)
            }
        })
        .collect();
    let raw_keywords: Vec<String> = query
        .split_whitespace()
        .map(|s| normalize_nfc_cow(s).into_owned())
        .collect();
    let all_ascii = keywords.iter().all(|k| k.is_ascii());
    let targets_hidden = keywords_target_hidden(false, &keywords);
    let ctx = RecordRankContext::default();

    let mut scored: Vec<(Reverse<_>, &str, usize, &str)> = Vec::new();
    for (ord, entry) in entries.iter().enumerate() {
        let folded = if entry.name.is_ascii() {
            None
        } else {
            Some(fold_str(&entry.name))
        };
        let Some(base) = score_name_rank(
            &entry.name,
            folded.as_deref(),
            &keywords,
            &raw_keywords,
            all_ascii,
            case_sensitive,
            explicit_lock,
        ) else {
            continue;
        };
        let parent = parent_slice(entry);
        let rank_score = score_record(base, entry.is_dir, parent, &ctx, targets_hidden);
        scored.push((Reverse(rank_score), entry.name.as_str(), ord, entry.path.as_str()));
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)).then_with(|| a.2.cmp(&b.2)));
    scored
        .into_iter()
        .take(limit)
        .map(|(rev, _, _, path)| (path.to_string(), rev.0.to_f64().to_bits()))
        .collect()
}

fn oracle_extension(entries: &[FileEntry], query: &str, limit: usize) -> Vec<(String, u64)> {
    let ext = fold_str(&query[1..]);
    let ext_ascii = ext.is_ascii();
    let ctx = RecordRankContext::default();
    let mut scored: Vec<(Reverse<_>, &str, usize, &str)> = Vec::new();
    for (ord, entry) in entries.iter().enumerate() {
        let ext_ok = if ext.is_empty() {
            entry.extension.is_empty()
        } else if ext_ascii {
            entry.extension.eq_ignore_ascii_case(&ext)
        } else {
            fold_str(&entry.extension) == ext
        };
        if !ext_ok {
            continue;
        }
        let name_ok = if ext.is_empty() {
            true
        } else if entry.name.is_ascii() && ext_ascii {
            entry
                .name
                .rsplit_once('.')
                .is_some_and(|(_, e)| e.eq_ignore_ascii_case(&ext))
        } else {
            let f = fold_str(&entry.name);
            f.rsplit_once('.').is_some_and(|(_, e)| e == ext)
        };
        if !name_ok {
            continue;
        }
        let base = BaseNameScore::for_exact_fast_path(&entry.name);
        let parent = parent_slice(entry);
        let rank_score = score_record(base, entry.is_dir, parent, &ctx, false);
        scored.push((Reverse(rank_score), entry.name.as_str(), ord, entry.path.as_str()));
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)).then_with(|| a.2.cmp(&b.2)));
    scored
        .into_iter()
        .take(limit)
        .map(|(rev, _, _, path)| (path.to_string(), rev.0.to_f64().to_bits()))
        .collect()
}

fn oracle_wildcard(
    entries: &[FileEntry],
    query: &str,
    cs_mode: CaseSensitivity,
    limit: usize,
) -> Vec<(String, u64)> {
    let (case_sensitive, _) = resolve_cs(query, cs_mode);
    let pat = if case_sensitive {
        normalize_and_simplify_cow(query).into_owned()
    } else {
        fold_str(query)
    };
    let targets_hidden = query.trim().starts_with('.');
    let ctx = RecordRankContext::default();
    let mut scored: Vec<(Reverse<_>, &str, usize, &str)> = Vec::new();
    for (ord, entry) in entries.iter().enumerate() {
        let matched = if case_sensitive {
            let norm = normalize_and_simplify_cow(&entry.name);
            glob_match::glob_match(&pat, &norm)
        } else {
            let folded = fold_str(&entry.name);
            glob_match::glob_match(&pat, &folded)
        };
        if !matched {
            continue;
        }
        let base = BaseNameScore::for_tier_only(&entry.name, MatchTier::Prefix, 0);
        let parent = parent_slice(entry);
        let rank_score = score_record(base, entry.is_dir, parent, &ctx, targets_hidden);
        scored.push((Reverse(rank_score), entry.name.as_str(), ord, entry.path.as_str()));
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)).then_with(|| a.2.cmp(&b.2)));
    scored
        .into_iter()
        .take(limit)
        .map(|(rev, _, _, path)| (path.to_string(), rev.0.to_f64().to_bits()))
        .collect()
}

#[test]
fn unpruned_brute_force_and_prefix_equivalence_matrix() {
    let entries = build_adversarial_corpus();
    let store = IndexStore::new();
    store.replace(entries.clone());
    store.warm_query_index();

    let limits = [1usize, 5, 20, 50, 200];
    let cases = [
        CaseSensitivity::Auto,
        CaseSensitivity::Sensitive,
        CaseSensitivity::Insensitive,
    ];
    let sorts = [
        SearchSort::Relevance,
        SearchSort::ModifiedDesc,
        SearchSort::SizeDesc,
        SearchSort::CreatedDesc,
    ];

    // A. Brute-force oracle vs Substring / Extension / Wildcard (Relevance)
    let sub_queries = [
        "file",
        "main",
        "user config",
        "foo file",
        "main main",
        "Demo",
        ".env",
        "env",
        "J",
        "J\u{030C}",
        "İ",
        "i\u{0307}stanbul",
        "café",
        "档案",
        "kaifa",
    ];
    for query in sub_queries {
        for &cs in &cases {
            for &limit in &limits {
                let req = SearchRequest {
                    query,
                    mode: SearchMode::Substring,
                    filter: QueryFilter::default(),
                    case_sensitivity: cs,
                    max_results: limit,
                    sort: SearchSort::Relevance,
                    match_path: false,
                };
                let actual: Vec<(String, u64)> = search_store(&store, &req)
                    .results
                    .into_iter()
                    .map(|r| (r.entry.path, r.score.to_bits()))
                    .collect();
                let expected = oracle_substring(&entries, query, cs, limit);
                assert_eq!(actual, expected, "substring brute-force q={query:?} cs={cs:?} lim={limit}");
            }
        }
    }

    for ext_q in [".rs", ".文档", "."] {
        for &limit in &limits {
            let req = SearchRequest {
                query: ext_q,
                mode: SearchMode::Substring,
                filter: QueryFilter::default(),
                case_sensitivity: CaseSensitivity::Auto,
                max_results: limit,
                sort: SearchSort::Relevance,
                match_path: false,
            };
            let actual: Vec<(String, u64)> = search_store(&store, &req)
                .results
                .into_iter()
                .map(|r| (r.entry.path, r.score.to_bits()))
                .collect();
            let expected = oracle_extension(&entries, ext_q, limit);
            assert_eq!(actual, expected, "ext brute-force q={ext_q:?} lim={limit}");
        }
    }

    for wc_q in [
        "*.rs",
        "*.tar.gz",
        "*.文档",
        "*.foo.",
        "file*",
        "J*",
        "[a-z]*.rs",
        "*001*",
    ] {
        for &cs in &cases {
            for &limit in &limits {
                let req = SearchRequest {
                    query: wc_q,
                    mode: SearchMode::Wildcard,
                    filter: QueryFilter::default(),
                    case_sensitivity: cs,
                    max_results: limit,
                    sort: SearchSort::Relevance,
                    match_path: false,
                };
                let actual: Vec<(String, u64)> = search_store(&store, &req)
                    .results
                    .into_iter()
                    .map(|r| (r.entry.path, r.score.to_bits()))
                    .collect();
                let expected = oracle_wildcard(&entries, wc_q, cs, limit);
                assert_eq!(actual, expected, "wildcard brute-force q={wc_q:?} cs={cs:?} lim={limit}");
            }
        }
    }

    // B. 全量无裁剪 Top-N vs 各截断 limit 前缀位级一致矩阵
    let full_limit = entries.len() + 100;
    let mode_queries: &[(&str, SearchMode)] = &[
        ("file", SearchMode::Substring),
        ("main", SearchMode::Substring),
        ("user config", SearchMode::Substring),
        (".rs", SearchMode::Substring),
        (".", SearchMode::Substring),
        (".env", SearchMode::Substring),
        ("type:code", SearchMode::Auto),
        ("type:folder", SearchMode::Auto),
        ("type:all", SearchMode::Auto),
        ("*", SearchMode::Wildcard),
        ("*.rs", SearchMode::Wildcard),
        ("file*", SearchMode::Wildcard),
        ("foo* *bar*", SearchMode::Wildcard),
        ("^file", SearchMode::Regex),
        ("(?i)^s", SearchMode::Regex),
        (r"^\.", SearchMode::Regex),
        ("in:/Users/u/Desktop", SearchMode::Auto),
        ("in:/Users/u/Desktop actual", SearchMode::Auto),
        ("Desktop/", SearchMode::Auto),
        ("Desktop/ desktop", SearchMode::Auto),
        ("src/ main", SearchMode::Auto),
        ("in:/Users/u/Desktop *.rs", SearchMode::Auto),
        ("file | main", SearchMode::Auto),
        (".rs | .md", SearchMode::Auto),
        ("in:/Users/u/Desktop desktop | .文档", SearchMode::Auto),
        ("fl01", SearchMode::Fuzzy),
    ];

    let filters = [
        QueryFilter::default(),
        QueryFilter {
            file_type: FileType::Code,
            size_filter: SizeFilter {
                min_bytes: Some(100),
                max_bytes: None,
            },
            ..Default::default()
        },
        QueryFilter {
            file_type: FileType::Folder,
            ..Default::default()
        },
    ];

    for &(query, mode) in mode_queries {
        for &sort in &sorts {
            for &cs in &cases {
                let filter = if query.starts_with("type:") {
                    QueryFilter::default()
                } else {
                    filters[0].clone()
                };
                let full_req = SearchRequest {
                    query,
                    mode,
                    filter: filter.clone(),
                    case_sensitivity: cs,
                    max_results: full_limit,
                    sort,
                    match_path: false,
                };
                let full: Vec<ResultSig> = search_store(&store, &full_req)
                    .results
                    .iter()
                    .map(snapshot_sig)
                    .collect();
                for &limit in &limits {
                    let req = SearchRequest {
                        query,
                        mode,
                        filter: filter.clone(),
                        case_sensitivity: cs,
                        max_results: limit,
                        sort,
                        match_path: false,
                    };
                    let sliced: Vec<ResultSig> = search_store(&store, &req)
                        .results
                        .iter()
                        .map(snapshot_sig)
                        .collect();
                    let expected_prefix: Vec<ResultSig> =
                        full.iter().take(limit).cloned().collect();
                    assert_eq!(
                        sliced, expected_prefix,
                        "prefix mismatch q={query:?} mode={mode:?} sort={sort:?} cs={cs:?} lim={limit}"
                    );
                }
            }
        }
    }

    // 额外校验 Filter 组合（type:file + min_size，type:folder，!noise）
    for filter in &filters[1..] {
        for &(query, mode) in &[
            ("file", SearchMode::Substring),
            ("*.rs", SearchMode::Wildcard),
            ("src/ main", SearchMode::Auto),
            ("file | main", SearchMode::Auto),
        ] {
            let full_req = SearchRequest {
                query,
                mode,
                filter: filter.clone(),
                case_sensitivity: CaseSensitivity::Auto,
                max_results: full_limit,
                sort: SearchSort::Relevance,
                match_path: false,
            };
            let full: Vec<ResultSig> = search_store(&store, &full_req)
                .results
                .iter()
                .map(snapshot_sig)
                .collect();
            for &limit in &[1usize, 5, 20, 50] {
                let req = SearchRequest {
                    query,
                    mode,
                    filter: filter.clone(),
                    case_sensitivity: CaseSensitivity::Auto,
                    max_results: limit,
                    sort: SearchSort::Relevance,
                    match_path: false,
                };
                let sliced: Vec<ResultSig> = search_store(&store, &req)
                    .results
                    .iter()
                    .map(snapshot_sig)
                    .collect();
                assert_eq!(
                    sliced,
                    full.iter().take(limit).cloned().collect::<Vec<_>>(),
                    "filter prefix mismatch q={query:?} filter={filter:?} lim={limit}"
                );
            }
        }
    }
}

#[test]
fn parallel_threshold_prefix_equivalence() {
    // 36,000 条 + >=18,000 唯一名 + >=18,000 唯一父目录，越过所有并行与探针阈值
    let mut entries = Vec::with_capacity(36_000);
    for i in 0..36_000 {
        let p_id = i % 18_500;
        let n_id = if i < 20_000 { i } else { i % 19_000 };
        let parent = if p_id % 7 == 0 {
            format!("/src/p{p_id:05}")
        } else {
            format!("/root/p{p_id:05}")
        };
        let ext = if i % 4 == 0 { "rs" } else { "txt" };
        let name = format!("file_n{n_id:05}.{ext}");
        entries.push(make_entry(
            &name,
            &format!("{parent}/{name}"),
            false,
            (i as u64 * 37) % 100_000 + 1,
            1_700_000_000 + (i as u64 * 13) % 500_000,
        ));
    }
    let store = IndexStore::new();
    store.replace(entries);
    store.warm_query_index();

    let full_limit = 40_000usize;
    let queries: &[(&str, SearchMode)] = &[
        ("file", SearchMode::Substring),
        ("file n0001", SearchMode::Substring),
        (".rs", SearchMode::Substring),
        (".", SearchMode::Substring),
        ("type:code", SearchMode::Auto),
        ("*", SearchMode::Wildcard),
        ("*.rs", SearchMode::Wildcard),
        ("file*", SearchMode::Wildcard),
        ("*0001*", SearchMode::Wildcard),
        ("^file", SearchMode::Regex),
        ("fl001", SearchMode::Fuzzy),
        ("in:/root/p00001", SearchMode::Auto),
        ("src/", SearchMode::Auto),
        ("file_n00001 | file_n00002", SearchMode::Auto),
    ];

    for &(query, mode) in queries {
        for &sort in &[
            SearchSort::Relevance,
            SearchSort::ModifiedDesc,
            SearchSort::SizeDesc,
        ] {
            let full_req = SearchRequest {
                query,
                mode,
                filter: QueryFilter::default(),
                case_sensitivity: CaseSensitivity::Auto,
                max_results: full_limit,
                sort,
                match_path: false,
            };
            let full: Vec<ResultSig> = search_store(&store, &full_req)
                .results
                .iter()
                .map(snapshot_sig)
                .collect();
            for &limit in &[1usize, 5, 50, 200] {
                let req = SearchRequest {
                    query,
                    mode,
                    filter: QueryFilter::default(),
                    case_sensitivity: CaseSensitivity::Auto,
                    max_results: limit,
                    sort,
                    match_path: false,
                };
                let got: Vec<ResultSig> = search_store(&store, &req)
                    .results
                    .iter()
                    .map(snapshot_sig)
                    .collect();
                assert_eq!(
                    got,
                    full.iter().take(limit).cloned().collect::<Vec<_>>(),
                    "parallel prefix mismatch q={query:?} mode={mode:?} sort={sort:?} lim={limit}"
                );
            }
        }
    }
}

#[test]
fn incremental_mutations_preserve_exact_equivalence() {
    let mut rng = Xorshift64(0x1234_5678_9ABC_DEF0);
    let mut mirror: BTreeMap<String, FileEntry> = BTreeMap::new();

    for i in 0..2_000 {
        let dir_idx = i / 20;
        let is_dir = i % 20 == 0;
        let path = if is_dir {
            format!("/work/d{dir_idx}")
        } else {
            let ext = if i % 3 == 0 { "rs" } else { "txt" };
            format!("/work/d{dir_idx}/item_{i:04}.{ext}")
        };
        let name = path.rsplit('/').next().unwrap().to_string();
        let entry = make_entry(&name, &path, is_dir, (i as u64) * 19, 1_700_000_000 + i as u64);
        mirror.insert(path, entry);
    }

    let mut idx_mut = CompactIndex::from_entries(mirror.values().cloned()).unwrap();
    idx_mut.warm_query_index();

    // 施加 200 次混合增量变更（新增、同路径覆盖、单文件改名、目录级联改名、单点删除、子树剪除）
    let mut seq = 2_000usize;
    for step in 0..200 {
        match step % 5 {
            0 => {
                // upsert_batch：包含新名、复用名、.app 目录、隐藏文件与覆写既有条目
                let mut creates = Vec::new();
                if step % 10 == 0 {
                    let p = "/work/Demo.app".to_string();
                    let e = make_entry("Demo.app", &p, true, 0, 1_800_000_000 + step as u64);
                    mirror.insert(p, e.clone());
                    creates.push(e);
                } else {
                    let existing_key = mirror.keys().nth(rng.gen_range(mirror.len())).cloned();
                    if let Some(k) = existing_key {
                        let mut updated = mirror.get(&k).unwrap().clone();
                        updated.size += 777;
                        updated.modified += 999;
                        mirror.insert(k, updated.clone());
                        creates.push(updated);
                    }
                }
                let hidden = step % 15 == 0;
                let name = if hidden {
                    format!(".env_{seq}")
                } else {
                    format!("dyn_{seq}.rs")
                };
                let p = format!("/work/d{}/{}", step % 40, name);
                let e = make_entry(&name, &p, false, 1234 + seq as u64, 1_800_100_000 + seq as u64);
                seq += 1;
                mirror.insert(p, e.clone());
                creates.push(e);
                let replace_paths: HashSet<String> =
                    creates.iter().map(|e| e.path.clone()).collect();
                let mut tmp_path = String::new();
                idx_mut
                    .upsert_batch(creates, |view| {
                        view.path_into(&mut tmp_path);
                        replace_paths.contains(&tmp_path)
                    })
                    .unwrap();
            }
            1 => {
                // 删除随机单条（若为目录则按子树前缀同步从镜像移除，与 apply_event_batch 一致）
                if mirror.len() > 200 {
                    let k = mirror.keys().nth(rng.gen_range(mirror.len())).cloned().unwrap();
                    let was_dir = mirror.get(&k).unwrap().is_dir;
                    mirror.remove(&k);
                    if was_dir {
                        let prefix = format!("{k}/");
                        mirror.retain(|p, _| !p.starts_with(&prefix));
                    }
                    idx_mut
                        .apply_event_batch(&[], &[], &[k], Vec::new())
                        .unwrap();
                }
            }
            2 => {
                // 目录或文件 rename_prefix
                let candidates: Vec<String> = mirror
                    .iter()
                    .filter(|(p, e)| e.is_dir && p.starts_with("/work/d"))
                    .map(|(p, _)| p.clone())
                    .collect();
                if !candidates.is_empty() {
                    let old_dir = candidates[rng.gen_range(candidates.len())].clone();
                    let new_dir = format!("/work/moved_{seq}");
                    seq += 1;
                    let prefix = format!("{old_dir}/");
                    let moved_keys: Vec<String> = mirror
                        .keys()
                        .filter(|p| *p == &old_dir || p.starts_with(&prefix))
                        .cloned()
                        .collect();
                    for k in moved_keys {
                        let mut e = mirror.remove(&k).unwrap();
                        if k == old_dir {
                            e.path = new_dir.clone();
                            e.name = new_dir.rsplit('/').next().unwrap().to_string();
                        } else {
                            let rest = &k[old_dir.len()..];
                            e.path = format!("{new_dir}{rest}");
                        }
                        mirror.insert(e.path.clone(), e);
                    }
                    idx_mut.rename_prefix(&old_dir, &new_dir).unwrap();
                }
            }
            3 => {
                // apply_event_batch：混合 remove + create + exclude
                let victim = mirror.keys().nth(rng.gen_range(mirror.len())).cloned();
                let mut removes = Vec::new();
                if let Some(v) = victim {
                    if !mirror.get(&v).unwrap().is_dir {
                        mirror.remove(&v);
                        removes.push(v);
                    }
                }
                let name = format!("batch_{seq}.txt");
                let p = format!("/work/d{}/{}", step % 25, name);
                let e = make_entry(&name, &p, false, 900, 1_850_000_000 + seq as u64);
                seq += 1;
                mirror.insert(p, e.clone());
                idx_mut
                    .apply_event_batch(&[], &[], &removes, vec![e])
                    .unwrap();
            }
            _ => {
                // retain_paths 剔除少量高序号文件
                let drop_name = format!("item_{:04}.txt", (step * 17) % 1_900);
                let removed_paths: Vec<String> = mirror
                    .iter()
                    .filter(|(_, e)| e.name == drop_name)
                    .map(|(p, _)| p.clone())
                    .collect();
                if !removed_paths.is_empty() {
                    let drop_set: HashSet<String> = removed_paths.into_iter().collect();
                    mirror.retain(|p, _| !drop_set.contains(p));
                    idx_mut.retain_paths(|p, _| !drop_set.contains(p));
                }
            }
        }
        if step % 25 == 0 {
            idx_mut.warm_query_index();
        }
    }
    idx_mut.warm_query_index();
    idx_mut.validate().unwrap();

    // 校验增量索引的逻辑条目集合与镜像 BTreeMap 严格一致，再与同序重建的 fresh 索引做全矩阵位级比对
    let store_mut = IndexStore::new();
    store_mut.replace_compact(idx_mut);
    let mut_entries: Vec<FileEntry> = store_mut
        .read()
        .iter()
        .map(|(_, v)| v.materialize())
        .collect();
    let actual_mirror: BTreeMap<String, FileEntry> = mut_entries
        .iter()
        .cloned()
        .map(|e| (e.path.clone(), e))
        .collect();
    assert_eq!(actual_mirror, mirror, "incremental entry set diverged from mirror");

    let store_fresh = IndexStore::new();
    store_fresh.replace(mut_entries);
    store_fresh.warm_query_index();

    let queries: &[(&str, SearchMode)] = &[
        ("item", SearchMode::Substring),
        ("dyn", SearchMode::Substring),
        ("Demo", SearchMode::Substring),
        (".rs", SearchMode::Substring),
        (".", SearchMode::Substring),
        (".env", SearchMode::Substring),
        ("*.rs", SearchMode::Wildcard),
        ("batch*", SearchMode::Wildcard),
        ("^item", SearchMode::Regex),
        ("in:/work/d0", SearchMode::Auto),
        ("moved_", SearchMode::Substring),
        ("item | dyn", SearchMode::Auto),
        ("itm", SearchMode::Fuzzy),
    ];

    for &(query, mode) in queries {
        for &sort in &[
            SearchSort::Relevance,
            SearchSort::ModifiedDesc,
            SearchSort::SizeDesc,
        ] {
            for &cs in &[CaseSensitivity::Auto, CaseSensitivity::Sensitive] {
                for &limit in &[1usize, 10, 50, 500] {
                    let req = SearchRequest {
                        query,
                        mode,
                        filter: QueryFilter::default(),
                        case_sensitivity: cs,
                        max_results: limit,
                        sort,
                        match_path: false,
                    };
                    let actual: Vec<ResultSig> = search_store(&store_mut, &req)
                        .results
                        .iter()
                        .map(snapshot_sig)
                        .collect();
                    let expected: Vec<ResultSig> = search_store(&store_fresh, &req)
                        .results
                        .iter()
                        .map(snapshot_sig)
                        .collect();
                    assert_eq!(
                        actual, expected,
                        "mutation mismatch q={query:?} mode={mode:?} sort={sort:?} cs={cs:?} lim={limit}"
                    );
                }
            }
        }
    }
}

#[test]
fn large_index_tombstone_overlay_exact_equivalence() {
    let mut rng = Xorshift64(0x9E37_79B9_7F4A_7C15);
    let mut mirror: BTreeMap<String, FileEntry> = BTreeMap::new();

    for i in 0..10_000usize {
        let dir_idx = i / 20;
        let is_dir = i % 20 == 0;
        let path = if is_dir {
            if i % 100 == 0 {
                format!("/work/d{dir_idx:03}/Demo{dir_idx:03}.app")
            } else {
                format!("/work/d{dir_idx:03}")
            }
        } else {
            let name = match i % 8 {
                0 => format!("item_{i:05}.rs"),
                1 => format!("文档_{i:05}.md"),
                2 => format!("Makefile_{i:05}"),
                3 => format!(".gitignore_{i:05}"),
                4 => format!("Café_{i:05}.txt"),
                5 => format!("noext_{i:05}"),
                6 => format!("開發_{i:05}.rs"),
                _ => format!("helper_{i:05}.rs"),
            };
            format!("/work/d{dir_idx:03}/{name}")
        };
        let name = path.rsplit('/').next().unwrap().to_string();
        let entry = make_entry(
            &name,
            &path,
            is_dir,
            100 + ((i as u64 * 97) % 50_000),
            1_700_000_000 + ((i as u64 * 31) % 200_000),
        );
        mirror.insert(path, entry);
    }

    let mut idx_mut = CompactIndex::from_entries(mirror.values().cloned()).unwrap();
    idx_mut.warm_query_index();
    let ranked_ptr = idx_mut.debug_ranked_identity();

    // 施加 150 次混合增量变更（新增、覆盖更新、单条目重命名、删除并复用释放槽位，包含字典序更大的复用名）
    let mut seq = 10_000usize;
    let mut freed_reused = 0usize;
    for step in 0..150usize {
        match step % 5 {
            0 => {
                // Create new ASCII / CJK / dotfile / empty-ext / dir entries (plus slot-reuse lexicographically larger names)
                let dir_idx = step % 50;
                let (name, is_dir) = match step % 15 {
                    0 => (format!("NewDir_{seq:05}"), true),
                    5 => (format!("测试创建_{seq:05}.md"), false),
                    10 => (format!("zzz_reused_overlay_{seq:05}"), false),
                    _ => (format!(".env_ov_{seq:05}"), false),
                };
                let p = format!("/work/d{dir_idx:03}/{name}");
                let e = make_entry(&name, &p, is_dir, 5_000 + seq as u64, 1_900_000_000 + seq as u64);
                seq += 1;
                mirror.insert(p, e.clone());
                idx_mut.apply_event_batch(&[], &[], &[], vec![e]).unwrap();
            }
            1 => {
                // Upsert existing file with higher modified/size
                let keys: Vec<String> = mirror
                    .iter()
                    .filter(|(_, e)| !e.is_dir)
                    .take(500)
                    .map(|(k, _)| k.clone())
                    .collect();
                if let Some(k) = keys.get(rng.gen_range(keys.len())) {
                    let mut updated = mirror.get(k).unwrap().clone();
                    updated.size += 12_345;
                    updated.modified += 50_000;
                    mirror.insert(k.clone(), updated.clone());
                    idx_mut
                        .apply_event_batch(&[], &[], &[], vec![updated])
                        .unwrap();
                }
            }
            2 => {
                // Single-file rename
                let keys: Vec<String> = mirror
                    .iter()
                    .filter(|(p, e)| !e.is_dir && p.contains("helper_"))
                    .take(200)
                    .map(|(k, _)| k.clone())
                    .collect();
                if let Some(old_path) = keys.get(rng.gen_range(keys.len())) {
                    let parent = old_path.rsplit_once('/').unwrap().0;
                    let new_name = format!("zzz_renamed_{seq:05}.rs");
                    let new_path = format!("{parent}/{new_name}");
                    seq += 1;
                    let mut moved = mirror.remove(old_path).unwrap();
                    moved.path = new_path.clone();
                    moved.name = new_name;
                    mirror.insert(new_path.clone(), moved);
                    idx_mut
                        .apply_event_batch(&[(old_path.clone(), new_path)], &[], &[], Vec::new())
                        .unwrap();
                }
            }
            3 => {
                // Delete file & recreate into freed name slot to exercise overlay slot reuse
                let keys: Vec<String> = mirror
                    .iter()
                    .filter(|(p, e)| !e.is_dir && (p.contains("item_") || p.contains("noext_")))
                    .take(300)
                    .map(|(k, _)| k.clone())
                    .collect();
                if let Some(victim) = keys.get(rng.gen_range(keys.len())) {
                    let old_name = mirror.get(victim).unwrap().name.clone();
                    mirror.remove(victim);
                    let reuse_name = format!("zzz_slot_reuse_{old_name}");
                    let reuse_path = format!("/work/d001/{reuse_name}");
                    let e = make_entry(&reuse_name, &reuse_path, false, 777, 1_950_000_000 + seq as u64);
                    seq += 1;
                    freed_reused += 1;
                    mirror.insert(reuse_path, e.clone());
                    idx_mut
                        .apply_event_batch(&[], &[], std::slice::from_ref(victim), vec![e])
                        .unwrap();
                }
            }
            _ => {
                // Pure delete (file or directory) to leave live tombstones
                let keys: Vec<String> = mirror.keys().take(400).cloned().collect();
                if let Some(k) = keys.get(rng.gen_range(keys.len())) {
                    let was_dir = mirror.get(k).unwrap().is_dir;
                    mirror.remove(k);
                    if was_dir {
                        let prefix = format!("{k}/");
                        mirror.retain(|p, _| !p.starts_with(&prefix));
                    }
                    idx_mut
                        .apply_event_batch(&[], &[], std::slice::from_ref(k), Vec::new())
                        .unwrap();
                }
            }
        }
    }

    assert!(freed_reused > 0);
    // 确保整轮变更均维持在基线 RankedIndex Arc 未重建 + 活墓碑/覆盖集有效状态
    assert_eq!(
        idx_mut.debug_ranked_identity(),
        ranked_ptr,
        "large index incremental batches unexpectedly rebuilt RankedIndex"
    );
    idx_mut.validate().unwrap();
    assert_eq!(idx_mut.len(), mirror.len());

    let store_mut = IndexStore::new();
    store_mut.replace_compact(idx_mut);
    let mut_entries: Vec<FileEntry> = store_mut
        .read()
        .iter()
        .map(|(_, v)| v.materialize())
        .collect();
    let actual_mirror: BTreeMap<String, FileEntry> = mut_entries
        .iter()
        .cloned()
        .map(|e| (e.path.clone(), e))
        .collect();
    if actual_mirror != mirror {
        let only_actual: Vec<_> = actual_mirror
            .iter()
            .filter(|(k, v)| mirror.get(*k) != Some(*v))
            .take(5)
            .collect();
        let only_mirror: Vec<_> = mirror
            .iter()
            .filter(|(k, v)| actual_mirror.get(*k) != Some(*v))
            .take(5)
            .collect();
        panic!(
            "live entry set diverged from mirror (actual={} mirror={})\nonly_actual={only_actual:?}\nonly_mirror={only_mirror:?}",
            actual_mirror.len(),
            mirror.len()
        );
    }

    let store_fresh = IndexStore::new();
    store_fresh.replace(mut_entries);
    store_fresh.warm_query_index();

    let queries: &[(&str, SearchMode)] = &[
        ("item", SearchMode::Substring),
        ("文档", SearchMode::Substring),
        ("Cafe", SearchMode::Substring),
        ("开发", SearchMode::Substring),
        ("zzz_slot_reuse", SearchMode::Substring),
        ("zzz_renamed", SearchMode::Substring),
        ("NewDir", SearchMode::Substring),
        (".gitignore", SearchMode::Substring),
        (".env_ov", SearchMode::Substring),
        (".rs", SearchMode::Substring),
        (".md", SearchMode::Substring),
        (".", SearchMode::Substring),
        ("item d001", SearchMode::Substring),
        ("测试 d0", SearchMode::Substring),
        ("item_0001 | 测试创建 | zzz_slot_reuse", SearchMode::Auto),
        ("*", SearchMode::Wildcard),
        ("*.rs", SearchMode::Wildcard),
        ("zzz*", SearchMode::Wildcard),
        ("*reuse*", SearchMode::Wildcard),
        ("itm", SearchMode::Fuzzy),
        ("zzrus", SearchMode::Fuzzy),
        ("^item_00", SearchMode::Regex),
        ("/測試.*\\.md$|测试/", SearchMode::Auto),
        ("in:/work/d001", SearchMode::Auto),
        ("d001/", SearchMode::Auto),
        ("/work/d001/", SearchMode::Auto),
    ];

    for &(query, mode) in queries {
        for &sort in &[
            SearchSort::Relevance,
            SearchSort::ModifiedDesc,
            SearchSort::SizeDesc,
            SearchSort::SizeAsc,
        ] {
            for &cs in &[CaseSensitivity::Auto, CaseSensitivity::Sensitive] {
                for &limit in &[10usize, 50, 500] {
                    let req = SearchRequest {
                        query,
                        mode,
                        filter: QueryFilter::default(),
                        case_sensitivity: cs,
                        max_results: limit,
                        sort,
                        match_path: false,
                    };
                    let actual: Vec<ResultSig> = search_store(&store_mut, &req)
                        .results
                        .iter()
                        .map(snapshot_sig)
                        .collect();
                    let expected: Vec<ResultSig> = search_store(&store_fresh, &req)
                        .results
                        .iter()
                        .map(snapshot_sig)
                        .collect();
                    assert_eq!(
                        actual, expected,
                        "large tombstone/overlay mismatch q={query:?} mode={mode:?} sort={sort:?} cs={cs:?} lim={limit}"
                    );
                }
            }
        }
    }
}
