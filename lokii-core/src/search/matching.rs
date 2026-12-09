use super::*;

/// 计算各关键词在 `name` 或拼音转写中的字节区间，供前端高亮。
/// 非 ASCII 文件名禁止直接复用原始字节切片索引，避免在 NFD 组合字符中间撕裂或遗漏，
/// 统一经 Unicode NFC/繁简归一化串定位后通过 `map_norm_span_to_orig` 按组合字符簇反投回原始字节边界。
pub(crate) fn find_positions<'a>(
    name: &str,
    name_lower: &str,
    keywords: &[(&'a str, &'a str)],
) -> Vec<(usize, usize)> {
    let mut positions = Vec::new();
    let mut unmatched_keywords = Vec::new();
    let name_is_ascii = name.is_ascii();
    let name_norm = (!name_is_ascii).then(|| crate::cjk::normalize_and_simplify_cow(name));
    let name_folded_buf = (!name_is_ascii && crate::cjk::needs_fold(name_lower))
        .then(|| crate::cjk::fold_str(name_lower));
    let name_folded = name_folded_buf.as_deref().unwrap_or(name_lower);

    for &(keyword, keyword_lower) in keywords {
        if keyword.is_empty() {
            continue;
        }
        if name_is_ascii && keyword.is_ascii() {
            if let Some(start) = name.find(keyword) {
                positions.push((start, start + keyword.len()));
            } else if let Some(start) = name_folded.find(keyword_lower) {
                positions.push((start, start + keyword_lower.len()));
            } else {
                unmatched_keywords.push(keyword);
            }
            continue;
        }

        let kw_norm = crate::cjk::normalize_and_simplify_cow(keyword);
        if let Some(ref norm) = name_norm {
            if let Some(start) = norm.find(kw_norm.as_ref()) {
                if let Some(pos) = map_norm_span_to_orig(name, norm, start, start + kw_norm.len()) {
                    positions.push(pos);
                    continue;
                }
            }
        } else if let Some(start) = name.find(kw_norm.as_ref()) {
            positions.push((start, start + kw_norm.len()));
            continue;
        }

        let kw_folded = crate::cjk::fold_cow(keyword_lower);
        if let Some(start) = name_folded.find(kw_folded.as_ref()) {
            if let Some(pos) =
                map_norm_span_to_orig(name, name_folded, start, start + kw_folded.len())
            {
                positions.push(pos);
                continue;
            }
        }

        unmatched_keywords.push(keyword);
    }

    if !unmatched_keywords.is_empty() && name.as_bytes().iter().any(|&b| b >= 0x80) {
        let pinyin_pos = crate::pinyin::find_pinyin_positions(name, &unmatched_keywords);
        positions.extend(pinyin_pos);
    }

    positions.sort_by_key(|&(s, e)| (s, e));
    positions.dedup();
    positions
}

/// 将归一化或大小写折叠后字符串中的字节区间，按 UAX #29 扩展组合字符簇（grapheme cluster）
/// 反投影为原字符串的安全 UTF-8 字节区间。
///
/// 仅当原串与目标串均为纯 ASCII 且长度相同时直接复用字节坐标；
/// 任何非 ASCII 文本（如 `İ` -> `i\u{0307}`、NFD `e\u{0301}` -> `é`、Hangul Jamo -> 音节块）
/// 都会映射到完整覆盖重叠字符簇的原串字节范围，绝不在组合附加符号中间截断。
pub(crate) fn map_norm_span_to_orig(
    orig: &str,
    norm: &str,
    norm_start: usize,
    norm_end: usize,
) -> Option<(usize, usize)> {
    if norm_start >= norm_end || norm_end > norm.len() {
        return None;
    }
    if orig.is_ascii() && norm.is_ascii() && orig.len() == norm.len() {
        return Some((norm_start, norm_end));
    }

    use unicode_segmentation::UnicodeSegmentation;
    let orig_graphemes: Vec<(usize, &str)> = orig.grapheme_indices(true).collect();
    let norm_graphemes: Vec<(usize, &str)> = norm.grapheme_indices(true).collect();

    if orig_graphemes.len() == norm_graphemes.len() {
        let mut mapped_start = None;
        let mut mapped_end = 0usize;
        for ((og_start, og), (ng_start, ng)) in orig_graphemes.iter().zip(norm_graphemes.iter()) {
            let ng_end = ng_start + ng.len();
            if ng_end > norm_start && *ng_start < norm_end {
                if mapped_start.is_none() {
                    mapped_start = Some(*og_start);
                }
                mapped_end = og_start + og.len();
            }
        }
        return mapped_start.map(|s| (s, mapped_end));
    }

    // 当极少数 Unicode 大写字符折叠后裂变为多个基本字母簇（如 'ẞ' -> "ss"）时，按每簇折叠长度步进投影
    map_norm_span_with_graphemes(&orig_graphemes, norm, norm_start, norm_end)
}

