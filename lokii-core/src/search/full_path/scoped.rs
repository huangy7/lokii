use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};


use super::super::filter::QueryToken;
use super::super::path_query::find_scope_highlight_range;
use super::super::ranking::{
    self, is_app_bundle_name, BaseNameScore, MatchTier, RankScore, RecordRankContext,
    PATH_BONUS_ANCESTOR, PATH_BONUS_DIRECT,
};
use super::super::text_match::text_contains_needle;
use super::super::top_k::TopK;
use super::super::{
    sort_key_for_store, AdvancedSearchResult, CompiledRecordFilter,
    SearchMode, SearchSort,
};
use crate::compact_index::{split_path, ColumnarQueryPlan, CompactIndex, EntryId};
use crate::string_pool::NameSignature;
use super::channel::*;

/// 高扇出 `partial_dirs` 分组自适应名表优先扫描：利用唯一名表 + 128 位列式签名过滤 + Rayon 并行，
/// 规避宽泛父目录词（如 `Users <rare>`）下的单线程百万记录全扫悬崖，同时保持与 `MmapV7` 增量层完全等价。
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_partial_group_name_first<'a>(
    read: &'a CompactIndex,
    group_dirs: &[(u32, DirTermEval, usize, bool)],
    missing_mask: u64,
    slash_mask: u64,
    terms: &[TermSpec],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    ch1_worst_score_f64: Option<f64>,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
) {
    let needs_boundary = (missing_mask & slash_mask) != 0;
    let lookup = if needs_boundary {
        let mut map = HashMap::with_capacity(group_dirs.len());
        for &(pid, ev, _, _) in group_dirs {
            map.insert(pid, ev);
        }
        GroupParentLookup::WithBoundary(map)
    } else {
        let slot_len = read.parent_slot_len();
        if group_dirs.len().saturating_mul(16) >= slot_len && slot_len > 0 {
            let mut table = vec![0u8; slot_len];
            for &(pid, ev, _, _) in group_dirs {
                if let Some(slot) = table.get_mut(pid as usize) {
                    *slot = if ev.is_direct { 2 } else { 1 };
                }
            }
            GroupParentLookup::Dense(table)
        } else {
            let mut map = HashMap::with_capacity(group_dirs.len());
            for &(pid, ev, _, _) in group_dirs {
                map.insert(pid, ev.is_direct);
            }
            GroupParentLookup::Sparse(map)
        }
    };

    let mut req = NameSignature::default();
    for (i, term) in terms.iter().enumerate() {
        let bit = 1u64 << i;
        if (missing_mask & bit) == 0 {
            continue;
        }
        if !term.has_slash {
            req = req.union(NameSignature::from_substring_query(&term.needle));
        } else if term.slash_variants.len() == 1 && !term.slash_variants[0].name_prefix.is_empty() {
            req = req.union(NameSignature::from_substring_query(
                &term.slash_variants[0].name_prefix,
            ));
        }
    }

    let ranked = read.ranked_handle();
    let query_view = read.query_view();
    let store = read.record_store();
    let has_sig = req != NameSignature::default();
    let col_plan = has_sig.then(|| ColumnarQueryPlan::compile(ranked.col_sigs(), req));
    let has_overlay = query_view.has_overlay();
    let allow_dirs = filter.allow_dirs();

    // 1. 增量覆盖名集合
    if has_overlay {
        let mut path_buf = String::with_capacity(256);
        let mut rel_cache = top_rel.worst().map_or(i64::MIN, |w| w.score.0);
        let mut sort_cache = top_sort.worst().map_or(0, |w| w.score);
        for &name_id in query_view.overlay_names() {
            if !query_view.is_ready(name_id) {
                continue;
            }
            if has_sig && !query_view.matches_sig(name_id, req, col_plan.as_ref()) {
                continue;
            }
            eval_partial_group_name_bucket(
                read,
                query_view,
                store,
                &lookup,
                needs_boundary,
                missing_mask,
                terms,
                filter,
                allow_dirs,
                is_case_sensitive,
                targets_hidden,
                sort,
                rank_ctx,
                ch1_worst_score_f64,
                seen_paths,
                name_id,
                top_rel,
                top_sort,
                None,
                None,
                &mut rel_cache,
                &mut sort_cache,
                &mut path_buf,
            );
        }
    }

    // 2. 静态基线唯一名表（按列式签名预筛并在达到规模阈值时自动升级 Rayon 并发）
    let col_sigs = ranked.col_sigs();
    let total_names = ranked.len();
    let words = col_sigs.words;
    let unconstrained = col_plan.as_ref().is_none();

    let scan_word_range = |w_start: usize,
                           w_end: usize,
                           rel_floor: Option<&AtomicI64>,
                           sort_floor: Option<&AtomicU64>|
     -> (TopK<'a, RankScore>, TopK<'a, u64>) {
        let mut local_rel = TopK::new(max_results);
        let mut local_sort = TopK::new(max_results);
        let mut rel_cache = rel_floor.map_or(i64::MIN, |f| f.load(AtomicOrdering::Relaxed));
        let mut sort_cache = sort_floor.map_or(0, |f| f.load(AtomicOrdering::Relaxed));
        let mut path_buf = String::with_capacity(256);

        for w in w_start..w_end {
            let rem = total_names.saturating_sub(w * 64);
            let valid = if rem >= 64 {
                u64::MAX
            } else if rem == 0 {
                0
            } else {
                (1u64 << rem) - 1
            };
            let mut mask = if let Some(plan) = col_plan.as_ref() {
                plan.match_word(col_sigs, w, valid)
            } else if unconstrained {
                valid
            } else {
                0
            };
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let name_id = ranked.rank_name_id(w * 64 + bit);
                if has_overlay && query_view.is_overlay_name(name_id) {
                    continue;
                }
                eval_partial_group_name_bucket(
                    read,
                    query_view,
                    store,
                    &lookup,
                    needs_boundary,
                    missing_mask,
                    terms,
                    filter,
                    allow_dirs,
                    is_case_sensitive,
                    targets_hidden,
                    sort,
                    rank_ctx,
                    ch1_worst_score_f64,
                    seen_paths,
                    name_id,
                    &mut local_rel,
                    &mut local_sort,
                    rel_floor,
                    sort_floor,
                    &mut rel_cache,
                    &mut sort_cache,
                    &mut path_buf,
                );
            }
        }
        (local_rel, local_sort)
    };

    if words >= super::super::pool::PAR_UNIQUE_NAMES_MIN / 64 {
        use rayon::prelude::*;
        let rel_floor = (sort == SearchSort::Relevance)
            .then(|| AtomicI64::new(top_rel.worst().map_or(i64::MIN, |w| w.score.0)));
        let sort_floor = (sort != SearchSort::Relevance)
            .then(|| AtomicU64::new(top_sort.worst().map_or(0, |w| w.score)));
        let chunk_words = (super::super::pool::PAR_UNIQUE_NAMES_CHUNK / 64).max(1);
        let num_chunks = words.div_ceil(chunk_words);
        let parts: Vec<(TopK<'a, RankScore>, TopK<'a, u64>)> =
            super::super::pool::search_pool().install(|| {
                (0..num_chunks)
                    .into_par_iter()
                    .map(|ci| {
                        let w_start = ci * chunk_words;
                        let w_end = (w_start + chunk_words).min(words);
                        scan_word_range(w_start, w_end, rel_floor.as_ref(), sort_floor.as_ref())
                    })
                    .collect()
            });
        for (lr, ls) in parts {
            top_rel.merge(lr);
            top_sort.merge(ls);
        }
    } else {
        let (lr, ls) = scan_word_range(0, words, None, None);
        top_rel.merge(lr);
        top_sort.merge(ls);
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_partial_group_name_bucket<'a>(
    read: &'a CompactIndex,
    query_view: crate::compact_index::QueryView<'a>,
    store: crate::compact_index::RecordStore<'a>,
    lookup: &GroupParentLookup,
    needs_boundary: bool,
    missing_mask: u64,
    terms: &[TermSpec],
    filter: &CompiledRecordFilter,
    allow_dirs: bool,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    ch1_worst_score_f64: Option<f64>,
    seen_paths: &HashSet<String>,
    name_id: u32,
    local_rel: &mut TopK<'a, RankScore>,
    local_sort: &mut TopK<'a, u64>,
    rel_floor: Option<&AtomicI64>,
    sort_floor: Option<&AtomicU64>,
    rel_cache: &mut i64,
    sort_cache: &mut u64,
    path_buf: &mut String,
) {
    let entries = query_view.entries(name_id);
    if entries.is_empty() {
        return;
    }
    let Some(name) = read.name_text(name_id) else {
        return;
    };

    // 对不含 `/` 缺失词元先行在唯一名粒度预评估，直接淘汰绝大部分无关文件名桶
    let prechecked = if !needs_boundary {
        let mut m_len = 0usize;
        let mut ok = true;
        for (i, term) in terms.iter().enumerate() {
            if (missing_mask & (1u64 << i)) == 0 {
                continue;
            }
            if !text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive) {
                ok = false;
                break;
            }
            m_len += term.needle.len();
        }
        if !ok {
            return;
        }
        if sort == SearchSort::Relevance {
            let coverage_bonus = (m_len.min(64) as i64) * 120;
            let ub = BaseNameScore::for_hybrid_parent_name(name, true, coverage_bonus)
                .upper_bound_with_extra(rank_ctx, allow_dirs, targets_hidden, PATH_BONUS_DIRECT);
            if ub.0 < *rel_cache {
                return;
            }
            if ch1_worst_score_f64.is_some_and(|w| ub.to_f64() < w) {
                return;
            }
            if let Some(worst) = local_rel.worst() {
                if ub < worst.score || (ub == worst.score && name > worst.name()) {
                    return;
                }
            }
        }
        Some(m_len)
    } else {
        // 含 `/` 缺失词元时先预检非斜杠缺失词元，同时若仅单个含 `/` 词元且未命中任一 name_prefix 则整体跳过
        for (i, term) in terms.iter().enumerate() {
            if (missing_mask & (1u64 << i)) == 0 {
                continue;
            }
            if !term.has_slash {
                if !text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive) {
                    return;
                }
            } else if !term.slash_variants.iter().any(|v| v.matches_name_boundary(name)) {
                return;
            }
        }
        None
    };

    for &ord_u32 in entries {
        let ord = ord_u32 as usize;
        let Some(hot) = store.get_hot(ord) else {
            continue;
        };
        if hot.raw_path {
            continue;
        }
        let Some((is_direct, boundary_mask)) = lookup.get(hot.path) else {
            continue;
        };
        if !filter.matches_hot_in(read, store, ord, hot, Some(name)) {
            continue;
        }

        let (name_match_len, single_slash_exact) = if let Some(len) = prechecked {
            (len, false)
        } else {
            let Some(pair) = check_missing_terms_in_name(
                read,
                hot,
                name,
                terms,
                missing_mask,
                boundary_mask,
                is_case_sensitive,
            ) else {
                continue;
            };
            pair
        };

        if sort == SearchSort::Relevance {
            let (depth, is_hidden_parent) = read.parent_meta(hot.path);
            let score = score_channel2a_hit(
                terms,
                name,
                hot,
                depth,
                is_hidden_parent,
                is_direct,
                name_match_len,
                single_slash_exact,
                targets_hidden,
                rank_ctx,
            );
            if score.0 < *rel_cache {
                continue;
            }
            if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                continue;
            }
            if let Some(worst) = local_rel.worst() {
                if score < worst.score || (score == worst.score && name > worst.name()) {
                    continue;
                }
            }
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            if !seen_paths.is_empty() {
                view.path_into(path_buf);
                if seen_paths.contains(path_buf.as_str()) {
                    continue;
                }
            }
            local_rel.offer_path(ord, score, view);
            if let (Some(worst), Some(rf)) = (local_rel.worst(), rel_floor) {
                if worst.score.0 > *rel_cache {
                    rf.fetch_max(worst.score.0, AtomicOrdering::Relaxed);
                }
                *rel_cache = rf.load(AtomicOrdering::Relaxed);
            }
        } else {
            let key = sort_key_for_store(store, ord, sort);
            if key < *sort_cache {
                continue;
            }
            if let Some(worst) = local_sort.worst() {
                if key < worst.score || (key == worst.score && name > worst.name()) {
                    continue;
                }
            }
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            if !seen_paths.is_empty() {
                view.path_into(path_buf);
                if seen_paths.contains(path_buf.as_str()) {
                    continue;
                }
            }
            local_sort.offer_path(ord, key, view);
            if let (Some(worst), Some(sf)) = (local_sort.worst(), sort_floor) {
                if worst.score > *sort_cache {
                    sf.fetch_max(worst.score, AtomicOrdering::Relaxed);
                }
                *sort_cache = sf.load(AtomicOrdering::Relaxed);
            }
        }
    }
}

