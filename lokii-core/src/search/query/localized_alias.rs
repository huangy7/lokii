use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::Utf32Str;

use crate::compact_index::{split_path, CompactIndex, EntryId, HotRecord, RecordStore};

use super::alias_index::{localized_aliases_for, AliasVariant, LocalizedAliasIndex};
use super::path_query::{
    apply_scope_highlights, find_scope_highlight_range, PathCandidate, PathQuery,
};
use super::plan::{cmp_advanced_by_sort, QueryPlan};
use super::super::engines::wildcard::{
    find_wildcard_positions, has_glob_meta, matches_wildcard_terms,
};
use super::super::filter::QueryToken;
use super::super::ranking::{
    is_app_bundle_name, keywords_target_hidden, score_name_rank, score_record_with_meta,
    BaseNameScore, MatchTier, RankScore, RecordRankContext,
};
use super::super::regex::UserRegex;
use super::super::{
    find_positions, merge_highlight_spans, AdvancedSearchResult, CompiledRecordFilter,
    DisjunctionQuery, SearchMode, SearchSort,
};

struct AliasCandidateMatch {
    ordinal: usize,
    score: RankScore,
    display_name: String,
    display_match_positions: Vec<(usize, usize)>,
    parent_match_positions: Vec<(usize, usize)>,
    search_mode: SearchMode,
}

impl AliasCandidateMatch {
    fn materialize(self, read: &CompactIndex) -> Option<AdvancedSearchResult> {
        let view = read.view(EntryId(self.ordinal))?;
        Some(AdvancedSearchResult {
            entry: view.materialize(),
            score: self.score.to_f64(),
            match_positions: Vec::new(),
            parent_match_positions: self.parent_match_positions,
            search_mode: self.search_mode,
            display_name: Some(self.display_name),
            display_match_positions: self.display_match_positions,
        })
    }
}

struct EntryFilterMeta {
    ordinal: usize,
    hot: HotRecord,
    is_app_bundle: bool,
    is_name_hidden: bool,
    parent_depth: usize,
    parent_hidden: bool,
}

#[inline]
fn resolve_entry_meta(
    read: &CompactIndex,
    store: RecordStore<'_>,
    ordinal: usize,
    filter: &CompiledRecordFilter,
) -> Option<EntryFilterMeta> {
    let hot = store.get_hot(ordinal)?;
    let disk_name = read.record_name_hot(hot);
    if !filter.is_passthrough()
        && !filter.matches_hot_in(read, store, ordinal, hot, Some(disk_name))
    {
        return None;
    }
    let (parent_depth, parent_hidden) = read.record_parent_meta_hot(hot);
    Some(EntryFilterMeta {
        ordinal,
        hot,
        is_app_bundle: is_app_bundle_name(disk_name),
        is_name_hidden: disk_name.starts_with('.'),
        parent_depth,
        parent_hidden,
    })
}

#[inline]
fn score_with_entry_meta(
    meta: &EntryFilterMeta,
    mut base: BaseNameScore,
    rank_ctx: &RecordRankContext,
    targets_hidden: bool,
) -> RankScore {
    base.is_app_bundle_name = meta.is_app_bundle;
    base.is_name_hidden = meta.is_name_hidden;
    score_record_with_meta(
        base,
        meta.hot.is_dir,
        meta.parent_depth,
        meta.parent_hidden,
        rank_ctx,
        targets_hidden,
        0,
    )
}

#[inline]
fn span_match_tier(start: usize, end: usize, full_len: usize) -> MatchTier {
    if start == 0 && end == full_len {
        MatchTier::FullExact
    } else if start == 0 {
        MatchTier::Prefix
    } else {
        MatchTier::Substring
    }
}

#[inline]
fn content_tokens_without_scope(tokens: &[QueryToken]) -> Vec<&QueryToken> {
    tokens
        .iter()
        .filter(|t| !t.negated && !t.text.is_empty() && (t.quoted || !t.text.starts_with("in:")))
        .collect()
}

fn prepare_substring_keywords(
    tokens: &[&QueryToken],
    case_sensitive: bool,
) -> (Vec<String>, Vec<String>) {
    let keywords: Vec<String> = tokens
        .iter()
        .map(|t| {
            if case_sensitive {
                crate::cjk::normalize_and_simplify_cow(&t.text).into_owned()
            } else {
                crate::cjk::fold_str(&t.text)
            }
        })
        .collect();
    let raw_keywords: Vec<String> = tokens
        .iter()
        .map(|t| crate::cjk::normalize_nfc_cow(&t.text).into_owned())
        .collect();
    (keywords, raw_keywords)
}

fn highlight_substring(orig: &str, keywords: &[String]) -> Vec<(usize, usize)> {
    let kw_prepared: Vec<(&str, String)> = keywords
        .iter()
        .map(|k| (k.as_str(), crate::cjk::fold_str(k)))
        .collect();
    let kw_refs: Vec<(&str, &str)> = kw_prepared
        .iter()
        .map(|(raw, lower)| (*raw, lower.as_str()))
        .collect();
    let orig_folded = crate::cjk::fold_cow(orig);
    find_positions(orig, orig_folded.as_ref(), &kw_refs)
}