/// 复用已切分的 `orig_graphemes` 将归一化/折叠串字节区间按字符簇步进投影回原串，
/// 避免批量高亮映射（如 `fuzzy` 逐索引投影）在循环内重复分配字素簇数组。
pub(crate) fn map_norm_span_with_graphemes(
    orig_graphemes: &[(usize, &str)],
    norm: &str,
    norm_start: usize,
    norm_end: usize,
) -> Option<(usize, usize)> {
    if norm_start >= norm_end || norm_end > norm.len() {
        return None;
    }
    let mut mapped_start = None;
    let mut mapped_end = 0usize;
    let mut norm_cursor = 0usize;
    for &(og_start, og) in orig_graphemes {
        let adv = if norm[norm_cursor..].starts_with(og) {
            og.len()
        } else {
            let folded = crate::cjk::fold_cow(og);
            if norm[norm_cursor..].starts_with(folded.as_ref()) {
                folded.len()
            } else {
                crate::cjk::normalize_nfc_cow(og).len()
            }
        };
        let seg_end = (norm_cursor + adv).min(norm.len());
        if seg_end > norm_start && norm_cursor < norm_end {
            if mapped_start.is_none() {
                mapped_start = Some(og_start);
            }
            mapped_end = og_start + og.len();
        }
        norm_cursor = seg_end;
        if norm_cursor >= norm_end && mapped_start.is_some() {
            break;
        }
    }
    mapped_start.map(|s| (s, mapped_end))
}

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};

use crate::compact_index::{
    ColumnarQueryPlan, CsrBucket, HotRecord, NameStaticMeta, OrderedNameIds, RankedHandle,
    RecordStore,
};

#[inline]
pub(crate) fn exact_upper_with_meta(
    base: ranking::BaseNameScore,
    meta: NameStaticMeta,
    allow_dirs: bool,
    targets_hidden: bool,
    rank_ctx: &ranking::RecordRankContext,
) -> ranking::RankScore {
    let effective_tier = if base.tier == ranking::MatchTier::StemExact
        && base.is_app_bundle_name
        && allow_dirs
        && meta.has_dir()
    {
        ranking::MatchTier::FullExact
    } else {
        base.tier
    };
    let (hidden_demoted, rec_adj) = if targets_hidden {
        (false, meta.max_any_adj as i64)
    } else if !base.is_name_hidden && meta.max_non_hidden_adj != i16::MIN {
        (false, meta.max_non_hidden_adj as i64)
    } else {
        (true, meta.max_any_adj as i64)
    };
    ranking::RankScore::assemble_with_ctx(
        effective_tier,
        base.sub_tier,
        base.name_sub + rec_adj + rank_ctx.max_dynamic_bonus(),
        hidden_demoted,
        rank_ctx,
    )
}

#[inline]
fn valid_mask_for_word(word_idx: usize, total: usize) -> u64 {
    let rem = total.saturating_sub(word_idx * 64);
    if rem >= 64 {
        u64::MAX
    } else if rem == 0 {
        0
    } else {
        (1u64 << rem) - 1
    }
}