/// `in:<scope>` 纯作用域查询的完整路径子树直扫：仅遍历作用域覆盖的父目录与 `raw_paths`。
pub(super) fn search_scoped_empty_tokens_full_path<'a>(
    read: &'a CompactIndex,
    scoped_dirs: Vec<(u32, bool)>,
    filter: &CompiledRecordFilter,
    max_results: usize,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let store = read.record_store();
    let pcsr = read.parent_csr();
    let targets_hidden = filter
        .scope_candidates()
        .iter()
        .any(|c| c.pattern.split('/').any(|seg| seg.starts_with('.')));
    let mut top_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'a, u64> = TopK::new(max_results);

    for (pid, is_direct) in scoped_dirs {
        let (depth, is_hidden_parent) = read.parent_meta(pid);
        let (base_s, ov_s) = pcsr.parent_slices(pid);
        for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
            let ord = ord_u32 as usize;
            let Some(hot) = store.get_hot(ord) else {
                continue;
            };
            if !filter.matches_hot_in(read, store, ord, hot, None) {
                continue;
            }
            if sort == SearchSort::Relevance {
                let name = read.record_name_hot(hot);
                let score = ranking::score_path_only_record(
                    hot.is_dir,
                    is_app_bundle_name(name),
                    depth,
                    is_hidden_parent || name.starts_with('.'),
                    targets_hidden,
                    is_direct,
                    rank_ctx,
                );
                if let Some(worst) = top_rel.worst() {
                    if score < worst.score || (score == worst.score && name > worst.name()) {
                        continue;
                    }
                }
                if let Some(view) = read.view(EntryId(ord)) {
                    top_rel.offer_path(ord, score, view);
                }
            } else {
                let key = sort_key_for_store(store, ord, sort);
                if let Some(worst) = top_sort.worst() {
                    if key < worst.score {
                        continue;
                    }
                }
                if let Some(view) = read.view(EntryId(ord)) {
                    top_sort.offer_path(ord, key, view);
                }
            }
        }
    }

    for &ord_u32 in &pcsr.raw_path_ordinals {
        let ord = ord_u32 as usize;
        let Some(hot) = store.get_hot(ord) else {
            continue;
        };
        if !filter.matches_hot_in(read, store, ord, hot, None) {
            continue;
        }
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        if sort == SearchSort::Relevance {
            let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
            let score = ranking::score_path_only_record(
                hot.is_dir,
                is_app_bundle_name(view.name),
                depth,
                is_hidden_parent || view.name.starts_with('.'),
                targets_hidden,
                true,
                rank_ctx,
            );
            top_rel.offer_path(ord, score, view);
        } else {
            top_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
        }
    }

    let winners = finish_channel2_top_k(sort, top_rel, top_sort);
    let mut out = Vec::with_capacity(winners.len());
    for (ord, score) in winners {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let parent = split_path(&entry.path).0;
        let parent_match_positions =
            find_scope_highlight_range(parent, filter.scope_candidates())
                .into_iter()
                .collect();
        out.push(AdvancedSearchResult {
            entry,
            score,
            match_positions: Vec::new(),
            parent_match_positions,
            search_mode: SearchMode::Substring,
        });
    }
    out
}

