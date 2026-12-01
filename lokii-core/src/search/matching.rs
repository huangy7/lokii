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

/// 在按名字字节序排好序的唯一名表上使用 128 位签名超集预筛后，先计算文件名级 `BaseNameScore`；
/// 再依据上界剪枝跳过必然落败的桶，最后按记录展开并计算上下文分数写入 Top-K 堆。
pub(crate) fn rank_unique_names<'a>(
    index: &'a CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    required_sig: NameSignature,
    targets_hidden: bool,
    rank_ctx: &ranking::RecordRankContext,
    mut score: impl FnMut(&'a str, Option<&'a str>) -> Option<ranking::BaseNameScore>,
) -> Vec<Candidate<'a, ranking::RankScore>> {
    let mut top = TopK::new(max_results);
    if max_results == 0 {
        return Vec::new();
    }
    let query_index = index.query_index();
    let passthrough = filter.is_passthrough();
    let allow_dirs = filter.allow_dirs();
    let records = index.records();
    for name_id in 0..query_index.slot_count() as u32 {
        let sig = query_index.signature_at(name_id);
        if sig == crate::string_pool::NameSignature::default() && !query_index.is_ready(name_id) {
            continue;
        }
        if !sig.contains(required_sig) {
            continue;
        }
        let entries = query_index.entries(name_id);
        if entries.is_empty() {
            continue;
        }
        let Some(name) = index.name_text(name_id) else {
            continue;
        };
        // 折叠串只为非 ASCII 名字保存，ASCII 名字直接跳过这次哈希查找
        let folded = if name.is_ascii() {
            None
        } else {
            query_index.folded(name_id)
        };
        let Some(base) = score(name, folded) else {
            continue;
        };
        let upper = base.upper_bound(rank_ctx, allow_dirs, targets_hidden);
        if let Some(worst) = top.worst() {
            if upper < worst.score || (upper == worst.score && name > worst.name()) {
                continue;
            }
        }
        let (head, tail) = ranking::bucket_slices(entries);
        for &ordinal in head.iter().chain(tail.iter()) {
            let Some(record) = records.get(ordinal as usize) else {
                continue;
            };
            if !passthrough && !filter.matches_record_in(index, record, Some(name)) {
                continue;
            }
            let (parent_depth, parent_hidden) = index.record_parent_meta(record, query_index);
            let final_score = ranking::score_record_with_meta(
                base,
                record.is_dir,
                parent_depth,
                parent_hidden,
                rank_ctx,
                targets_hidden,
                0,
            );
            top.offer(ordinal as usize, final_score, name);
        }
    }
    top.finish()
}

/// 按记录字段（体积、修改时间、创建时间）执行全索引 Top-K 筛选与排序：
/// 禁用 `BaseNameScore::upper_bound` 剪枝与重名桶截断，改用 `TopK<u64>` 堆顶阈值前置短路。
pub(crate) fn rank_unique_names_sorted<'a>(
    index: &'a CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    required_sig: NameSignature,
    sort: SearchSort,
    mut match_name: impl FnMut(&'a str, Option<&'a str>) -> bool,
) -> Vec<Candidate<'a, u64>> {
    let mut top = TopK::new(max_results);
    if max_results == 0 {
        return Vec::new();
    }
    let query_index = index.query_index();
    let passthrough = filter.is_passthrough();
    let records = index.records();
    for name_id in 0..query_index.slot_count() as u32 {
        let sig = query_index.signature_at(name_id);
        if sig == crate::string_pool::NameSignature::default() && !query_index.is_ready(name_id) {
            continue;
        }
        if !sig.contains(required_sig) {
            continue;
        }
        let entries = query_index.entries(name_id);
        if entries.is_empty() {
            continue;
        }
        let Some(name) = index.name_text(name_id) else {
            continue;
        };
        let folded = if name.is_ascii() {
            None
        } else {
            query_index.folded(name_id)
        };
        if !match_name(name, folded) {
            continue;
        }
        for &ordinal in entries {
            let ord_usize = ordinal as usize;
            let Some(record) = records.get(ord_usize) else {
                continue;
            };
            let key = sort_key_for_record(record, sort);
            if let Some(worst) = top.worst() {
                if key < worst.score || (key == worst.score && name > worst.name()) {
                    continue;
                }
            }
            if !passthrough && !filter.matches_record_in(index, record, Some(name)) {
                continue;
            }
            if let Some(view) = index.view(crate::compact_index::EntryId(ord_usize)) {
                top.offer_path(ord_usize, key, view);
            }
        }
    }
    top.finish()
}