/// 对单个预排 CSR 桶执行严格等价早停扫描（若当前处于可早停基桶且无 `.app` 混桶晋升风险，
/// 按单段或非隐藏/隐藏双段分别在 `final_score < worst.score` 或同分字典序落败时立即 `break`）。
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_csr_bucket_relevance<'a, F>(
    index: &'a CompactIndex,
    store: RecordStore<'a>,
    bucket: CsrBucket<'_>,
    name: &'a str,
    base: ranking::BaseNameScore,
    targets_hidden: bool,
    rank_ctx: &ranking::RecordRankContext,
    top: &mut TopK<'a, ranking::RankScore>,
    mut record_filter: F,
) where
    F: FnMut(usize, HotRecord, &'a str) -> bool,
{
    let can_early_break = bucket.is_sorted_base
        && rank_ctx.max_dynamic_bonus() == 0
        && !(base.tier == ranking::MatchTier::StemExact && base.is_app_bundle_name);

    let mut scan_segment = |segment: &[u32], allow_break: bool| {
        for &ordinal in segment {
            let ord_usize = ordinal as usize;
            let Some(hot) = store.get_hot(ord_usize) else {
                continue;
            };
            let (parent_depth, parent_hidden) = index.record_parent_meta_hot(hot);
            let final_score = ranking::score_record_with_meta(
                base,
                hot.is_dir,
                parent_depth,
                parent_hidden,
                rank_ctx,
                targets_hidden,
                0,
            );
            // 必须先于 record_filter 执行早停判定，避免高分被过滤条目阻断后续单调截断机会
            if allow_break {
                if let Some(worst) = top.worst() {
                    if final_score < worst.score
                        || (final_score == worst.score
                            && (name > worst.name()
                                || (name == worst.name() && ord_usize > worst.ordinal)))
                    {
                        break;
                    }
                }
            }
            if !record_filter(ord_usize, hot, name) {
                continue;
            }
            top.offer(ord_usize, final_score, name);
        }
    };

    if can_early_break {
        if !targets_hidden && !base.is_name_hidden {
            scan_segment(bucket.entries, true);
        } else {
            let split = bucket.non_hidden_len.min(bucket.entries.len());
            scan_segment(&bucket.entries[..split], true);
            scan_segment(&bucket.entries[split..], true);
        }
    } else {
        scan_segment(bucket.entries, false);
    }
}

/// Phase-A：独立求值增量覆盖集 `QueryView::overlay_names`，先行写入 Top-K 推高剪枝下界。
/// 不读取基线 `ranked.name_meta(name_id)`，避免复用槽位沿用旧元数据；基线扫描按位图跳过覆盖集。
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_overlay_relevance<'a, S, R>(
    index: &'a CompactIndex,
    top: &mut TopK<'a, ranking::RankScore>,
    required_sig: NameSignature,
    allow_dirs: bool,
    targets_hidden: bool,
    rank_ctx: &ranking::RecordRankContext,
    score_fn: S,
    record_filter: R,
) where
    S: Fn(u32, &'a str, Option<&'a str>) -> Option<ranking::BaseNameScore>,
    R: Fn(usize, HotRecord, &'a str) -> bool,
{
    let query_view = index.query_view();
    let overlay = query_view.overlay_names();
    if overlay.is_empty() {
        return;
    }
    let store = index.record_store();
    let has_sig = required_sig != NameSignature::default();
    for &name_id in overlay {
        if !query_view.is_ready(name_id) {
            continue;
        }
        if has_sig && !query_view.matches_sig(name_id, required_sig, None) {
            continue;
        }
        let bucket = query_view.bucket(name_id);
        if bucket.entries.is_empty() {
            continue;
        }
        let Some(name) = index.name_text(name_id) else {
            continue;
        };
        let folded = if name.is_ascii() {
            None
        } else {
            query_view.folded(name_id)
        };
        let Some(base) = score_fn(name_id, name, folded) else {
            continue;
        };
        let upper = base.upper_bound(rank_ctx, allow_dirs, targets_hidden);
        if let Some(worst) = top.worst() {
            if upper < worst.score || (upper == worst.score && name > worst.name()) {
                continue;
            }
        }
        scan_csr_bucket_relevance(
            index,
            store,
            bucket,
            name,
            base,
            targets_hidden,
            rank_ctx,
            top,
            |ord, hot, n| record_filter(ord, hot, n),
        );
    }
}

/// Phase-A：面向自定义属性排序的增量覆盖集独立求值。
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_overlay_sorted<'a, M, R>(
    index: &'a CompactIndex,
    top: &mut TopK<'a, u64>,
    required_sig: NameSignature,
    sort: SearchSort,
    match_name: M,
    record_filter: R,
) where
    M: Fn(&'a str, Option<&'a str>) -> bool,
    R: Fn(usize, HotRecord, &'a str) -> bool,
{
    let query_view = index.query_view();
    let overlay = query_view.overlay_names();
    if overlay.is_empty() {
        return;
    }
    let store = index.record_store();
    let has_sig = required_sig != NameSignature::default();
    for &name_id in overlay {
        if !query_view.is_ready(name_id) {
            continue;
        }
        if has_sig && !query_view.matches_sig(name_id, required_sig, None) {
            continue;
        }
        let entries = query_view.entries(name_id);
        if entries.is_empty() {
            continue;
        }
        let Some(name) = index.name_text(name_id) else {
            continue;
        };
        let folded = if name.is_ascii() {
            None
        } else {
            query_view.folded(name_id)
        };
        if !match_name(name, folded) {
            continue;
        }
        for &ordinal in entries {
            let ord_usize = ordinal as usize;
            let Some(hot) = store.get_hot(ord_usize) else {
                continue;
            };
            let key = sort_key_for_store(store, ord_usize, sort);
            if let Some(worst) = top.worst() {
                if key < worst.score || (key == worst.score && name > worst.name()) {
                    continue;
                }
            }
            if !record_filter(ord_usize, hot, name) {
                continue;
            }
            if let Some(view) = index.view(crate::compact_index::EntryId(ord_usize)) {
                top.offer_path(ord_usize, key, view);
            }
        }
    }
}

/// 面向静态有序切片的两段式探针 + 并行升级相关度检索器：
/// 先在调用线程扫前 `PREFIX_PROBE_NAMES` 项（若 `allow_cross_name_break` 且满足上界条件直接零唤醒截断）；
/// 否则当剩余名量达到 `PAR_UNIQUE_NAMES_MIN` 时携共享 `AtomicI64` `global_floor` 升级 `search::pool` 分块扫描，
/// 跨线程仅以严格 `<` 跳过低分块/低分名，分片本地 `TopK` 保留 100% 同分决胜精度。
#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_ordered_slice_relevance<'a, U, S, R>(
    index: &'a CompactIndex,
    ranked: &RankedHandle,
    ids: OrderedNameIds<'_>,
    initial_top: Option<TopK<'a, ranking::RankScore>>,
    max_results: usize,
    required_sig: NameSignature,
    allow_dirs: bool,
    targets_hidden: bool,
    allow_cross_name_break: bool,
    rank_ctx: &ranking::RecordRankContext,
    upper_fn: U,
    score_fn: S,
    record_filter: R,
) -> TopK<'a, ranking::RankScore>
where
    U: Fn(NameStaticMeta) -> ranking::RankScore + Sync,
    S: Fn(u32, &'a str, Option<&'a str>) -> Option<ranking::BaseNameScore> + Sync,
    R: Fn(usize, HotRecord, &'a str) -> bool + Sync,
{
    let mut top = initial_top.unwrap_or_else(|| TopK::new(max_results));
    if max_results == 0 || ids.is_empty() {
        return top;
    }

    let query_view = index.query_view();
    let store = index.record_store();
    let has_sig = required_sig != NameSignature::default();
    let col_plan = has_sig.then(|| ColumnarQueryPlan::compile(ranked.col_sigs(), required_sig));
    let has_overlay = query_view.has_overlay();

    let probe_len = if ids.len() >= pool::PREFIX_PROBE_NAMES + pool::PAR_UNIQUE_NAMES_MIN {
        pool::PREFIX_PROBE_NAMES
    } else {
        ids.len()
    };

    for name_id in ids.slice(0, probe_len).iter() {
        if has_overlay && query_view.is_overlay_name(name_id) {
            continue;
        }
        let meta = ranked.name_meta(name_id);
        if allow_cross_name_break {
            if let Some(worst) = top.worst() {
                let upper = upper_fn(meta);
                if upper < worst.score {
                    return top;
                }
                if upper == worst.score {
                    if let Some(name) = index.name_text(name_id) {
                        if name > worst.name() {
                            return top;
                        }
                    }
                }
            }
        }
        if has_sig && !query_view.matches_sig(name_id, required_sig, col_plan.as_ref()) {
            continue;
        }
        let bucket = query_view.bucket(name_id);
        if bucket.entries.is_empty() {
            continue;
        }
        let Some(name) = index.name_text(name_id) else {
            continue;
        };
        let folded = if meta.is_ascii() {
            None
        } else {
            query_view.folded(name_id)
        };
        let Some(base) = score_fn(name_id, name, folded) else {
            continue;
        };
        let exact_upper = exact_upper_with_meta(base, meta, allow_dirs, targets_hidden, rank_ctx);
        if let Some(worst) = top.worst() {
            if exact_upper < worst.score || (exact_upper == worst.score && name > worst.name()) {
                continue;
            }
        }
        scan_csr_bucket_relevance(
            index,
            store,
            bucket,
            name,
            base,
            targets_hidden,
            rank_ctx,
            &mut top,
            |ord, hot, n| record_filter(ord, hot, n),
        );
    }

    let rest = ids.slice(probe_len, ids.len());
    if rest.is_empty() {
        return top;
    }

    use rayon::prelude::*;
    let global_floor = AtomicI64::new(top.worst().map_or(i64::MIN, |w| w.score.0));
    let chunk_size = pool::PAR_UNIQUE_NAMES_CHUNK;
    let num_chunks = rest.len().div_ceil(chunk_size);
    let chunk_tops: Vec<TopK<'a, ranking::RankScore>> = pool::search_pool().install(|| {
        (0..num_chunks)
            .into_par_iter()
            .map(|chunk_idx| {
                let chunk = rest.slice(
                    chunk_idx * chunk_size,
                    ((chunk_idx + 1) * chunk_size).min(rest.len()),
                );
                let mut local = TopK::new(max_results);
                let Some(first_id) = chunk.first() else {
                    return local;
                };
                let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                if allow_cross_name_break && upper_fn(ranked.name_meta(first_id)).0 < floor_cache {
                    return local;
                }
                for name_id in chunk.iter() {
                    if has_overlay && query_view.is_overlay_name(name_id) {
                        continue;
                    }
                    let meta = ranked.name_meta(name_id);
                    if allow_cross_name_break {
                        let upper = upper_fn(meta);
                        if upper.0 < floor_cache {
                            break;
                        }
                        if let Some(worst) = local.worst() {
                            if upper < worst.score {
                                break;
                            }
                            if upper == worst.score {
                                if let Some(name) = index.name_text(name_id) {
                                    if name > worst.name() {
                                        break;
                                    }
                                }
                            }
                        }
                    } else if upper_fn(meta).0 < floor_cache {
                        continue;
                    }
                    if has_sig && !query_view.matches_sig(name_id, required_sig, col_plan.as_ref())
                    {
                        continue;
                    }
                    let bucket = query_view.bucket(name_id);
                    if bucket.entries.is_empty() {
                        continue;
                    }
                    let Some(name) = index.name_text(name_id) else {
                        continue;
                    };
                    let folded = if meta.is_ascii() {
                        None
                    } else {
                        query_view.folded(name_id)
                    };
                    let Some(base) = score_fn(name_id, name, folded) else {
                        continue;
                    };
                    let exact_upper =
                        exact_upper_with_meta(base, meta, allow_dirs, targets_hidden, rank_ctx);
                    if exact_upper.0 < floor_cache {
                        continue;
                    }
                    if let Some(worst) = local.worst() {
                        if exact_upper < worst.score
                            || (exact_upper == worst.score && name > worst.name())
                        {
                            continue;
                        }
                    }
                    scan_csr_bucket_relevance(
                        index,
                        store,
                        bucket,
                        name,
                        base,
                        targets_hidden,
                        rank_ctx,
                        &mut local,
                        |ord, hot, n| record_filter(ord, hot, n),
                    );
                    if let Some(worst) = local.worst() {
                        if worst.score.0 > floor_cache {
                            global_floor.fetch_max(worst.score.0, AtomicOrdering::Relaxed);
                        }
                        floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                    }
                }
                local
            })
            .collect()
    });

    for chunk_top in chunk_tops {
        top.merge(chunk_top);
    }
    top
}