/// 轻量 `in:<scope>` + 关键词的完整路径子树直扫：单次遍历作用域父目录完成通道 1 与通道 2。
#[allow(clippy::too_many_arguments)]
pub(super) fn search_scoped_tokens_full_path<'a>(
    read: &'a CompactIndex,
    scoped_dirs: &[(u32, bool)],
    content_tokens: &[QueryToken],
    terms: &[TermSpec],
    has_any_slash: bool,
    targets_hidden: bool,
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let store = read.record_store();
    let pcsr = read.parent_csr();
    let all_mask: u64 = if terms.len() == 64 {
        u64::MAX
    } else {
        (1u64 << terms.len()) - 1
    };
    let slash_mask: u64 = terms
        .iter()
        .enumerate()
        .filter(|(_, t)| t.has_slash)
        .fold(0, |mask, (i, _)| mask | (1u64 << i));

    let ch1_keywords: Vec<String> = content_tokens
        .iter()
        .filter(|t| !t.text.is_empty())
        .map(|t| {
            if is_case_sensitive {
                crate::cjk::normalize_and_simplify_cow(&t.text).into_owned()
            } else {
                crate::cjk::fold_str(&t.text)
            }
        })
        .collect();
    let ch1_raw_keywords: Vec<String> = content_tokens
        .iter()
        .filter(|t| !t.text.is_empty())
        .map(|t| crate::cjk::normalize_nfc_cow(&t.text).into_owned())
        .collect();
    let ch1_all_ascii = ch1_keywords.iter().all(|k| k.is_ascii());
    let ch1_targets_hidden =
        ranking::keywords_target_hidden(false, &ch1_keywords) || filter.targets_hidden_scope();

    let ch1_kw_folded: Vec<String> = ch1_keywords
        .iter()
        .map(|k| crate::cjk::fold_str(k))
        .collect();
    let ch1_kw_pairs: Vec<(&str, &str)> = ch1_keywords
        .iter()
        .zip(ch1_kw_folded.iter())
        .map(|(k, f)| (k.as_str(), f.as_str()))
        .collect();

    let mut ch1_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut ch1_sort: TopK<'a, u64> = TopK::new(max_results);
    let mut ch2_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut ch2_sort: TopK<'a, u64> = TopK::new(max_results);

    scan_scoped_parent_dirs(
        read,
        store,
        pcsr,
        scoped_dirs,
        terms,
        all_mask,
        slash_mask,
        has_any_slash,
        targets_hidden,
        &ch1_keywords,
        &ch1_raw_keywords,
        ch1_all_ascii,
        ch1_targets_hidden,
        filter,
        is_case_sensitive,
        explicit_lock,
        sort,
        rank_ctx,
        &mut ch1_rel,
        &mut ch1_sort,
        &mut ch2_rel,
        &mut ch2_sort,
    );

    scan_scoped_raw_paths(
        read,
        store,
        pcsr,
        terms,
        has_any_slash,
        targets_hidden,
        &ch1_keywords,
        &ch1_raw_keywords,
        ch1_all_ascii,
        ch1_targets_hidden,
        filter,
        is_case_sensitive,
        explicit_lock,
        sort,
        rank_ctx,
        &mut ch1_rel,
        &mut ch1_sort,
        &mut ch2_rel,
        &mut ch2_sort,
    );

    let materialize_scoped = |pairs: Vec<(usize, f64)>| -> Vec<AdvancedSearchResult> {
        let mut out = Vec::with_capacity(pairs.len());
        for (ord, score) in pairs {
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            let entry = view.materialize();
            let parent = split_path(&entry.path).0;
            let (mut match_positions, mut parent_match_positions) =
                compute_full_path_highlights(parent, &entry.name, terms, is_case_sensitive);
            if !has_any_slash && match_positions.is_empty() && !ch1_kw_pairs.is_empty() {
                let name_folded = crate::cjk::fold_cow(&entry.name);
                match_positions =
                    super::super::find_positions(&entry.name, name_folded.as_ref(), &ch1_kw_pairs);
            }
            if parent_match_positions.is_empty() {
                parent_match_positions = find_scope_highlight_range(
                    parent,
                    filter.scope_candidates(),
                )
                .into_iter()
                .collect();
            }
            out.push(AdvancedSearchResult {
                entry,
                score,
                match_positions,
                parent_match_positions,
                search_mode: SearchMode::Substring,
            });
        }
        out
    };

    let ch1_list = materialize_scoped(finish_channel2_top_k(sort, ch1_rel, ch1_sort));
    if sort == SearchSort::Relevance && ch1_list.len() >= max_results && !has_any_slash {
        let ch1_worst_f64 = ch1_list.last().map_or(0.0, |r| r.score);
        let ch2_max_score = if terms.len() == 1 {
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true, rank_ctx)
                .to_f64()
        } else {
            RankScore::assemble_with_ctx(MatchTier::Fuzzy, 2, 59_999, false, rank_ctx).to_f64()
        };
        if ch1_worst_f64 > ch2_max_score {
            return ch1_list;
        }
    }
    let ch2_list = materialize_scoped(finish_channel2_top_k(sort, ch2_rel, ch2_sort));
    merge_channel_results(ch1_list, ch2_list, max_results, sort)
}

