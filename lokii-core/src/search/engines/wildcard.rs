use glob_match::glob_match;

use super::super::filter::QueryToken;
use super::super::ranking::{BaseNameScore, MatchTier, RecordRankContext};
use super::super::text_match::first_char_folded_head;
use super::super::{AdvancedSearchResult, CompiledRecordFilter, SearchMode};
use crate::compact_index::CompactIndex;
use crate::indexer::IndexStore;
use crate::string_pool::NameSignature;

#[inline]
pub(crate) fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// 从通配符模式中提取所有不跨越 `*`/`?`/`[`/`]`/`{`/`}` 的字面量片段并生成签名超集掩码。
/// 进入提取前先执行 Unicode NFC 与繁简/大小写折叠，避免 NFD 字符先入签名造成假阴性剪枝。
pub(crate) fn required_signature_for_glob(pattern: &str) -> NameSignature {
    let folded = crate::cjk::fold_cow(pattern);
    if folded.starts_with('!') || folded.contains('[') || folded.contains('{') || folded.contains('\\') {
        return NameSignature::default();
    }
    let mut sig = NameSignature::default();
    for segment in folded.split(['*', '?']) {
        if !segment.is_empty() {
            sig = sig.union(NameSignature::from_substring_query(segment));
        }
    }
    sig
}

/// 评估已折叠/规范化的单个文件名是否满足多词通配符 AND 交集条件。
///
/// 规则：
/// - 单词元或全部词元均不含通配元字符时，沿用整体 `glob_match` 全名匹配；
/// - 多词元且至少一词含通配元字符（如 `report *2026*.pdf`）时，含通配符的词元执行 `glob_match`，
///   普通词元执行子串包含（AND 交集），避免空格被误作必含字面量。
#[allow(clippy::too_many_arguments)]
pub(crate) fn matches_wildcard_terms(
    name: &str,
    folded: Option<&str>,
    patterns: &[String],
    quoted: Option<&[bool]>,
    multi_and_mode: bool,
    simple_suffix: Option<&str>,
    case_sensitive: bool,
    ascii_buf: &mut Vec<u8>,
) -> bool {
    if !multi_and_mode {
        let pattern = match patterns.first() {
            Some(p) => p.as_str(),
            None => return false,
        };
        if case_sensitive {
            let name_norm = crate::cjk::normalize_and_simplify_cow(name);
            return if let Some(ext) = simple_suffix {
                let suffix_len = ext.len() + 1;
                let nb = name_norm.as_bytes();
                nb.len() >= suffix_len
                    && nb[nb.len() - suffix_len] == b'.'
                    && nb.ends_with(ext.as_bytes())
            } else {
                glob_match(pattern, &name_norm)
            };
        }
        if let Some(ext) = simple_suffix {
            let suffix_len = ext.len() + 1;
            return if let Some(f) = folded {
                let fb = f.as_bytes();
                fb.len() >= suffix_len
                    && fb[fb.len() - suffix_len] == b'.'
                    && fb.ends_with(ext.as_bytes())
            } else {
                let bytes = name.as_bytes();
                bytes.len() >= suffix_len
                    && bytes[bytes.len() - suffix_len] == b'.'
                    && bytes[bytes.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
            };
        }
        return if let Some(f) = folded {
            glob_match(pattern, f)
        } else if !name.bytes().any(|b| b.is_ascii_uppercase()) {
            glob_match(pattern, name)
        } else {
            ascii_buf.clear();
            ascii_buf.extend(name.bytes().map(|b| b.to_ascii_lowercase()));
            let lower_str = std::str::from_utf8(ascii_buf).unwrap_or(name);
            glob_match(pattern, lower_str)
        };
    }

    let target: std::borrow::Cow<'_, str> = if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(name)
    } else if let Some(f) = folded {
        std::borrow::Cow::Borrowed(f)
    } else if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(name)
    } else {
        ascii_buf.clear();
        ascii_buf.extend(name.bytes().map(|b| b.to_ascii_lowercase()));
        std::borrow::Cow::Borrowed(std::str::from_utf8(ascii_buf).unwrap_or(name))
    };
    let target_str = target.as_ref();
    patterns.iter().enumerate().all(|(idx, pat)| {
        let is_quoted = quoted.and_then(|q| q.get(idx).copied()).unwrap_or(false);
        if !is_quoted && has_glob_meta(pat) {
            glob_match(pat, target_str)
        } else {
            target_str.contains(pat.as_str())
        }
    })
}