#[allow(clippy::too_many_arguments)]
fn scan_best_alias_matches<P>(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    rank_ctx: &RecordRankContext,
    targets_hidden: bool,
    search_mode: SearchMode,
    mut score_variant: impl FnMut(&AliasVariant) -> Option<(BaseNameScore, P)>,
    mut make_spans: impl FnMut(&AliasVariant, P) -> Vec<(usize, usize)>,
) -> Vec<AdvancedSearchResult> {
    let alias_index = localized_aliases_for(read);
    if alias_index.entries.is_empty() {
        return Vec::new();
    }
    let store = read.record_store();
    let mut results = Vec::new();

    for entry in &alias_index.entries {
        let Some(meta) = resolve_entry_meta(read, store, entry.ordinal, filter) else {
            continue;
        };
        let mut best: Option<(RankScore, &AliasVariant, P)> = None;
        for variant in &entry.variants {
            let Some((base, payload)) = score_variant(variant) else {
                continue;
            };
            let score = score_with_entry_meta(&meta, base, rank_ctx, targets_hidden);
            if best.as_ref().is_none_or(|(prev, _, _)| score > *prev) {
                best = Some((score, variant, payload));
            }
        }
        if let Some((score, variant, payload)) = best {
            let matched = AliasCandidateMatch {
                ordinal: meta.ordinal,
                score,
                display_name: variant.orig.clone(),
                display_match_positions: make_spans(variant, payload),
                parent_match_positions: Vec::new(),
                search_mode,
            };
            if let Some(res) = matched.materialize(read) {
                results.push(res);
            }
        }
    }

    results
}

fn search_localized_substring_tokens(
    read: &CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    case_sensitive: bool,
    explicit_lock: bool,
    rank_ctx: RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let content = content_tokens_without_scope(tokens);
    if content.is_empty() {
        return Vec::new();
    }
    if content.len() == 1
        && !content[0].quoted
        && content[0].text.starts_with('.')
        && !super::super::filter::is_dotfile_query(&content[0].text)
    {
        return Vec::new();
    }

    let (keywords, raw_keywords) = prepare_substring_keywords(&content, case_sensitive);
    if keywords.is_empty() {
        return Vec::new();
    }
    let all_ascii = keywords.iter().all(|k| k.is_ascii());
    let targets_hidden = keywords_target_hidden(false, &keywords);

    scan_best_alias_matches(
        read,
        filter,
        &rank_ctx,
        targets_hidden,
        SearchMode::Substring,
        |variant| {
            score_name_rank(
                &variant.orig,
                Some(&variant.folded),
                &keywords,
                &raw_keywords,
                all_ascii,
                case_sensitive,
                explicit_lock,
            )
            .map(|base| (base, ()))
        },
        |variant, ()| highlight_substring(&variant.orig, &keywords),
    )
}