#[allow(clippy::too_many_arguments)]
fn scan_scoped_parent_dirs<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    scoped_dirs: &[(u32, bool)],
    terms: &[TermSpec],
    all_mask: u64,
    slash_mask: u64,
    has_any_slash: bool,
    targets_hidden: bool,
    ch1_keywords: &[String],
    ch1_raw_keywords: &[String],
    ch1_all_ascii: bool,
    ch1_targets_hidden: bool,
    filter: &CompiledRecordFilter,
    is_case_sensitive: bool,
    explicit_lock: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    ch1_rel: &mut TopK<'a, RankScore>,
    ch1_sort: &mut TopK<'a, u64>,
    ch2_rel: &mut TopK<'a, RankScore>,
    ch2_sort: &mut TopK<'a, u64>,
) {
    let mut parent_buf = String::with_capacity(256);

    for &(pid, _) in scoped_dirs {
        if !read.parent_into(pid, &mut parent_buf) {
            continue;
        }
        let (ev, _) = eval_parent_against_terms(&parent_buf, terms, all_mask, is_case_sensitive);
        let (depth, is_hidden_parent) = read.parent_meta(pid);
        let is_full_parent = ev.matched_mask == all_mask;
        let can_partial_parent = if !is_full_parent && (ev.matched_mask | ev.boundary_mask) != 0 {
            let missing_mask = all_mask & !ev.matched_mask;
            (missing_mask & slash_mask & !ev.boundary_mask) == 0
        } else {
            false
        };
        let (base_s, ov_s) = pcsr.parent_slices(pid);
        for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
            let ord = ord_u32 as usize;
            let Some(hot) = store.get_hot(ord) else {
                continue;
            };
            let Some((name, folded)) = read.name_entry(hot.name) else {
                continue;
            };
            if !filter.matches_hot_in(read, store, ord, hot, Some(name)) {
                continue;
            }

            if !has_any_slash && !ch1_keywords.is_empty() {
                if let Some(base) = ranking::score_name_rank(
                    name,
                    folded,
                    ch1_keywords,
                    ch1_raw_keywords,
                    ch1_all_ascii,
                    is_case_sensitive,
                    explicit_lock,
                ) {
                    if sort == SearchSort::Relevance {
                        let score = ranking::score_record_with_meta(
                            base,
                            hot.is_dir,
                            depth,
                            is_hidden_parent,
                            rank_ctx,
                            ch1_targets_hidden,
                            0,
                        );
                        if ch1_rel.worst().is_none_or(|w| {
                            score > w.score || (score == w.score && name <= w.name())
                        }) {
                            if let Some(view) = read.view(EntryId(ord)) {
                                ch1_rel.offer_path(ord, score, view);
                            }
                        }
                    } else {
                        let key = sort_key_for_store(store, ord, sort);
                        if ch1_sort.worst().is_none_or(|w| key >= w.score) {
                            if let Some(view) = read.view(EntryId(ord)) {
                                ch1_sort.offer_path(ord, key, view);
                            }
                        }
                    }
                    continue;
                }
            }

            if is_full_parent {
                if sort == SearchSort::Relevance {
                    let mut partial_len = 0usize;
                    if terms.len() > 1 {
                        for t in terms {
                            if !t.has_slash
                                && text_contains_needle(name, &t.needle, t.is_ascii, is_case_sensitive)
                            {
                                partial_len += t.needle.len();
                            }
                        }
                    }
                    let score = if partial_len > 0 {
                        let coverage_bonus = (partial_len.min(64) as i64) * 120;
                        let extra = if ev.is_direct {
                            PATH_BONUS_DIRECT
                        } else {
                            PATH_BONUS_ANCESTOR
                        };
                        ranking::score_record_with_meta(
                            BaseNameScore::for_hybrid_parent_name(name, ev.is_direct, coverage_bonus),
                            hot.is_dir,
                            depth,
                            is_hidden_parent,
                            rank_ctx,
                            targets_hidden,
                            extra,
                        )
                    } else {
                        ranking::score_path_only_record(
                            hot.is_dir,
                            is_app_bundle_name(name),
                            depth,
                            is_hidden_parent || name.starts_with('.'),
                            targets_hidden,
                            ev.is_direct,
                            rank_ctx,
                        )
                    };
                    if ch2_rel.worst().is_none_or(|w| {
                        score > w.score || (score == w.score && name <= w.name())
                    }) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_rel.offer_path(ord, score, view);
                        }
                    }
                } else {
                    let key = sort_key_for_store(store, ord, sort);
                    if ch2_sort.worst().is_none_or(|w| key >= w.score) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_sort.offer_path(ord, key, view);
                        }
                    }
                }
            } else if can_partial_parent {
                let missing_mask = all_mask & !ev.matched_mask;
                let Some((name_match_len, single_slash_exact)) = check_missing_terms_in_name(
                    read,
                    hot,
                    name,
                    terms,
                    missing_mask,
                    ev.boundary_mask,
                    is_case_sensitive,
                ) else {
                    continue;
                };
                if sort == SearchSort::Relevance {
                    let score = score_channel2a_hit(
                        terms,
                        name,
                        hot,
                        depth,
                        is_hidden_parent,
                        ev.is_direct,
                        name_match_len,
                        single_slash_exact,
                        targets_hidden,
                        rank_ctx,
                    );
                    if ch2_rel.worst().is_none_or(|w| {
                        score > w.score || (score == w.score && name <= w.name())
                    }) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_rel.offer_path(ord, score, view);
                        }
                    }
                } else {
                    let key = sort_key_for_store(store, ord, sort);
                    if ch2_sort.worst().is_none_or(|w| key >= w.score) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_sort.offer_path(ord, key, view);
                        }
                    }
                }
            }
        }
    }
}