/// 面向 `ranked.ordered_all()` 的 64 路列式字符位图探针 + 并行升级相关度检索器：
/// 每 64 个名一次性按特征位稀缺度做列式位与屏蔽非命中名，跳过指针追逐与名称评分，
/// 同时完整保留预探针、跨名精确早停、并行 `AtomicI64` 下界同步与严格同分决胜语义。
#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_ranked_names_relevance_columnar<'a, U, S, R>(
    index: &'a CompactIndex,
    ranked: &RankedHandle,
    initial_top: Option<TopK<'a, ranking::RankScore>>,
    max_results: usize,
    required_sig: NameSignature,
    allow_dirs: bool,
    targets_hidden: bool,
    allow_cross_name_break: bool,
    rank_ctx: &ranking::RecordRankContext,
    upper_fn: U,
    score_fn: S,
    record_filter: R,
) -> TopK<'a, ranking::RankScore>
where
    U: Fn(NameStaticMeta) -> ranking::RankScore + Sync,
    S: Fn(u32, &'a str, Option<&'a str>) -> Option<ranking::BaseNameScore> + Sync,
    R: Fn(usize, HotRecord, &'a str) -> bool + Sync,
{
    let mut top = initial_top.unwrap_or_else(|| TopK::new(max_results));
    let total_names = ranked.len();
    let col_sigs = ranked.col_sigs();
    let words = col_sigs.words;
    if max_results == 0 || total_names == 0 || words == 0 {
        return top;
    }

    let query_view = index.query_view();
    let store = index.record_store();
    let has_overlay = query_view.has_overlay();
    let plan = ColumnarQueryPlan::compile(col_sigs, required_sig);
    let unconstrained = plan.is_unconstrained();
    let can_break_tie_by_name = !targets_hidden;

    let probe_words = if words >= (pool::PREFIX_PROBE_NAMES / 64) + (pool::PAR_UNIQUE_NAMES_MIN / 64)
    {
        pool::PREFIX_PROBE_NAMES / 64
    } else {
        words
    };

    for w in 0..probe_words {
        if allow_cross_name_break {
            if let Some(worst) = top.worst() {
                let first_id = ranked.rank_name_id(w * 64);
                let first_meta = ranked.name_meta(first_id);
                let upper = upper_fn(first_meta);
                if upper < worst.score
                    || (can_break_tie_by_name
                        && upper == worst.score
                        && !(has_overlay && query_view.is_overlay_name(first_id))
                        && index.name_text(first_id).is_some_and(|n| n > worst.name()))
                {
                    return top;
                }
            }
        }
        let valid = valid_mask_for_word(w, total_names);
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
            let meta = ranked.name_meta(name_id);
            if allow_cross_name_break {
                if let Some(worst) = top.worst() {
                    let upper = upper_fn(meta);
                    if upper < worst.score
                        || (can_break_tie_by_name
                            && upper == worst.score
                            && index.name_text(name_id).is_some_and(|n| n > worst.name()))
                    {
                        return top;
                    }
                }
            }
            let bucket = query_view.bucket(name_id);
            if bucket.entries.is_empty() {
                continue;
            }
            let Some(name) = index.name_text(name_id) else {
                continue;
            };
            let folded = if meta.is_ascii() {
                None
            } else {
                query_view.folded(name_id)
            };
            let Some(base) = score_fn(name_id, name, folded) else {
                continue;
            };
            let exact_upper =
                exact_upper_with_meta(base, meta, allow_dirs, targets_hidden, rank_ctx);
            if let Some(worst) = top.worst() {
                if exact_upper < worst.score
                    || (exact_upper == worst.score && name > worst.name())
                {
                    continue;
                }
            }
            scan_csr_bucket_relevance(
                index,
                store,
                bucket,
                name,
                base,
                targets_hidden,
                rank_ctx,
                &mut top,
                |ord, hot, n| record_filter(ord, hot, n),
            );
        }
    }

    if probe_words >= words {
        return top;
    }

    use rayon::prelude::*;
    let global_floor = AtomicI64::new(top.worst().map_or(i64::MIN, |w| w.score.0));
    let chunk_words = pool::PAR_UNIQUE_NAMES_CHUNK / 64;
    let num_chunks = (words - probe_words).div_ceil(chunk_words);
    let chunk_tops: Vec<TopK<'a, ranking::RankScore>> = pool::search_pool().install(|| {
        (0..num_chunks)
            .into_par_iter()
            .map(|chunk_idx| {
                let mut local = TopK::new(max_results);
                let w_start = probe_words + chunk_idx * chunk_words;
                let w_end = (w_start + chunk_words).min(words);
                let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                let first_id = ranked.rank_name_id(w_start * 64);
                if allow_cross_name_break && upper_fn(ranked.name_meta(first_id)).0 < floor_cache {
                    return local;
                }
                'word_loop: for w in w_start..w_end {
                    let word_first_id = ranked.rank_name_id(w * 64);
                    if allow_cross_name_break {
                        let word_upper = upper_fn(ranked.name_meta(word_first_id));
                        if word_upper.0 < floor_cache {
                            break;
                        }
                        if let Some(worst) = local.worst() {
                            if word_upper < worst.score
                                || (can_break_tie_by_name
                                    && word_upper == worst.score
                                    && !(has_overlay && query_view.is_overlay_name(word_first_id))
                                    && index
                                        .name_text(word_first_id)
                                        .is_some_and(|n| n > worst.name()))
                            {
                                break;
                            }
                        }
                    }
                    let valid = valid_mask_for_word(w, total_names);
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
                        let meta = ranked.name_meta(name_id);
                        if allow_cross_name_break {
                            let upper = upper_fn(meta);
                            if upper.0 < floor_cache {
                                break 'word_loop;
                            }
                            if let Some(worst) = local.worst() {
                                if upper < worst.score
                                    || (can_break_tie_by_name
                                        && upper == worst.score
                                        && index
                                            .name_text(name_id)
                                            .is_some_and(|n| n > worst.name()))
                                {
                                    break 'word_loop;
                                }
                            }
                        } else if upper_fn(meta).0 < floor_cache {
                            continue;
                        }
                        let bucket = query_view.bucket(name_id);
                        if bucket.entries.is_empty() {
                            continue;
                        }
                        let Some(name) = index.name_text(name_id) else {
                            continue;
                        };
                        let folded = if meta.is_ascii() {
                            None
                        } else {
                            query_view.folded(name_id)
                        };
                        let Some(base) = score_fn(name_id, name, folded) else {
                            continue;
                        };
                        let exact_upper =
                            exact_upper_with_meta(base, meta, allow_dirs, targets_hidden, rank_ctx);
                        if exact_upper.0 < floor_cache {
                            continue;
                        }
                        if let Some(worst) = local.worst() {
                            if exact_upper < worst.score
                                || (exact_upper == worst.score && name > worst.name())
                            {
                                continue;
                            }
                        }
                        scan_csr_bucket_relevance(
                            index,
                            store,
                            bucket,
                            name,
                            base,
                            targets_hidden,
                            rank_ctx,
                            &mut local,
                            |ord, hot, n| record_filter(ord, hot, n),
                        );
                        if let Some(worst) = local.worst() {
                            if worst.score.0 > floor_cache {
                                global_floor.fetch_max(worst.score.0, AtomicOrdering::Relaxed);
                            }
                            floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                        }
                    }
                }
                local
            })
            .collect()
    });

    for chunk_top in chunk_tops {
        top.merge(chunk_top);
    }
    top
}

