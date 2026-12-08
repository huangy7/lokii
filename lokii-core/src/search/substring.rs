use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::compact_index::{CompactIndex, NameStaticMeta};
use crate::indexer::IndexStore;
use crate::string_pool::NameSignature;

use super::disjunction::{extension_matches, extension_signature};
use super::filter::QueryToken;
use super::path_query::PathCandidate;
use super::ranking::{
    keywords_target_hidden, score_name_rank, score_record_with_meta, BaseNameScore, MatchTier,
    RankScore, RecordRankContext,
};
use super::{
    find_positions, is_dotfile_query, map_norm_span_to_orig, merge_highlight_spans,
    resolve_case_sensitive_tokens, AdvancedSearchResult, CaseSensitivity, CompiledRecordFilter,
    DisjunctionQuery, SearchMode,
};

#[inline]
fn first_char_folded_head(s: &str) -> Option<u8> {
    let first_ch = s.chars().next()?;
    if first_ch.is_ascii() {
        return Some((first_ch as u8).to_ascii_lowercase());
    }
    let mut ch_buf = [0u8; 4];
    let first_str = first_ch.encode_utf8(&mut ch_buf);
    crate::cjk::fold_cow(first_str).as_bytes().first().copied()
}

/// 自定义属性排序下的纯子串布尔判定（免除完整边界与词干打分流水线开销）。
#[inline]
fn matches_substring_keywords(
    orig_name: &str,
    folded_opt: Option<&str>,
    keywords: &[String],
    raw_keywords: &[String],
    all_ascii: bool,
    case_sensitive: bool,
    explicit_lock: bool,
) -> bool {
    if !case_sensitive && orig_name.is_ascii() {
        if !all_ascii {
            return false;
        }
        return keywords.iter().all(|kw| {
            crate::string_pool::ascii_contains_ignore_case(orig_name.as_bytes(), kw.as_bytes())
        });
    }
    if orig_name.is_ascii() && !all_ascii {
        return false;
    }
    let haystack: Cow<'_, str> = if case_sensitive {
        if orig_name.is_ascii() {
            Cow::Borrowed(orig_name)
        } else {
            crate::cjk::normalize_and_simplify_cow(orig_name)
        }
    } else if let Some(folded) = folded_opt {
        Cow::Borrowed(folded)
    } else {
        Cow::Borrowed(orig_name)
    };
    if keywords.iter().all(|kw| haystack.contains(kw.as_str())) {
        return true;
    }
    score_name_rank(
        orig_name,
        folded_opt,
        keywords,
        raw_keywords,
        all_ascii,
        case_sensitive,
        explicit_lock,
    )
    .is_some()
}

/// 子串检索器，接入预编译位掩码记录过滤器以达成零堆分配预筛选。
/// 保持原有语义：扩展名过滤、多关键词 AND 匹配、Exact > Prefix > Substring 排序。
pub fn search(
    store: &IndexStore,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
) -> Vec<AdvancedSearchResult> {
    let read = store.read();
    search_index(&read, query, filter, max_results, false, false)
}

/// 扩展名池槽位匹配器：纯 ASCII 退化为单一整数 ID 等值比较；非 ASCII 使用位图覆盖多规范化变体槽位。
pub(crate) enum ExtMatcher {
    ExactId(u32),
    Mask(Vec<bool>),
}

impl ExtMatcher {
    pub(crate) fn compile(read: &CompactIndex, extension: &str) -> Option<Self> {
        if extension.is_ascii() {
            read.extension_id(extension).map(Self::ExactId)
        } else {
            let mask = read.evaluate_extensions(|slot| {
                super::filter::ext_matches_folded(slot, extension)
            });
            mask.iter().any(|&m| m).then_some(Self::Mask(mask))
        }
    }

    #[inline]
    pub(crate) fn matches(&self, ext_id: u32) -> bool {
        match self {
            Self::ExactId(id) => ext_id == *id,
            Self::Mask(mask) => mask.get(ext_id as usize).copied().unwrap_or(false),
        }
    }
}

/// 接收统一快照读锁的子串检索实现，将空白分隔词元转为未加引号词元后委托 `search_index_tokens`。
pub fn search_index(
    read: &CompactIndex,
    query: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    explicit_lock: bool,
) -> Vec<AdvancedSearchResult> {
    let tokens: Vec<QueryToken> = query
        .split_whitespace()
        .map(|s| QueryToken {
            text: s.to_string(),
            quoted: false,
            negated: false,
            raw: s.to_string(),
            had_escaped_meta: false,
            was_sanitized_pasted_path: false,
        })
        .collect();
    search_index_tokens(
        read,
        &tokens,
        filter,
        max_results,
        case_sensitive,
        explicit_lock,
    )
}

/// 基于结构化正向词元的子串检索核心实现：保留带引号短语完整性（不拆词且不误触发 `.ext` 扩展名快路径）。
pub fn search_index_tokens(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    explicit_lock: bool,
) -> Vec<AdvancedSearchResult> {
    search_index_tokens_with_ordinals(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        explicit_lock,
        None,
        super::SearchSort::Relevance,
    )
    .0
}

pub(crate) fn single_inferred_extension(tokens: &[QueryToken]) -> Option<String> {
    let [token] = tokens else { return None };
    let single = token.text.trim();
    (!token.quoted && single.starts_with('.') && !single.contains(' ') && !is_dotfile_query(single))
        .then(|| crate::cjk::fold_str(&single[1..]))
}

/// 在纯文件名子串检索未填满 `max_results` 时，按相邻切分追加 `parent_term + filename_term` 混合召回。
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_index_tokens_with_hybrid_and_sort(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    case_sensitivity: CaseSensitivity,
    explicit_lock: bool,
    inferred_extension_exists: Option<bool>,
    sort: super::SearchSort,
) -> Vec<AdvancedSearchResult> {
    let (mut results, matched_ordinals) = search_index_tokens_with_ordinals(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        explicit_lock,
        inferred_extension_exists,
        sort,
    );
    if sort == super::SearchSort::Relevance {
        let remaining = max_results.saturating_sub(results.len());
        if remaining == 0 || positive_tokens.len() < 2 {
            return results;
        }

        append_hybrid_parent_name_hits(
            read,
            positive_tokens,
            filter,
            remaining,
            case_sensitivity,
            &matched_ordinals,
            sort,
            &mut results,
        );
        return results;
    }

    if positive_tokens.len() >= 2 && max_results > 0 {
        append_hybrid_parent_name_hits(
            read,
            positive_tokens,
            filter,
            max_results,
            case_sensitivity,
            &matched_ordinals,
            sort,
            &mut results,
        );
        results.sort_by(|a, b| super::cmp_advanced_by_sort(a, b, sort));
        results.truncate(max_results);
    }
    results
}