fn search_localized_wildcard(
    read: &CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    case_sensitive: bool,
    rank_ctx: RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let active_tokens = content_tokens_without_scope(tokens);
    if active_tokens.is_empty() {
        return Vec::new();
    }
    if active_tokens.len() == 1
        && !active_tokens[0].quoted
        && active_tokens[0].text.trim() == "*"
    {
        return Vec::new();
    }

    let has_any_glob = active_tokens
        .iter()
        .any(|t| !t.quoted && has_glob_meta(t.text.trim()));
    let multi_and_mode = active_tokens.len() > 1 && has_any_glob;
    let (patterns, quoted_flags): (Vec<String>, Vec<bool>) = if multi_and_mode {
        active_tokens
            .iter()
            .map(|t| {
                let raw = t.text.trim();
                let pat = if case_sensitive {
                    crate::cjk::normalize_and_simplify_cow(raw).into_owned()
                } else {
                    crate::cjk::fold_str(raw)
                };
                (pat, t.quoted)
            })
            .unzip()
    } else {
        let joined = active_tokens
            .iter()
            .map(|t| t.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let pat = if case_sensitive {
            crate::cjk::normalize_and_simplify_cow(&joined).into_owned()
        } else {
            crate::cjk::fold_str(&joined)
        };
        (vec![pat], vec![false])
    };

    let simple_suffix = if !multi_and_mode {
        patterns[0]
            .strip_prefix("*.")
            .filter(|rest| !rest.is_empty() && !rest.contains(['*', '?', '[', ']', '{', '}', '\\']))
    } else {
        None
    };
    let targets_hidden = patterns.iter().any(|p| p.starts_with('.'));

    super::super::pool::with_ascii_buf(|ascii_buf| {
        scan_best_alias_matches(
            read,
            filter,
            &rank_ctx,
            targets_hidden,
            SearchMode::Wildcard,
            |variant| {
                if !matches_wildcard_terms(
                    &variant.orig,
                    Some(&variant.folded),
                    &patterns,
                    Some(&quoted_flags),
                    multi_and_mode,
                    simple_suffix,
                    case_sensitive,
                    ascii_buf,
                ) {
                    return None;
                }
                let spans = find_wildcard_positions(
                    &variant.orig,
                    &patterns,
                    Some(&quoted_flags),
                    case_sensitive,
                );
                let tier = spans
                    .first()
                    .map_or(MatchTier::Substring, |&(s, e)| {
                        span_match_tier(s, e, variant.orig.len())
                    });
                Some((BaseNameScore::for_tier_only(&variant.orig, tier, 0), spans))
            },
            |_variant, spans| spans,
        )
    })
}

fn search_localized_regex(
    read: &CompactIndex,
    compiled: &UserRegex,
    filter: &CompiledRecordFilter,
    rank_ctx: RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let targets_hidden = compiled.targets_hidden();
    scan_best_alias_matches(
        read,
        filter,
        &rank_ctx,
        targets_hidden,
        SearchMode::Regex,
        |variant| {
            let orig_nfc = crate::cjk::normalize_nfc_cow(&variant.orig);
            let m = compiled.regex.find(&orig_nfc)?;
            let tier = span_match_tier(m.start(), m.end(), orig_nfc.len());
            Some((BaseNameScore::for_tier_only(&variant.orig, tier, 0), ()))
        },
        |variant, ()| compiled.highlight_spans(&variant.orig),
    )
}

fn search_localized_fuzzy_jump(
    read: &CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    case_sensitive: bool,
    seen: &HashSet<String>,
) -> Vec<(AdvancedSearchResult, u32)> {
    let content = content_tokens_without_scope(tokens);
    if content.is_empty() {
        return Vec::new();
    }
    let joined = content
        .iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let query = joined.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let alias_index = localized_aliases_for(read);
    if alias_index.entries.is_empty() {
        return Vec::new();
    }

    let query_norm = crate::cjk::normalize_and_simplify_cow(query);
    let case_matching = if case_sensitive {
        CaseMatching::Respect
    } else {
        CaseMatching::Ignore
    };
    let pattern = Pattern::new(
        &query_norm,
        case_matching,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let targets_hidden = content.iter().any(|t| t.text.starts_with('.'));
    let rank_ctx = RecordRankContext::default();
    let store = read.record_store();
    let mut indices = Vec::new();

    super::super::pool::with_fuzzy_scratch(|matcher, buffer| {
        alias_index
            .entries
            .iter()
            .filter_map(|entry| {
                if seen.contains(&entry.path) {
                    return None;
                }
                let meta = resolve_entry_meta(read, store, entry.ordinal, filter)?;
                let mut best: Option<(AliasCandidateMatch, u32)> = None;
                for variant in &entry.variants {
                    let target: Cow<'_, str> = if case_sensitive {
                        crate::cjk::normalize_and_simplify_cow(&variant.orig)
                    } else {
                        Cow::Borrowed(variant.folded.as_str())
                    };
                    let haystack = Utf32Str::new(&target, buffer);
                    let Some(raw_score) = pattern.score(haystack, matcher) else {
                        continue;
                    };
                    let base = BaseNameScore::for_fuzzy(&variant.orig, raw_score);
                    let score = score_with_entry_meta(&meta, base, &rank_ctx, targets_hidden);
                    if best.as_ref().is_none_or(|(prev, _)| score > prev.score) {
                        let norm = crate::cjk::normalize_and_simplify_cow(&variant.orig);
                        let norm_haystack = Utf32Str::new(&norm, buffer);
                        indices.clear();
                        let matched_norm = pattern
                            .indices(norm_haystack, matcher, &mut indices)
                            .is_some();
                        let spans = if matched_norm || case_sensitive {
                            indices.sort_unstable();
                            indices.dedup();
                            super::super::engines::fuzzy::map_fuzzy_indices_to_orig(
                                &variant.orig,
                                &norm,
                                norm_haystack,
                                &indices,
                            )
                        } else {
                            let folded_haystack = Utf32Str::new(&variant.folded, buffer);
                            indices.clear();
                            pattern.indices(folded_haystack, matcher, &mut indices);
                            indices.sort_unstable();
                            indices.dedup();
                            super::super::engines::fuzzy::map_fuzzy_indices_to_orig(
                                &variant.orig,
                                &variant.folded,
                                folded_haystack,
                                &indices,
                            )
                        };
                        best = Some((
                            AliasCandidateMatch {
                                ordinal: meta.ordinal,
                                score,
                                display_name: variant.orig.clone(),
                                display_match_positions: spans,
                                parent_match_positions: Vec::new(),
                                search_mode: SearchMode::Fuzzy,
                            },
                            raw_score,
                        ));
                    }
                }
                best.and_then(|(matched, raw_score)| {
                    matched.materialize(read).map(|res| (res, raw_score))
                })
            })
            .collect()
    })
}

fn search_localized_disjunction(
    read: &CompactIndex,
    disjunction: &DisjunctionQuery,
    fallback_filter: &CompiledRecordFilter,
    clause_filters: &[CompiledRecordFilter],
    explicit_lock: bool,
    rank_ctx: RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let alias_index = localized_aliases_for(read);
    if alias_index.entries.is_empty() || disjunction.is_empty() {
        return Vec::new();
    }

    struct ClauseMatcher<'a> {
        is_wildcard: bool,
        multi_and_wildcard: bool,
        simple_suffix: Option<String>,
        keywords: Vec<String>,
        raw_keywords: Vec<String>,
        all_ascii: bool,
        case_sensitive: bool,
        targets_hidden: bool,
        filter: &'a CompiledRecordFilter,
        scope_candidates: &'a [PathCandidate],
    }

    let prepared: Vec<ClauseMatcher<'_>> = disjunction
        .clauses
        .iter()
        .enumerate()
        .filter_map(|(idx, clause)| {
            if clause.extension.is_some() || clause.keywords.is_empty() {
                return None;
            }
            let filter = clause_filters.get(idx).unwrap_or(fallback_filter);
            let multi_and_wildcard = clause.is_wildcard
                && clause.keywords.len() > 1
                && clause.keywords.iter().any(|k| has_glob_meta(k));
            let simple_suffix = if clause.is_wildcard && !multi_and_wildcard {
                clause
                    .keywords
                    .first()
                    .and_then(|p| p.strip_prefix("*."))
                    .filter(|rest| {
                        !rest.is_empty()
                            && !rest.contains(['*', '?', '[', ']', '{', '}', '\\'])
                    })
                    .map(str::to_owned)
            } else {
                None
            };
            let keywords = if clause.is_wildcard && !multi_and_wildcard && clause.keywords.len() > 1
            {
                vec![clause.keywords.join(" ")]
            } else {
                clause.keywords.clone()
            };
            let all_ascii = keywords.iter().all(|k| k.is_ascii());
            let targets_hidden = keywords_target_hidden(false, &keywords);
            Some(ClauseMatcher {
                is_wildcard: clause.is_wildcard,
                multi_and_wildcard,
                simple_suffix,
                keywords,
                raw_keywords: clause.raw_keywords.clone(),
                all_ascii,
                case_sensitive: clause.is_case_sensitive,
                targets_hidden,
                filter,
                scope_candidates: &clause.scope_candidates,
            })
        })
        .collect();

    if prepared.is_empty() {
        return Vec::new();
    }

    let store = read.record_store();
    let mut results = Vec::new();

    super::super::pool::with_ascii_buf(|ascii_buf| {
        for entry in &alias_index.entries {
            let ordinal = entry.ordinal;
            let Some(hot) = store.get_hot(ordinal) else {
                continue;
            };
            let disk_name = read.record_name_hot(hot);
            let (parent_depth, parent_hidden) = read.record_parent_meta_hot(hot);
            let is_app = is_app_bundle_name(disk_name);
            let is_name_hidden = disk_name.starts_with('.');

            struct BestDisjunctionHit<'a> {
                score: RankScore,
                orig: &'a str,
                spans: Vec<(usize, usize)>,
                parent_spans: Vec<(usize, usize)>,
            }
            let mut best_overall: Option<BestDisjunctionHit<'_>> = None;

            for clause in &prepared {
                if !clause.filter.is_passthrough()
                    && !clause
                        .filter
                        .matches_hot_in(read, store, ordinal, hot, Some(disk_name))
                {
                    continue;
                }
                for variant in &entry.variants {
                    let base = if clause.is_wildcard {
                        if !matches_wildcard_terms(
                            &variant.orig,
                            Some(&variant.folded),
                            &clause.keywords,
                            None,
                            clause.multi_and_wildcard,
                            clause.simple_suffix.as_deref(),
                            clause.case_sensitive,
                            ascii_buf,
                        ) {
                            continue;
                        }
                        BaseNameScore::for_tier_only(&variant.orig, MatchTier::Substring, 0)
                    } else {
                        let Some(b) = score_name_rank(
                            &variant.orig,
                            Some(&variant.folded),
                            &clause.keywords,
                            &clause.raw_keywords,
                            clause.all_ascii,
                            clause.case_sensitive,
                            explicit_lock,
                        ) else {
                            continue;
                        };
                        b
                    };

                    let mut adjusted_base = base;
                    adjusted_base.is_app_bundle_name = is_app;
                    adjusted_base.is_name_hidden = is_name_hidden;
                    let score = score_record_with_meta(
                        adjusted_base,
                        hot.is_dir,
                        parent_depth,
                        parent_hidden,
                        &rank_ctx,
                        clause.targets_hidden,
                        0,
                    );
                    let spans = if clause.is_wildcard {
                        find_wildcard_positions(
                            &variant.orig,
                            &clause.keywords,
                            None,
                            clause.case_sensitive,
                        )
                    } else {
                        highlight_substring(&variant.orig, &clause.keywords)
                    };
                    let mut parent_spans = Vec::new();
                    if !clause.scope_candidates.is_empty() {
                        let parent = read.record_parent_cow_hot(hot);
                        if let Some(pspan) =
                            find_scope_highlight_range(parent.as_ref(), clause.scope_candidates)
                        {
                            parent_spans.push(pspan);
                        }
                    }

                    match &mut best_overall {
                        Some(best) => {
                            if best.orig == variant.orig.as_str() {
                                if score > best.score {
                                    best.score = score;
                                }
                                best.spans.extend(spans);
                                best.parent_spans.extend(parent_spans);
                            } else if score > best.score {
                                *best = BestDisjunctionHit {
                                    score,
                                    orig: variant.orig.as_str(),
                                    spans,
                                    parent_spans,
                                };
                            }
                        }
                        None => {
                            best_overall = Some(BestDisjunctionHit {
                                score,
                                orig: variant.orig.as_str(),
                                spans,
                                parent_spans,
                            });
                        }
                    }
                }
            }

            if let Some(BestDisjunctionHit {
                score,
                orig,
                mut spans,
                parent_spans,
            }) = best_overall
            {
                spans.retain(|&(s, e)| {
                    s < e
                        && e <= orig.len()
                        && orig.is_char_boundary(s)
                        && orig.is_char_boundary(e)
                });
                let display_match_positions = merge_highlight_spans(spans, orig.len());
                let parent_match_positions = if parent_spans.is_empty() {
                    Vec::new()
                } else {
                    let parent_cow = read.record_parent_cow_hot(hot);
                    let parent = parent_cow.as_ref().trim_end_matches('/');
                    merge_highlight_spans(parent_spans, parent.len())
                };
                if let Some(view) = read.view(EntryId(ordinal)) {
                    results.push(AdvancedSearchResult {
                        entry: view.materialize(),
                        score: score.to_f64(),
                        match_positions: Vec::new(),
                        parent_match_positions,
                        search_mode: SearchMode::Substring,
                        display_name: Some(orig.to_owned()),
                        display_match_positions,
                    });
                }
            }
        }
    });

    results
}

