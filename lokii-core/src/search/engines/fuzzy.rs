use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::Utf32Str;

use crate::compact_index::CompactIndex;
use crate::indexer::IndexStore;

use super::super::{AdvancedSearchResult, CompiledRecordFilter, SearchMode};

/// 模糊检索器，接入预编译位掩码记录过滤器以达成零堆分配预筛选。
///
/// Returns results sorted by fuzzy score descending. Entries where nucleo
/// returns None (no match) are excluded -- trusting nucleo's threshold per D-08.
///
/// match_positions are individual character indices converted to byte-range pairs
/// of (byte_start, byte_start + char_len) for each matched character.
pub fn search(
    store: &IndexStore,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
) -> Vec<AdvancedSearchResult> {
    let read = store.read();
    search_index(&read, query, filter, max_results, case_sensitive)
}

/// 将 `nucleo_matcher` 产出的索引位置转换为原始字符串 `orig` 中的安全 UTF-8 字符簇字节区间。
/// 纯 ASCII 走零分配直接坐标映射；非 ASCII 外层单次收集 `orig` 与 `norm` 字符簇数组，
/// 消除循环内重复 `grapheme_indices().collect()` 堆分配。
fn map_fuzzy_indices_to_orig(
    orig: &str,
    norm: &str,
    haystack: Utf32Str<'_>,
    indices: &[u32],
) -> Vec<(usize, usize)> {
    if orig.is_ascii() && norm.is_ascii() && orig.len() == norm.len() {
        return indices
            .iter()
            .filter_map(|&idx| {
                let start = idx as usize;
                (start < orig.len()).then_some((start, start + 1))
            })
            .collect();
    }
    use unicode_segmentation::UnicodeSegmentation;
    let orig_graphemes: Vec<(usize, &str)> = orig.grapheme_indices(true).collect();
    let norm_graphemes: Vec<(usize, &str)> = norm.grapheme_indices(true).collect();
    let is_ascii_haystack = matches!(haystack, Utf32Str::Ascii(_));

    if orig_graphemes.len() == norm_graphemes.len() {
        return indices
            .iter()
            .filter_map(|&idx| {
                let idx = idx as usize;
                let g_idx = if is_ascii_haystack {
                    let pos = norm_graphemes.partition_point(|&(gs, _)| gs < idx);
                    norm_graphemes
                        .get(pos)
                        .filter(|&&(gs, _)| gs == idx)
                        .map(|_| pos)?
                } else {
                    idx
                };
                let &(og_start, og) = orig_graphemes.get(g_idx)?;
                Some((og_start, og_start + og.len()))
            })
            .collect();
    }

    indices
        .iter()
        .filter_map(|&idx| {
            let idx = idx as usize;
            let (norm_start, norm_end) = if is_ascii_haystack {
                let pos = norm_graphemes.partition_point(|&(gs, _)| gs < idx);
                let end = norm_graphemes
                    .get(pos)
                    .filter(|&&(gs, _)| gs == idx)
                    .map(|&(gs, g)| gs + g.len())
                    .unwrap_or_else(|| (idx + 1).min(norm.len()));
                (idx, end)
            } else {
                let &(gs, g) = norm_graphemes.get(idx)?;
                (gs, gs + g.len())
            };
            super::super::map_norm_span_with_graphemes(
                &orig_graphemes,
                norm,
                norm_start,
                norm_end,
            )
        })
        .collect()
}

/// 接收统一快照读锁的模糊检索实现，委托结构化正向词元实现以避免重复路径。
pub fn search_index(
    read: &CompactIndex,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
) -> Vec<AdvancedSearchResult> {
    let tokens: Vec<super::super::filter::QueryToken> = query
        .split_whitespace()
        .map(|s| super::super::filter::QueryToken {
            text: s.to_string(),
            quoted: false,
            negated: false,
            raw: s.to_string(),
            had_escaped_meta: false,
            was_sanitized_pasted_path: false,
        })
        .collect();
    search_index_tokens(read, &tokens, filter, max_results, case_sensitive)
}