#[allow(clippy::too_many_arguments)]
fn search_index_tokens_with_ordinals(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    explicit_lock: bool,
    inferred_extension_exists: Option<bool>,
    sort: super::SearchSort,
) -> (Vec<AdvancedSearchResult>, Vec<usize>) {
    if max_results == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut extension = if inferred_extension_exists == Some(false) {
        None
    } else {
        single_inferred_extension(positive_tokens)
    };

    // 扩展名回退机制（Fallback Guard）：
    // 若查询形式形似单扩展名（以单点开头），但在当前索引库中查无该扩展名记录
    // （例如用户正在键入的隐藏点文件前缀 .giti、.myse 等），
    // 绝不可直接返回空列表，而应将 extension 撤销为 None，
    // 顺畅回退至常规子串匹配流程，避免静默漏搜。
    let compiled_ext = extension
        .as_deref()
        .and_then(|ext| ExtMatcher::compile(read, ext));
    if extension.is_some() && compiled_ext.is_none() {
        if inferred_extension_exists == Some(true) {
            return (Vec::new(), Vec::new());
        }
        extension = None;
    }
    let keywords: Vec<String> = positive_tokens
        .iter()
        .filter(|t| !t.text.is_empty())
        .map(|t| {
            if case_sensitive {
                crate::cjk::normalize_and_simplify_cow(&t.text).into_owned()
            } else {
                crate::cjk::fold_str(&t.text)
            }
        })
        .collect();
    let raw_keywords: Vec<String> = positive_tokens
        .iter()
        .filter(|t| !t.text.is_empty())
        .map(|t| crate::cjk::normalize_nfc_cow(&t.text).into_owned())
        .collect();
    let rank_ctx = RecordRankContext::default();
    let targets_hidden = keywords_target_hidden(extension.is_some(), &keywords);

    let matches: Vec<(usize, f64)> = match (&extension, compiled_ext.as_ref()) {
        (Some(extension), Some(ext_matcher)) => {
            let req = extension_signature(extension);
            let ext_ascii = extension.is_ascii();
            let ranked = read.ranked_handle();
            let target_ids = if extension.is_empty() {
                crate::compact_index::OrderedNameIds::Slice(ranked.empty_ext_names())
            } else if !extension.contains('.') {
                crate::compact_index::OrderedNameIds::Slice(
                    ranked.ext_bucket(crate::string_pool::hash_str_64(extension)),
                )
            } else {
                ranked.ordered_all()
            };
            let passthrough = filter.is_passthrough();
            if sort != super::SearchSort::Relevance {
                let mut top = super::top_k::TopK::new(max_results);
                super::eval_overlay_sorted(
                    read,
                    &mut top,
                    req,
                    sort,
                    |name, folded| extension_matches(name, folded, extension, ext_ascii),
                    |ordinal, hot, name| {
                        ext_matcher.matches(hot.extension)
                            && (passthrough
                                || filter.matches_hot_in(
                                    read,
                                    read.record_store(),
                                    ordinal,
                                    hot,
                                    Some(name),
                                ))
                    },
                );
                super::rank_ordered_slice_sorted(
                    read,
                    &ranked,
                    target_ids,
                    Some(top),
                    max_results,
                    req,
                    sort,
                    |name, folded| extension_matches(name, folded, extension, ext_ascii),
                    |ordinal, hot, name| {
                        ext_matcher.matches(hot.extension)
                            && (passthrough
                                || filter.matches_hot_in(
                                    read,
                                    read.record_store(),
                                    ordinal,
                                    hot,
                                    Some(name),
                                ))
                    },
                )
                .into_iter()
                .map(|c| (c.ordinal, 1.0))
                .collect()
            } else {
                let dyn_bonus = rank_ctx.max_dynamic_bonus();
                let mut top = super::top_k::TopK::new(max_results);
                super::eval_overlay_relevance(
                    read,
                    &mut top,
                    req,
                    filter.allow_dirs(),
                    false,
                    &rank_ctx,
                    |_name_id, name, folded| {
                        extension_matches(name, folded, extension, ext_ascii)
                            .then(|| BaseNameScore::for_exact_fast_path(name))
                    },
                    |ordinal, hot, name| {
                        ext_matcher.matches(hot.extension)
                            && (passthrough
                                || filter.matches_hot_in(
                                    read,
                                    read.record_store(),
                                    ordinal,
                                    hot,
                                    Some(name),
                                ))
                    },
                );
                super::rank_ordered_slice_relevance(
                    read,
                    &ranked,
                    target_ids,
                    Some(top),
                    max_results,
                    req,
                    filter.allow_dirs(),
                    false,
                    true,
                    &rank_ctx,
                    |meta| {
                        let (hidden_demoted, adj) = meta.static_exact_key();
                        RankScore::assemble(MatchTier::FullExact, 0, adj + dyn_bonus, hidden_demoted)
                    },
                    |_name_id, name, folded| {
                        extension_matches(name, folded, extension, ext_ascii)
                            .then(|| BaseNameScore::for_exact_fast_path(name))
                    },
                    |ordinal, hot, name| {
                        ext_matcher.matches(hot.extension)
                            && (passthrough
                                || filter.matches_hot_in(
                                    read,
                                    read.record_store(),
                                    ordinal,
                                    hot,
                                    Some(name),
                                ))
                    },
                )
                .finish()
                .into_iter()
                .map(|c| (c.ordinal, c.score.to_f64()))
                .collect()
            }
        }
        _ => {
            if keywords.is_empty() {
                // 纯否定过滤词（如 `!test` / `!.pdf`）在无正向筛选条件与无 `type:all` 时不返回全量文件
                if !filter.has_positive_filter() && !filter.has_explicit_type_all() {
                    Vec::new()
                } else if sort != super::SearchSort::Relevance {
                    let passthrough = filter.is_passthrough();
                    let store = read.record_store();
                    let total_records = store.len();
                    if total_records >= super::pool::PAR_RECORDS_MIN {
                        use rayon::prelude::*;
                        use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

                        let global_floor = AtomicU64::new(0);
                        let chunk_size = super::pool::PAR_RECORDS_CHUNK;
                        let num_chunks = total_records.div_ceil(chunk_size);
                        let chunk_tops: Vec<super::top_k::TopK<'_, u64>> =
                            super::pool::search_pool().install(|| {
                                (0..num_chunks)
                                    .into_par_iter()
                                    .map(|chunk_idx| {
                                        let mut local: super::top_k::TopK<'_, u64> =
                                            super::top_k::TopK::new(max_results);
                                        let mut floor_cache =
                                            global_floor.load(AtomicOrdering::Relaxed);
                                        let start_ord = chunk_idx * chunk_size;
                                        let end_ord = (start_ord + chunk_size).min(total_records);
                                        for ordinal in start_ord..end_ord {
                                            let Some(hot) = store.get_hot(ordinal) else {
                                                continue;
                                            };
                                            let key = super::sort_key_for_store(store, ordinal, sort);
                                            if key < floor_cache {
                                                continue;
                                            }
                                            if let Some(worst) = local.worst() {
                                                if key < worst.score {
                                                    continue;
                                                }
                                            }
                                            if !passthrough
                                                && !filter.matches_hot_in(
                                                    read,
                                                    store,
                                                    ordinal,
                                                    hot,
                                                    None,
                                                )
                                            {
                                                continue;
                                            }
                                            if let Some(view) =
                                                read.view(crate::compact_index::EntryId(ordinal))
                                            {
                                                local.offer_path(ordinal, key, view);
                                                if let Some(worst) = local.worst() {
                                                    if worst.score > floor_cache {
                                                        global_floor.fetch_max(
                                                            worst.score,
                                                            AtomicOrdering::Relaxed,
                                                        );
                                                    }
                                                    floor_cache =
                                                        global_floor.load(AtomicOrdering::Relaxed);
                                                }
                                            }
                                        }
                                        local
                                    })
                                    .collect()
                            });
                        let mut top = super::top_k::TopK::new(max_results);
                        for chunk_top in chunk_tops {
                            top.merge(chunk_top);
                        }
                        top.finish().into_iter().map(|c| (c.ordinal, 1.0)).collect()
                    } else {
                        let mut top: super::top_k::TopK<'_, u64> =
                            super::top_k::TopK::new(max_results);
                        for ordinal in 0..total_records {
                            let Some(hot) = store.get_hot(ordinal) else {
                                continue;
                            };
                            let key = super::sort_key_for_store(store, ordinal, sort);
                            if let Some(worst) = top.worst() {
                                if key < worst.score {
                                    continue;
                                }
                            }
                            if !passthrough
                                && !filter.matches_hot_in(read, store, ordinal, hot, None)
                            {
                                continue;
                            }
                            if let Some(view) = read.view(crate::compact_index::EntryId(ordinal)) {
                                top.offer_path(ordinal, key, view);
                            }
                        }
                        top.finish().into_iter().map(|c| (c.ordinal, 1.0)).collect()
                    }
                } else {
                    let ranked = read.ranked_handle();
                    let store = read.record_store();
                    let passthrough = filter.is_passthrough();
                    let dyn_bonus = rank_ctx.max_dynamic_bonus();
                    let mut top = super::top_k::TopK::new(max_results);
                    super::eval_overlay_relevance(
                        read,
                        &mut top,
                        NameSignature::default(),
                        filter.allow_dirs(),
                        false,
                        &rank_ctx,
                        |_name_id, name, _folded| Some(BaseNameScore::for_exact_fast_path(name)),
                        |ordinal, hot, name| {
                            passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(name))
                        },
                    );
                    super::rank_ordered_slice_relevance(
                        read,
                        &ranked,
                        ranked.ordered_all(),
                        Some(top),
                        max_results,
                        NameSignature::default(),
                        filter.allow_dirs(),
                        false,
                        true,
                        &rank_ctx,
                        |meta| {
                            let (hidden_demoted, adj) = meta.static_exact_key();
                            RankScore::assemble(
                                MatchTier::FullExact,
                                0,
                                adj + dyn_bonus,
                                hidden_demoted,
                            )
                        },
                        |_name_id, name, _folded| Some(BaseNameScore::for_exact_fast_path(name)),
                        |ordinal, hot, name| {
                            passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(name))
                        },
                    )
                    .finish()
                    .into_iter()
                    .map(|c| (c.ordinal, c.score.to_f64()))
                    .collect()
                }
            } else {
                let mut req = NameSignature::default();
                for kw in &keywords {
                    req = req.union(NameSignature::from_substring_query(kw));
                }
                let all_ascii = keywords.iter().all(|k| k.is_ascii());
                if sort != super::SearchSort::Relevance {
                    super::rank_unique_names_sorted(
                        read,
                        filter,
                        max_results,
                        req,
                        sort,
                        |name, folded| {
                            matches_substring_keywords(
                                name,
                                folded,
                                &keywords,
                                &raw_keywords,
                                all_ascii,
                                case_sensitive,
                                explicit_lock,
                            )
                        },
                    )
                    .into_iter()
                    .map(|c| (c.ordinal, 1.0))
                    .collect()
                } else if targets_hidden {
                    super::rank_unique_names(
                        read,
                        filter,
                        max_results,
                        req,
                        true,
                        &rank_ctx,
                        |name, folded| {
                            score_name_rank(
                                name,
                                folded,
                                &keywords,
                                &raw_keywords,
                                all_ascii,
                                case_sensitive,
                                explicit_lock,
                            )
                        },
                    )
                    .into_iter()
                    .map(|c| (c.ordinal, c.score.to_f64()))
                    .collect()
                } else {
                    // 三阶段不相交上界分桶与精确早停：
                    // Stage 1: Exact / StemExact 桶直达；
                    // Stage 2: 首字节前缀桶（及 case_sensitive 特例表）上界剪枝；
                    // Stage 3: 剩余词边界/子串/拼音上界剪枝并在阈值满足时立即停扫。
                    let ranked = read.ranked_handle();
                    let query_view = read.query_view();
                    let store = read.record_store();
                    let passthrough = filter.is_passthrough();
                    let allow_dirs = filter.allow_dirs();
                    let has_sig = req != NameSignature::default();
                    let dyn_bonus = rank_ctx.max_dynamic_bonus();
                    let k = keywords.len();
                    let stage1_col_plan = has_sig.then(|| {
                        crate::compact_index::ColumnarQueryPlan::compile(ranked.col_sigs(), req)
                    });

                    // Stage 1: Exact / StemExact（已去重按 name_id 升序）
                    let mut exact_owned: Vec<u32> = Vec::new();
                    let exact_candidates: &[u32] = if k == 1 {
                        let kw0 = &keywords[0];
                        let folded_kw: Cow<'_, str> = if case_sensitive {
                            crate::cjk::fold_cow(kw0)
                        } else {
                            Cow::Borrowed(kw0.as_str())
                        };
                        ranked.exact_bucket(crate::string_pool::hash_str_64(folded_kw.as_ref()))
                    } else {
                        for kw in &keywords {
                            let folded_kw: Cow<'_, str> = if case_sensitive {
                                crate::cjk::fold_cow(kw)
                            } else {
                                Cow::Borrowed(kw.as_str())
                            };
                            exact_owned.extend_from_slice(
                                ranked.exact_bucket(crate::string_pool::hash_str_64(folded_kw.as_ref())),
                            );
                        }
                        exact_owned.sort_unstable();
                        exact_owned.dedup();
                        &exact_owned
                    };

                    let has_overlay = query_view.has_overlay();
                    let mut top = super::top_k::TopK::new(max_results);
                    super::eval_overlay_relevance(
                        read,
                        &mut top,
                        req,
                        allow_dirs,
                        false,
                        &rank_ctx,
                        |_name_id, name, folded| {
                            score_name_rank(
                                name,
                                folded,
                                &keywords,
                                &raw_keywords,
                                all_ascii,
                                case_sensitive,
                                explicit_lock,
                            )
                        },
                        |ordinal, hot, n| {
                            passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                        },
                    );
                    for &name_id in exact_candidates {
                        if has_overlay && query_view.is_overlay_name(name_id) {
                            continue;
                        }
                        if has_sig
                            && !query_view.matches_sig(name_id, req, stage1_col_plan.as_ref())
                        {
                            continue;
                        }
                        let bucket = query_view.bucket(name_id);
                        if bucket.entries.is_empty() {
                            continue;
                        }
                        let Some(name) = read.name_text(name_id) else {
                            continue;
                        };
                        let meta = ranked.name_meta(name_id);
                        let folded = if meta.is_ascii() {
                            None
                        } else {
                            query_view.folded(name_id)
                        };
                        let Some(base) = score_name_rank(
                            name,
                            folded,
                            &keywords,
                            &raw_keywords,
                            all_ascii,
                            case_sensitive,
                            explicit_lock,
                        ) else {
                            continue;
                        };
                        let exact_upper = super::exact_upper_with_meta(
                            base, meta, allow_dirs, false, &rank_ctx,
                        );
                        if let Some(worst) = top.worst() {
                            if exact_upper < worst.score
                                || (exact_upper == worst.score && name > worst.name())
                            {
                                continue;
                            }
                        }
                        super::scan_csr_bucket_relevance(
                            read,
                            store,
                            bucket,
                            name,
                            base,
                            false,
                            &rank_ctx,
                            &mut top,
                            |ordinal, hot, n| {
                                passthrough
                                    || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                            },
                        );
                    }

                    // Stage 2: Prefix（按首字节去重扫描不相交 head_buckets，plus case_sensitive 特例名）
                    let mut stage2_heads: Vec<u8> = Vec::with_capacity(k);
                    for kw in &keywords {
                        let head_opt = if !case_sensitive {
                            kw.as_bytes().first().copied()
                        } else {
                            first_char_folded_head(kw)
                        };
                        if let Some(h) = head_opt {
                            stage2_heads.push(h);
                        }
                    }
                    stage2_heads.sort_unstable();
                    stage2_heads.dedup();

                    let extra_kw_cap = ((k - 1).min(5) as i64) * 100;
                    let max_prefix_sub = if k == 1 { 1u8 } else { 2u8 };
                    let max_prefix_bonus = 200 + 512 + extra_kw_cap + dyn_bonus;
                    let stage2_upper = |meta: NameStaticMeta| {
                        let (hid, adj) = meta.static_exact_key();
                        RankScore::assemble(
                            MatchTier::Prefix,
                            max_prefix_sub,
                            adj + max_prefix_bonus,
                            hid,
                        )
                    };

                    for &h in &stage2_heads {
                        let bucket_ids = ranked.head_bucket(h);
                        if bucket_ids.is_empty() {
                            continue;
                        }
                        if bucket_ids.len() >= super::pool::PAR_UNIQUE_NAMES_MIN
                            && bucket_ids.len() * 4 >= ranked.len()
                            && req != NameSignature::default()
                        {
                            top = super::rank_ranked_names_relevance_columnar(
                                read,
                                &ranked,
                                Some(top),
                                max_results,
                                req,
                                allow_dirs,
                                false,
                                true,
                                &rank_ctx,
                                stage2_upper,
                                |name_id, name, folded| {
                                    if ranked.name_meta(name_id).folded_head != h
                                        || exact_candidates.binary_search(&name_id).is_ok()
                                    {
                                        return None;
                                    }
                                    score_name_rank(
                                        name,
                                        folded,
                                        &keywords,
                                        &raw_keywords,
                                        all_ascii,
                                        case_sensitive,
                                        explicit_lock,
                                    )
                                },
                                |ordinal, hot, n| {
                                    passthrough
                                        || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                                },
                            );
                        } else {
                            top = super::rank_ordered_slice_relevance(
                                read,
                                &ranked,
                                crate::compact_index::OrderedNameIds::Slice(bucket_ids),
                                Some(top),
                                max_results,
                                req,
                                allow_dirs,
                                false,
                                true,
                                &rank_ctx,
                                stage2_upper,
                                |name_id, name, folded| {
                                    if exact_candidates.binary_search(&name_id).is_ok() {
                                        return None;
                                    }
                                    score_name_rank(
                                        name,
                                        folded,
                                        &keywords,
                                        &raw_keywords,
                                        all_ascii,
                                        case_sensitive,
                                        explicit_lock,
                                    )
                                },
                                |ordinal, hot, n| {
                                    passthrough
                                        || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                                },
                            );
                        }
                    }

                    let anomalies = ranked.case_sensitive_head_anomalies();
                    let mut sorted_anomalies: Vec<u32> = Vec::new();
                    if case_sensitive && !anomalies.is_empty() {
                        top = super::rank_ordered_slice_relevance(
                            read,
                            &ranked,
                            crate::compact_index::OrderedNameIds::Slice(anomalies),
                            Some(top),
                            max_results,
                            req,
                            allow_dirs,
                            false,
                            true,
                            &rank_ctx,
                            stage2_upper,
                            |name_id, name, folded| {
                                let head = ranked.name_meta(name_id).folded_head;
                                if stage2_heads.contains(&head)
                                    || exact_candidates.binary_search(&name_id).is_ok()
                                {
                                    return None;
                                }
                                score_name_rank(
                                    name,
                                    folded,
                                    &keywords,
                                    &raw_keywords,
                                    all_ascii,
                                    case_sensitive,
                                    explicit_lock,
                                )
                            },
                            |ordinal, hot, n| {
                                passthrough
                                    || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                            },
                        );
                        if anomalies.len() > 16 {
                            sorted_anomalies = anomalies.to_vec();
                            sorted_anomalies.sort_unstable();
                        }
                    }

                    // Stage 3: 剩余词边界 / 子串 / 拼音（跳过已评估的 Stage 1 & Stage 2 候选）
                    let max_wb_sub = if k == 1 { 1u8 } else { 2u8 };
                    let max_wb_bonus = 200 + 504 + extra_kw_cap + dyn_bonus;
                    let stage3_upper = |meta: NameStaticMeta| {
                        let (hid, adj) = meta.static_exact_key();
                        RankScore::assemble(
                            MatchTier::WordBoundary,
                            max_wb_sub,
                            adj + max_wb_bonus,
                            hid,
                        )
                    };
                    let check_anomalies = case_sensitive && !anomalies.is_empty();
                    let use_anomaly_bs = !sorted_anomalies.is_empty();

                    top = super::rank_ranked_names_relevance_columnar(
                        read,
                        &ranked,
                        Some(top),
                        max_results,
                        req,
                        allow_dirs,
                        false,
                        true,
                        &rank_ctx,
                        stage3_upper,
                        |name_id, name, folded| {
                            let head = ranked.name_meta(name_id).folded_head;
                            if stage2_heads.contains(&head)
                                || exact_candidates.binary_search(&name_id).is_ok()
                            {
                                return None;
                            }
                            if check_anomalies {
                                let in_anomalies = if use_anomaly_bs {
                                    sorted_anomalies.binary_search(&name_id).is_ok()
                                } else {
                                    anomalies.contains(&name_id)
                                };
                                if in_anomalies {
                                    return None;
                                }
                            }
                            score_name_rank(
                                name,
                                folded,
                                &keywords,
                                &raw_keywords,
                                all_ascii,
                                case_sensitive,
                                explicit_lock,
                            )
                        },
                        |ordinal, hot, n| {
                            passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                        },
                    );

                    top.finish()
                        .into_iter()
                        .map(|c| (c.ordinal, c.score.to_f64()))
                        .collect()
                }
            }
        }
    };
    let kw_prepared: Vec<(&str, String)> = keywords
        .iter()
        .map(|k| (k.as_str(), crate::cjk::fold_str(k)))
        .collect();
    let kw_refs: Vec<(&str, &str)> = kw_prepared
        .iter()
        .map(|(raw, lower)| (*raw, lower.as_str()))
        .collect();

    let ordinals: Vec<usize> = matches.iter().map(|&(ord, _)| ord).collect();
    let results = matches
        .into_iter()
        .map(|(ordinal, score)| {
            let view = read
                .view(crate::compact_index::EntryId(ordinal))
                .unwrap();
            let match_positions = if extension.is_some() || keywords.is_empty() {
                Vec::new()
            } else {
                let name_folded = crate::cjk::fold_cow(view.name);
                find_positions(view.name, name_folded.as_ref(), &kw_refs)
            };
            AdvancedSearchResult {
                entry: view.materialize(),
                score,
                match_positions,
                parent_match_positions: Vec::new(),
                search_mode: SearchMode::Substring,
            }
        })
        .collect();
    (results, ordinals)
}