fn search_localized_single_clause(
    read: &CompactIndex,
    plan: &QueryPlan,
    compiled_filter: &CompiledRecordFilter,
    run_fuzzy_jump: bool,
) -> Vec<AdvancedSearchResult> {
    if plan.single_extension_exists == Some(true) {
        return Vec::new();
    }
    let rank_ctx = if plan.full_path_active {
        RecordRankContext::full_path()
    } else {
        RecordRankContext::default()
    };

    match plan.effective_mode {
        SearchMode::Auto | SearchMode::Substring => search_localized_substring_tokens(
            read,
            &plan.parsed.positive_tokens,
            compiled_filter,
            plan.is_case_sensitive,
            plan.explicit_lock,
            rank_ctx,
        ),
        SearchMode::Wildcard => search_localized_wildcard(
            read,
            &plan.parsed.positive_tokens,
            compiled_filter,
            plan.is_case_sensitive,
            rank_ctx,
        ),
        SearchMode::Regex => match &plan.compiled_regex {
            Some(Ok(Some(compiled))) => {
                search_localized_regex(read, compiled, compiled_filter, rank_ctx)
            }
            _ => Vec::new(),
        },
        SearchMode::Fuzzy => {
            let fuzzy_tokens = plan.fuzzy_tokens();
            let mut res = search_localized_substring_tokens(
                read,
                fuzzy_tokens,
                compiled_filter,
                plan.is_case_sensitive,
                plan.explicit_lock,
                RecordRankContext::default(),
            );
            if run_fuzzy_jump {
                let seen: HashSet<String> = res.iter().map(|r| r.entry.path.clone()).collect();
                let jump = search_localized_fuzzy_jump(
                    read,
                    fuzzy_tokens,
                    compiled_filter,
                    plan.is_case_sensitive,
                    &seen,
                );
                res.extend(jump.into_iter().map(|(r, _)| r));
            }
            res
        }
    }
}

