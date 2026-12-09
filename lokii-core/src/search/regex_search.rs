use regex::RegexBuilder;

use super::ranking::{BaseNameScore, MatchTier, RecordRankContext};
use super::{AdvancedSearchResult, CompiledRecordFilter, SearchMode};
use crate::compact_index::CompactIndex;
use crate::indexer::IndexStore;
use crate::string_pool::NameSignature;

/// 从正则中提取“所有命中都必然包含”的 ASCII 字面量片段，生成签名超集掩码。
///
/// 这里刻意只处理可证明安全的子集：普通字母/数字/下划线/中划线、转义标点，
/// 以及 `.`、`^`、`$` 这类不产生字符的锚点。分组、字符类、花括号量词、分支
/// 一律放弃预筛——它们的字面量并不一定是命中名字的连续子串，强行要求会静默漏结果。
/// 量词会撤销前一个字符：`ab?` 的 `b`、`foo*` 的最后一个 `o` 都不是必然出现的，
/// 连同相邻 bigram 一起丢弃，宁可少剪枝也不能漏召回。
fn required_signature_for_regex(pattern: &str) -> NameSignature {
    let bytes = pattern.as_bytes();
    let mut sig = NameSignature::default();
    let mut run = String::new();

    fn flush(run: &mut String, sig: &mut NameSignature) {
        if !run.is_empty() {
            *sig = sig.union(NameSignature::from_substring_query(run));
            run.clear();
        }
    }

    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            // 分组、字符类、花括号量词、分支：无法廉价证明“必然子串”。
            b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'|' => {
                return NameSignature::default();
            }
            // 转义：只有“转义标点”仍是固定字面量（\.、\+ 等）；
            // \d、\w、\xNN、\p{..} 这类字符类/编码转义必须整体放弃预筛。
            // 将转义标点推入当前 run 而非立即并入 sig，以便后续紧跟 * / + / ? 量词时可由 run.pop() 正确撤销。
            b'\\' => {
                let Some(&next) = bytes.get(i + 1) else {
                    return NameSignature::default();
                };
                if next.is_ascii_alphanumeric() || !next.is_ascii() {
                    return NameSignature::default();
                }
                run.push(next as char);
                i += 1;
            }
            // 量词：前一个字符不是必然出现（* / ?），或与前一字符的相邻关系不成立（+）。
            b'*' | b'+' | b'?' => {
                run.pop();
                flush(&mut run, &mut sig);
            }
            // 零宽锚点与任意字符：只结束当前字面量，不产生必需位。
            b'.' | b'^' | b'$' => flush(&mut run, &mut sig),
            _ if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' => {
                run.push(b.to_ascii_lowercase() as char);
            }
            _ => flush(&mut run, &mut sig),
        }
        i += 1;
    }
    flush(&mut run, &mut sig);
    sig
}

/// 正则检索器，接入预编译位掩码记录过滤器以达成零堆分配预筛选。
///
/// Queries are expected to start with "regex:" prefix (stripped before compilation).
/// Case-insensitive matching per R1.3. Invalid regex returns an error string
/// instead of panicking (per D-07). A size_limit caps pathological patterns.
pub fn search(
    store: &IndexStore,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
) -> (Vec<AdvancedSearchResult>, Option<String>) {
    let read = store.read();
    search_index(&read, query, filter, max_results, false)
}

/// 接收统一快照读锁的正则检索实现，杜绝锁重入与快照位掩码漂移。
pub fn search_index(
    read: &CompactIndex,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
) -> (Vec<AdvancedSearchResult>, Option<String>) {
    search_index_with_sort(
        read,
        query,
        filter,
        max_results,
        case_sensitive,
        super::SearchSort::Relevance,
    )
}

pub(crate) fn search_index_with_sort(
    read: &CompactIndex,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    sort: super::SearchSort,
) -> (Vec<AdvancedSearchResult>, Option<String>) {
    search_index_with_sort_and_ctx(
        read,
        query,
        filter,
        max_results,
        case_sensitive,
        sort,
        RecordRankContext::default(),
    )
}