/// 精准提取通配符查询命中的非通配字面片段，并投影为原文件名上的安全 UTF-8 高亮字节区间。
/// 若模式不含任何固定字面片段（如 `???` 或纯字符类），安全回退高亮全文件名。
pub(crate) fn find_wildcard_positions(
    orig_name: &str,
    patterns: &[String],
    quoted: Option<&[bool]>,
    case_sensitive: bool,
) -> Vec<(usize, usize)> {
    if orig_name.is_empty() || patterns.is_empty() {
        return Vec::new();
    }
    let norm_cow: std::borrow::Cow<'_, str> = if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(orig_name)
    } else {
        crate::cjk::fold_cow(orig_name)
    };
    let norm = norm_cow.as_ref();
    let mut spans = Vec::new();

    for (idx, pat) in patterns.iter().enumerate() {
        if pat.is_empty() {
            continue;
        }
        let is_quoted = quoted.and_then(|q| q.get(idx).copied()).unwrap_or(false);
        if is_quoted || !has_glob_meta(pat) {
            if let Some(pos) = norm.find(pat.as_str()) {
                if let Some(orig_span) =
                    super::super::map_norm_span_to_orig(orig_name, norm, pos, pos + pat.len())
                {
                    spans.push(orig_span);
                }
            }
            continue;
        }
        if pat.contains('[') || pat.contains('{') || pat.contains('\\') {
            continue;
        }

        let leading_wild = pat.starts_with(['*', '?']);
        let trailing_wild = pat.ends_with(['*', '?']);
        let segments: Vec<&str> = pat.split(['*', '?']).filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            continue;
        }

        let mut cursor = 0usize;
        let last_idx = segments.len() - 1;
        for (idx, &seg) in segments.iter().enumerate() {
            let found = if idx == 0 && !leading_wild && norm.starts_with(seg) {
                Some(0)
            } else if idx == last_idx && !trailing_wild && norm[cursor..].ends_with(seg) {
                Some(norm.len() - seg.len())
            } else {
                norm[cursor..].find(seg).map(|rel| cursor + rel)
            };
            if let Some(start) = found {
                let end = start + seg.len();
                if let Some(orig_span) = super::super::map_norm_span_to_orig(orig_name, norm, start, end)
                {
                    spans.push(orig_span);
                }
                cursor = end;
            }
        }
    }

    if spans.is_empty() {
        return vec![(0, orig_name.len())];
    }
    super::super::disjunction::merge_highlight_spans(spans, orig_name.len())
}

/// 通配符检索器，接入预编译位掩码记录过滤器与双层复合排序模型。
pub fn search(
    store: &IndexStore,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
) -> Vec<AdvancedSearchResult> {
    let read = store.read();
    search_index(&read, query, filter, max_results, false)
}

/// 接收统一快照读锁的通配符检索实现，杜绝锁重入与快照位掩码漂移。
pub fn search_index(
    read: &CompactIndex,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
) -> Vec<AdvancedSearchResult> {
    search_index_with_sort(
        read,
        query,
        filter,
        max_results,
        case_sensitive,
        crate::search::SearchSort::Relevance,
    )
}

pub(crate) fn search_index_with_sort(
    read: &CompactIndex,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    sort: crate::search::SearchSort,
) -> Vec<AdvancedSearchResult> {
    let raw_pattern = query.trim();
    if raw_pattern.is_empty() || max_results == 0 {
        return Vec::new();
    }
    let parts: Vec<&str> = raw_pattern.split_whitespace().collect();
    if parts.len() > 1 && parts.iter().any(|p| has_glob_meta(p)) {
        let tokens: Vec<QueryToken> = parts
            .into_iter()
            .map(|s| QueryToken {
                text: s.to_string(),
                quoted: false,
                negated: false,
                raw: s.to_string(),
                had_escaped_meta: false,
                was_sanitized_pasted_path: false,
            })
            .collect();
        search_index_tokens_with_sort(read, &tokens, filter, max_results, case_sensitive, sort)
    } else {
        let token = QueryToken {
            text: raw_pattern.to_string(),
            quoted: false,
            negated: false,
            raw: raw_pattern.to_string(),
            had_escaped_meta: false,
            was_sanitized_pasted_path: false,
        };
        search_index_tokens_with_sort(
            read,
            std::slice::from_ref(&token),
            filter,
            max_results,
            case_sensitive,
            sort,
        )
    }
}