struct HybridSplitPlan {
    parent_terms: Vec<String>,
    all_parent_ascii: bool,
    name_keywords: Vec<String>,
    name_raw_keywords: Vec<String>,
    all_name_ascii: bool,
    name_case_sensitive: bool,
    name_explicit_lock: bool,
    required_sig: NameSignature,
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum HybridParentMatch {
    Miss = 0,
    Substring = 1,
    WordBoundary = 2,
}

#[inline]
fn is_parent_word_boundary(haystack_bytes: &[u8], pos: usize) -> bool {
    pos == 0 || matches!(haystack_bytes[pos - 1], b'/' | b'_' | b'-' | b' ' | b'.')
}

/// 在剔除末尾 `/` 后的父路径上检查是否包含所有 `parent_terms`，并判别是否全部命中在段/词边界。
/// 纯 ASCII 父路径走零分配大小写无关字节匹配，消除父目录池预评估阶段的字符串堆分配。
fn evaluate_hybrid_parent_raw(
    parent: &str,
    parent_terms: &[String],
    all_parent_ascii: bool,
) -> HybridParentMatch {
    let parent_no_slash = parent.trim_end_matches('/');
    if parent_no_slash.is_empty() {
        return HybridParentMatch::Miss;
    }

    if all_parent_ascii && parent_no_slash.is_ascii() {
        let bytes = parent_no_slash.as_bytes();
        let mut all_boundary = true;
        for term in parent_terms {
            if term.is_empty() {
                continue;
            }
            let tb = term.as_bytes();
            let mut found_any = false;
            let mut found_boundary = false;
            let mut offset = 0usize;
            while offset + tb.len() <= bytes.len() {
                let Some(rel) = crate::string_pool::find_ascii_ignore_case(&bytes[offset..], tb)
                else {
                    break;
                };
                let abs = offset + rel;
                found_any = true;
                if is_parent_word_boundary(bytes, abs) {
                    found_boundary = true;
                    break;
                }
                offset = abs + 1;
            }
            if !found_any {
                return HybridParentMatch::Miss;
            }
            if !found_boundary {
                all_boundary = false;
            }
        }
        return if all_boundary {
            HybridParentMatch::WordBoundary
        } else {
            HybridParentMatch::Substring
        };
    }

    let parent_folded = crate::cjk::fold_cow(parent_no_slash);
    match evaluate_hybrid_parent(&parent_folded, parent_terms) {
        Some(true) => HybridParentMatch::WordBoundary,
        Some(false) => HybridParentMatch::Substring,
        None => HybridParentMatch::Miss,
    }
}

/// 在剔除末尾 `/` 后的父路径上检查是否包含所有 `parent_terms`，并判别是否全部命中在段/词边界。
fn evaluate_hybrid_parent(parent_folded: &str, parent_terms: &[String]) -> Option<bool> {
    let bytes = parent_folded.as_bytes();
    let mut all_boundary = true;
    for term in parent_terms {
        if term.is_empty() {
            continue;
        }
        let mut found_any = false;
        let mut found_boundary = false;
        let mut offset = 0;
        while let Some(rel) = parent_folded[offset..].find(term.as_str()) {
            let abs = offset + rel;
            found_any = true;
            if is_parent_word_boundary(bytes, abs) {
                found_boundary = true;
                break;
            }
            let step = parent_folded[abs..].chars().next().map_or(1, char::len_utf8);
            offset = abs + step;
        }
        if !found_any {
            return None;
        }
        if !found_boundary {
            all_boundary = false;
        }
    }
    Some(all_boundary)
}

fn compute_parent_match_positions(parent: &str, parent_terms: &[String]) -> Vec<(usize, usize)> {
    let parent_no_slash = parent.trim_end_matches('/');
    if parent_no_slash.is_empty() {
        return Vec::new();
    }
    let parent_folded = crate::cjk::fold_cow(parent_no_slash);
    let bytes = parent_folded.as_bytes();
    let mut spans = Vec::new();
    for term in parent_terms {
        if term.is_empty() {
            continue;
        }
        let mut chosen: Option<(usize, usize)> = None;
        let mut offset = 0;
        while let Some(rel) = parent_folded[offset..].find(term.as_str()) {
            let abs = offset + rel;
            if chosen.is_none() {
                chosen = Some((abs, abs + term.len()));
            }
            if is_parent_word_boundary(bytes, abs) {
                chosen = Some((abs, abs + term.len()));
                break;
            }
            let step = parent_folded[abs..].chars().next().map_or(1, char::len_utf8);
            offset = abs + step;
        }
        if let Some((ns, ne)) = chosen {
            if let Some(orig) = map_norm_span_to_orig(parent_no_slash, &parent_folded, ns, ne) {
                spans.push(orig);
            }
        }
    }
    merge_highlight_spans(spans, parent_no_slash.len())
}

#[allow(clippy::too_many_arguments)]
fn append_hybrid_parent_name_hits(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    remaining: usize,
    case_sensitivity: CaseSensitivity,
    pure_matched_ordinals: &[usize],
    sort: super::SearchSort,
    results: &mut Vec<AdvancedSearchResult>,
) {
    let k = positive_tokens.len();
    let mut plans = Vec::new();
    for split in (1..k).rev() {
        let lead = &positive_tokens[..split];
        let tail = &positive_tokens[split..];
        if lead.iter().any(|t| t.quoted || t.text.is_empty())
            || tail.iter().all(|t| t.text.is_empty())
        {
            continue;
        }
        let parent_terms: Vec<String> = lead.iter().map(|t| crate::cjk::fold_str(&t.text)).collect();
        let all_parent_ascii = parent_terms.iter().all(|t| t.is_ascii());
        let name_cs =
            resolve_case_sensitive_tokens(tail, case_sensitivity, SearchMode::Substring);
        let name_explicit_lock = case_sensitivity == CaseSensitivity::Sensitive;
        let name_keywords: Vec<String> = tail
            .iter()
            .filter(|t| !t.text.is_empty())
            .map(|t| {
                if name_cs {
                    crate::cjk::normalize_and_simplify_cow(&t.text).into_owned()
                } else {
                    crate::cjk::fold_str(&t.text)
                }
            })
            .collect();
        if name_keywords.is_empty() {
            continue;
        }
        let name_raw_keywords: Vec<String> = tail
            .iter()
            .filter(|t| !t.text.is_empty())
            .map(|t| crate::cjk::normalize_nfc_cow(&t.text).into_owned())
            .collect();
        let all_name_ascii = name_keywords.iter().all(|kw| kw.is_ascii());
        let mut required_sig = NameSignature::default();
        for kw in &name_keywords {
            required_sig = required_sig.union(NameSignature::from_substring_query(kw));
        }
        plans.push(HybridSplitPlan {
            parent_terms,
            all_parent_ascii,
            name_keywords,
            name_raw_keywords,
            all_name_ascii,
            name_case_sensitive: name_cs,
            name_explicit_lock,
            required_sig,
        });
    }
    if plans.is_empty() {
        return;
    }

    let all_folded_terms: Vec<String> = positive_tokens
        .iter()
        .filter(|t| !t.text.is_empty())
        .map(|t| crate::cjk::fold_str(&t.text))
        .collect();
    let targets_hidden = keywords_target_hidden(false, &all_folded_terms);
    let rank_ctx = RecordRankContext::default();
    let pure_seen: HashSet<usize> = pure_matched_ordinals.iter().copied().collect();

    let ranked = read.ranked_handle();
    let query_view = read.query_view();
    let store = read.record_store();
    let passthrough = filter.is_passthrough();
    let allow_dirs = filter.allow_dirs();

    let eval_plan_parents = |plan: &HybridSplitPlan| -> Option<Vec<HybridParentMatch>> {
        let slots = read.parent_slot_len();
        if slots >= super::pool::PAR_PARENTS_MIN {
            Some(read.evaluate_parents_dfs(HybridParentMatch::Miss, |parent| {
                let m = evaluate_hybrid_parent_raw(parent, &plan.parent_terms, plan.all_parent_ascii);
                (m, m == HybridParentMatch::WordBoundary)
            }))
        } else {
            Some(read.evaluate_parents_dfs(HybridParentMatch::Miss, |parent| {
                let m = evaluate_hybrid_parent_raw(parent, &plan.parent_terms, plan.all_parent_ascii);
                (m, m == HybridParentMatch::WordBoundary)
            }))
        }
    };

    let collect_name_matches = |plan: &HybridSplitPlan| -> (Vec<(u32, BaseNameScore)>, usize) {
        let col_sigs = ranked.col_sigs();
        let col_plan = crate::compact_index::ColumnarQueryPlan::compile(
            col_sigs,
            plan.required_sig,
        );
        let unconstrained = col_plan.is_unconstrained();
        let has_overlay = query_view.has_overlay();
        let total_names = ranked.len();
        let words = col_sigs.words;
        let eval_words = |w_start: usize, w_end: usize| -> (Vec<(u32, BaseNameScore)>, usize) {
            let mut hits = Vec::new();
            let mut rec_count = 0usize;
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
                    col_plan.match_word(col_sigs, w, valid)
                };
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let name_id = ranked.rank_name_id(w * 64 + bit);
                    if has_overlay && query_view.is_overlay_name(name_id) {
                        continue;
                    }
                    let entries = query_view.entries(name_id);
                    if entries.is_empty() {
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
                    if let Some(base) = score_name_rank(
                        name,
                        folded,
                        &plan.name_keywords,
                        &plan.name_raw_keywords,
                        plan.all_name_ascii,
                        plan.name_case_sensitive,
                        plan.name_explicit_lock,
                    ) {
                        rec_count += entries.len();
                        hits.push((name_id, base));
                    }
                }
            }
            (hits, rec_count)
        };
        let (mut merged, mut total_rec) = if words >= (super::pool::PAR_UNIQUE_NAMES_MIN / 64) {
            use rayon::prelude::*;
            let chunk_words = super::pool::PAR_UNIQUE_NAMES_CHUNK / 64;
            let num_chunks = words.div_ceil(chunk_words);
            let parts: Vec<(Vec<(u32, BaseNameScore)>, usize)> =
                super::pool::search_pool().install(|| {
                    (0..num_chunks)
                        .into_par_iter()
                        .map(|ci| {
                            let w_start = ci * chunk_words;
                            let w_end = (w_start + chunk_words).min(words);
                            eval_words(w_start, w_end)
                        })
                        .collect()
                });
            let mut merged = Vec::new();
            let mut total_rec = 0usize;
            for (part, cnt) in parts {
                merged.extend(part);
                total_rec += cnt;
            }
            (merged, total_rec)
        } else {
            eval_words(0, words)
        };
        if has_overlay {
            let has_sig = plan.required_sig != NameSignature::default();
            for &name_id in query_view.overlay_names() {
                if !query_view.is_ready(name_id) {
                    continue;
                }
                if has_sig && !query_view.matches_sig(name_id, plan.required_sig, Some(&col_plan)) {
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
                if let Some(base) = score_name_rank(
                    name,
                    folded,
                    &plan.name_keywords,
                    &plan.name_raw_keywords,
                    plan.all_name_ascii,
                    plan.name_case_sensitive,
                    plan.name_explicit_lock,
                ) {
                    total_rec += entries.len();
                    merged.push((name_id, base));
                }
            }
        }
        (merged, total_rec)
    };