/// 面向全库自定义属性排序（如 ModifiedDesc / SizeDesc）的记录优先并行扫描器：
/// 直接按 16,384 条分片顺序流式遍历连续存储，通过共享 `AtomicU64` 下界先用单一整数比较剔除 >99.9% 的低分记录，
/// 仅对通过 `key >= floor_cache` 的稀少幸存记录按需校验签名、名字与记录过滤器，彻底消除热重名桶负载失衡与大数组随机跳址。
#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_all_records_sorted<'a, M, R>(
    index: &'a CompactIndex,
    ranked: &RankedHandle,
    max_results: usize,
    required_sig: NameSignature,
    sort: SearchSort,
    match_name: M,
    record_filter: R,
) -> Vec<Candidate<'a, u64>>
where
    M: Fn(&'a str, Option<&'a str>) -> bool + Sync,
    R: Fn(usize, HotRecord, &'a str) -> bool + Sync,
{
    if max_results == 0 {
        return Vec::new();
    }
    let query_view = index.query_view();
    let store = index.record_store();
    let total_records = store.len();
    if total_records == 0 {
        return Vec::new();
    }
    let has_sig = required_sig != NameSignature::default();
    let col_plan = has_sig.then(|| ColumnarQueryPlan::compile(ranked.col_sigs(), required_sig));

    use rayon::prelude::*;
    let global_floor = AtomicU64::new(0);
    let chunk_size = pool::PAR_RECORDS_CHUNK;
    let num_chunks = total_records.div_ceil(chunk_size);
    let chunk_tops: Vec<TopK<'a, u64>> = pool::search_pool().install(|| {
        (0..num_chunks)
            .into_par_iter()
            .map(|chunk_idx| {
                let mut local = TopK::new(max_results);
                let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                let base_ord = chunk_idx * chunk_size;
                let end_ord = (base_ord + chunk_size).min(total_records);
                for ordinal in base_ord..end_ord {
                    if store.is_tombstone(ordinal) {
                        continue;
                    }
                    let key = sort_key_for_store(store, ordinal, sort);
                    if key < floor_cache {
                        continue;
                    }
                    if let Some(worst) = local.worst() {
                        if key < worst.score {
                            continue;
                        }
                    }
                    let Some(hot) = store.get_hot(ordinal) else {
                        continue;
                    };
                    let name_id = hot.name;
                    if has_sig
                        && !query_view.matches_sig(name_id, required_sig, col_plan.as_ref())
                    {
                        continue;
                    }
                    let Some(name) = index.name_text(name_id) else {
                        continue;
                    };
                    if let Some(worst) = local.worst() {
                        if key == worst.score && name > worst.name() {
                            continue;
                        }
                    }
                    let folded = if name.is_ascii() {
                        None
                    } else {
                        query_view.folded(name_id)
                    };
                    if !match_name(name, folded) {
                        continue;
                    }
                    if !record_filter(ordinal, hot, name) {
                        continue;
                    }
                    if let Some(view) = index.view(crate::compact_index::EntryId(ordinal)) {
                        local.offer_path(ordinal, key, view);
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
    let mut top = TopK::new(max_results);
    for chunk_top in chunk_tops {
        top.merge(chunk_top);
    }
    top.finish()
}

/// 面向静态有序切片的自定义属性排序检索器（大于阈值时在 `search::pool` 并行分块 + `AtomicU64` 下界剪枝）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_ordered_slice_sorted<'a, M, R>(
    index: &'a CompactIndex,
    ranked: &RankedHandle,
    ids: OrderedNameIds<'_>,
    initial_top: Option<TopK<'a, u64>>,
    max_results: usize,
    required_sig: NameSignature,
    sort: SearchSort,
    match_name: M,
    record_filter: R,
) -> Vec<Candidate<'a, u64>>
where
    M: Fn(&'a str, Option<&'a str>) -> bool + Sync,
    R: Fn(usize, HotRecord, &'a str) -> bool + Sync,
{
    if max_results == 0 {
        return Vec::new();
    }
    let mut top = initial_top.unwrap_or_else(|| TopK::new(max_results));
    if ids.is_empty() {
        return top.finish();
    }
    let query_view = index.query_view();
    let store = index.record_store();
    let has_sig = required_sig != NameSignature::default();
    let col_plan = has_sig.then(|| ColumnarQueryPlan::compile(ranked.col_sigs(), required_sig));
    let has_overlay = query_view.has_overlay();

    if ids.len() < pool::PAR_UNIQUE_NAMES_MIN {
        for name_id in ids.iter() {
            if has_overlay && query_view.is_overlay_name(name_id) {
                continue;
            }
            if has_sig && !query_view.matches_sig(name_id, required_sig, col_plan.as_ref()) {
                continue;
            }
            let entries = query_view.entries(name_id);
            if entries.is_empty() {
                continue;
            }
            let Some(name) = index.name_text(name_id) else {
                continue;
            };
            let meta = ranked.name_meta(name_id);
            let folded = if meta.is_ascii() {
                None
            } else {
                query_view.folded(name_id)
            };
            if !match_name(name, folded) {
                continue;
            }
            for &ordinal in entries {
                let ord_usize = ordinal as usize;
                let Some(hot) = store.get_hot(ord_usize) else {
                    continue;
                };
                let key = sort_key_for_store(store, ord_usize, sort);
                if let Some(worst) = top.worst() {
                    if key < worst.score || (key == worst.score && name > worst.name()) {
                        continue;
                    }
                }
                if !record_filter(ord_usize, hot, name) {
                    continue;
                }
                if let Some(view) = index.view(crate::compact_index::EntryId(ord_usize)) {
                    top.offer_path(ord_usize, key, view);
                }
            }
        }
        return top.finish();
    }

    use rayon::prelude::*;
    let global_floor = AtomicU64::new(top.worst().map_or(0, |w| w.score));
    let chunk_size = 2_048;
    let num_chunks = ids.len().div_ceil(chunk_size);
    let chunk_tops: Vec<TopK<'a, u64>> = pool::search_pool().install(|| {
        (0..num_chunks)
            .into_par_iter()
            .map(|chunk_idx| {
                let chunk = ids.slice(
                    chunk_idx * chunk_size,
                    ((chunk_idx + 1) * chunk_size).min(ids.len()),
                );
                let mut local = TopK::new(max_results);
                let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                for name_id in chunk.iter() {
                    if has_overlay && query_view.is_overlay_name(name_id) {
                        continue;
                    }
                    if has_sig
                        && !query_view.matches_sig(name_id, required_sig, col_plan.as_ref())
                    {
                        continue;
                    }
                    let entries = query_view.entries(name_id);
                    if entries.is_empty() {
                        continue;
                    }
                    let Some(name) = index.name_text(name_id) else {
                        continue;
                    };
                    let meta = ranked.name_meta(name_id);
                    let folded = if meta.is_ascii() {
                        None
                    } else {
                        query_view.folded(name_id)
                    };
                    if !match_name(name, folded) {
                        continue;
                    }
                    for &ordinal in entries {
                        let ord_usize = ordinal as usize;
                        let Some(hot) = store.get_hot(ord_usize) else {
                            continue;
                        };
                        let key = sort_key_for_store(store, ord_usize, sort);
                        if key < floor_cache {
                            continue;
                        }
                        if let Some(worst) = local.worst() {
                            if key < worst.score || (key == worst.score && name > worst.name()) {
                                continue;
                            }
                        }
                        if !record_filter(ord_usize, hot, name) {
                            continue;
                        }
                        if let Some(view) = index.view(crate::compact_index::EntryId(ord_usize)) {
                            local.offer_path(ord_usize, key, view);
                            if let Some(worst) = local.worst() {
                                if worst.score > floor_cache {
                                    global_floor.fetch_max(worst.score, AtomicOrdering::Relaxed);
                                }
                                floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                            }
                        }
                    }
                }
                local
            })
            .collect()
    });
    for chunk_top in chunk_tops {
        top.merge(chunk_top);
    }
    top.finish()
}

/// 在静态有序唯一名表上使用 128 位签名超集预筛后，计算文件名级 `BaseNameScore`；
/// 再依据全局与桶内预排上界剪枝展开记录并写入 Top-K 堆。
pub(crate) fn rank_unique_names<'a>(
    index: &'a CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    required_sig: NameSignature,
    targets_hidden: bool,
    rank_ctx: &ranking::RecordRankContext,
    score: impl Fn(&'a str, Option<&'a str>) -> Option<ranking::BaseNameScore> + Sync,
) -> Vec<Candidate<'a, ranking::RankScore>> {
    if max_results == 0 {
        return Vec::new();
    }
    let ranked = index.ranked_handle();
    let store = index.record_store();
    let passthrough = filter.is_passthrough();
    let allow_dirs = filter.allow_dirs();
    let dyn_bonus = rank_ctx.max_dynamic_bonus();
    let mut top = TopK::new(max_results);
    eval_overlay_relevance(
        index,
        &mut top,
        required_sig,
        allow_dirs,
        targets_hidden,
        rank_ctx,
        |_name_id, name, folded| score(name, folded),
        |ord, hot, name| passthrough || filter.matches_hot_in(index, store, ord, hot, Some(name)),
    );
    rank_ranked_names_relevance_columnar(
        index,
        &ranked,
        Some(top),
        max_results,
        required_sig,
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
            ranking::RankScore::assemble_with_ctx(
                ranking::MatchTier::FullExact,
                0,
                adj + 1212 + dyn_bonus,
                hidden_demoted,
                rank_ctx,
            )
        },
        |_name_id, name, folded| score(name, folded),
        |ord, hot, name| passthrough || filter.matches_hot_in(index, store, ord, hot, Some(name)),
    )
    .finish()
}

