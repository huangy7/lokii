use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};


use super::super::filter::QueryToken;
use super::super::path_query::DriftRewrite;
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
use crate::compact_index::{split_path, CompactIndex, EntryId};
use super::channel::*;
use super::scoped::*;
use super::{ADAPTIVE_NAME_FIRST_THRESHOLD, PAR_DIR_RECORDS_THRESHOLD, SCOPED_DIRECT_SCAN_THRESHOLD};

/// 完整路径子串 / 多词检索（支持普通词、多词跨路径与文件名联合、含 `/` 词元展开与 `in:` 正交叠加）。
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn search_substring_full_path<'a>(
    read: &'a CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    single_extension_exists: Option<bool>,
    sort: SearchSort,
    shard_drift: Option<&DriftRewrite>,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }
    let rank_ctx = RecordRankContext::full_path();
    let content_tokens = strip_scope_tokens(tokens);
    if content_tokens.is_empty() {
        if let Some(scoped_dirs) = filter.collect_scope_parent_ids(read) {
            return search_scoped_empty_tokens_full_path(
                read,
                scoped_dirs,
                filter,
                max_results,
                sort,
                &rank_ctx,
            );
        }
        return super::super::substring::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
            rank_ctx,
        );
    }

    // 单纯扩展名查询（如 `.rs`）语义已等价于完整路径，直接走亚毫秒扩展名快路径并维持严格隐藏降权。
    let single_ext_opt = super::super::substring::single_inferred_extension(&content_tokens);
    let is_single_ext = match single_extension_exists {
        Some(true) => single_ext_opt.is_some(),
        Some(false) => false,
        None => single_ext_opt.is_some_and(|ext| read.extension_id(&ext).is_some()),
    };
    if is_single_ext {
        return super::super::substring::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
            rank_ctx,
        );
    }

    let terms: Vec<TermSpec> = content_tokens
        .iter()
        .filter_map(|t| TermSpec::from_token(t, is_case_sensitive, explicit_lock, shard_drift))
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }

    let has_any_slash = terms.iter().any(|t| t.has_slash);
    let targets_hidden = content_tokens
        .iter()
        .any(|t| is_effective_dot_target(t, read))
        || filter.targets_hidden_scope();

    // 当存在 `in:<scope>` 作用域且子树记录数可控时，直接沿作用域父目录子树一次完成通道 1 与通道 2，
    // 免除全盘 16 万唯一名表与全盘目录树遍历。
    if terms.len() <= 64 {
        if let Some(scoped_dirs) = filter.collect_scope_parent_ids(read) {
            let scoped_records: usize = scoped_dirs
                .iter()
                .map(|&(pid, _)| read.parent_ref_count(pid))
                .sum();
            if scoped_records <= SCOPED_DIRECT_SCAN_THRESHOLD {
                return search_scoped_tokens_full_path(
                    read,
                    &scoped_dirs,
                    &content_tokens,
                    &terms,
                    has_any_slash,
                    targets_hidden,
                    filter,
                    max_results,
                    is_case_sensitive,
                    explicit_lock,
                    sort,
                    &rank_ctx,
                );
            }
        }
    }

    // 1. 通道 1：无含 `/` 词元时先走纯文件名亚毫秒引擎（内置严格隐藏降权，防止隐藏项挤掉可见项）。
    let mut channel1 = if !has_any_slash {
        super::super::substring::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
            rank_ctx,
        )
    } else {
        Vec::new()
    };

    // 仅为通道 1 最终 Top-K 补充父路径高亮（至多 max_results 条），零热路径开销。
    for res in &mut channel1 {
        if res.parent_match_positions.is_empty() {
            let parent = split_path(&res.entry.path).0;
            res.parent_match_positions =
                find_substring_spans(parent_display(parent), &terms, is_case_sensitive);
        }
    }

    // 广匹配精确早停：相关度排序下若通道 1 已填满 max_results，且最差项严格优于通道 2 的理论最高分，
    // 直接跳过目录树 DFS 与 ParentCsr 构建。
    if sort == SearchSort::Relevance && channel1.len() >= max_results && !has_any_slash {
        let ch1_worst_f64 = channel1.last().map_or(0.0, |r| r.score);
        let ch2_max_score = if terms.len() == 1 {
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true, &rank_ctx)
                .to_f64()
        } else {
            RankScore::assemble_with_ctx(MatchTier::Fuzzy, 2, 59_999, false, &rank_ctx).to_f64()
        };
        if ch1_worst_f64 > ch2_max_score {
            return channel1;
        }
    }

    // 超过 64 词元的极端查询安全走简化全路径回退。
    if terms.len() > 64 {
        return search_substring_full_path_many_terms(
            read,
            &terms,
            filter,
            channel1,
            max_results,
            is_case_sensitive,
            targets_hidden,
            sort,
            &rank_ctx,
        );
    }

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

    // 2. 并行 DFS 评估全部唯一父目录
    let dir_hits = eval_dirs_parallel(
        read,
        |ev: DirTermEval| ev.matched_mask != 0 || ev.boundary_mask != 0,
        |parent| eval_parent_against_terms(parent, &terms, all_mask, is_case_sensitive),
    );

    let mut full_dirs: Vec<(u32, bool, u64, usize, bool)> = Vec::new();
    let mut partial_dirs: Vec<(u32, DirTermEval, usize, bool)> = Vec::new();
    for (pid, ev) in dir_hits {
        if !filter.allows_parent_id(pid) || read.parent_ref_count(pid) == 0 {
            continue;
        }
        let (depth, is_hidden_parent) = read.parent_meta(pid);
        if ev.matched_mask == all_mask {
            full_dirs.push((pid, ev.is_direct, ev.boundary_mask, depth, is_hidden_parent));
        } else if (ev.matched_mask | ev.boundary_mask) != 0 {
            let missing_mask = all_mask & !ev.matched_mask;
            let unresolvable_slash = (missing_mask & slash_mask & !ev.boundary_mask) != 0;
            if !unresolvable_slash {
                partial_dirs.push((pid, ev, depth, is_hidden_parent));
            }
        }
    }

    let store = read.record_store();
    let has_raw_paths = read.pool_counts().3 > 0;
    if full_dirs.is_empty() && partial_dirs.is_empty() && !has_raw_paths {
        return channel1;
    }

    let seen_paths: HashSet<String> = channel1.iter().map(|r| r.entry.path.clone()).collect();
    let pcsr = read.parent_csr();
    let ch1_worst_score_f64 = if sort == SearchSort::Relevance && channel1.len() >= max_results {
        Some(channel1.last().map_or(0.0, |r| r.score))
    } else {
        None
    };
    let mut path_buf = String::with_capacity(256);

    let mut top_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'a, u64> = TopK::new(max_results);

    // 3a. 通道 2a：多词跨路径+文件名联合命中 & 含 `/` 跨父目录/文件名边界命中
    scan_substring_channel2a_partial(
        read,
        store,
        pcsr,
        partial_dirs,
        all_mask,
        slash_mask,
        &terms,
        filter,
        max_results,
        is_case_sensitive,
        targets_hidden,
        sort,
        &rank_ctx,
        ch1_worst_score_f64,
        &seen_paths,
        &mut top_rel,
        &mut top_sort,
        &mut path_buf,
    );

    // 3b. 通道 2b：全词元已在父路径命中的目录展开（按目录理论分上界单调降序排列，严格支持早停）。
    scan_substring_channel2b_full(
        read,
        store,
        pcsr,
        full_dirs,
        &terms,
        filter,
        max_results,
        is_case_sensitive,
        targets_hidden,
        sort,
        &rank_ctx,
        ch1_worst_score_f64,
        &seen_paths,
        &mut top_rel,
        &mut top_sort,
        &mut path_buf,
    );

    // 3c. 少量原始路径记录（如根目录 `"/"` 或 `name != basename(path)` 的原始路径项）
    scan_substring_raw_paths(
        read,
        store,
        pcsr,
        &terms,
        filter,
        is_case_sensitive,
        targets_hidden,
        sort,
        &rank_ctx,
        &seen_paths,
        &mut top_rel,
        &mut top_sort,
    );

    // 4. 仅对通道 2 最终胜出项物化与计算高亮，再与通道 1 归并
    let ch2_ordinals = finish_channel2_top_k(sort, top_rel, top_sort);
    let mut channel2 = Vec::with_capacity(ch2_ordinals.len());
    for (ord, score) in ch2_ordinals {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let parent = split_path(&entry.path).0;
        let (match_positions, parent_match_positions) =
            compute_full_path_highlights(parent, &entry.name, &terms, is_case_sensitive);
        channel2.push(AdvancedSearchResult::from_disk_hit(
            entry,
            score,
            match_positions,
            parent_match_positions,
            SearchMode::Substring,
        ));
    }

    merge_channel_results(channel1, channel2, max_results, sort)
}

