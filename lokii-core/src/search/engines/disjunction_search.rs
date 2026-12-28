use crate::compact_index::CompactIndex;
use crate::string_pool::NameSignature;

use super::super::disjunction::extension_matches;
use super::super::path_query::PathCandidate;
use super::super::ranking::{
    keywords_target_hidden, score_name_rank, score_record_with_meta, BaseNameScore, MatchTier,
    RankScore, RecordRankContext,
};
use super::super::substring::ExtMatcher;
use super::super::{
    find_positions, merge_highlight_spans, AdvancedSearchResult, CompiledRecordFilter,
    DisjunctionQuery, SearchMode,
};

struct PreparedDisjunctionClause<'a> {
    clause_idx: usize,
    is_extension: bool,
    is_filter_only: bool,
    is_wildcard: bool,
    multi_and_wildcard: bool,
    simple_suffix: Option<String>,
    extension: Option<&'a str>,
    ext_matcher: Option<ExtMatcher>,
    ext_ascii: bool,
    exact_suffix: Option<String>,
    keywords: Vec<String>,
    raw_keywords: Vec<String>,
    all_ascii: bool,
    case_sensitive: bool,
    targets_hidden: bool,
    required_sig: NameSignature,
    col_plan: Option<crate::compact_index::ColumnarQueryPlan>,
    kw_prepared: Vec<(&'a str, String)>,
    scope_candidates: &'a [PathCandidate],
}

impl PreparedDisjunctionClause<'_> {
    fn matches_suffix_case(&self, name: &str) -> bool {
        self.exact_suffix.as_ref().is_none_or(|suffix| {
            crate::cjk::normalize_and_simplify_cow(name).ends_with(suffix.as_str())
        })
    }
}

/// 并集检索执行引擎：支持带管道符多子句的单趟签名位运算预筛、上界剪枝与双层复合打分。
pub fn search_disjunction(
    read: &CompactIndex,
    query: &DisjunctionQuery,
    filter: &CompiledRecordFilter,
    max_results: usize,
    explicit_lock: bool,
) -> Vec<AdvancedSearchResult> {
    search_disjunction_with_filters(read, query, filter, None, max_results, explicit_lock)
}