    // 针对最常见的双词查询（单一划分子计划）：先经列式位图确定名字匹配集合与候选规模；
    // 若名未命中则零成本返回；若候选记录较稀则惰性记忆化评估实际涉及的父目录，免全库父目录扫描。
    if plans.len() == 1 {
        let plan = &plans[0];
        let (matched_names, total_candidate_records) = collect_name_matches(plan);
        if matched_names.is_empty() {
            return;
        }
        let parent_matches: Option<Vec<HybridParentMatch>> =
            if total_candidate_records <= 8_192
                || total_candidate_records.saturating_mul(4) <= read.parent_slot_len()
            {
                None
            } else {
                eval_plan_parents(plan)
            };
        let mut lazy_parent_buf = String::with_capacity(256);
        let mut lazy_parent_cache: HashMap<u32, HybridParentMatch> = if parent_matches.is_none() {
            HashMap::with_capacity(total_candidate_records.min(1024))
        } else {
            HashMap::new()
        };

        let mut top = super::top_k::TopK::new(remaining);
        let mut sorted_top: super::top_k::TopK<'_, u64> = super::top_k::TopK::new(remaining);
        let use_custom_sort = sort != super::SearchSort::Relevance;
        for (name_id, name_base) in matched_names {
            let entries = query_view.entries(name_id);
            let Some(name) = read.name_text(name_id) else {
                continue;
            };

            if use_custom_sort {
                for &ordinal in entries {
                    let ord_usize = ordinal as usize;
                    if pure_seen.contains(&ord_usize) {
                        continue;
                    }
                    let Some(hot) = store.get_hot(ord_usize) else {
                        continue;
                    };
                    let key = super::sort_key_for_store(store, ord_usize, sort);
                    if let Some(worst) = sorted_top.worst() {
                        if key < worst.score || (key == worst.score && name > worst.name()) {
                            continue;
                        }
                    }
                    let pmatch = if hot.raw_path {
                        let parent = read.record_parent_cow_hot(hot);
                        evaluate_hybrid_parent_raw(
                            parent.as_ref(),
                            &plan.parent_terms,
                            plan.all_parent_ascii,
                        )
                    } else if let Some(ref pre) = parent_matches {
                        pre.get(hot.path as usize)
                            .copied()
                            .unwrap_or(HybridParentMatch::Miss)
                    } else {
                        *lazy_parent_cache.entry(hot.path).or_insert_with(|| {
                            if read.parent_into(hot.path, &mut lazy_parent_buf) {
                                evaluate_hybrid_parent_raw(
                                    &lazy_parent_buf,
                                    &plan.parent_terms,
                                    plan.all_parent_ascii,
                                )
                            } else {
                                HybridParentMatch::Miss
                            }
                        })
                    };
                    if pmatch == HybridParentMatch::Miss {
                        continue;
                    }
                    if !passthrough && !filter.matches_hot_in(read, store, ord_usize, hot, Some(name)) {
                        continue;
                    }
                    if let Some(view) = read.view(crate::compact_index::EntryId(ord_usize)) {
                        sorted_top.offer_path(ord_usize, key, view);
                    }
                }
                continue;
            }

            let name_quality_bonus =
                ((name_base.tier as i64) * 2_000) + ((name_base.sub_tier as i64) * 200);
            let upper = BaseNameScore::for_hybrid_parent_name(name, true, name_quality_bonus)
                .upper_bound(&rank_ctx, allow_dirs, targets_hidden);
            if let Some(worst) = top.worst() {
                if upper < worst.score || (upper == worst.score && name > worst.name()) {
                    continue;
                }
            }

            for &ordinal in entries {
                let ord_usize = ordinal as usize;
                if pure_seen.contains(&ord_usize) {
                    continue;
                }
                let Some(hot) = store.get_hot(ord_usize) else {
                    continue;
                };
                let pmatch = if hot.raw_path {
                    let parent = read.record_parent_cow_hot(hot);
                    evaluate_hybrid_parent_raw(
                        parent.as_ref(),
                        &plan.parent_terms,
                        plan.all_parent_ascii,
                    )
                } else if let Some(ref pre) = parent_matches {
                    pre.get(hot.path as usize)
                        .copied()
                        .unwrap_or(HybridParentMatch::Miss)
                } else {
                    *lazy_parent_cache.entry(hot.path).or_insert_with(|| {
                        if read.parent_into(hot.path, &mut lazy_parent_buf) {
                            evaluate_hybrid_parent_raw(
                                &lazy_parent_buf,
                                &plan.parent_terms,
                                plan.all_parent_ascii,
                            )
                        } else {
                            HybridParentMatch::Miss
                        }
                    })
                };
                if pmatch == HybridParentMatch::Miss {
                    continue;
                }
                if !passthrough && !filter.matches_hot_in(read, store, ord_usize, hot, Some(name)) {
                    continue;
                }
                let is_word_boundary = pmatch == HybridParentMatch::WordBoundary;
                let hybrid_base = BaseNameScore::for_hybrid_parent_name(
                    name,
                    is_word_boundary,
                    name_quality_bonus,
                );
                let (parent_depth, parent_hidden) = read.record_parent_meta_hot(hot);
                let score = score_record_with_meta(
                    hybrid_base,
                    hot.is_dir,
                    parent_depth,
                    parent_hidden,
                    &rank_ctx,
                    targets_hidden,
                    0,
                );
                top.offer(ord_usize, score, name);
            }
        }

        let chosen: Vec<(usize, f64)> = if use_custom_sort {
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
        if chosen.is_empty() {
            return;
        }
        let prepared_kw: Vec<(&str, String)> = plan
            .name_keywords
            .iter()
            .map(|k| (k.as_str(), crate::cjk::fold_str(k)))
            .collect();
        let kw_refs: Vec<(&str, &str)> = prepared_kw
            .iter()
            .map(|(raw, lower)| (*raw, lower.as_str()))
            .collect();

        for (ordinal, score) in chosen {
            let view = read
                .view(crate::compact_index::EntryId(ordinal))
                .expect("valid compact reference");
            let name_folded = crate::cjk::fold_cow(view.name);
            let match_positions = find_positions(view.name, name_folded.as_ref(), &kw_refs);
            let parent_cow = match view.raw_path() {
                Some(raw) => Cow::Borrowed(crate::compact_index::split_path(raw).0),
                None => view.parent_cow(),
            };
            let parent_match_positions =
                compute_parent_match_positions(parent_cow.as_ref(), &plan.parent_terms);

            results.push(AdvancedSearchResult {
                entry: view.materialize(),
                score,
                match_positions,
                parent_match_positions,
                search_mode: SearchMode::Substring,
            });
        }
        return;
    }

    // 多切分计划（3 词及以上）：同样名优先收集并按规模选择惰性记忆化或并行父目录评估
    let use_custom_sort = sort != super::SearchSort::Relevance;
    let mut best_by_ordinal: HashMap<usize, (usize, RankScore, &str)> = HashMap::new();
    let mut sorted_top: super::top_k::TopK<'_, u64> = super::top_k::TopK::new(remaining);
    let mut plan_by_ordinal: HashMap<usize, usize> = if use_custom_sort {
        HashMap::with_capacity(remaining)
    } else {
        HashMap::new()
    };

    for (plan_idx, plan) in plans.iter().enumerate() {
        let (matched_names, total_candidate_records) = collect_name_matches(plan);
        if matched_names.is_empty() {
            continue;
        }
        let parent_matches: Option<Vec<HybridParentMatch>> =
            if total_candidate_records <= 8_192
                || total_candidate_records.saturating_mul(4) <= read.parent_slot_len()
            {
                None
            } else {
                eval_plan_parents(plan)
            };
        let mut lazy_parent_buf = String::with_capacity(256);
        let mut lazy_parent_cache: HashMap<u32, HybridParentMatch> = if parent_matches.is_none() {
            HashMap::with_capacity(total_candidate_records.min(1024))
        } else {
            HashMap::new()
        };

        for (name_id, name_base) in matched_names {
            let entries = query_view.entries(name_id);
            let Some(name) = read.name_text(name_id) else {
                continue;
            };
            let name_quality_bonus =
                ((name_base.tier as i64) * 2_000) + ((name_base.sub_tier as i64) * 200);

            if use_custom_sort {
                for &ordinal in entries {
                    let ord_usize = ordinal as usize;
                    if pure_seen.contains(&ord_usize) {
                        continue;
                    }
                    let Some(hot) = store.get_hot(ord_usize) else {
                        continue;
                    };
                    let key = super::sort_key_for_store(store, ord_usize, sort);
                    if let Some(worst) = sorted_top.worst() {
                        if key < worst.score || (key == worst.score && name > worst.name()) {
                            continue;
                        }
                    }
                    if plan_by_ordinal.contains_key(&ord_usize) {
                        continue;
                    }
                    let pmatch = if hot.raw_path {
                        let parent = read.record_parent_cow_hot(hot);
                        evaluate_hybrid_parent_raw(
                            parent.as_ref(),
                            &plan.parent_terms,
                            plan.all_parent_ascii,
                        )
                    } else if let Some(ref pre) = parent_matches {
                        pre.get(hot.path as usize)
                            .copied()
                            .unwrap_or(HybridParentMatch::Miss)
                    } else {
                        *lazy_parent_cache.entry(hot.path).or_insert_with(|| {
                            if read.parent_into(hot.path, &mut lazy_parent_buf) {
                                evaluate_hybrid_parent_raw(
                                    &lazy_parent_buf,
                                    &plan.parent_terms,
                                    plan.all_parent_ascii,
                                )
                            } else {
                                HybridParentMatch::Miss
                            }
                        })
                    };
                    if pmatch == HybridParentMatch::Miss {
                        continue;
                    }
                    if !passthrough && !filter.matches_hot_in(read, store, ord_usize, hot, Some(name)) {
                        continue;
                    }
                    if let Some(view) = read.view(crate::compact_index::EntryId(ord_usize)) {
                        let (inserted, evicted) = sorted_top.offer_path_tracked(ord_usize, key, view);
                        if inserted {
                            if let Some(evicted_ord) = evicted {
                                plan_by_ordinal.remove(&evicted_ord);
                            }
                            plan_by_ordinal.insert(ord_usize, plan_idx);
                        }
                    }
                }
                continue;
            }

            for &ordinal in entries {
                let ord_usize = ordinal as usize;
                if pure_seen.contains(&ord_usize) {
                    continue;
                }
                let Some(hot) = store.get_hot(ord_usize) else {
                    continue;
                };
                let pmatch = if hot.raw_path {
                    let parent = read.record_parent_cow_hot(hot);
                    evaluate_hybrid_parent_raw(
                        parent.as_ref(),
                        &plan.parent_terms,
                        plan.all_parent_ascii,
                    )
                } else if let Some(ref pre) = parent_matches {
                    pre.get(hot.path as usize)
                        .copied()
                        .unwrap_or(HybridParentMatch::Miss)
                } else {
                    *lazy_parent_cache.entry(hot.path).or_insert_with(|| {
                        if read.parent_into(hot.path, &mut lazy_parent_buf) {
                            evaluate_hybrid_parent_raw(
                                &lazy_parent_buf,
                                &plan.parent_terms,
                                plan.all_parent_ascii,
                            )
                        } else {
                            HybridParentMatch::Miss
                        }
                    })
                };
                if pmatch == HybridParentMatch::Miss {
                    continue;
                }
                if !passthrough && !filter.matches_hot_in(read, store, ord_usize, hot, Some(name)) {
                    continue;
                }

                let is_word_boundary = pmatch == HybridParentMatch::WordBoundary;
                let hybrid_base = BaseNameScore::for_hybrid_parent_name(
                    name,
                    is_word_boundary,
                    name_quality_bonus,
                );
                let (parent_depth, parent_hidden) = read.record_parent_meta_hot(hot);
                let score = score_record_with_meta(
                    hybrid_base,
                    hot.is_dir,
                    parent_depth,
                    parent_hidden,
                    &rank_ctx,
                    targets_hidden,
                    0,
                );
                match best_by_ordinal.get_mut(&ord_usize) {
                    Some((prev_plan, prev_score, _)) => {
                        if score > *prev_score {
                            *prev_plan = plan_idx;
                            *prev_score = score;
                        }
                    }
                    None => {
                        best_by_ordinal.insert(ord_usize, (plan_idx, score, name));
                    }
                }
            }
        }
    }

    let chosen: Vec<(usize, usize, f64)> = if use_custom_sort {
        if plan_by_ordinal.is_empty() {
            return;
        }
        sorted_top
            .finish()
            .into_iter()
            .filter_map(|c| {
                plan_by_ordinal
                    .get(&c.ordinal)
                    .map(|&plan_idx| (c.ordinal, plan_idx, 1.0))
            })
            .collect()
    } else {
        if best_by_ordinal.is_empty() {
            return;
        }
        let mut top = super::top_k::TopK::new(remaining);
        for (&ordinal, &(_, score, name)) in &best_by_ordinal {
            top.offer(ordinal, score, name);
        }
        top.finish()
            .into_iter()
            .filter_map(|c| {
                best_by_ordinal
                    .get(&c.ordinal)
                    .map(|&(plan_idx, _, _)| (c.ordinal, plan_idx, c.score.to_f64()))
            })
            .collect()
    };

    let prepared_kws: Vec<Vec<(&str, String)>> = plans
        .iter()
        .map(|plan| {
            plan.name_keywords
                .iter()
                .map(|k| (k.as_str(), crate::cjk::fold_str(k)))
                .collect()
        })
        .collect();

    for (ordinal, plan_idx, score) in chosen {
        let plan = &plans[plan_idx];
        let view = read
            .view(crate::compact_index::EntryId(ordinal))
            .expect("valid compact reference");
        let name_folded = crate::cjk::fold_cow(view.name);
        let kw_refs: Vec<(&str, &str)> = prepared_kws[plan_idx]
            .iter()
            .map(|(raw, lower)| (*raw, lower.as_str()))
            .collect();
        let match_positions = find_positions(view.name, name_folded.as_ref(), &kw_refs);
        let parent_cow = match view.raw_path() {
            Some(raw) => Cow::Borrowed(crate::compact_index::split_path(raw).0),
            None => view.parent_cow(),
        };
        let parent_match_positions =
            compute_parent_match_positions(parent_cow.as_ref(), &plan.parent_terms);

        results.push(AdvancedSearchResult {
            entry: view.materialize(),
            score,
            match_positions,
            parent_match_positions,
            search_mode: SearchMode::Substring,
        });
    }
}

struct PreparedDisjunctionClause<'a> {
    clause_idx: usize,
    is_extension: bool,
    is_wildcard: bool,
    multi_and_wildcard: bool,
    simple_suffix: Option<String>,
    extension: Option<&'a str>,
    ext_matcher: Option<ExtMatcher>,
    ext_ascii: bool,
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
        super::SearchSort::Relevance,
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
    sort: super::SearchSort,
    use_custom_sort: bool,
    has_overlay: bool,
    name_id: u32,
    skip_overlay: bool,
    ascii_buf: &mut Vec<u8>,
    matched_clauses: &mut Vec<(usize, Option<BaseNameScore>, Option<&'q ExtMatcher>)>,
    local_top: &mut super::top_k::TopK<'idx, RankScore>,
    local_sorted_top: &mut super::top_k::TopK<'idx, u64>,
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
        if clause.is_extension {
            if let (Some(ext), Some(ref matcher)) = (clause.extension, &clause.ext_matcher) {
                if extension_matches(name, folded, ext, clause.ext_ascii) {
                    matched_clauses.push((prep_idx, None, Some(matcher)));
                }
            }
        } else if clause.is_wildcard {
            if super::wildcard::matches_wildcard_terms(
                name,
                folded,
                &clause.keywords,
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
            let key = super::sort_key_for_store(store, ord_usize, sort);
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
    sort: super::SearchSort,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 || query.is_empty() {
        return Vec::new();
    }

    let ranked = read.ranked_handle();
    let col_sigs = ranked.col_sigs();
    let mut prepared_clauses = Vec::with_capacity(query.clauses.len());
    for (clause_idx, clause) in query.clauses.iter().enumerate() {
        let is_extension = clause.extension.is_some();
        if clause.keywords.is_empty() && !is_extension {
            continue;
        }

        let case_sensitive = clause.is_case_sensitive;
        let ext_str = clause.extension.as_deref();
        let ext_matcher = ext_str.and_then(|ext| ExtMatcher::compile(read, ext));
        let ext_ascii = ext_str.is_none_or(|ext| ext.is_ascii());

        let keywords = clause.keywords.clone();
        let raw_keywords = clause.raw_keywords.clone();
        let all_ascii = keywords.iter().all(|k| k.is_ascii());
        let targets_hidden = keywords_target_hidden(is_extension, &keywords);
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
            is_wildcard,
            multi_and_wildcard,
            simple_suffix,
            extension: ext_str,
            ext_matcher,
            ext_ascii,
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

    if prepared_clauses.is_empty() {
        return Vec::new();
    }

    let use_custom_sort = sort != super::SearchSort::Relevance;
    let query_view = read.query_view();
    let rank_ctx = RecordRankContext::default();
    let store = read.record_store();

    let has_overlay = query_view.has_overlay();

    let process_ranked_range = |rank_start: usize,
                                rank_end: usize,
                                rel_floor: Option<&std::sync::atomic::AtomicI64>,
                                sort_floor: Option<&std::sync::atomic::AtomicU64>|
     -> (super::top_k::TopK<'_, RankScore>, super::top_k::TopK<'_, u64>) {
        let mut local_top = super::top_k::TopK::new(max_results);
        let mut local_sorted_top: super::top_k::TopK<'_, u64> = super::top_k::TopK::new(max_results);
        if rank_start >= rank_end || col_sigs.words == 0 {
            return (local_top, local_sorted_top);
        }
        let mut rel_cache = rel_floor.map_or(i64::MIN, |a| a.load(std::sync::atomic::Ordering::Relaxed));
        let mut sort_cache = sort_floor.map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed));
        let mut matched_clauses: Vec<(usize, Option<BaseNameScore>, Option<&ExtMatcher>)> =
            Vec::with_capacity(prepared_clauses.len());

        super::pool::with_ascii_buf(|ascii_buf| {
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
                    if (c.keywords.is_empty() && !c.is_extension)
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
        if total_names >= super::pool::PAR_UNIQUE_NAMES_MIN {
            use rayon::prelude::*;
            use std::sync::atomic::{AtomicI64, AtomicU64};

            let rel_floor = (!use_custom_sort).then(|| AtomicI64::new(i64::MIN));
            let sort_floor = use_custom_sort.then(|| AtomicU64::new(0));
            let chunk_size = super::pool::PAR_UNIQUE_NAMES_CHUNK.next_multiple_of(64);
            let num_chunks = total_names.div_ceil(chunk_size);
            let chunk_tops: Vec<(super::top_k::TopK<'_, RankScore>, super::top_k::TopK<'_, u64>)> =
                super::pool::search_pool().install(|| {
                    (0..num_chunks)
                        .into_par_iter()
                        .map(|ci| {
                            let start = ci * chunk_size;
                            let end = (start + chunk_size).min(total_names);
                            process_ranked_range(start, end, rel_floor.as_ref(), sort_floor.as_ref())
                        })
                        .collect()
                });
            let mut merged_rel = super::top_k::TopK::new(max_results);
            let mut merged_sorted = super::top_k::TopK::new(max_results);
            for (lt, ls) in chunk_tops {
                merged_rel.merge(lt);
                merged_sorted.merge(ls);
            }
            (merged_rel, merged_sorted)
        } else {
            process_ranked_range(0, total_names, None, None)
        };
    if has_overlay {
        let mut ov_rel = super::top_k::TopK::new(max_results);
        let mut ov_sort: super::top_k::TopK<'_, u64> = super::top_k::TopK::new(max_results);
        let mut matched_clauses: Vec<(usize, Option<BaseNameScore>, Option<&ExtMatcher>)> =
            Vec::with_capacity(prepared_clauses.len());
        let mut rel_cache = i64::MIN;
        let mut sort_cache = 0u64;
        super::pool::with_ascii_buf(|ascii_buf| {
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
        for clause in &prepared_clauses {
            if clause.is_extension && clause.scope_candidates.is_empty() {
                continue;
            }
            if !clause.is_extension && clause.keywords.is_empty() {
                continue;
            }
            let cf = clause_filters
                .and_then(|fs| fs.get(clause.clause_idx))
                .unwrap_or(filter);
            if !cf.is_passthrough() && !cf.matches_hot_in(read, store, ordinal, hot, Some(name)) {
                continue;
            }
            let matched = if clause.is_extension {
                clause.ext_matcher.as_ref().is_some_and(|m| !hot.is_dir && m.matches(hot.extension))
            } else if clause.is_wildcard {
                super::pool::with_ascii_buf(|ascii_buf| {
                    super::wildcard::matches_wildcard_terms(
                        name,
                        folded,
                        &clause.keywords,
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
                    all_spans.extend(super::wildcard::find_wildcard_positions(
                        name,
                        &clause.keywords,
                        clause.case_sensitive,
                    ));
                } else if !clause.is_extension {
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
                    if let Some(pspan) = super::path_search::find_scope_highlight_range(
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

        results.push(AdvancedSearchResult {
            entry: view.materialize(),
            score,
            match_positions,
            parent_match_positions,
            search_mode: SearchMode::Substring,
        });
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::{FileEntry, IndexStore};

    fn make_entry(name: &str, path: &str, is_dir: bool) -> FileEntry {
        let extension = if is_dir {
            String::new()
        } else {
            std::path::Path::new(name)
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir,
            size: 1024,
            modified: 1700000000,
            created_at: 0,
            extension,
        }
    }

    #[test]
    fn test_substring_basic() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/src/main.rs", false),
            make_entry("readme.md", "/readme.md", false),
        ]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "main", &filter, 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "main.rs");
        assert_eq!(results[0].search_mode, SearchMode::Substring);
        assert!(results[0].score > 0.0);
    }

    #[test]
    fn test_substring_match_positions() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("main.rs", "/main.rs", false)]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "main", &filter, 500);
        assert!(!results[0].match_positions.is_empty());
        assert_eq!(results[0].match_positions[0], (0, 4));
    }

    #[test]
    fn test_extension_filter_uses_field() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("report.pdf", "/report.pdf", false),
            make_entry("data.csv", "/data.csv", false),
        ]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, ".pdf", &filter, 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "report.pdf");
    }

    #[test]
    fn test_empty_query_returns_empty() {
        let store = IndexStore::new();
        store.replace(vec![make_entry("file.txt", "/file.txt", false)]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "", &filter, 500);
        assert!(results.is_empty());
    }

    #[test]
    fn test_ranking_prefers_prefix_over_substring() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/main.rs", false), // prefix match for "main"
            make_entry("my_main.rs", "/my_main.rs", false), // substring match
        ]);
        let filter = CompiledRecordFilter::default();
        let results = search(&store, "main", &filter, 500);
        assert_eq!(results.len(), 2);
        // Prefix（`main.rs`）严格高于 WordBoundary（`my_main.rs`）
        assert!(results[0].score > results[1].score);
        assert!(results[0].score > 0.8);
        assert!(results[1].score > 0.65 && results[1].score < results[0].score);
    }

    #[test]
    fn test_substring_with_compiled_filter() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/src/main.rs", false),
            make_entry("main.md", "/main.md", false),
        ]);
        let read = store.read();
        let query_filter = crate::search::QueryFilter {
            file_type: crate::search::FileType::Code,
            custom_ext: None,
            ..Default::default()
        };
        let filter = CompiledRecordFilter::compile(&read, &query_filter);
        drop(read);