/// 基于结构化正向词元的模糊检索实现：仅正向词元参与模式构造与隐藏文件瞄准判定（`!.hidden` 不消除隐藏惩罚）。
pub fn search_index_tokens(
    read: &CompactIndex,
    positive_tokens: &[super::super::filter::QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
) -> Vec<AdvancedSearchResult> {
    search_index_tokens_with_sort(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        crate::search::SearchSort::Relevance,
    )
}

pub(crate) fn search_index_tokens_with_sort(
    read: &CompactIndex,
    positive_tokens: &[super::super::filter::QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    sort: crate::search::SearchSort,
) -> Vec<AdvancedSearchResult> {
    search_index_tokens_inner(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        None,
        sort,
    )
    .into_iter()
    .map(|(result, _)| result)
    .collect()
}

pub(crate) fn search_index_tokens_raw_with_sort(
    read: &CompactIndex,
    positive_tokens: &[super::super::filter::QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    seen: &std::collections::HashSet<String>,
    sort: crate::search::SearchSort,
) -> Vec<(AdvancedSearchResult, u32)> {
    search_index_tokens_inner(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        Some(seen),
        sort,
    )
}

#[inline]
fn is_ascii_subseq(haystack: &[u8], needle: &[u8], case_sensitive: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut ni = 0usize;
    let first = needle[0];
    if case_sensitive {
        for &hb in haystack {
            if hb == needle[ni] {
                ni += 1;
                if ni == needle.len() {
                    return true;
                }
            }
        }
    } else {
        let _ = first;
        for &hb in haystack {
            if hb.eq_ignore_ascii_case(&needle[ni]) {
                ni += 1;
                if ni == needle.len() {
                    return true;
                }
            }
        }
    }
    false
}

fn search_index_tokens_inner(
    read: &CompactIndex,
    positive_tokens: &[super::super::filter::QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    raw_order_excluding: Option<&std::collections::HashSet<String>>,
    sort: crate::search::SearchSort,
) -> Vec<(AdvancedSearchResult, u32)> {
    if positive_tokens.is_empty() || max_results == 0 {
        return Vec::new();
    }
    let joined: String = positive_tokens
        .iter()
        .map(|t| t.text.as_str())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let query = joined.trim();
    if query.is_empty() {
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
    let req = crate::string_pool::NameSignature::from_fuzzy_query(&query_norm);
    let targets_hidden = positive_tokens.iter().any(|t| t.text.starts_with('.'));
    let rank_ctx = super::super::ranking::RecordRankContext::default();
    let max_fuzzy_bonus: i64 = if !query_norm.contains('\\') {
        (query_norm
            .split_whitespace()
            .map(|t| 10 + 26 * (t.chars().count() as u32))
            .sum::<u32>()
            .min(2000) as i64)
            * 10
    } else {
        20_000
    };
    let ascii_atoms: Option<Vec<&[u8]>> = (query_norm.is_ascii() && !query_norm.contains('\\'))
        .then(|| {
            query_norm
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .map(str::as_bytes)
                .collect()
        });
    let score_name = |name: &str, folded: Option<&str>| {
        if name.is_ascii() {
            if let Some(ref atoms) = ascii_atoms {
                let nb = name.as_bytes();
                if !atoms
                    .iter()
                    .all(|atom| is_ascii_subseq(nb, atom, case_sensitive))
                {
                    return None;
                }
            }
        }
        // 大小写无关模式下直接复用 QueryIndex 预缓存的非 ASCII 折叠串（已完成 NFC 合成与繁简转换），
        // 避免对每个 macOS NFD 文件名重复做堆分配归一化；ASCII 名直接借用原串保留驼峰边界奖励。
        let name_target: std::borrow::Cow<'_, str> = if !case_sensitive {
            if let Some(f) = folded {
                std::borrow::Cow::Borrowed(f)
            } else if name.is_ascii() {
                std::borrow::Cow::Borrowed(name)
            } else {
                crate::cjk::normalize_and_simplify_cow(name)
            }
        } else if name.is_ascii() {
            std::borrow::Cow::Borrowed(name)
        } else {
            crate::cjk::normalize_and_simplify_cow(name)
        };
        super::super::pool::with_fuzzy_scratch(|matcher, buffer| {
            let haystack = Utf32Str::new(&name_target, buffer);
            pattern.score(haystack, matcher)
        })
    };
    let matches: Vec<_> = if sort != crate::search::SearchSort::Relevance {
        scan_fuzzy_custom_sort(
            read,
            filter,
            max_results,
            req,
            raw_order_excluding,
            sort,
            &score_name,
        )
    } else if let Some(seen) = raw_order_excluding {
        scan_fuzzy_raw_order(
            read,
            filter,
            max_results,
            req,
            seen,
            &rank_ctx,
            targets_hidden,
            &score_name,
        )
    } else {
        scan_fuzzy_relevance(
            read,
            filter,
            max_results,
            req,
            &rank_ctx,
            targets_hidden,
            max_fuzzy_bonus,
            &score_name,
        )
    };
    let mut indices = Vec::new();
    super::super::pool::with_fuzzy_scratch(|matcher, buffer| {
        matches
            .into_iter()
            .map(|(ordinal, score, raw_score)| {
                let view = read.view(crate::compact_index::EntryId(ordinal)).unwrap();
                let name_norm = crate::cjk::normalize_and_simplify_cow(view.name);
                let haystack = Utf32Str::new(&name_norm, buffer);
                indices.clear();
                let matched_norm = pattern.indices(haystack, matcher, &mut indices).is_some();
                let positions = if matched_norm || case_sensitive {
                    indices.sort_unstable();
                    indices.dedup();
                    map_fuzzy_indices_to_orig(view.name, &name_norm, haystack, &indices)
                } else {
                    // 极少数特殊大小写折叠字符（如 'İ'、'Ł'）在折叠串命中后回退至折叠串反投影高亮
                    let name_folded = crate::cjk::fold_cow(view.name);
                    let folded_haystack = Utf32Str::new(&name_folded, buffer);
                    indices.clear();
                    pattern.indices(folded_haystack, matcher, &mut indices);
                    indices.sort_unstable();
                    indices.dedup();
                    map_fuzzy_indices_to_orig(view.name, &name_folded, folded_haystack, &indices)
                };
                let result = AdvancedSearchResult {
                    entry: view.materialize(),
                    score,
                    match_positions: positions,
                    parent_match_positions: Vec::new(),
                    search_mode: SearchMode::Fuzzy,
                };
                (result, raw_score)
            })
            .collect()
    })
}

fn scan_fuzzy_custom_sort<F>(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    req: crate::string_pool::NameSignature,
    raw_order_excluding: Option<&std::collections::HashSet<String>>,
    sort: crate::search::SearchSort,
    score_name: &F,
) -> Vec<(usize, f64, u32)>
where
    F: Fn(&str, Option<&str>) -> Option<u32> + Sync,
{
    let Some(seen) = raw_order_excluding else {
        return super::super::rank_unique_names_sorted(
            read,
            filter,
            max_results,
            req,
            sort,
            |name, folded| score_name(name, folded).is_some(),
        )
        .into_iter()
        .map(|candidate| (candidate.ordinal, 1.0f64, 0u32))
        .collect();
    };
    let ranked = read.ranked_handle();
    let passthrough = filter.is_passthrough();
    let query_view = read.query_view();
    let store = read.record_store();
    let has_overlay = query_view.has_overlay();
    let has_sig = req != crate::string_pool::NameSignature::default();
    let col_plan = has_sig
        .then(|| crate::compact_index::ColumnarQueryPlan::compile(ranked.col_sigs(), req));
    let eval_custom_chunk = |ids: crate::compact_index::OrderedNameIds<'_>,
                             skip_overlay: bool,
                             floor: Option<&std::sync::atomic::AtomicU64>|
     -> super::super::top_k::TopK<'_, u64> {
        let mut local = super::super::top_k::TopK::new(max_results);
        let mut path = String::new();
        let mut floor_cache =
            floor.map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed));
        for name_id in ids.iter() {
            if skip_overlay {
                if has_overlay && query_view.is_overlay_name(name_id) {
                    continue;
                }
            } else if !query_view.is_ready(name_id) {
                continue;
            }
            if has_sig && !query_view.matches_sig(name_id, req, col_plan.as_ref()) {
                continue;
            }
            let entries = query_view.entries(name_id);
            if entries.is_empty() {
                continue;
            }
            let Some(name) = read.name_text(name_id) else {
                continue;
            };
            let folded = if name.is_ascii() {
                None
            } else {
                query_view.folded(name_id)
            };
            if score_name(name, folded).is_none() {
                continue;
            }
            for &ordinal in entries {
                let ord_usize = ordinal as usize;
                let Some(hot) = store.get_hot(ord_usize) else {
                    continue;
                };
                let key = super::super::sort_key_for_store(store, ord_usize, sort);
                if key < floor_cache {
                    continue;
                }
                if let Some(worst) = local.worst() {
                    if key < worst.score || (key == worst.score && name > worst.name()) {
                        continue;
                    }
                }
                if !passthrough && !filter.matches_hot_in(read, store, ord_usize, hot, Some(name)) {
                    continue;
                }
                let Some(view) = read.view(crate::compact_index::EntryId(ord_usize)) else {
                    continue;
                };
                if !seen.is_empty() {
                    view.path_into(&mut path);
                    if seen.contains(&path) {
                        continue;
                    }
                }
                local.offer_path(ord_usize, key, view);
                if let (Some(worst), Some(f)) = (local.worst(), floor) {
                    if worst.score > floor_cache {
                        f.fetch_max(worst.score, std::sync::atomic::Ordering::Relaxed);
                    }
                    floor_cache = f.load(std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        local
    };

    let all_ids = ranked.ordered_all();
    let mut top = if all_ids.len() >= super::super::pool::PAR_UNIQUE_NAMES_MIN {
        use rayon::prelude::*;
        use std::sync::atomic::AtomicU64;

        let global_floor = AtomicU64::new(0);
        let chunk_size = super::super::pool::PAR_UNIQUE_NAMES_CHUNK;
        let num_chunks = all_ids.len().div_ceil(chunk_size);
        let chunk_tops: Vec<super::super::top_k::TopK<'_, u64>> =
            super::super::pool::search_pool().install(|| {
                (0..num_chunks)
                    .into_par_iter()
                    .map(|ci| {
                        let chunk = all_ids.slice(
                            ci * chunk_size,
                            ((ci + 1) * chunk_size).min(all_ids.len()),
                        );
                        eval_custom_chunk(chunk, true, Some(&global_floor))
                    })
                    .collect()
            });
        let mut merged = super::super::top_k::TopK::new(max_results);
        for ct in chunk_tops {
            merged.merge(ct);
        }
        merged
    } else {
        eval_custom_chunk(all_ids, true, None)
    };
    if has_overlay {
        top.merge(eval_custom_chunk(
            crate::compact_index::OrderedNameIds::Slice(query_view.overlay_names()),
            false,
            None,
        ));
    }
    top.finish()
        .into_iter()
        .map(|candidate| (candidate.ordinal, 1.0f64, 0u32))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn scan_fuzzy_raw_order<F>(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    req: crate::string_pool::NameSignature,
    seen: &std::collections::HashSet<String>,
    rank_ctx: &super::super::ranking::RecordRankContext,
    targets_hidden: bool,
    score_name: &F,
) -> Vec<(usize, f64, u32)>
where
    F: Fn(&str, Option<&str>) -> Option<u32> + Sync,
{
    let ranked = read.ranked_handle();
    let passthrough = filter.is_passthrough();
    let query_view = read.query_view();
    let store = read.record_store();
    let col_sigs = ranked.col_sigs();
    let plan = crate::compact_index::ColumnarQueryPlan::compile(col_sigs, req);
    let unconstrained = plan.is_unconstrained();
    let has_overlay = query_view.has_overlay();
    let total_names = ranked.len();
    let words = col_sigs.words;

    let eval_raw_words = |w_start: usize,
                          w_end: usize,
                          floor: Option<&std::sync::atomic::AtomicU32>|
     -> super::super::top_k::TopK<'_, u32> {
        let mut local = super::super::top_k::TopK::new(max_results);
        let mut path = String::new();
        let mut floor_cache = floor.map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed));
        for w in w_start..w_end {
            let rem = total_names.saturating_sub(w * 64);
            let valid = if rem >= 64 {
                u64::MAX
            } else if rem == 0 {
                0
            } else {
                (1u64 << rem) - 1
            };
            let mut mask = if unconstrained {
                valid
            } else {
                plan.match_word(col_sigs, w, valid)
            };
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let name_id = ranked.rank_name_id(w * 64 + bit);
                if has_overlay && query_view.is_overlay_name(name_id) {
                    continue;
                }
                let Some(name) = read.name_text(name_id) else {
                    continue;
                };
                let folded = if ranked.name_meta(name_id).is_ascii() {
                    None
                } else {
                    query_view.folded(name_id)
                };
                let Some(raw_score) = score_name(name, folded) else {
                    continue;
                };
                if raw_score < floor_cache {
                    continue;
                }
                if let Some(worst) = local.worst() {
                    if raw_score < worst.score || (raw_score == worst.score && name > worst.name()) {
                        continue;
                    }
                }
                for &ordinal in query_view.entries(name_id) {
                    let ordinal = ordinal as usize;
                    let Some(hot) = store.get_hot(ordinal) else {
                        continue;
                    };
                    if !passthrough && !filter.matches_hot_in(read, store, ordinal, hot, Some(name)) {
                        continue;
                    }
                    let Some(view) = read.view(crate::compact_index::EntryId(ordinal)) else {
                        continue;
                    };
                    if !seen.is_empty() {
                        view.path_into(&mut path);
                        if seen.contains(&path) {
                            continue;
                        }
                    }
                    local.offer_path(ordinal, raw_score, view);
                }
                if let (Some(worst), Some(f)) = (local.worst(), floor) {
                    if worst.score > floor_cache {
                        f.fetch_max(worst.score, std::sync::atomic::Ordering::Relaxed);
                    }
                    floor_cache = f.load(std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        local
    };

    let mut top = if words >= (super::super::pool::PAR_UNIQUE_NAMES_MIN / 64) {
        use rayon::prelude::*;
        use std::sync::atomic::AtomicU32;

        let global_floor = AtomicU32::new(0);
        let chunk_words = super::super::pool::PAR_UNIQUE_NAMES_CHUNK / 64;
        let num_chunks = words.div_ceil(chunk_words);
        let chunk_tops: Vec<super::super::top_k::TopK<'_, u32>> =
            super::super::pool::search_pool().install(|| {
                (0..num_chunks)
                    .into_par_iter()
                    .map(|ci| {
                        let w_start = ci * chunk_words;
                        let w_end = (w_start + chunk_words).min(words);
                        eval_raw_words(w_start, w_end, Some(&global_floor))
                    })
                    .collect()
            });
        let mut merged = super::super::top_k::TopK::new(max_results);
        for ct in chunk_tops {
            merged.merge(ct);
        }
        merged
    } else {
        eval_raw_words(0, words, None)
    };
    if has_overlay {
        let mut ov_local = super::super::top_k::TopK::new(max_results);
        let mut path = String::new();
        let has_sig = req != crate::string_pool::NameSignature::default();
        for &name_id in query_view.overlay_names() {
            if !query_view.is_ready(name_id) {
                continue;
            }
            if has_sig && !query_view.matches_sig(name_id, req, None) {
                continue;
            }
            let entries = query_view.entries(name_id);
            if entries.is_empty() {
                continue;
            }
            let Some(name) = read.name_text(name_id) else {
                continue;
            };
            let folded = if name.is_ascii() {
                None
            } else {
                query_view.folded(name_id)
            };
            let Some(raw_score) = score_name(name, folded) else {
                continue;
            };
            if let Some(worst) = ov_local.worst() {
                if raw_score < worst.score || (raw_score == worst.score && name > worst.name()) {
                    continue;
                }
            }
            for &ordinal in entries {
                let ordinal = ordinal as usize;
                let Some(hot) = store.get_hot(ordinal) else {
                    continue;
                };
                if !passthrough && !filter.matches_hot_in(read, store, ordinal, hot, Some(name)) {
                    continue;
                }
                let Some(view) = read.view(crate::compact_index::EntryId(ordinal)) else {
                    continue;
                };
                if !seen.is_empty() {
                    view.path_into(&mut path);
                    if seen.contains(&path) {
                        continue;
                    }
                }
                ov_local.offer_path(ordinal, raw_score, view);
            }
        }
        top.merge(ov_local);
    }
    top.finish()
        .into_iter()
        .map(|candidate| {
            let hot = store.get_hot(candidate.ordinal).unwrap();
            let name = read.record_name_hot(hot);
            let base = super::super::ranking::BaseNameScore::for_fuzzy(name, candidate.score);
            let (parent_depth, parent_hidden) = read.record_parent_meta_hot(hot);
            let display_score = super::super::ranking::score_record_with_meta(
                base,
                hot.is_dir,
                parent_depth,
                parent_hidden,
                rank_ctx,
                targets_hidden,
                0,
            );
            (candidate.ordinal, display_score.to_f64(), candidate.score)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn scan_fuzzy_relevance<F>(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    req: crate::string_pool::NameSignature,
    rank_ctx: &super::super::ranking::RecordRankContext,
    targets_hidden: bool,
    max_fuzzy_bonus: i64,
    score_name: &F,
) -> Vec<(usize, f64, u32)>
where
    F: Fn(&str, Option<&str>) -> Option<u32> + Sync,
{
    let ranked = read.ranked_handle();
    let passthrough = filter.is_passthrough();
    let allow_dirs = filter.allow_dirs();
    let store = read.record_store();
    let dyn_bonus = rank_ctx.max_dynamic_bonus();
    let mut init_top = super::super::top_k::TopK::new(max_results);
    super::super::eval_overlay_relevance(
        read,
        &mut init_top,
        req,
        allow_dirs,
        targets_hidden,
        rank_ctx,
        |_name_id, name, folded| {
            score_name(name, folded).map(|raw| super::super::ranking::BaseNameScore::for_fuzzy(name, raw))
        },
        |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
    );
    super::super::rank_ranked_names_relevance_columnar(
        read,
        &ranked,
        Some(init_top),
        max_results,
        req,
        allow_dirs,
        targets_hidden,
        !targets_hidden,
        rank_ctx,
        |meta| {
            let (hidden_demoted, adj) = if targets_hidden {
                (false, meta.static_targets_hidden_adj())
            } else {
                meta.static_exact_key()
            };
            super::super::ranking::RankScore::assemble(
                super::super::ranking::MatchTier::Fuzzy,
                0,
                adj + max_fuzzy_bonus + dyn_bonus,
                hidden_demoted,
            )
        },
        |_name_id, name, folded| {
            score_name(name, folded).map(|raw| super::super::ranking::BaseNameScore::for_fuzzy(name, raw))
        },
        |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
    )
    .finish()
    .into_iter()
    .map(|candidate| (candidate.ordinal, candidate.score.to_f64(), 0))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::{FileEntry, IndexStore};

    fn make_entry(name: &str) -> FileEntry {
        let extension = std::path::Path::new(name)
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        FileEntry {
            name: name.to_string(),
            path: format!("/{name}"),
            is_dir: false,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension,
        }
    }

    #[test]
    fn test_fuzzy_basic() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs"), make_entry("readme.md")]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "mnrs", &filter, 500, false);
        assert!(!results.is_empty(), "mnrs should fuzzy match main.rs");
        assert_eq!(results[0].entry.name, "main.rs");
        assert_eq!(results[0].search_mode, SearchMode::Fuzzy);
    }

    #[test]
    fn test_fuzzy_no_match() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs")]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "xxxxxx", &filter, 500, false);
        assert!(results.is_empty());
    }

    #[test]
    fn test_fuzzy_case_sensitive() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs"), make_entry("MAIN.rs")]);
        let filter = CompiledRecordFilter::default();

        let sensitive: Vec<_> = search(&store, "MAIN", &filter, 500, true)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(sensitive, ["MAIN.rs"]);

        let insensitive: Vec<_> = search(&store, "MAIN", &filter, 500, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(insensitive.len(), 2);
    }

    #[test]
    fn test_fuzzy_match_positions() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs")]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "mnrs", &filter, 500, false);
        assert!(
            !results[0].match_positions.is_empty(),
            "Should have match positions for highlighted chars"
        );
    }

    #[test]
    fn test_fuzzy_score_ranking() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs"),
            make_entry("my_amazing_narrative.rs"),
        ]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "mnrs", &filter, 500, false);
        // main.rs should score higher (shorter, more compact match)
        if results.len() >= 2 {
            assert!(results[0].score >= results[1].score);
        }
    }

    #[test]
    fn test_fuzzy_empty_query() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs")]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "", &filter, 500, false);
        assert!(results.is_empty());
    }

    #[test]
    fn test_fuzzy_with_compiled_filter() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs"), make_entry("main.md")]);
        let read = store.read();
        let query_filter = crate::search::QueryFilter {
            file_type: crate::search::FileType::Document,
            custom_ext: None,
            ..Default::default()
        };
        let filter = CompiledRecordFilter::compile(&read, &query_filter);
        drop(read);

        let results = search(&store, "mn", &filter, 500, false);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "main.md");
    }

    #[test]
    fn test_fuzzy_matches_accented_filenames() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("café.txt"),
            make_entry("naïve.md"),
            make_entry("中文文档.txt"),
        ]);
        let filter = CompiledRecordFilter::default();

        let cafe_results: Vec<_> = search(&store, "cafe", &filter, 500, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(cafe_results, ["café.txt"]);

        let naive_results: Vec<_> = search(&store, "naive", &filter, 500, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(naive_results, ["naïve.md"]);
    }

    /// 签名预筛只能做超集剪枝：nucleo 判定的每个命中，其索引签名必须包含查询要求的全部位。
    /// 覆盖汉字、繁体、假名、谚文、变音拉丁与纯 ASCII，防止收紧预筛后静默漏结果。
    #[test]
    fn signature_prefilter_never_drops_a_real_match() {
        let names = [
            "作业.docx", "作业本", "zuoye.txt", "哈哈哈.txt", "amplitude.txt",
            "cafe.md", "café.md", "檔案.txt", "档案.txt", "ファイル.txt", "한글.txt",
            "example.rs", "hc_a.txt", "Hadoopabc.md",
        ];
        let store = IndexStore::new();
        store.replace(names.iter().map(|name| make_entry(name)).collect());

        let queries = [
            "作业", "哈哈哈", "档案", "檔案", "cafe", "café", "abcd", "ha", "la",
            "ファイル", "한글", "xyz",
        ];
        // 直接检查索引里真实生成的签名，避免在测试里复刻折叠规则
        let read = store.read();
        let index = read.query_index();
        let mut matcher = nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT);
        let mut buffer = Vec::new();
        let mut checked = 0usize;

        for query in queries {
            let query_fold = crate::cjk::to_simplified_str(query);
            let required = crate::string_pool::NameSignature::from_fuzzy_query(&query_fold);
            let pattern = nucleo_matcher::pattern::Pattern::new(
                &query_fold,
                nucleo_matcher::pattern::CaseMatching::Ignore,
                nucleo_matcher::pattern::Normalization::Smart,
                nucleo_matcher::pattern::AtomKind::Fuzzy,
            );
            for name_id in 0..index.slot_count() as u32 {
                if !index.is_ready(name_id) {
                    continue;
                }
                let Some(name) = read.name_text(name_id) else {
                    continue;
                };
                // 与模糊检索一致：打分输入是折叠后的文件名，不是原始名
                let name_cjk = crate::cjk::to_simplified_str(name);
                let matched = pattern
                    .score(nucleo_matcher::Utf32Str::new(&name_cjk, &mut buffer), &mut matcher)
                    .is_some();
                if !matched {
                    continue;
                }
                checked += 1;
                assert!(
                    index.signature_at(name_id).contains(required),
                    "签名预筛会漏掉命中: q={query} name={name}"
                );
            }
        }
        assert!(checked > 0, "用例应至少产生一个真实命中");
    }

    #[test]
    fn cjk_fuzzy_query_still_finds_results() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("作业.docx"),
            make_entry("作业本"),
            make_entry("zuoye.txt"),
        ]);
        let filter = CompiledRecordFilter::default();

        let names: Vec<_> = search(&store, "作业", &filter, 500, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert!(names.contains(&"作业.docx".to_string()), "汉字模糊检索结果: {names:?}");
        assert!(names.contains(&"作业本".to_string()), "汉字模糊检索结果: {names:?}");
    }
}