/// 支持按子句独立作用域编译过滤器的并集检索引擎（如 `foo !a | bar !b`、`test_* | *_spec.rs`、`in:src foo | in:tests bar`）。
///
/// 算法核心机制：
/// 1. 单趟 128 位超集签名预筛：多子句签名求或（Any），零堆分配短路快速跳过无关名字；
/// 2. 桶级子句匹配收集与上界剪枝：先行以桶上界淘汰必然落败的名字桶；
/// 3. 双层记录扩展与子句过滤器隔离：仅由通过各自子句过滤器的分支参与计分；
/// 4. 命中子句高亮隔离：仅对通过自身过滤器且实际命中该记录的子句提取高亮字符区间。
pub fn search_disjunction_with_filters(
    read: &CompactIndex,
    query: &DisjunctionQuery,
    filter: &CompiledRecordFilter,
    clause_filters: Option<&[CompiledRecordFilter]>,
    max_results: usize,
    explicit_lock: bool,
) -> Vec<AdvancedSearchResult> {
    search_disjunction_with_filters_and_sort(
        read,
        query,
        filter,
        clause_filters,
        max_results,
        explicit_lock,
        super::super::SearchSort::Relevance,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn eval_disjunction_name<'idx, 'q>(
    read: &'idx CompactIndex,
    query_view: crate::compact_index::QueryView<'idx>,
    store: crate::compact_index::RecordStore<'idx>,
    prepared_clauses: &'q [PreparedDisjunctionClause<'q>],
    filter: &CompiledRecordFilter,
    clause_filters: Option<&[CompiledRecordFilter]>,
    rank_ctx: &RecordRankContext,
    explicit_lock: bool,
    sort: super::super::SearchSort,
    use_custom_sort: bool,
    has_overlay: bool,
    name_id: u32,
    skip_overlay: bool,
    ascii_buf: &mut Vec<u8>,
    matched_clauses: &mut Vec<(usize, Option<BaseNameScore>, Option<&'q ExtMatcher>)>,
    local_top: &mut super::super::top_k::TopK<'idx, RankScore>,
    local_sorted_top: &mut super::super::top_k::TopK<'idx, u64>,
    rel_cache: &mut i64,
    sort_cache: &mut u64,
    rel_floor: Option<&std::sync::atomic::AtomicI64>,
    sort_floor: Option<&std::sync::atomic::AtomicU64>,
) where
    'idx: 'q,
{
    if skip_overlay {
        if has_overlay && query_view.is_overlay_name(name_id) {
            return;
        }
    } else if !query_view.is_ready(name_id) {
        return;
    }
    if !skip_overlay {
        let signature_matched = prepared_clauses.iter().any(|c| {
            if c.is_filter_only {
                return true;
            }
            if c.keywords.is_empty() && !c.is_extension {
                return false;
            }
            if c.is_extension && c.ext_matcher.is_none() {
                return false;
            }
            query_view.matches_sig(name_id, c.required_sig, c.col_plan.as_ref())
        });
        if !signature_matched {
            return;
        }
    }

    let entries = query_view.entries(name_id);
    if entries.is_empty() {
        return;
    }
    let Some(name) = read.name_text(name_id) else {
        return;
    };
    let folded = if name.is_ascii() {
        None
    } else {
        query_view.folded(name_id)
    };

    matched_clauses.clear();
    for (prep_idx, clause) in prepared_clauses.iter().enumerate() {
        if clause.is_filter_only {
            matched_clauses.push((
                prep_idx,
                Some(BaseNameScore::for_exact_fast_path(name)),
                None,
            ));
        } else if clause.is_extension {
            if let (Some(ext), Some(ref matcher)) = (clause.extension, &clause.ext_matcher) {
                if extension_matches(name, folded, ext, clause.ext_ascii)
                    && clause.matches_suffix_case(name)
                {
                    matched_clauses.push((prep_idx, None, Some(matcher)));
                }
            }
        } else if clause.is_wildcard {
            if super::super::wildcard::matches_wildcard_terms(
                name,
                folded,
                &clause.keywords,
                None,
                clause.multi_and_wildcard,
                clause.simple_suffix.as_deref(),
                clause.case_sensitive,
                ascii_buf,
            ) {
                matched_clauses.push((
                    prep_idx,
                    Some(BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0)),
                    None,
                ));
            }
        } else if let Some(base) = score_name_rank(
            name,
            folded,
            &clause.keywords,
            &clause.raw_keywords,
            clause.all_ascii,
            clause.case_sensitive,
            explicit_lock,
        ) {
            matched_clauses.push((prep_idx, Some(base), None));
        }
    }

    if matched_clauses.is_empty() {
        return;
    }

    if use_custom_sort {
        for &ordinal in entries {
            let ord_usize = ordinal as usize;
            let Some(hot) = store.get_hot(ord_usize) else {
                continue;
            };
            let key = super::super::sort_key_for_store(store, ord_usize, sort);
            if key < *sort_cache {
                continue;
            }
            if let Some(worst) = local_sorted_top.worst() {
                if key < worst.score || (key == worst.score && name > worst.name()) {
                    continue;
                }
            }
            let mut any_clause_matched = false;
            for &(prep_idx, base_opt, ext_opt) in matched_clauses.iter() {
                let c = &prepared_clauses[prep_idx];
                let cf = clause_filters
                    .and_then(|fs| fs.get(c.clause_idx))
                    .unwrap_or(filter);
                if !cf.is_passthrough()
                    && !cf.matches_hot_in(read, store, ord_usize, hot, Some(name))
                {
                    continue;
                }
                if ext_opt.is_some_and(|m| !hot.is_dir && m.matches(hot.extension))
                    || base_opt.is_some()
                {
                    any_clause_matched = true;
                    break;
                }
            }
            if any_clause_matched {
                if let Some(view) = read.view(crate::compact_index::EntryId(ord_usize)) {
                    local_sorted_top.offer_path(ord_usize, key, view);
                    if let (Some(worst), Some(sf)) = (local_sorted_top.worst(), sort_floor) {
                        if worst.score > *sort_cache {
                            sf.fetch_max(worst.score, std::sync::atomic::Ordering::Relaxed);
                        }
                        *sort_cache = sf.load(std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }
        return;
    }

    let ext_base = matched_clauses
        .iter()
        .any(|(_, _, ext_opt)| ext_opt.is_some())
        .then(|| BaseNameScore::for_exact_fast_path(name));
    let mut bucket_upper: Option<RankScore> = None;
    for &(prep_idx, base_opt, ext_opt) in matched_clauses.iter() {
        let c = &prepared_clauses[prep_idx];
        let cf = clause_filters
            .and_then(|fs| fs.get(c.clause_idx))
            .unwrap_or(filter);
        if ext_opt.is_some() {
            if let Some(base) = ext_base {
                let ub = base.upper_bound(rank_ctx, false, false);
                bucket_upper = Some(bucket_upper.map_or(ub, |cur| cur.max(ub)));
            }
        }
        if let Some(base) = base_opt {
            let ub = base.upper_bound(rank_ctx, cf.allow_dirs(), c.targets_hidden);
            bucket_upper = Some(bucket_upper.map_or(ub, |cur| cur.max(ub)));
        }
    }
    if let Some(upper) = bucket_upper {
        if upper.0 < *rel_cache {
            return;
        }
        if let Some(worst) = local_top.worst() {
            if upper < worst.score || (upper == worst.score && name > worst.name()) {
                return;
            }
        }
    }

    for &ordinal in entries {
        let ord_usize = ordinal as usize;
        let Some(hot) = store.get_hot(ord_usize) else {
            continue;
        };

        let (parent_depth, parent_hidden) = read.record_parent_meta_hot(hot);
        let mut best_record_score: Option<RankScore> = None;

        for &(prep_idx, base_opt, ext_opt) in matched_clauses.iter() {
            let c = &prepared_clauses[prep_idx];
            let cf = clause_filters
                .and_then(|fs| fs.get(c.clause_idx))
                .unwrap_or(filter);
            if !cf.is_passthrough()
                && !cf.matches_hot_in(read, store, ord_usize, hot, Some(name))
            {
                continue;
            }

            if let Some(matcher) = ext_opt {
                if !hot.is_dir && matcher.matches(hot.extension) {
                    if let Some(base) = ext_base {
                        let s = score_record_with_meta(
                            base,
                            false,
                            parent_depth,
                            parent_hidden,
                            rank_ctx,
                            false,
                            0,
                        );
                        best_record_score =
                            Some(best_record_score.map_or(s, |cur| cur.max(s)));
                    }
                }
            }
            if let Some(base) = base_opt {
                let s = score_record_with_meta(
                    base,
                    hot.is_dir,
                    parent_depth,
                    parent_hidden,
                    rank_ctx,
                    c.targets_hidden,
                    0,
                );
                best_record_score = Some(best_record_score.map_or(s, |cur| cur.max(s)));
            }
        }

        if let Some(score) = best_record_score {
            local_top.offer(ord_usize, score, name);
        }
    }
    if let (Some(worst), Some(rf)) = (local_top.worst(), rel_floor) {
        if worst.score.0 > *rel_cache {
            rf.fetch_max(worst.score.0, std::sync::atomic::Ordering::Relaxed);
        }
        *rel_cache = rf.load(std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) fn search_disjunction_with_filters_and_sort(
    read: &CompactIndex,
    query: &DisjunctionQuery,
    filter: &CompiledRecordFilter,
    clause_filters: Option<&[CompiledRecordFilter]>,
    max_results: usize,
    explicit_lock: bool,
    sort: super::super::SearchSort,
) -> Vec<AdvancedSearchResult> {
    search_disjunction_with_filters_sort_and_ctx(
        read,
        query,
        filter,
        clause_filters,
        max_results,
        explicit_lock,
        sort,
        RecordRankContext::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn search_disjunction_with_filters_sort_and_ctx(
    read: &CompactIndex,
    query: &DisjunctionQuery,
    filter: &CompiledRecordFilter,
    clause_filters: Option<&[CompiledRecordFilter]>,
    max_results: usize,
    explicit_lock: bool,
    sort: super::super::SearchSort,
    rank_ctx: RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 || query.is_empty() {
        return Vec::new();
    }

    let ranked = read.ranked_handle();
    let col_sigs = ranked.col_sigs();
    let prepared_clauses = prepare_disjunction_clauses(read, query, filter, clause_filters, col_sigs);
    if prepared_clauses.is_empty() {
        return Vec::new();
    }

    let use_custom_sort = sort != super::super::SearchSort::Relevance;
    let query_view = read.query_view();
    let store = read.record_store();

    let has_overlay = query_view.has_overlay();

    let process_ranked_range = |rank_start: usize,
                                rank_end: usize,
                                rel_floor: Option<&std::sync::atomic::AtomicI64>,
                                sort_floor: Option<&std::sync::atomic::AtomicU64>|
     -> (super::super::top_k::TopK<'_, RankScore>, super::super::top_k::TopK<'_, u64>) {
        let mut local_top = super::super::top_k::TopK::new(max_results);
        let mut local_sorted_top: super::super::top_k::TopK<'_, u64> = super::super::top_k::TopK::new(max_results);
        if rank_start >= rank_end || col_sigs.words == 0 {
            return (local_top, local_sorted_top);
        }
        let mut rel_cache = rel_floor.map_or(i64::MIN, |a| a.load(std::sync::atomic::Ordering::Relaxed));
        let mut sort_cache = sort_floor.map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed));
        let mut matched_clauses: Vec<(usize, Option<BaseNameScore>, Option<&ExtMatcher>)> =
            Vec::with_capacity(prepared_clauses.len());

        super::super::pool::with_ascii_buf(|ascii_buf| {
            let first_word = rank_start >> 6;
            let last_word = (rank_end - 1) >> 6;
            for w in first_word..=last_word {
                let word_base = w << 6;
                let lo_bit = rank_start.saturating_sub(word_base);
                let hi_bit = (rank_end - word_base).min(64);
                let valid_mask = if lo_bit == 0 && hi_bit == 64 {
                    u64::MAX
                } else {
                    let upper = if hi_bit == 64 {
                        u64::MAX
                    } else {
                        (1u64 << hi_bit) - 1
                    };
                    upper & (!0u64 << lo_bit)
                };
                let mut word_mask = 0u64;
                for c in &prepared_clauses {
                    if (c.keywords.is_empty() && !c.is_extension && !c.is_filter_only)
                        || (c.is_extension && c.ext_matcher.is_none())
                    {
                        continue;
                    }
                    if let Some(plan) = c.col_plan.as_ref() {
                        word_mask |= plan.match_word(col_sigs, w, valid_mask);
                    } else {
                        word_mask = valid_mask;
                        break;
                    }
                }
                while word_mask != 0 {
                    let bit = word_mask.trailing_zeros() as usize;
                    word_mask &= word_mask - 1;
                    let rank_pos = word_base + bit;
                    let name_id = ranked.rank_name_id(rank_pos);
                    eval_disjunction_name(
                        read,
                        query_view,
                        store,
                        &prepared_clauses,
                        filter,
                        clause_filters,
                        &rank_ctx,
                        explicit_lock,
                        sort,
                        use_custom_sort,
                        has_overlay,
                        name_id,
                        true,
                        ascii_buf,
                        &mut matched_clauses,
                        &mut local_top,
                        &mut local_sorted_top,
                        &mut rel_cache,
                        &mut sort_cache,
                        rel_floor,
                        sort_floor,
                    );
                }
            }
        });
        (local_top, local_sorted_top)
    };

    let ordered_ranked = ranked.ordered_all();
    let total_names = ordered_ranked.len();
    let (mut top, mut sorted_top) =
        if total_names >= super::super::pool::PAR_UNIQUE_NAMES_MIN {
            use rayon::prelude::*;
            use std::sync::atomic::{AtomicI64, AtomicU64};

            let rel_floor = (!use_custom_sort).then(|| AtomicI64::new(i64::MIN));
            let sort_floor = use_custom_sort.then(|| AtomicU64::new(0));
            let chunk_size = super::super::pool::PAR_UNIQUE_NAMES_CHUNK.next_multiple_of(64);
            let num_chunks = total_names.div_ceil(chunk_size);
            let chunk_tops: Vec<(super::super::top_k::TopK<'_, RankScore>, super::super::top_k::TopK<'_, u64>)> =
                super::super::pool::search_pool().install(|| {
                    (0..num_chunks)
                        .into_par_iter()
                        .map(|ci| {
                            let start = ci * chunk_size;
                            let end = (start + chunk_size).min(total_names);
                            process_ranked_range(start, end, rel_floor.as_ref(), sort_floor.as_ref())
                        })
                        .collect()
                });
            let mut merged_rel = super::super::top_k::TopK::new(max_results);
            let mut merged_sorted = super::super::top_k::TopK::new(max_results);
            for (lt, ls) in chunk_tops {
                merged_rel.merge(lt);
                merged_sorted.merge(ls);
            }
            (merged_rel, merged_sorted)
        } else {
            process_ranked_range(0, total_names, None, None)
        };
    if has_overlay {
        let mut ov_rel = super::super::top_k::TopK::new(max_results);
        let mut ov_sort: super::super::top_k::TopK<'_, u64> = super::super::top_k::TopK::new(max_results);
        let mut matched_clauses: Vec<(usize, Option<BaseNameScore>, Option<&ExtMatcher>)> =
            Vec::with_capacity(prepared_clauses.len());
        let mut rel_cache = i64::MIN;
        let mut sort_cache = 0u64;
        super::super::pool::with_ascii_buf(|ascii_buf| {
            for &name_id in query_view.overlay_names() {
                eval_disjunction_name(
                    read,
                    query_view,
                    store,
                    &prepared_clauses,
                    filter,
                    clause_filters,
                    &rank_ctx,
                    explicit_lock,
                    sort,
                    use_custom_sort,
                    has_overlay,
                    name_id,
                    false,
                    ascii_buf,
                    &mut matched_clauses,
                    &mut ov_rel,
                    &mut ov_sort,
                    &mut rel_cache,
                    &mut sort_cache,
                    None,
                    None,
                );
            }
        });
        top.merge(ov_rel);
        sorted_top.merge(ov_sort);
    }

    // 4. 高亮隔离与三态合并
    let candidates: Vec<(usize, f64)> = if use_custom_sort {
        sorted_top
            .finish()
            .into_iter()
            .map(|c| (c.ordinal, 1.0))
            .collect()
    } else {
        top.finish()
            .into_iter()
            .map(|c| (c.ordinal, c.score.to_f64()))
            .collect()
    };
    materialize_disjunction_results(
        read,
        store,
        candidates,
        &prepared_clauses,
        filter,
        clause_filters,
        explicit_lock,
    )
}

fn prepare_disjunction_clauses<'q>(
    read: &CompactIndex,
    query: &'q DisjunctionQuery,
    filter: &CompiledRecordFilter,
    clause_filters: Option<&[CompiledRecordFilter]>,
    col_sigs: crate::compact_index::ColumnarRef<'_>,
) -> Vec<PreparedDisjunctionClause<'q>> {
    let mut prepared_clauses = Vec::with_capacity(query.clauses.len());
    for (clause_idx, clause) in query.clauses.iter().enumerate() {
        let is_extension = clause.extension.is_some();
        let is_filter_only = !is_extension && clause.keywords.is_empty();
        let cf = clause_filters
            .and_then(|fs| fs.get(clause_idx))
            .unwrap_or(filter);
        if is_filter_only && cf.is_passthrough() && clause.scope_candidates.is_empty() {
            continue;
        }

        let case_sensitive = clause.is_case_sensitive;
        let ext_str = clause.extension.as_deref();
        let ext_matcher = ext_str.and_then(|ext| ExtMatcher::compile(read, ext));
        let ext_ascii = ext_str.is_none_or(|ext| ext.is_ascii());
        // 扩展名索引已折叠大小写，区分大小写时还需核对原始通配符后缀。
        let exact_suffix = if is_extension && case_sensitive {
            clause.positive_tokens.iter().find_map(|token| {
                token.text.strip_prefix("*.").filter(|ext| !ext.is_empty()).map(|ext| {
                    format!(".{}", crate::cjk::normalize_and_simplify_cow(ext))
                })
            })
        } else {
            None
        };

        let keywords = clause.keywords.clone();
        let raw_keywords = clause.raw_keywords.clone();
        let all_ascii = keywords.iter().all(|k| k.is_ascii());
        let targets_hidden =
            keywords_target_hidden(is_extension, &keywords) || cf.targets_hidden_scope();
        let is_wildcard = clause.is_wildcard;
        let multi_and_wildcard = is_wildcard && keywords.len() > 1;
        let simple_suffix = if is_wildcard && !multi_and_wildcard {
            keywords.first().and_then(|p| {
                p.strip_prefix("*.")
                    .filter(|rest| {
                        !rest.is_empty()
                            && !rest.contains(['*', '?', '[', ']', '{', '}', '\\'])
                            && rest.is_ascii()
                    })
                    .map(str::to_owned)
            })
        } else {
            None
        };

        let kw_prepared: Vec<(&str, String)> = clause
            .keywords
            .iter()
            .map(|k| (k.as_str(), crate::cjk::fold_str(k)))
            .collect();
        let col_plan = (clause.required_sig != NameSignature::default())
            .then(|| crate::compact_index::ColumnarQueryPlan::compile(col_sigs, clause.required_sig));

        prepared_clauses.push(PreparedDisjunctionClause {
            clause_idx,
            is_extension,
            is_filter_only,
            is_wildcard,
            multi_and_wildcard,
            simple_suffix,
            extension: ext_str,
            ext_matcher,
            ext_ascii,
            exact_suffix,
            keywords,
            raw_keywords,
            all_ascii,
            case_sensitive,
            targets_hidden,
            required_sig: clause.required_sig,
            col_plan,
            kw_prepared,
            scope_candidates: &clause.scope_candidates,
        });
    }
    prepared_clauses
}

/// 高亮隔离与三态合并：仅对通过自身过滤器且实际命中该记录的子句提取高亮区间。
fn materialize_disjunction_results(
    read: &CompactIndex,
    store: crate::compact_index::RecordStore<'_>,
    candidates: Vec<(usize, f64)>,
    prepared_clauses: &[PreparedDisjunctionClause<'_>],
    filter: &CompiledRecordFilter,
    clause_filters: Option<&[CompiledRecordFilter]>,
    explicit_lock: bool,
) -> Vec<AdvancedSearchResult> {
    let mut results = Vec::with_capacity(candidates.len());

    for (ordinal, score) in candidates {
        let Some(view) = read.view(crate::compact_index::EntryId(ordinal)) else {
            continue;
        };
        let Some(hot) = store.get_hot(ordinal) else {
            continue;
        };
        let name = view.name;
        let name_folded = crate::cjk::fold_cow(name);
        let folded = read.name_entry(hot.name).and_then(|(_, f)| f);

        let mut all_spans = Vec::new();
        let mut parent_spans = Vec::new();
        for clause in prepared_clauses {
            if (clause.is_extension || clause.is_filter_only) && clause.scope_candidates.is_empty() {
                continue;
            }
            if !clause.is_extension && !clause.is_filter_only && clause.keywords.is_empty() {
                continue;
            }
            let cf = clause_filters
                .and_then(|fs| fs.get(clause.clause_idx))
                .unwrap_or(filter);
            if !cf.is_passthrough() && !cf.matches_hot_in(read, store, ordinal, hot, Some(name)) {
                continue;
            }
            let matched = if clause.is_filter_only {
                true
            } else if clause.is_extension {
                clause.matches_suffix_case(name)
                    && clause.ext_matcher.as_ref().is_some_and(|m| !hot.is_dir && m.matches(hot.extension))
            } else if clause.is_wildcard {
                super::super::pool::with_ascii_buf(|ascii_buf| {
                    super::super::wildcard::matches_wildcard_terms(
                        name,
                        folded,
                        &clause.keywords,
                        None,
                        clause.multi_and_wildcard,
                        clause.simple_suffix.as_deref(),
                        clause.case_sensitive,
                        ascii_buf,
                    )
                })
            } else {
                score_name_rank(
                    name,
                    folded,
                    &clause.keywords,
                    &clause.raw_keywords,
                    clause.all_ascii,
                    clause.case_sensitive,
                    explicit_lock,
                )
                .is_some()
            };

            if matched {
                if clause.is_wildcard {
                    all_spans.extend(super::super::wildcard::find_wildcard_positions(
                        name,
                        &clause.keywords,
                        None,
                        clause.case_sensitive,
                    ));
                } else if !clause.is_extension && !clause.is_filter_only {
                    let kw_refs: Vec<(&str, &str)> = clause
                        .kw_prepared
                        .iter()
                        .map(|(raw, lower)| (*raw, lower.as_str()))
                        .collect();
                    let spans = find_positions(name, name_folded.as_ref(), &kw_refs);
                    all_spans.extend(spans);
                }
                if !clause.scope_candidates.is_empty() {
                    let parent = read.record_parent_cow_hot(hot);
                    if let Some(pspan) = super::super::path_query::find_scope_highlight_range(
                        parent.as_ref(),
                        clause.scope_candidates,
                    ) {
                        parent_spans.push(pspan);
                    }
                }
            }
        }

        all_spans.retain(|&(s, e)| {
            s < e
                && e <= name.len()
                && name.is_char_boundary(s)
                && name.is_char_boundary(e)
        });
        let match_positions = merge_highlight_spans(all_spans, name.len());
        let parent_match_positions = if parent_spans.is_empty() {
            Vec::new()
        } else {
            let parent_cow = read.record_parent_cow_hot(hot);
            let parent = parent_cow.as_ref().trim_end_matches('/');
            merge_highlight_spans(parent_spans, parent.len())
        };

        results.push(AdvancedSearchResult::from_disk_hit(
            view.materialize(),
            score,
            match_positions,
            parent_match_positions,
            SearchMode::Substring,
        ));
    }

    results
}