/// 作用域内的 raw_paths 补扫。
#[allow(clippy::too_many_arguments)]
fn scan_scoped_raw_paths<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    terms: &[TermSpec],
    has_any_slash: bool,
    targets_hidden: bool,
    ch1_keywords: &[String],
    ch1_raw_keywords: &[String],
    ch1_all_ascii: bool,
    ch1_targets_hidden: bool,
    filter: &CompiledRecordFilter,
    is_case_sensitive: bool,
    explicit_lock: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    ch1_rel: &mut TopK<'a, RankScore>,
    ch1_sort: &mut TopK<'a, u64>,
    ch2_rel: &mut TopK<'a, RankScore>,
    ch2_sort: &mut TopK<'a, u64>,
) {
    for &ord_u32 in &pcsr.raw_path_ordinals {
        let ord = ord_u32 as usize;
        let Some(hot) = store.get_hot(ord) else {
            continue;
        };
        if !filter.matches_hot_in(read, store, ord, hot, None) {
            continue;
        }
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let Some(raw_path) = view.raw_path() else {
            continue;
        };
        let folded = read.name_entry(hot.name).and_then(|(_, f)| f);
        let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);

        if !has_any_slash && !ch1_keywords.is_empty() {
            if let Some(base) = ranking::score_name_rank(
                view.name,
                folded,
                ch1_keywords,
                ch1_raw_keywords,
                ch1_all_ascii,
                is_case_sensitive,
                explicit_lock,
            ) {
                if sort == SearchSort::Relevance {
                    let score = ranking::score_record_with_meta(
                        base,
                        hot.is_dir,
                        depth,
                        is_hidden_parent,
                        rank_ctx,
                        ch1_targets_hidden,
                        0,
                    );
                    ch1_rel.offer_path(ord, score, view);
                } else {
                    ch1_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
                }
                continue;
            }
        }

        let (r_parent, r_name) = split_path(raw_path);
        if !terms.iter().all(|t| {
            if !t.has_slash {
                text_contains_needle(r_parent, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(r_name, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(view.name, &t.needle, t.is_ascii, is_case_sensitive)
            } else {
                t.slash_variants.iter().any(|v| {
                    v.matches_parent_full(r_parent)
                        || (v.matches_parent_boundary(r_parent)
                            && (v.matches_name_boundary(r_name)
                                || v.matches_name_boundary(view.name)))
                })
            }
        }) {
            continue;
        }
        if sort == SearchSort::Relevance {
            let name_match_len: usize = terms
                .iter()
                .filter(|t| {
                    !t.has_slash
                        && text_contains_needle(view.name, &t.needle, t.is_ascii, is_case_sensitive)
                })
                .map(|t| t.needle.len())
                .sum();
            let score = if name_match_len > 0 {
                let coverage_bonus = (name_match_len.min(64) as i64) * 120;
                ranking::score_record_with_meta(
                    BaseNameScore::for_hybrid_parent_name(view.name, true, coverage_bonus),
                    hot.is_dir,
                    depth,
                    is_hidden_parent,
                    rank_ctx,
                    targets_hidden,
                    PATH_BONUS_DIRECT,
                )
            } else {
                ranking::score_path_only_record(
                    hot.is_dir,
                    is_app_bundle_name(view.name),
                    depth,
                    is_hidden_parent || view.name.starts_with('.'),
                    targets_hidden,
                    true,
                    rank_ctx,
                )
            };
            ch2_rel.offer_path(ord, score, view);
        } else {
            ch2_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
        }
    }
}