/// 基于结构化正向词元的通配符检索实现：
/// - `"*"` 走修改时间倒序（或指定 `sort` 维度）全局 Top-K 并前置堆顶阈值短路；
/// - 非 `"*"` 接入 `rank_unique_names` 双层复合排序（路径深度、隐藏降权、目录与长度权重）并支持多词 AND 交集与字面片段高亮。
pub(crate) fn search_index_tokens_with_sort(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    sort: crate::search::SearchSort,
) -> Vec<AdvancedSearchResult> {
    search_index_tokens_with_sort_and_ctx(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        sort,
        RecordRankContext::default(),
    )
}

/// 允许注入 `RecordRankContext` 的纯文件名通配符检索入口（供完整路径模式统一隐藏项降权尺度）。
pub(crate) fn search_index_tokens_with_sort_and_ctx(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    sort: crate::search::SearchSort,
    rank_ctx: RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    if positive_tokens.is_empty() || max_results == 0 {
        return Vec::new();
    }

    let active_tokens: Vec<&QueryToken> = positive_tokens
        .iter()
        .filter(|t| !t.negated && !t.text.trim().is_empty())
        .collect();
    if active_tokens.is_empty() {
        return Vec::new();
    }

    // 单个未加引号 "*"：全局遍历所有记录并按目标维度（默认修改时间倒序）保留 Top-K，大于阈值时并行分块 + AtomicU64 下界剪枝
    if active_tokens.len() == 1 && !active_tokens[0].quoted && active_tokens[0].text.trim() == "*" {
        return search_wildcard_star_all(read, filter, max_results, sort);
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

    let req = patterns
        .iter()
        .enumerate()
        .fold(NameSignature::default(), |sig, (idx, pat)| {
            let is_quoted = quoted_flags.get(idx).copied().unwrap_or(false);
            sig.union(if multi_and_mode && (is_quoted || !has_glob_meta(pat)) {
                NameSignature::from_substring_query(pat)
            } else {
                required_signature_for_glob(pat)
            })
        });

    // 针对单一纯 `*.ext` 模式（无其他通配符），跳过 `glob_match` 自动机直接做后缀比对（兼容 *.tar.gz 与非 ASCII）
    let simple_suffix = if !multi_and_mode {
        patterns[0]
            .strip_prefix("*.")
            .filter(|rest| !rest.is_empty() && !rest.contains(['*', '?', '[', ']', '{', '}', '\\']))
    } else {
        None
    };

    let targets_hidden = active_tokens.iter().any(|t| t.text.trim().starts_with('.'));
    let ranked = read.ranked_handle();

    // 选择最窄安全候选切片：
    // Case A: 纯 *.ext（末尾非 '.'）直达 ext_names；
    // Case B: 锚定首字符字面通配模式直达最小 head_bucket（case_sensitive 时补扫特例表）；
    // Case C: 回退全量 ranked_names。
    let (target_ids, head_for_anomalies, is_full_ranked): (
        crate::compact_index::OrderedNameIds<'_>,
        Option<u8>,
        bool,
    ) = if let Some(ext) = simple_suffix.filter(|e| !e.ends_with('.')) {
        let lookup_ext = ext.rsplit_once('.').map_or(ext, |(_, tail)| tail);
        let ext_hash = if case_sensitive {
            crate::string_pool::hash_str_64(&crate::cjk::fold_cow(lookup_ext))
        } else {
            crate::string_pool::hash_str_64(lookup_ext)
        };
        (
            crate::compact_index::OrderedNameIds::Slice(ranked.ext_bucket(ext_hash)),
            None,
            false,
        )
    } else {
        let mut best_head: Option<(u8, usize)> = None;
        for (idx, pat) in patterns.iter().enumerate() {
            let is_quoted = quoted_flags.get(idx).copied().unwrap_or(false);
            if multi_and_mode && (is_quoted || !has_glob_meta(pat)) {
                continue;
            }
            let Some(first_ch) = pat.chars().next() else {
                continue;
            };
            if matches!(first_ch, '*' | '?' | '[' | ']' | '{' | '}' | '\\' | '!') {
                continue;
            }
            let head_opt = if case_sensitive {
                first_char_folded_head(pat)
            } else {
                pat.as_bytes().first().copied()
            };
            if let Some(h) = head_opt {
                let len = ranked.head_bucket(h).len();
                if best_head.is_none_or(|(_, best_len)| len < best_len) {
                    best_head = Some((h, len));
                }
            }
        }
        if let Some((h, _)) = best_head {
            (
                crate::compact_index::OrderedNameIds::Slice(ranked.head_bucket(h)),
                Some(h),
                false,
            )
        } else {
            (ranked.ordered_all(), None, true)
        }
    };

    let needs_anomalies = case_sensitive
        && head_for_anomalies.is_some()
        && !ranked.case_sensitive_head_anomalies().is_empty();

    if sort != crate::search::SearchSort::Relevance {
        return scan_wildcard_custom_sort(
            read,
            filter,
            max_results,
            req,
            sort,
            &patterns,
            &quoted_flags,
            multi_and_mode,
            simple_suffix,
            case_sensitive,
            target_ids,
            head_for_anomalies,
            is_full_ranked,
            needs_anomalies,
        );
    }

    scan_wildcard_relevance(
        read,
        filter,
        max_results,
        req,
        &rank_ctx,
        targets_hidden,
        &patterns,
        &quoted_flags,
        multi_and_mode,
        simple_suffix,
        case_sensitive,
        target_ids,
        head_for_anomalies,
        is_full_ranked,
        needs_anomalies,
    )
}

fn search_wildcard_star_all(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    sort: crate::search::SearchSort,
) -> Vec<AdvancedSearchResult> {
    let effective_star_sort = if sort == crate::search::SearchSort::Relevance {
        crate::search::SearchSort::ModifiedDesc
    } else {
        sort
    };
    let passthrough = filter.is_passthrough();
    let store = read.record_store();
    let total_records = store.len();
    let finish_sorted = |top: super::super::top_k::TopK<'_, u64>| -> Vec<AdvancedSearchResult> {
        top.finish()
            .into_iter()
            .map(|candidate| {
                let view = read
                    .view(crate::compact_index::EntryId(candidate.ordinal))
                    .unwrap();
                AdvancedSearchResult {
                    entry: view.materialize(),
                    score: 1.0,
                    match_positions: Vec::new(),
                    parent_match_positions: Vec::new(),
                    search_mode: SearchMode::Wildcard,
                }
            })
            .collect()
    };
    if total_records >= super::super::pool::PAR_RECORDS_MIN {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

        let global_floor = AtomicU64::new(0);
        let chunk_size = super::super::pool::PAR_RECORDS_CHUNK;
        let num_chunks = total_records.div_ceil(chunk_size);
        let chunk_tops: Vec<super::super::top_k::TopK<'_, u64>> = super::super::pool::search_pool().install(|| {
            (0..num_chunks)
                .into_par_iter()
                .map(|chunk_idx| {
                    let mut local = super::super::top_k::TopK::new(max_results);
                    let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                    let base_ord = chunk_idx * chunk_size;
                    let end_ord = (base_ord + chunk_size).min(total_records);
                    for ordinal in base_ord..end_ord {
                        if store.is_tombstone(ordinal) {
                            continue;
                        }
                        let key = super::super::sort_key_for_store(store, ordinal, effective_star_sort);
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
                        if !passthrough && !filter.matches_hot_in(read, store, ordinal, hot, None) {
                            continue;
                        }
                        if let Some(view) = read.view(crate::compact_index::EntryId(ordinal)) {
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
        let mut top = super::super::top_k::TopK::new(max_results);
        for chunk_top in chunk_tops {
            top.merge(chunk_top);
        }
        finish_sorted(top)
    } else {
        let mut top = super::super::top_k::TopK::new(max_results);
        for ordinal in 0..total_records {
            if store.is_tombstone(ordinal) {
                continue;
            }
            let key = super::super::sort_key_for_store(store, ordinal, effective_star_sort);
            if let Some(worst) = top.worst() {
                if key < worst.score {
                    continue;
                }
            }
            let Some(hot) = store.get_hot(ordinal) else {
                continue;
            };
            if !passthrough && !filter.matches_hot_in(read, store, ordinal, hot, None) {
                continue;
            }
            if let Some(view) = read.view(crate::compact_index::EntryId(ordinal)) {
                top.offer_path(ordinal, key, view);
            }
        }
        finish_sorted(top)
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_wildcard_custom_sort(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    req: NameSignature,
    sort: crate::search::SearchSort,
    patterns: &[String],
    quoted_flags: &[bool],
    multi_and_mode: bool,
    simple_suffix: Option<&str>,
    case_sensitive: bool,
    target_ids: crate::compact_index::OrderedNameIds<'_>,
    head_for_anomalies: Option<u8>,
    is_full_ranked: bool,
    needs_anomalies: bool,
) -> Vec<AdvancedSearchResult> {
    let ranked = read.ranked_handle();
    let store = read.record_store();
    let passthrough = filter.is_passthrough();
    let mut candidates = if is_full_ranked {
        super::super::rank_unique_names_sorted(read, filter, max_results, req, sort, |name, folded| {
            super::super::pool::with_ascii_buf(|ascii_buf| {
                matches_wildcard_terms(
                    name,
                    folded,
                    patterns,
                    Some(quoted_flags),
                    multi_and_mode,
                    simple_suffix,
                    case_sensitive,
                    ascii_buf,
                )
            })
        })
    } else {
        let mut top_init = super::super::top_k::TopK::new(max_results);
        super::super::eval_overlay_sorted(
            read,
            &mut top_init,
            req,
            sort,
            |name, folded| {
                super::super::pool::with_ascii_buf(|ascii_buf| {
                    matches_wildcard_terms(
                        name,
                        folded,
                        patterns,
                        Some(quoted_flags),
                        multi_and_mode,
                        simple_suffix,
                        case_sensitive,
                        ascii_buf,
                    )
                })
            },
            |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
        );
        super::super::rank_ordered_slice_sorted(
            read,
            &ranked,
            target_ids,
            Some(top_init),
            max_results,
            req,
            sort,
            |name, folded| {
                super::super::pool::with_ascii_buf(|ascii_buf| {
                    matches_wildcard_terms(
                        name,
                        folded,
                        patterns,
                        Some(quoted_flags),
                        multi_and_mode,
                        simple_suffix,
                        case_sensitive,
                        ascii_buf,
                    )
                })
            },
            |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
        )
    };
    if needs_anomalies {
        let h = head_for_anomalies.unwrap();
        let extra = super::super::rank_ordered_slice_sorted(
            read,
            &ranked,
            crate::compact_index::OrderedNameIds::Slice(ranked.case_sensitive_head_anomalies()),
            None,
            max_results,
            req,
            sort,
            |name, folded| {
                super::super::pool::with_ascii_buf(|ascii_buf| {
                    matches_wildcard_terms(
                        name,
                        folded,
                        patterns,
                        Some(quoted_flags),
                        multi_and_mode,
                        simple_suffix,
                        case_sensitive,
                        ascii_buf,
                    )
                })
            },
            |ord, hot, name| {
                if ranked.name_meta(hot.name).folded_head == h {
                    return false;
                }
                passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name))
            },
        );
        let mut merged = super::super::top_k::TopK::new(max_results);
        for cand in candidates.into_iter().chain(extra) {
            if let Some(view) = read.view(crate::compact_index::EntryId(cand.ordinal)) {
                merged.offer_path(cand.ordinal, cand.score, view);
            }
        }
        candidates = merged.finish();
    }
    candidates
        .into_iter()
        .map(|candidate| {
            let view = read
                .view(crate::compact_index::EntryId(candidate.ordinal))
                .unwrap();
            let match_positions =
                find_wildcard_positions(view.name, patterns, Some(quoted_flags), case_sensitive);
            AdvancedSearchResult {
                entry: view.materialize(),
                score: 1.0,
                match_positions,
                parent_match_positions: Vec::new(),
                search_mode: SearchMode::Wildcard,
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn scan_wildcard_relevance(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    req: NameSignature,
    rank_ctx: &RecordRankContext,
    targets_hidden: bool,
    patterns: &[String],
    quoted_flags: &[bool],
    multi_and_mode: bool,
    simple_suffix: Option<&str>,
    case_sensitive: bool,
    target_ids: crate::compact_index::OrderedNameIds<'_>,
    head_for_anomalies: Option<u8>,
    is_full_ranked: bool,
    needs_anomalies: bool,
) -> Vec<AdvancedSearchResult> {
    let ranked = read.ranked_handle();
    let store = read.record_store();
    let passthrough = filter.is_passthrough();
    let allow_dirs = filter.allow_dirs();
    let dyn_bonus = rank_ctx.max_dynamic_bonus();
    let upper_fn = |meta: crate::compact_index::NameStaticMeta| {
        let (hidden_demoted, adj) = if targets_hidden {
            (false, meta.static_targets_hidden_adj())
        } else {
            meta.static_exact_key()
        };
        super::super::ranking::RankScore::assemble_with_ctx(
            MatchTier::Prefix,
            0,
            adj + dyn_bonus,
            hidden_demoted,
            rank_ctx,
        )
    };
    let mut init_top = super::super::top_k::TopK::new(max_results);
    super::super::eval_overlay_relevance(
        read,
        &mut init_top,
        req,
        allow_dirs,
        targets_hidden,
        rank_ctx,
        |_name_id, name, folded| {
            let matched = super::super::pool::with_ascii_buf(|ascii_buf| {
                matches_wildcard_terms(
                    name,
                    folded,
                    patterns,
                    Some(quoted_flags),
                    multi_and_mode,
                    simple_suffix,
                    case_sensitive,
                    ascii_buf,
                )
            });
            matched.then(|| BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0))
        },
        |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
    );
    let mut top = if is_full_ranked {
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
            upper_fn,
            |_name_id, name, folded| {
                let matched = super::super::pool::with_ascii_buf(|ascii_buf| {
                    matches_wildcard_terms(
                        name,
                        folded,
                        patterns,
                        Some(quoted_flags),
                        multi_and_mode,
                        simple_suffix,
                        case_sensitive,
                        ascii_buf,
                    )
                });
                matched.then(|| BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0))
            },
            |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
        )
    } else {
        super::super::rank_ordered_slice_relevance(
            read,
            &ranked,
            target_ids,
            Some(init_top),
            max_results,
            req,
            allow_dirs,
            targets_hidden,
            !targets_hidden,
            rank_ctx,
            upper_fn,
            |_name_id, name, folded| {
                let matched = super::super::pool::with_ascii_buf(|ascii_buf| {
                    matches_wildcard_terms(
                        name,
                        folded,
                        patterns,
                        Some(quoted_flags),
                        multi_and_mode,
                        simple_suffix,
                        case_sensitive,
                        ascii_buf,
                    )
                });
                matched.then(|| BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0))
            },
            |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
        )
    };
    if needs_anomalies {
        let h = head_for_anomalies.unwrap();
        top = super::super::rank_ordered_slice_relevance(
            read,
            &ranked,
            crate::compact_index::OrderedNameIds::Slice(ranked.case_sensitive_head_anomalies()),
            Some(top),
            max_results,
            req,
            allow_dirs,
            targets_hidden,
            !targets_hidden,
            rank_ctx,
            upper_fn,
            |name_id, name, folded| {
                if ranked.name_meta(name_id).folded_head == h {
                    return None;
                }
                let matched = super::super::pool::with_ascii_buf(|ascii_buf| {
                    matches_wildcard_terms(
                        name,
                        folded,
                        patterns,
                        Some(quoted_flags),
                        multi_and_mode,
                        simple_suffix,
                        case_sensitive,
                        ascii_buf,
                    )
                });
                matched.then(|| BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0))
            },
            |ord, hot, name| passthrough || filter.matches_hot_in(read, store, ord, hot, Some(name)),
        );
    }
    top.finish()
        .into_iter()
        .map(|candidate| {
            let view = read
                .view(crate::compact_index::EntryId(candidate.ordinal))
                .unwrap();
            let match_positions =
                find_wildcard_positions(view.name, patterns, Some(quoted_flags), case_sensitive);
            AdvancedSearchResult {
                entry: view.materialize(),
                score: candidate.score.to_f64(),
                match_positions,
                parent_match_positions: Vec::new(),
                search_mode: SearchMode::Wildcard,
            }
        })
        .collect()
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
            make_entry("report.pdf", "/report.pdf"),
            make_entry("report.txt", "/report.txt"),
            make_entry("test_01.rs", "/test_01.rs"),
            make_entry("test_1.rs", "/test_1.rs"),
            make_entry("my_main.rs", "/my_main.rs"),
            make_entry("main.rs", "/main.rs"),
        ]);
        store
    }

    #[test]
    fn test_star_pdf_matches_pdf_not_txt() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "*.pdf", &filter, 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "report.pdf");
    }

    #[test]
    fn test_question_mark_two_chars() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "test_??.rs", &filter, 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "test_01.rs");
    }

    #[test]
    fn test_case_insensitive() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "*.PDF", &filter, 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "report.pdf");
    }

    #[test]
    fn test_star_main_star() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "*main*", &filter, 500);
        assert_eq!(results.len(), 2);
        // Alphabetical: main.rs, my_main.rs
        assert_eq!(results[0].entry.name, "main.rs");
        assert_eq!(results[1].entry.name, "my_main.rs");
    }

    #[test]
    fn test_match_positions_literal_segments() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "*.pdf", &filter, 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].match_positions, vec![(6, "report.pdf".len())]);

        let qmark = search(&store, "test_??.rs", &filter, 500);
        assert_eq!(qmark.len(), 1);
        assert_eq!(qmark[0].match_positions, vec![(0, 5), (7, 10)]);
    }

    #[test]
    fn test_results_sorted_alphabetically() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("c_file.rs", "/c_file.rs"),
            make_entry("a_file.rs", "/a_file.rs"),
            make_entry("b_file.rs", "/b_file.rs"),
        ]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "*.rs", &filter, 500);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].entry.name, "a_file.rs");
        assert_eq!(results[1].entry.name, "b_file.rs");
        assert_eq!(results[2].entry.name, "c_file.rs");
    }

    #[test]
    fn test_empty_query_returns_empty() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "", &filter, 500);
        assert!(results.is_empty());
    }

    #[test]
    fn test_whitespace_query_returns_empty() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "   ", &filter, 500);
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_mode_is_wildcard() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "*.rs", &filter, 500);
        assert!(!results.is_empty());
        for r in &results {
            assert_eq!(r.search_mode, SearchMode::Wildcard);
        }
    }

    #[test]
    fn test_max_results_truncation() {
        let store = test_store();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "*.rs", &filter, 2);
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_wildcard_with_compiled_filter() {
        let store = test_store();
        let read = store.read();
        let query_filter = crate::search::QueryFilter {
            file_type: crate::search::FileType::Code,
            custom_ext: None,
            ..Default::default()
        };
        let filter = CompiledRecordFilter::compile(&read, &query_filter);
        drop(read);

        // "report.*" 匹配 report.pdf 和 report.txt，但在 Code 过滤下应全被排除
        let results = search(&store, "report.*", &filter, 500);
        assert!(results.is_empty());

        // "*test*" 在 Code 过滤下命中 test_01.rs 与 test_1.rs
        let results_code = search(&store, "*test*", &filter, 500);
        assert_eq!(results_code.len(), 2);
    }

    #[test]
    fn test_wildcard_star_early_pruning_preserves_exact_top_k_ties() {
        let mut entries = Vec::new();
        for i in 0..100u64 {
            entries.push(FileEntry {
                name: format!("old_{i:03}.txt"),
                path: format!("/old/old_{i:03}.txt"),
                is_dir: false,
                size: 100,
                modified: 1_000 + i,
                created_at: 0,
                extension: "txt".to_string(),
            });
        }
        // 两条相同最新时间戳，核验阈值短路不误杀平分字典序胜者
        entries.push(FileEntry {
            name: "z_latest.txt".to_string(),
            path: "/z_latest.txt".to_string(),
            is_dir: false,
            size: 100,
            modified: 9_999,
            created_at: 0,
            extension: "txt".to_string(),
        });
        entries.push(FileEntry {
            name: "a_latest.txt".to_string(),
            path: "/a_latest.txt".to_string(),
            is_dir: false,
            size: 100,
            modified: 9_999,
            created_at: 0,
            extension: "txt".to_string(),
        });
        entries.push(FileEntry {
            name: "mid_recent.txt".to_string(),
            path: "/mid_recent.txt".to_string(),
            is_dir: false,
            size: 100,
            modified: 5_000,
            created_at: 0,
            extension: "txt".to_string(),
        });

        let store = IndexStore::new();
        store.replace(entries);
        let filter = CompiledRecordFilter::default();

        let top2 = search(&store, "*", &filter, 2);
        let top2_names: Vec<_> = top2.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(top2_names, vec!["a_latest.txt", "z_latest.txt"]);

        let top3 = search(&store, "*", &filter, 3);
        let top3_names: Vec<_> = top3.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(top3_names, vec!["a_latest.txt", "z_latest.txt", "mid_recent.txt"]);
    }

    #[test]
    fn test_multi_token_wildcard_and_literal_highlights() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("my_report_2026_final.pdf", "/docs/my_report_2026_final.pdf"),
            make_entry("report_2025_final.pdf", "/docs/report_2025_final.pdf"),
            make_entry("summary_2026.pdf", "/docs/summary_2026.pdf"),
        ]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "report *2026*.pdf", &filter, 10);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "my_report_2026_final.pdf");
        // 高亮精准落于 "report"(3..9), "2026"(10..14), ".pdf"(20..24)
        assert_eq!(results[0].match_positions, vec![(3, 9), (10, 14), (20, 24)]);
    }

    #[test]
    fn test_wildcard_ext_bucket_head_bucket_and_unicode_edge_cases() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("lib.rs", "/a/lib.rs"),
            make_entry("UPPER.RS", "/a/UPPER.RS"),
            make_entry("archive.tar.gz", "/a/archive.tar.gz"),
            make_entry("not_tar.gz", "/a/not_tar.gz"),
            make_entry("说明.文档", "/a/说明.文档"),
            make_entry("sample.foo.", "/a/sample.foo."),
            make_entry("foobar_test.rs", "/a/foobar_test.rs"),
            make_entry("test.txt", "/a/test.txt"),
            make_entry("J\u{030C}est.txt", "/a/J\u{030C}est.txt"),
        ]);
        store.warm_query_index();
        let read = store.read();
        let filter = CompiledRecordFilter::default();

        let rs: Vec<_> = search_index(&read, "*.rs", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(rs, vec!["lib.rs", "UPPER.RS", "foobar_test.rs"]);

        let tar: Vec<_> = search_index(&read, "*.tar.gz", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(tar, vec!["archive.tar.gz"]);

        let doc: Vec<_> = search_index(&read, "*.文档", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(doc, vec!["说明.文档"]);

        let dot: Vec<_> = search_index(&read, "*.foo.", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(dot, vec!["sample.foo."]);

        let foo: Vec<_> = search_index(&read, "foo*", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(foo, vec!["foobar_test.rs"]);

        let multi: Vec<_> = search_index(&read, "foo* *bar*", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(multi, vec!["foobar_test.rs"]);

        let brackets_cs: Vec<_> = search_index(&read, "[a-z]*.rs", &filter, 10, true)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(brackets_cs, vec!["lib.rs", "foobar_test.rs"]);

        let brackets_ci: Vec<_> = search_index(&read, "[a-z]*.rs", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(brackets_ci, vec!["lib.rs", "UPPER.RS", "foobar_test.rs"]);

        let qm: Vec<_> = search_index(&read, "?est.txt", &filter, 10, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(qm, vec!["test.txt"]);

        let j_cs: Vec<_> = search_index(&read, "J*", &filter, 10, true)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(j_cs, vec!["J\u{030C}est.txt"]);
    }
}