        let results = search(&store, "main", &filter, 500);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "main.rs");
    }

    #[test]
    fn test_non_ascii_extensions_and_bare_dot() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("u.文档", "/u.文档", false),
            make_entry("x.café", "/x.café", false),
            make_entry("Makefile", "/Makefile", false),
            make_entry("foo.", "/foo.", false),
            make_entry("noext", "/noext", false),
            make_entry("main.rs", "/main.rs", false),
        ]);
        let filter = CompiledRecordFilter::default();

        let doc_names: Vec<_> = search(&store, ".文档", &filter, 500)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(doc_names, ["u.文档"]);

        let cafe_names: Vec<_> = search(&store, ".café", &filter, 500)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(cafe_names, ["x.café"]);

        let bare_dot_names: Vec<_> = search(&store, ".", &filter, 500)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(bare_dot_names, ["foo.", "noext", "Makefile"]);

        let rs_names: Vec<_> = search(&store, ".rs", &filter, 500)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(rs_names, ["main.rs"]);

        let store_doc: Vec<_> = store
            .search(".文档", 500)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(store_doc, ["u.文档"]);
    }

    #[test]
    fn test_dotfiles_searchable_in_auto_and_substring() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry(".env", "/project/.env", false),
            make_entry(".env.local", "/project/.env.local", false),
            make_entry(".gitignore", "/project/.gitignore", false),
            make_entry("test.gitignore", "/project/test.gitignore", false),
            make_entry(".zshrc", "/Users/me/.zshrc", false),
            make_entry(".bashrc", "/Users/me/.bashrc", false),
            make_entry(".npmrc", "/project/.npmrc", false),
            make_entry(".dockerignore", "/project/.dockerignore", false),
            make_entry(".mysecret", "/project/.mysecret", false),
            make_entry("regular.rs", "/project/regular.rs", false),
        ]);
        let filter = CompiledRecordFilter::default();

        // 1. .env
        let env_res = search(&store, ".env", &filter, 500);
        let env_names: Vec<_> = env_res.iter().map(|r| r.entry.name.as_str()).collect();
        assert!(env_names.contains(&".env"));
        assert!(env_names.contains(&".env.local"));

        // 2. .gitignore 完整匹配与前缀匹配（如用户键入 .giti / .gitig 时）
        let gitignore_res = search(&store, ".gitignore", &filter, 500);
        let gitignore_names: Vec<_> = gitignore_res.iter().map(|r| r.entry.name.as_str()).collect();
        assert!(gitignore_names.contains(&".gitignore"));
        assert!(gitignore_names.contains(&"test.gitignore"));

        let giti_res = search(&store, ".giti", &filter, 500);
        let giti_names: Vec<_> = giti_res.iter().map(|r| r.entry.name.as_str()).collect();
        assert!(giti_names.contains(&".gitignore"));
        assert!(giti_names.contains(&"test.gitignore"));

        // 3. 未知点文件前缀（如 .myse 查找 .mysecret，数据库中无 myse 扩展名，无缝回退子串匹配）
        let myse_res = search(&store, ".myse", &filter, 500);
        assert_eq!(myse_res.len(), 1);
        assert_eq!(myse_res[0].entry.name, ".mysecret");

        // 3. .zshrc
        let zshrc_res = search(&store, ".zshrc", &filter, 500);
        assert_eq!(zshrc_res.len(), 1);
        assert_eq!(zshrc_res[0].entry.name, ".zshrc");

        // 4. .bashrc
        let bashrc_res = search(&store, ".bashrc", &filter, 500);
        assert_eq!(bashrc_res.len(), 1);
        assert_eq!(bashrc_res[0].entry.name, ".bashrc");

        // 5. .npmrc
        let npmrc_res = search(&store, ".npmrc", &filter, 500);
        assert_eq!(npmrc_res.len(), 1);
        assert_eq!(npmrc_res[0].entry.name, ".npmrc");

        // 6. .dockerignore
        let dockerignore_res = search(&store, ".dockerignore", &filter, 500);
        assert_eq!(dockerignore_res.len(), 1);
        assert_eq!(dockerignore_res[0].entry.name, ".dockerignore");

        // 7. 常规扩展名 .rs 依然走扩展名检索
        let rs_res = search(&store, ".rs", &filter, 500);
        assert_eq!(rs_res.len(), 1);
        assert_eq!(rs_res[0].entry.name, "regular.rs");
    }

    #[test]
    fn test_type_all_returns_top_k() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("file1.txt", "/file1.txt", false),
            make_entry("file2.rs", "/file2.rs", false),
        ]);

        let (results_empty, _) = crate::search::dispatch(&store, "", SearchMode::Auto, 500);
        assert!(results_empty.is_empty(), "纯空搜索框应当返回空列表");

        let (results_type_all, _) = crate::search::dispatch(&store, "type:all", SearchMode::Auto, 500);
        assert_eq!(results_type_all.len(), 2, "显式 type:all 应当返回前 Top-K 结果");

        let (results_type_all_query, _) = crate::search::dispatch(&store, "type:all file1", SearchMode::Auto, 500);
        assert_eq!(results_type_all_query.len(), 1);
        assert_eq!(results_type_all_query[0].entry.name, "file1.txt");
    }

    #[test]
    fn test_app_mixed_bucket_csr_promotion_beats_regular_file() {
        let store = IndexStore::new();
        let mut entries = vec![
            make_entry("Demo.app", "/Demo.app", false),
            make_entry("Demo.app", "/a/b/c/d/Demo.app", true),
        ];
        for i in 0..64 {
            entries.push(make_entry(
                &format!("Demo_noise_{i}.txt"),
                &format!("/noise/Demo_noise_{i}.txt"),
                false,
            ));
        }
        store.replace(entries);
        store.warm_query_index();
        let read = store.read();
        let filter = CompiledRecordFilter::default();

        let res = search_index(&read, "Demo", &filter, 1, false, false);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry.path, "/a/b/c/d/Demo.app");
        assert!(res[0].entry.is_dir);
    }

    #[test]
    fn test_hidden_file_two_segment_csr_scan() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry(".env", "/.hidden_dir/a/.env", false),
            make_entry(".env", "/visible/a/b/c/.env", false),
            make_entry(".env", "/visible/.env", false),
            make_entry("env_readme.txt", "/visible/env_readme.txt", false),
        ]);
        store.warm_query_index();
        let read = store.read();
        let filter = CompiledRecordFilter::default();

        let res_dot = search_index(&read, ".env", &filter, 1, false, false);
        assert_eq!(res_dot[0].entry.path, "/visible/.env");

        // targets_hidden == true 时，隐藏文件/隐藏祖先均免予降权，同分层级下仅按父深度排序：
        // /visible/.env (depth 1) > /.hidden_dir/a/.env (depth 2) > /visible/a/b/c/.env (depth 4)
        let res_dot_all = search_index(&read, ".env", &filter, 10, false, false);
        assert_eq!(res_dot_all[0].entry.path, "/visible/.env");
        assert_eq!(res_dot_all[1].entry.path, "/.hidden_dir/a/.env");
        assert_eq!(res_dot_all[2].entry.path, "/visible/a/b/c/.env");

        let res_plain = search_index(&read, "env", &filter, 10, false, false);
        assert_eq!(res_plain[0].entry.path, "/visible/env_readme.txt");
        let hidden_paths: Vec<&str> = res_plain[1..]
            .iter()
            .map(|r| r.entry.path.as_str())
            .collect();
        assert_eq!(
            hidden_paths,
            vec!["/visible/.env", "/.hidden_dir/a/.env", "/visible/a/b/c/.env"]
        );
    }

    #[test]
    fn test_unicode_combining_and_case_sensitive_head_anomalies() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("J\u{030C}est.txt", "/a/J\u{030C}est.txt", false),
            make_entry("İstanbul.txt", "/a/İstanbul.txt", false),
            make_entry("Cafe\u{0301}.txt", "/a/Cafe\u{0301}.txt", false),
            make_entry("檔案.txt", "/a/檔案.txt", false),
        ]);
        store.warm_query_index();
        let read = store.read();
        let filter = CompiledRecordFilter::default();

        // cs=true 时 "J\u{030C}est.txt" folded_head='ǰ'(0xC7) 而保留原形首字为 'J'，依赖 anomalies 兜底命中；
        // cs=false 时 fold_str("J\u{030C}")=="ǰ"，与原串折叠一致，均严格命中。
        let r_j_cs = search_index(&read, "J", &filter, 10, true, false);
        assert!(
            r_j_cs.iter().any(|r| r.entry.name == "J\u{030C}est.txt"),
            "cs=true should find J\\u{{030C}}est.txt for 'J' via head anomalies"
        );
        for cs in [false, true] {
            let r_jc = search_index(&read, "J\u{030C}", &filter, 10, cs, false);
            assert_eq!(r_jc.len(), 1);
            assert_eq!(r_jc[0].entry.name, "J\u{030C}est.txt");
        }

        // 'İ' (U+0130) 小写折叠展开为 "i\u{0307}"，故 folded 首字节同为 'i' 且仅完整组合匹配或后缀 "stanbul" 命中；
        // cs=true 时以 'İ' 查询亦可命中。
        let r_ist_cs = search_index(&read, "İ", &filter, 10, true, false);
        assert!(r_ist_cs.iter().any(|r| r.entry.name == "İstanbul.txt"));
        let r_ist_ci = search_index(&read, "i\u{0307}stanbul", &filter, 10, false, false);
        assert!(r_ist_ci.iter().any(|r| r.entry.name == "İstanbul.txt"));
        let r_cafe = search_index(&read, "café", &filter, 10, false, false);
        assert!(r_cafe.iter().any(|r| r.entry.name == "Cafe\u{0301}.txt"));
        let r_cjk = search_index(&read, "档案", &filter, 10, false, false);
        assert!(r_cjk.iter().any(|r| r.entry.name == "檔案.txt"));
    }

    #[test]
    fn test_multi_keyword_stage3_word_boundary_full_stem() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("_user_config.json", "/a/_user_config.json", false),
            make_entry("my_user_config_helper.json", "/a/my_user_config_helper.json", false),
            make_entry("user_config_extra.json", "/a/user_config_extra.json", false),
            make_entry("foo_bar_file.rs", "/a/foo_bar_file.rs", false),
            make_entry("main.rs", "/a/main.rs", false),
        ]);
        store.warm_query_index();
        let read = store.read();
        let filter = CompiledRecordFilter::default();

        let res = search_index(&read, "user config", &filter, 10, false, false);
        let names: Vec<&str> = res.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "user_config_extra.json",
                "_user_config.json",
                "my_user_config_helper.json"
            ]
        );
        let top1 = search_index(&read, "user config", &filter, 1, false, false);
        assert_eq!(top1[0].entry.name, "user_config_extra.json");

        let res_dup = search_index(&read, "main main", &filter, 5, false, false);
        assert_eq!(res_dup.len(), 1);
        assert_eq!(res_dup[0].entry.name, "main.rs");

        let res_foo = search_index(&read, "foo file", &filter, 5, false, false);
        assert_eq!(res_foo.len(), 1);
        assert_eq!(res_foo[0].entry.name, "foo_bar_file.rs");
    }

    #[test]
    fn test_ext_bucket_and_bare_dot_edge_cases() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("lib.rs", "/a/lib.rs", false),
            make_entry("UPPER.RS", "/b/UPPER.RS", false),
            make_entry("说明.文档", "/a/说明.文档", false),
            make_entry("Makefile", "/a/Makefile", false),
            make_entry("trailing.", "/a/trailing.", false),
            make_entry(".mysecret", "/a/.mysecret", false),
        ]);
        store.warm_query_index();
        let read = store.read();
        let filter = CompiledRecordFilter::default();

        let rs: Vec<_> = search_index(&read, ".rs", &filter, 10, false, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(rs, vec!["lib.rs", "UPPER.RS"]);

        let doc: Vec<_> = search_index(&read, ".文档", &filter, 10, false, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert_eq!(doc, vec!["说明.文档"]);

        let bare: Vec<_> = search_index(&read, ".", &filter, 10, false, false)
            .into_iter()
            .map(|r| r.entry.name)
            .collect();
        assert!(bare.contains(&"Makefile".to_string()));
        assert!(bare.contains(&"trailing.".to_string()));

        let fallback = search_index(&read, ".myse", &filter, 10, false, false);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].entry.name, ".mysecret");
    }
}