#[allow(clippy::too_many_arguments)]
fn scan_substring_channel2a_partial<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    partial_dirs: Vec<(u32, DirTermEval, usize, bool)>,
    all_mask: u64,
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
    path_buf: &mut String,
) {
    let partial_total_records: usize = partial_dirs
        .iter()
        .map(|&(pid, ..)| read.parent_ref_count(pid))
        .sum();
    let scan_partial_dir_driven =
        |dirs: &[(u32, DirTermEval, usize, bool)],
         top_rel: &mut TopK<'a, RankScore>,
         top_sort: &mut TopK<'a, u64>,
         path_buf: &mut String| {
            for &(pid, ev, depth, is_hidden_parent) in dirs {
                let missing_mask = all_mask & !ev.matched_mask;
                let (base_s, ov_s) = pcsr.parent_slices(pid);
                for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
                    let ord = ord_u32 as usize;
                    let Some(hot) = store.get_hot(ord) else {
                        continue;
                    };
                    if !filter.matches_hot_in(read, store, ord, hot, None) {
                        continue;
                    }
                    let name = read.record_name_hot(hot);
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
                        if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                            continue;
                        }
                        if let Some(worst) = top_rel.worst() {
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
                        top_rel.offer_path(ord, score, view);
                    } else {
                        let key = sort_key_for_store(store, ord, sort);
                        if let Some(worst) = top_sort.worst() {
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
                        top_sort.offer_path(ord, key, view);
                    }
                }
            }
        };

    if partial_total_records <= ADAPTIVE_NAME_FIRST_THRESHOLD {
        scan_partial_dir_driven(&partial_dirs, top_rel, top_sort, path_buf);
    } else {
        type MissingDirGroup = (usize, Vec<(u32, DirTermEval, usize, bool)>);
        let mut by_missing: HashMap<u64, MissingDirGroup> = HashMap::new();
        for item in partial_dirs {
            let missing_mask = all_mask & !item.1.matched_mask;
            let cnt = read.parent_ref_count(item.0);
            let entry = by_missing.entry(missing_mask).or_insert_with(|| (0, Vec::new()));
            entry.0 += cnt;
            entry.1.push(item);
        }
        for (missing_mask, (group_records, group_dirs)) in by_missing {
            if group_records <= ADAPTIVE_NAME_FIRST_THRESHOLD {
                scan_partial_dir_driven(&group_dirs, top_rel, top_sort, path_buf);
            } else {
                scan_partial_group_name_first(
                    read,
                    &group_dirs,
                    missing_mask,
                    slash_mask,
                    terms,
                    filter,
                    max_results,
                    is_case_sensitive,
                    targets_hidden,
                    sort,
                    rank_ctx,
                    ch1_worst_score_f64,
                    seen_paths,
                    top_rel,
                    top_sort,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_substring_channel2b_full<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    full_dirs: Vec<(u32, bool, u64, usize, bool)>,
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
    path_buf: &mut String,
) {
    let multi_term = terms.len() > 1;
    let mut full_dirs_ranked: Vec<(RankScore, u32, bool, u64, usize, bool)> = full_dirs
        .into_iter()
        .map(|(pid, is_direct, boundary_mask, depth, is_hidden_parent)| {
            let dir_upper = if boundary_mask != 0 {
                let base_ub = if !multi_term {
                    BaseNameScore::for_tier_only("a.app", MatchTier::FullExact, 0)
                } else {
                    BaseNameScore::for_hybrid_parent_name_upper(true, 64 * 120)
                };
                ranking::score_record_with_meta(
                    base_ub,
                    true,
                    depth,
                    is_hidden_parent,
                    rank_ctx,
                    targets_hidden,
                    PATH_BONUS_DIRECT,
                )
            } else if multi_term {
                let extra = if is_direct {
                    PATH_BONUS_DIRECT
                } else {
                    PATH_BONUS_ANCESTOR
                };
                ranking::score_record_with_meta(
                    BaseNameScore::for_hybrid_parent_name_upper(is_direct, 64 * 120),
                    true,
                    depth,
                    is_hidden_parent,
                    rank_ctx,
                    targets_hidden,
                    extra,
                )
            } else {
                ranking::score_path_only_record(
                    true,
                    true,
                    depth,
                    is_hidden_parent,
                    targets_hidden,
                    is_direct,
                    rank_ctx,
                )
            };
            (dir_upper, pid, is_direct, boundary_mask, depth, is_hidden_parent)
        })
        .collect();
    if sort == SearchSort::Relevance {
        full_dirs_ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }

    if sort != SearchSort::Relevance {
        let full_total_records: usize = full_dirs_ranked
            .iter()
            .map(|&(_, pid, ..)| read.parent_ref_count(pid))
            .sum();
        if full_total_records > PAR_DIR_RECORDS_THRESHOLD {
            use rayon::prelude::*;
            let global_floor = AtomicU64::new(top_sort.worst().map_or(0, |w| w.score));
            let chunk_size = (full_dirs_ranked.len() / (rayon::current_num_threads().max(2) * 4)).max(64);
            let parts: Vec<TopK<'_, u64>> = super::super::pool::search_pool().install(|| {
                full_dirs_ranked
                    .par_chunks(chunk_size)
                    .map(|chunk| {
                        let mut local = TopK::new(max_results);
                        let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                        let mut local_path = String::with_capacity(256);
                        for &(_, pid, ..) in chunk {
                            let (base_s, ov_s) = pcsr.parent_slices(pid);
                            for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
                                let ord = ord_u32 as usize;
                                let Some(hot) = store.get_hot(ord) else {
                                    continue;
                                };
                                if !filter.matches_hot_in(read, store, ord, hot, None) {
                                    continue;
                                }
                                let key = sort_key_for_store(store, ord, sort);
                                if key < floor_cache {
                                    continue;
                                }
                                if let Some(worst) = local.worst() {
                                    if key < worst.score {
                                        continue;
                                    }
                                }
                                let Some(view) = read.view(EntryId(ord)) else {
                                    continue;
                                };
                                if !seen_paths.is_empty() {
                                    view.path_into(&mut local_path);
                                    if seen_paths.contains(local_path.as_str()) {
                                        continue;
                                    }
                                }
                                local.offer_path(ord, key, view);
                                if let Some(worst) = local.worst() {
                                    if worst.score > floor_cache {
                                        global_floor.fetch_max(worst.score, AtomicOrdering::Relaxed);
                                    }
                                    floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                                }
                            }
                        }
                        local
                    })
                    .collect()
            });
            for part in parts {
                top_sort.merge(part);
            }
        } else {
            for &(_, pid, ..) in &full_dirs_ranked {
                let (base_s, ov_s) = pcsr.parent_slices(pid);
                for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
                    let ord = ord_u32 as usize;
                    let Some(hot) = store.get_hot(ord) else {
                        continue;
                    };
                    if !filter.matches_hot_in(read, store, ord, hot, None) {
                        continue;
                    }
                    let key = sort_key_for_store(store, ord, sort);
                    if let Some(worst) = top_sort.worst() {
                        if key < worst.score {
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
                    top_sort.offer_path(ord, key, view);
                }
            }
        }
    } else {
        for &(dir_upper, pid, is_direct, boundary_mask, depth, is_hidden_parent) in &full_dirs_ranked {
            if ch1_worst_score_f64.is_some_and(|w| dir_upper.to_f64() < w) {
                break;
            }
            if let Some(worst) = top_rel.worst() {
                if dir_upper < worst.score {
                    break;
                }
            }
            let (base_s, ov_s) = pcsr.parent_slices(pid);
            for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
                let ord = ord_u32 as usize;
                let Some(hot) = store.get_hot(ord) else {
                    continue;
                };
                if !filter.matches_hot_in(read, store, ord, hot, None) {
                    continue;
                }
                let name = read.record_name_hot(hot);
                let is_hidden = is_hidden_parent || name.starts_with('.');
                let mut partial_name_match_len = 0usize;
                if multi_term {
                    for term in terms {
                        if !term.has_slash
                            && text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive)
                        {
                            partial_name_match_len += term.needle.len();
                        }
                    }
                }
                let boundary_hit = if boundary_mask != 0 {
                    check_missing_terms_in_name(
                        read,
                        hot,
                        name,
                        terms,
                        boundary_mask,
                        boundary_mask,
                        is_case_sensitive,
                    )
                } else {
                    None
                };
                let score = if let Some((b_len, single_slash_exact)) = boundary_hit {
                    score_channel2a_hit(
                        terms,
                        name,
                        hot,
                        depth,
                        is_hidden_parent,
                        true,
                        b_len + partial_name_match_len,
                        single_slash_exact,
                        targets_hidden,
                        rank_ctx,
                    )
                } else if partial_name_match_len > 0 {
                    let coverage_bonus = (partial_name_match_len.min(64) as i64) * 120;
                    let extra = if is_direct {
                        PATH_BONUS_DIRECT
                    } else {
                        PATH_BONUS_ANCESTOR
                    };
                    ranking::score_record_with_meta(
                        BaseNameScore::for_hybrid_parent_name(name, is_direct, coverage_bonus),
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
                        is_hidden,
                        targets_hidden,
                        is_direct,
                        rank_ctx,
                    )
                };
                if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                    continue;
                }
                if let Some(worst) = top_rel.worst() {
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
                top_rel.offer_path(ord, score, view);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_substring_raw_paths<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    terms: &[TermSpec],
    filter: &CompiledRecordFilter,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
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
        if !seen_paths.is_empty() && seen_paths.contains(raw_path) {
            continue;
        }
        if sort == SearchSort::Relevance {
            let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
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
            top_rel.offer_path(ord, score, view);
        } else {
            let key = sort_key_for_store(store, ord, sort);
            top_sort.offer_path(ord, key, view);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn search_substring_full_path_many_terms(
    read: &CompactIndex,
    terms: &[TermSpec],
    filter: &CompiledRecordFilter,
    channel1: Vec<AdvancedSearchResult>,
    max_results: usize,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let seen_paths: HashSet<String> = channel1.iter().map(|r| r.entry.path.clone()).collect();
    let store = read.record_store();
    let total = store.len();
    let mut channel2 = Vec::new();
    for ord in 0..total {
        let Some(hot) = store.get_hot(ord) else {
            continue;
        };
        if !filter.matches_hot_in(read, store, ord, hot, None) {
            continue;
        }
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        if seen_paths.contains(entry.path.as_str()) {
            continue;
        }
        let (parent, name) = split_path(&entry.path);
        if !terms.iter().all(|t| {
            if !t.has_slash {
                text_contains_needle(&entry.path, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(&entry.name, &t.needle, t.is_ascii, is_case_sensitive)
            } else {
                t.slash_variants.iter().any(|v| {
                    v.matches_parent_full(parent)
                        || (v.matches_parent_boundary(parent)
                            && (v.matches_name_boundary(name)
                                || v.matches_name_boundary(&entry.name)))
                })
            }
        }) {
            continue;
        }
        let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
        let score = ranking::score_path_only_record(
            hot.is_dir,
            is_app_bundle_name(&entry.name),
            depth,
            is_hidden_parent || entry.name.starts_with('.'),
            targets_hidden,
            false,
            rank_ctx,
        )
        .to_f64();
        let (match_positions, parent_match_positions) =
            compute_full_path_highlights(parent, &entry.name, terms, is_case_sensitive);
        channel2.push(AdvancedSearchResult::from_disk_hit(
            entry,
            score,
            match_positions,
            parent_match_positions,
            SearchMode::Substring,
        ));
    }
    merge_channel_results(channel1, channel2, max_results, sort)
}