/// 允许注入 `RecordRankContext` 的纯文件名正则检索入口（供完整路径模式统一隐藏项降权尺度）。
pub(crate) fn search_index_with_sort_and_ctx(
    read: &CompactIndex,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    sort: super::SearchSort,
    rank_ctx: RecordRankContext,
) -> (Vec<AdvancedSearchResult>, Option<String>) {
    let raw_pattern = query.trim().strip_prefix("regex:").unwrap_or(query.trim());
    if raw_pattern.is_empty() {
        return (Vec::new(), None);
    }
    if raw_pattern.len() > 1024 {
        return (
            Vec::new(),
            Some("Regex pattern exceeds 1024 bytes limit".to_string()),
        );
    }
    let pattern_nfc = crate::cjk::normalize_nfc_cow(raw_pattern);
    let regex = match RegexBuilder::new(&pattern_nfc)
        .case_insensitive(!case_sensitive)
        .size_limit(10_000_000)
        .build()
    {
        Ok(regex) => regex,
        Err(error) => return (Vec::new(), Some(format!("Invalid regex: {error}"))),
    };
    let req = required_signature_for_regex(&pattern_nfc);
    let targets_hidden = raw_pattern.starts_with(r"\.") || raw_pattern.starts_with(r"^\.");
    let ranked_entries: Vec<(usize, f64)> = if sort != super::SearchSort::Relevance {
        super::rank_unique_names_sorted(read, filter, max_results, req, sort, |name, _folded| {
            let name_nfc = crate::cjk::normalize_nfc_cow(name);
            regex.is_match(&name_nfc)
        })
        .into_iter()
        .map(|c| (c.ordinal, 1.0))
        .collect()
    } else {
        super::rank_unique_names(
            read,
            filter,
            max_results,
            req,
            targets_hidden,
            &rank_ctx,
            |name, _folded| {
                let name_nfc = crate::cjk::normalize_nfc_cow(name);
                let m = regex.find(&name_nfc)?;
                let tier = if m.start() == 0 && m.end() == name_nfc.len() {
                    MatchTier::FullExact
                } else if m.start() == 0 {
                    MatchTier::Prefix
                } else {
                    MatchTier::Substring
                };
                Some(BaseNameScore::for_tier_only(name, tier, 0))
            },
        )
        .into_iter()
        .map(|c| (c.ordinal, c.score.to_f64()))
        .collect()
    };
    let capture_count = regex.captures_len();
    let results = ranked_entries
        .into_iter()
        .filter_map(|(ordinal, score)| {
            let view = read.view(crate::compact_index::EntryId(ordinal))?;
            let name = view.name;
            let name_nfc = crate::cjk::normalize_nfc_cow(name);
            let name_is_ascii = name.is_ascii();
            let mut match_positions = Vec::new();
            let push_span = |spans: &mut Vec<(usize, usize)>, s: usize, e: usize| {
                if name_is_ascii {
                    spans.push((s, e));
                } else if let Some(orig_span) = super::map_norm_span_to_orig(name, &name_nfc, s, e) {
                    spans.push(orig_span);
                }
            };

            if capture_count > 1 {
                // 模式 A：用户显式定义了捕获组（如 /(test_\d+)/ 或 prefix_(.+)_suffix）
                // 优先提取 1..N 捕获组区间，为用户提供靶向投影高亮
                for caps in regex.captures_iter(&name_nfc) {
                    let mut captured_any = false;
                    for i in 1..caps.len() {
                        if let Some(m) = caps.get(i) {
                            if !m.as_str().is_empty() {
                                push_span(&mut match_positions, m.start(), m.end());
                                captured_any = true;
                            }
                        }
                    }
                    if !captured_any {
                        if let Some(m0) = caps.get(0) {
                            push_span(&mut match_positions, m0.start(), m0.end());
                        }
                    }
                }
            } else {
                // 模式 B：普通正则，提取所有匹配到的整体区间（支持单文件名内多处命中）
                for m in regex.find_iter(&name_nfc) {
                    push_span(&mut match_positions, m.start(), m.end());
                }
            }

            let merged_positions =
                super::disjunction::merge_highlight_spans(match_positions, name.len());

            Some(AdvancedSearchResult {
                entry: view.materialize(),
                score,
                match_positions: merged_positions,
                parent_match_positions: Vec::new(),
                search_mode: SearchMode::Regex,
            })
        })
        .collect();
    (results, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::{FileEntry, IndexStore};

    fn make_entry(name: &str, path: &str) -> FileEntry {
        let extension = std::path::Path::new(name)
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension,
        }
    }

    fn test_store() -> IndexStore {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/main.rs"),
            make_entry("my_main.rs", "/my_main.rs"),
            make_entry("main.py", "/main.py"),
            make_entry("readme.md", "/readme.md"),
        ]);
        store
    }

    #[test]
    fn test_regex_caret_main() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, error) = search(&store, "regex:^main", &filter, 500);
        assert!(error.is_none());
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].entry.name, "main.py");
        assert_eq!(results[1].entry.name, "main.rs");
    }

    #[test]
    fn test_regex_rs_extension() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, error) = search(&store, r"regex:\.rs$", &filter, 500);
        assert!(error.is_none());
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].entry.name, "main.rs");
        assert_eq!(results[1].entry.name, "my_main.rs");
    }

    #[test]
    fn test_regex_case_insensitive() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, error) = search(&store, "regex:MAIN", &filter, 500);
        assert!(error.is_none());
        // All entries with "main" in name
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn test_invalid_regex_returns_error() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, error) = search(&store, "regex:[invalid", &filter, 500);
        assert!(results.is_empty());
        assert!(error.is_some());
        assert!(error.unwrap().contains("Invalid regex:"));
    }

    #[test]
    fn test_match_positions_contains_regex_range() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, _) = search(&store, "regex:^main", &filter, 500);
        assert!(!results.is_empty());
        // "main.py" -> match at (0, 4) for "main"
        let main_py = results.iter().find(|r| r.entry.name == "main.py").unwrap();
        assert_eq!(main_py.match_positions, vec![(0, 4)]);
    }

    #[test]
    fn test_results_sorted_by_name() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, _) = search(&store, "regex:main", &filter, 500);
        let names: Vec<&str> = results.iter().map(|r| r.entry.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn test_empty_pattern_after_prefix() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, error) = search(&store, "regex:", &filter, 500);
        assert!(results.is_empty());
        assert!(error.is_none());
    }

    #[test]
    fn test_search_mode_is_regex() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, _) = search(&store, "regex:main", &filter, 500);
        for r in &results {
            assert_eq!(r.search_mode, SearchMode::Regex);
        }
    }

    #[test]
    fn regex_prefilter_keeps_quantified_grouped_and_escaped_literals() {
        let store = IndexStore::new();
        store.replace(
            ["ac", "aa", "fo", "bar", "A.txt"]
                .into_iter()
                .map(|name| make_entry(name, &format!("/{name}")))
                .collect(),
        );

        let filter = CompiledRecordFilter::default();
        for (pattern, expected) in [
            ("regex:ab{0,1}c", "ac"),
            ("regex:(fo)?bar", "bar"),
            ("regex:\\x41", "A.txt"),
            ("regex:a{2}", "aa"),
            ("regex:foo*", "fo"),
        ] {
            let (results, error) = search(&store, pattern, &filter, 100);
            assert!(error.is_none(), "{pattern}: {error:?}");
            assert!(
                results.iter().any(|result| result.entry.name == expected),
                "{pattern} must match {expected}, got {:?}",
                results.iter().map(|r| r.entry.name.as_str()).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn regex_prefilter_never_drops_a_match() {
        use regex::RegexBuilder;

        let names = [
            "ac", "aa", "fo", "bar", "A.txt", "foo", "a", "ab", "abc", "a-b", "fao",
        ];
        let patterns = [
            "ab{0,1}c",
            "(fo)?bar",
            r"\x41",
            "a{2}",
            "foo*",
            "fo*",
            "ab?",
            "[a-c]+",
            "^foo",
            "foo$",
            "foo|bar",
            "a.b",
            r"a\+b",
            r"a\.?b",
            r"a\.*b",
            r"a\.+b",
            r"\d+",
            r"[\]]",
            "f.o",
            ".*",
        ];

        for pattern in patterns {
            let regex = RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .unwrap();
            let required = required_signature_for_regex(pattern);
            for name in names {
                if !regex.is_match(name) {
                    continue;
                }
                let signature = NameSignature::from_name(name, None);
                assert!(
                    signature.contains(required),
                    "prefilter for {pattern:?} must keep matching name {name:?}"
                );
            }
        }
    }

    #[test]
    fn test_max_results_truncation() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let (results, _) = search(&store, "regex:main", &filter, 1);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_regex_with_compiled_filter() {
        let store = test_store();
        let read = store.read();
        let query_filter = super::super::QueryFilter {
            file_type: super::super::FileType::Document,
            custom_ext: None,
            ..Default::default()
        };
        let filter = CompiledRecordFilter::compile(&read, &query_filter);
        drop(read);

        // "main" 匹配 main.rs, my_main.rs, main.py，但在 Document 过滤下应全被排除
        let (results, error) = search(&store, "regex:main", &filter, 500);
        assert!(error.is_none());
        assert!(results.is_empty());

        // "readme" 在 Document 过滤下命中 readme.md
        let (results_doc, error_doc) = search(&store, "regex:readme", &filter, 500);
        assert!(error_doc.is_none());
        assert_eq!(results_doc.len(), 1);
        assert_eq!(results_doc[0].entry.name, "readme.md");
    }

    #[test]
    fn test_regex_escaped_literal_with_quantifier() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("ab", "/ab"),
            make_entry("a.b", "/a.b"),
            make_entry("axb", "/axb"),
        ]);
        let filter = CompiledRecordFilter::default();
        let (results, error) = search(&store, r"regex:^a\.?b$", &filter, 500);
        assert!(error.is_none());
        let names: Vec<_> = results.into_iter().map(|r| r.entry.name).collect();
        // 接入双层复合排序后，更凝练的全名精确命中 "ab" 排在 "a.b" 之前
        assert_eq!(names, ["ab", "a.b"]);
    }

    #[test]
    fn test_regex_long_s_case_folding_no_head_bucket_false_negative() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("ſample.txt", "/a/ſample.txt"),
            make_entry("other.txt", "/a/other.txt"),
        ]);
        store.warm_query_index();
        let filter = CompiledRecordFilter::default();
        let (results, error) = search(&store, r"regex:(?i)^s", &filter, 50);
        assert!(error.is_none());
        let names: Vec<_> = results.into_iter().map(|r| r.entry.name).collect();
        assert_eq!(names, ["ſample.txt"]);
    }
}