fn merge_alias_matches(
    results: &mut Vec<AdvancedSearchResult>,
    alias_matches: Vec<AdvancedSearchResult>,
    max_results: usize,
    sort: SearchSort,
) {
    if alias_matches.is_empty() || max_results == 0 {
        return;
    }
    let mut by_path: HashMap<String, usize> = HashMap::with_capacity(results.len());
    for (idx, item) in results.iter().enumerate() {
        by_path.insert(item.entry.path.clone(), idx);
    }
    for alias_res in alias_matches {
        if let Some(&idx) = by_path.get(&alias_res.entry.path) {
            if sort == SearchSort::Relevance && alias_res.score > results[idx].score {
                results[idx] = alias_res;
            }
        } else {
            by_path.insert(alias_res.entry.path.clone(), results.len());
            results.push(alias_res);
        }
    }
    results.sort_by(|a, b| cmp_advanced_by_sort(a, b, sort));
    results.truncate(max_results);
}

#[inline]
fn decorate_entry(item: &mut AdvancedSearchResult, alias_index: &LocalizedAliasIndex) {
    if item.display_name.is_none() {
        if let Some(dn) = alias_index.display_name_for_path(&item.entry.path) {
            item.display_name = Some(dn.to_owned());
        }
    }
}

/// 主本地分片上的应用与系统目录本地化别名叠加模块：
/// 将多分支检索、路径去重合并与 `display_name` 回填收敛在单一接缝之后。
pub(super) struct AliasOverlay<'a> {
    read: &'a CompactIndex,
    enabled: bool,
}

impl<'a> AliasOverlay<'a> {
    #[inline]
    pub(super) fn new(shard_ctx: &super::plan::ShardContext<'a>) -> Self {
        Self {
            read: shard_ctx.index(),
            enabled: shard_ctx.supports_localized_aliases(),
        }
    }