/// 按记录字段（体积、修改时间、创建时间）执行全索引 Top-K 筛选与排序：
/// 基于 `RankedHandle` / 记录优先并行分块扫描并使用 `TopK<u64>` 堆顶阈值前置短路。
pub(crate) fn rank_unique_names_sorted<'a>(
    index: &'a CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    required_sig: NameSignature,
    sort: SearchSort,
    match_name: impl Fn(&'a str, Option<&'a str>) -> bool + Sync,
) -> Vec<Candidate<'a, u64>> {
    if max_results == 0 {
        return Vec::new();
    }
    let ranked = index.ranked_handle();
    let store = index.record_store();
    let passthrough = filter.is_passthrough();
    if store.len() >= pool::PAR_RECORDS_MIN {
        rank_all_records_sorted(
            index,
            &ranked,
            max_results,
            required_sig,
            sort,
            match_name,
            |ord, hot, name| passthrough || filter.matches_hot_in(index, store, ord, hot, Some(name)),
        )
    } else {
        let mut top = TopK::new(max_results);
        eval_overlay_sorted(
            index,
            &mut top,
            required_sig,
            sort,
            &match_name,
            |ord, hot, name| passthrough || filter.matches_hot_in(index, store, ord, hot, Some(name)),
        );
        rank_ordered_slice_sorted(
            index,
            &ranked,
            ranked.ordered_all(),
            Some(top),
            max_results,
            required_sig,
            sort,
            match_name,
            |ord, hot, name| passthrough || filter.matches_hot_in(index, store, ord, hot, Some(name)),
        )
    }
}