    pub(super) fn apply_disjunction(
        &self,
        results: &mut Vec<AdvancedSearchResult>,
        plan: &QueryPlan,
        disjunction: &DisjunctionQuery,
        fallback_filter: &CompiledRecordFilter,
        clause_filters: &[CompiledRecordFilter],
        max_results: usize,
    ) {
        if !self.enabled || max_results == 0 {
            return;
        }
        let rank_ctx = if plan.full_path_active {
            RecordRankContext::full_path()
        } else {
            RecordRankContext::default()
        };
        let alias_matches = search_localized_disjunction(
            self.read,
            disjunction,
            fallback_filter,
            clause_filters,
            plan.explicit_lock,
            rank_ctx,
        );
        merge_alias_matches(results, alias_matches, max_results, plan.effective_sort);
        self.decorate(results);
    }

    pub(super) fn apply_path_query(
        &self,
        results: &mut Vec<AdvancedSearchResult>,
        shard_ctx: &crate::search::plan::ShardContext<'_>,
        plan: &QueryPlan,
        path_query: &PathQuery,
        compiled_filter: &CompiledRecordFilter,
        max_results: usize,
    ) {
        if !self.enabled || max_results == 0 {
            return;
        }
        if path_query.path_pattern.is_none()
            && !path_query.is_dir_only
            && !path_query.is_absolute_prefix
            && path_query.extension.is_none()
            && !path_query.name_terms.is_empty()
        {
            let scoped_filter = (!path_query.scope_candidates.is_empty()).then(|| {
                shard_ctx.compile_filter_with_drifted_scope(
                    &plan.effective_filter,
                    plan.is_case_sensitive,
                    &path_query.scope_candidates,
                    &plan.root_scope_candidates,
                )
            });
            let filter_ref = scoped_filter.as_ref().unwrap_or(compiled_filter);
            let mut alias_matches = search_localized_substring_tokens(
                self.read,
                &plan.parsed.positive_tokens,
                filter_ref,
                plan.is_case_sensitive,
                plan.explicit_lock,
                RecordRankContext::default(),
            );
            apply_scope_highlights(&mut alias_matches, &path_query.scope_candidates);
            merge_alias_matches(results, alias_matches, max_results, plan.effective_sort);
        }
        self.decorate(results);
    }

    pub(super) fn apply_single_clause(
        &self,
        results: &mut Vec<AdvancedSearchResult>,
        plan: &QueryPlan,
        compiled_filter: &CompiledRecordFilter,
        max_results: usize,
        run_fuzzy_jump: bool,
    ) {
        if !self.enabled || max_results == 0 {
            return;
        }
        let alias_matches =
            search_localized_single_clause(self.read, plan, compiled_filter, run_fuzzy_jump);
        merge_alias_matches(results, alias_matches, max_results, plan.effective_sort);
        self.decorate(results);
    }

    pub(super) fn decorate(&self, results: &mut [AdvancedSearchResult]) {
        if !self.enabled || results.is_empty() {
            return;
        }
        let alias_index = localized_aliases_for(self.read);
        if alias_index.entries.is_empty() {
            return;
        }
        for item in results {
            decorate_entry(item, alias_index);
        }
    }

    pub(super) fn apply_fuzzy_jump(
        &self,
        raw: &mut Vec<(AdvancedSearchResult, u32)>,
        plan: &QueryPlan,
        compiled_filter: &CompiledRecordFilter,
        max_results: usize,
        scope_candidates: &[PathCandidate],
        seen: &HashSet<String>,
    ) {
        if self.enabled && max_results > 0 {
            let mut jump_seen = seen.clone();
            for (res, _) in raw.iter() {
                jump_seen.insert(res.entry.path.clone());
            }
            let mut alias_jump = search_localized_fuzzy_jump(
                self.read,
                plan.fuzzy_tokens(),
                compiled_filter,
                plan.is_case_sensitive,
                &jump_seen,
            );
            raw.append(&mut alias_jump);
        }
        if !scope_candidates.is_empty() {
            for (item, _) in raw.iter_mut() {
                if item.parent_match_positions.is_empty() {
                    let parent = split_path(&item.entry.path).0;
                    if let Some(span) = find_scope_highlight_range(parent, scope_candidates) {
                        item.parent_match_positions = vec![span];
                    }
                }
            }
        }
        if self.enabled && !raw.is_empty() {
            let alias_index = localized_aliases_for(self.read);
            if !alias_index.entries.is_empty() {
                for (item, _) in raw.iter_mut() {
                    decorate_entry(item, alias_index);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use crate::indexer::{FileEntry, IndexStore};
    use crate::search::{
        search_shards, search_store, CaseSensitivity, FileType, QueryFilter, SearchMode,
        SearchRequest, SearchShard, SearchSort,
    };

    fn create_mock_app(
        root: &Path,
        dir_name: &str,
        zh_hans_name: &str,
        en_name: Option<&str>,
    ) -> String {
        let app_dir = root.join(dir_name);
        let res = app_dir.join("Contents/Resources");
        fs::create_dir_all(res.join("zh-Hans.lproj")).unwrap();
        fs::write(
            res.join("zh-Hans.lproj/InfoPlist.strings"),
            format!("\"CFBundleDisplayName\" = \"{zh_hans_name}\";\n"),
        )
        .unwrap();
        if let Some(en) = en_name {
            fs::create_dir_all(res.join("en.lproj")).unwrap();
            fs::write(
                res.join("en.lproj/InfoPlist.strings"),
                format!("\"CFBundleDisplayName\" = \"{en}\";\n"),
            )
            .unwrap();
        }
        app_dir.to_string_lossy().into_owned()
    }

    fn dir_entry(name: &str, path: &str, is_app: bool) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir: true,
            size: 0,
            modified: 1_700_000_000,
            created_at: 1_700_000_000,
            extension: if is_app {
                "app".to_string()
            } else {
                String::new()
            },
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn exclude_localized_app_name() {
        let tmp = tempfile::tempdir().unwrap();
        let app = create_mock_app(tmp.path(), "WeChat.app", "微信", Some("WeChat"));
        let store = IndexStore::new();
        store.replace(vec![dir_entry("WeChat.app", &app, true)]);
        store.warm_localized_aliases();
        for q in ["微信", "WeChat"] {
            assert_eq!(search_store(&store, &SearchRequest::new(q, 20)).results.len(), 1);
        }
        for q in ["WeChat !WeChat", "微信 !WeChat", "微信 !微信", "WeChat !微信", "微信 !微"] {
            let res = search_store(&store, &SearchRequest::new(q, 20));
            assert!(res.results.is_empty(), "query={q}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn exclude_alias_only_for_the_matching_bundle_and_clause() {
        let tmp = tempfile::tempdir().unwrap();
        let first = create_mock_app(&tmp.path().join("A"), "Demo.app", "笔记", None);
        let second = create_mock_app(&tmp.path().join("B"), "Demo.app", "日历", None);
        let store = IndexStore::new();
        store.replace(vec![
            dir_entry("Demo.app", &first, true),
            dir_entry("Demo.app", &second, true),
        ]);
        let res = search_store(&store, &SearchRequest::new("Demo !筆記", 20));
        assert_eq!(res.results.len(), 1);
        assert_eq!(res.results[0].entry.path, second);
        let union = search_store(&store, &SearchRequest::new("Demo !笔记 | 笔记", 20));
        assert_eq!(union.results.len(), 2);
    }

    #[test]
    fn localized_app_aliases_cover_pinyin_disjunction_wildcard_regex_fuzzy_and_scopes() {
        let tmp = tempfile::tempdir().unwrap();
        let apps_dir = tmp.path().join("Applications");
        let docs_dir = tmp.path().join("Docs");
        fs::create_dir_all(&apps_dir).unwrap();
        fs::create_dir_all(&docs_dir).unwrap();

        let wechat_path = create_mock_app(&apps_dir, "WeChat.app", "微信", Some("WeChat"));
        let lark_path = create_mock_app(&apps_dir, "Lark.app", "飞书", Some("Feishu"));
        let note_path = docs_dir.join("微信截图记录.txt");
        fs::write(&note_path, b"demo").unwrap();

        let store = IndexStore::new();
        store.replace(vec![
            dir_entry("Applications", &apps_dir.to_string_lossy(), false),
            dir_entry("WeChat.app", &wechat_path, true),
            dir_entry("Lark.app", &lark_path, true),
            FileEntry {
                name: "微信截图记录.txt".to_string(),
                path: note_path.to_string_lossy().into_owned(),
                is_dir: false,
                size: 4,
                modified: 1_700_000_000,
                created_at: 1_700_000_000,
                extension: "txt".to_string(),
            },
            dir_entry("Applications", "/Applications", false),
        ]);
        store.warm_localized_aliases();

        // 1. 搜索「微信」：WeChat.app 排在普通文本之前，且高亮 display_name 而非 disk name
        let zh = search_store(&store, &SearchRequest::new("微信", 20));
        assert_eq!(zh.results[0].entry.path, wechat_path);
        assert_eq!(zh.results[0].display_name.as_deref(), Some("微信"));
        assert!(!zh.results[0].display_match_positions.is_empty());
        assert!(zh.results[0].match_positions.is_empty());

        // 2. 全拼与简拼
        for q in ["weixin", "wx"] {
            let res = search_store(&store, &SearchRequest::new(q, 20));
            assert_eq!(
                res.results.first().map(|r| r.entry.path.as_str()),
                Some(wechat_path.as_str()),
                "query={q}"
            );
            assert_eq!(res.results[0].display_name.as_deref(), Some("微信"));
            assert!(!res.results[0].display_match_positions.is_empty());
        }

        // 3. 搜英文磁盘名 WeChat：同步附带 display_name = "微信"，且高亮磁盘名
        let en = search_store(&store, &SearchRequest::new("WeChat", 20));
        assert_eq!(en.results[0].entry.path, wechat_path);
        assert_eq!(en.results[0].display_name.as_deref(), Some("微信"));
        assert!(!en.results[0].match_positions.is_empty());
        assert!(en.results[0].display_match_positions.is_empty());

        // 4. 并集检索「微信 | 飞书」
        let dis = search_store(&store, &SearchRequest::new("微信 | 飞书", 20));
        let dis_paths: Vec<&str> = dis.results.iter().map(|r| r.entry.path.as_str()).collect();
        assert!(dis_paths.contains(&wechat_path.as_str()));
        assert!(dis_paths.contains(&lark_path.as_str()));

        // 5. 通配符 `*微信*`
        let wild = search_store(&store, &SearchRequest::new("*微信*", 20));
        assert!(wild.results.iter().any(|r| r.entry.path == wechat_path));

        // 6. 正则 `/^微/`
        let regex = search_store(&store, &SearchRequest::new("/^微/", 20));
        assert_eq!(regex.results[0].entry.path, wechat_path);
        assert_eq!(regex.results[0].display_name.as_deref(), Some("微信"));

        // 7. 模糊模式 `wx`
        let fuzzy = search_store(
            &store,
            &SearchRequest {
                query: "wx",
                mode: SearchMode::Fuzzy,
                filter: QueryFilter::default(),
                case_sensitivity: CaseSensitivity::Auto,
                max_results: 20,
                sort: SearchSort::Relevance,
                match_path: false,
            },
        );
        assert!(fuzzy.results.iter().any(|r| r.entry.path == wechat_path));

        // 8. `type:folder` 与 `type:doc` 过滤分别隔离 .app 目录与普通文档
        let folder_only = search_store(
            &store,
            &SearchRequest {
                query: "微信",
                mode: SearchMode::Auto,
                filter: QueryFilter {
                    file_type: FileType::Folder,
                    ..Default::default()
                },
                case_sensitivity: CaseSensitivity::Auto,
                max_results: 20,
                sort: SearchSort::Relevance,
                match_path: false,
            },
        );
        assert_eq!(folder_only.results.len(), 1);
        assert_eq!(folder_only.results[0].entry.path, wechat_path);

        let doc_only = search_store(
            &store,
            &SearchRequest {
                query: "微信",
                mode: SearchMode::Auto,
                filter: QueryFilter {
                    file_type: FileType::Document,
                    ..Default::default()
                },
                case_sensitivity: CaseSensitivity::Auto,
                max_results: 20,
                sort: SearchSort::Relevance,
                match_path: false,
            },
        );
        assert_eq!(doc_only.results.len(), 1);
        assert_eq!(doc_only.results[0].entry.path, note_path.to_string_lossy());

        // 9. `in:<dir> 微信` 作用域过滤生效
        let scoped_apps = format!("in:{} 微信", apps_dir.to_string_lossy());
        let scoped = search_store(&store, &SearchRequest::new(&scoped_apps, 20));
        assert_eq!(scoped.results.len(), 1);
        assert_eq!(scoped.results[0].entry.path, wechat_path);
        assert!(!scoped.results[0].parent_match_positions.is_empty());

        // 10. 顶层系统目录 `/Applications` 搜「应用程序」命中且带展示名
        let sys_apps = search_store(&store, &SearchRequest::new("应用程序", 20));
        let hit_sys = sys_apps
            .results
            .iter()
            .find(|r| r.entry.path == "/Applications")
            .expect("/Applications should match 应用程序");
        assert!(hit_sys.display_name.is_some());
        assert!(!hit_sys.display_match_positions.is_empty());

        // 11. 外置/离线分片不触发别名检索或装饰
        let read = store.read();
        let ext_shard = SearchShard {
            index: &read,
            configured_path: Some("/Volumes/Ext"),
            active_path: Some("/Volumes/Ext"),
            volume_name: Some("Ext"),
            is_offline: false,
        };
        let ext_res = search_shards(&[ext_shard], &SearchRequest::new("飞书", 20), true);
        assert!(ext_res.results.is_empty());

        let offline_shard = SearchShard {
            index: &read,
            configured_path: None,
            active_path: None,
            volume_name: None,
            is_offline: true,
        };
        let offline_res = search_shards(&[offline_shard], &SearchRequest::new("飞书", 20), true);
        assert!(offline_res.results.is_empty());
    }

    #[test]
    fn non_primary_and_offline_shards_skip_alias_cache_on_exclude_queries() {
        let store = IndexStore::new();
        store.replace(vec![FileEntry {
            name: "report.txt".to_string(),
            path: "/Volumes/Ext/report.txt".to_string(),
            is_dir: false,
            size: 16,
            modified: 1,
            created_at: 1,
            extension: "txt".to_string(),
        }]);
        let read = store.read();
        assert!(!read.has_derived_cache());

        let ext_shard = SearchShard {
            index: &read,
            configured_path: Some("/Volumes/Ext"),
            active_path: Some("/Volumes/Ext"),
            volume_name: Some("Ext"),
            is_offline: false,
        };
        let ext_res = search_shards(&[ext_shard], &SearchRequest::new("report !微信", 20), true);
        assert_eq!(ext_res.results.len(), 1);
        assert!(!read.has_derived_cache());

        let offline_shard = SearchShard {
            index: &read,
            configured_path: None,
            active_path: None,
            volume_name: None,
            is_offline: true,
        };
        let offline_res = search_shards(&[offline_shard], &SearchRequest::new("report !微信", 20), true);
        assert_eq!(offline_res.results.len(), 1);
        assert!(!read.has_derived_cache());
    }
}
