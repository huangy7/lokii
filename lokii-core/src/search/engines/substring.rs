use std::borrow::Cow;

use crate::compact_index::{CompactIndex, NameStaticMeta};
use crate::indexer::IndexStore;
use crate::string_pool::NameSignature;

use super::super::disjunction::{extension_matches, extension_signature};
use super::super::filter::QueryToken;
use super::super::ranking::{
    keywords_target_hidden, score_name_rank, BaseNameScore, MatchTier, RankScore,
    RecordRankContext,
};
use super::super::text_match::first_char_folded_head;
use super::super::{
    find_positions, is_dotfile_query, AdvancedSearchResult, CompiledRecordFilter, SearchMode,
};

pub use super::super::disjunction_search::{search_disjunction, search_disjunction_with_filters};
pub(crate) use super::super::disjunction_search::{
    search_disjunction_with_filters_and_sort, search_disjunction_with_filters_sort_and_ctx,
};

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
                super::super::filter::ext_matches_folded(slot, extension)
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
        super::super::SearchSort::Relevance,
        RecordRankContext::default(),
    )
    .0
}

pub(crate) fn single_inferred_extension(tokens: &[QueryToken]) -> Option<String> {
    let [token] = tokens else { return None };
    let single = token.text.trim();
    (!token.quoted && single.starts_with('.') && !single.contains(' ') && !is_dotfile_query(single))
        .then(|| crate::cjk::fold_str(&single[1..]))
}

/// 纯文件名子串检索入口（支持扩展名快路径与服务端全量属性排序）；
/// 跨父目录与文件名联合匹配及目录展开统一由完整路径模式（`match_path = true`）负责。
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_index_tokens_with_sort(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    explicit_lock: bool,
    inferred_extension_exists: Option<bool>,
    sort: super::super::SearchSort,
) -> Vec<AdvancedSearchResult> {
    search_index_tokens_with_sort_and_ctx(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        explicit_lock,
        inferred_extension_exists,
        sort,
        RecordRankContext::default(),
    )
}

/// 允许外部注入 `RecordRankContext` 的纯文件名子串检索入口（供完整路径模式统一隐藏项降权尺度）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_index_tokens_with_sort_and_ctx(
    read: &CompactIndex,
    positive_tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    explicit_lock: bool,
    inferred_extension_exists: Option<bool>,
    sort: super::super::SearchSort,
    rank_ctx: RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    search_index_tokens_with_ordinals(
        read,
        positive_tokens,
        filter,
        max_results,
        case_sensitive,
        explicit_lock,
        inferred_extension_exists,
        sort,
        rank_ctx,
    )
    .0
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
    sort: super::super::SearchSort,
    rank_ctx: RecordRankContext,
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
    let targets_hidden = keywords_target_hidden(extension.is_some(), &keywords);

    let matches: Vec<(usize, f64)> = match (&extension, compiled_ext.as_ref()) {
        (Some(extension), Some(ext_matcher)) => scan_extension_only_matches(
            read,
            filter,
            max_results,
            sort,
            &rank_ctx,
            extension,
            ext_matcher,
        ),
        _ if keywords.is_empty() => {
            scan_filter_only_matches(read, filter, max_results, sort, &rank_ctx)
        }
        _ => {
            let mut req = NameSignature::default();
            for kw in &keywords {
                req = req.union(NameSignature::from_substring_query(kw));
            }
            let all_ascii = keywords.iter().all(|k| k.is_ascii());
            if sort != super::super::SearchSort::Relevance {
                super::super::rank_unique_names_sorted(read, filter, max_results, req, sort, |name, folded| {
                    matches_substring_keywords(
                        name,
                        folded,
                        &keywords,
                        &raw_keywords,
                        all_ascii,
                        case_sensitive,
                        explicit_lock,
                    )
                })
                .into_iter()
                .map(|c| (c.ordinal, 1.0))
                .collect()
            } else if targets_hidden {
                super::super::rank_unique_names(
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
                scan_keyword_matches_relevance(
                    read,
                    filter,
                    max_results,
                    &rank_ctx,
                    req,
                    &keywords,
                    &raw_keywords,
                    all_ascii,
                    case_sensitive,
                    explicit_lock,
                )
            }
        }
    };

    materialize_substring_results(read, matches, extension.is_some(), &keywords)
}

fn scan_extension_only_matches(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    sort: super::super::SearchSort,
    rank_ctx: &RecordRankContext,
    extension: &str,
    ext_matcher: &ExtMatcher,
) -> Vec<(usize, f64)> {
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
    if sort != super::super::SearchSort::Relevance {
        let mut top = super::super::top_k::TopK::new(max_results);
        super::super::eval_overlay_sorted(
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
        super::super::rank_ordered_slice_sorted(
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
        let mut top = super::super::top_k::TopK::new(max_results);
        super::super::eval_overlay_relevance(
            read,
            &mut top,
            req,
            filter.allow_dirs(),
            false,
            rank_ctx,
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
        super::super::rank_ordered_slice_relevance(
            read,
            &ranked,
            target_ids,
            Some(top),
            max_results,
            req,
            filter.allow_dirs(),
            false,
            true,
            rank_ctx,
            |meta| {
                let (hidden_demoted, adj) = meta.static_exact_key();
                RankScore::assemble_with_ctx(
                    MatchTier::FullExact,
                    0,
                    adj + dyn_bonus,
                    hidden_demoted,
                    rank_ctx,
                )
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

fn scan_filter_only_matches(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    sort: super::super::SearchSort,
    rank_ctx: &RecordRankContext,
) -> Vec<(usize, f64)> {
    // 纯否定过滤词（如 `!test` / `!.pdf`）在无正向筛选条件与无 `type:all` 时不返回全量文件
    if !filter.has_positive_filter() && !filter.has_explicit_type_all() {
        return Vec::new();
    }
    let passthrough = filter.is_passthrough();
    let store = read.record_store();
    if sort != super::super::SearchSort::Relevance {
        let total_records = store.len();
        if total_records >= super::super::pool::PAR_RECORDS_MIN {
            use rayon::prelude::*;
            use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

            let global_floor = AtomicU64::new(0);
            let chunk_size = super::super::pool::PAR_RECORDS_CHUNK;
            let num_chunks = total_records.div_ceil(chunk_size);
            let chunk_tops: Vec<super::super::top_k::TopK<'_, u64>> =
                super::super::pool::search_pool().install(|| {
                    (0..num_chunks)
                        .into_par_iter()
                        .map(|chunk_idx| {
                            let mut local: super::super::top_k::TopK<'_, u64> =
                                super::super::top_k::TopK::new(max_results);
                            let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                            let start_ord = chunk_idx * chunk_size;
                            let end_ord = (start_ord + chunk_size).min(total_records);
                            for ordinal in start_ord..end_ord {
                                let Some(hot) = store.get_hot(ordinal) else {
                                    continue;
                                };
                                let key = super::super::sort_key_for_store(store, ordinal, sort);
                                if key < floor_cache {
                                    continue;
                                }
                                if let Some(worst) = local.worst() {
                                    if key < worst.score {
                                        continue;
                                    }
                                }
                                if !passthrough
                                    && !filter.matches_hot_in(read, store, ordinal, hot, None)
                                {
                                    continue;
                                }
                                if let Some(view) =
                                    read.view(crate::compact_index::EntryId(ordinal))
                                {
                                    local.offer_path(ordinal, key, view);
                                    if let Some(worst) = local.worst() {
                                        if worst.score > floor_cache {
                                            global_floor
                                                .fetch_max(worst.score, AtomicOrdering::Relaxed);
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
            top.finish().into_iter().map(|c| (c.ordinal, 1.0)).collect()
        } else {
            let mut top: super::super::top_k::TopK<'_, u64> = super::super::top_k::TopK::new(max_results);
            for ordinal in 0..total_records {
                let Some(hot) = store.get_hot(ordinal) else {
                    continue;
                };
                let key = super::super::sort_key_for_store(store, ordinal, sort);
                if let Some(worst) = top.worst() {
                    if key < worst.score {
                        continue;
                    }
                }
                if !passthrough && !filter.matches_hot_in(read, store, ordinal, hot, None) {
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
        let dyn_bonus = rank_ctx.max_dynamic_bonus();
        let mut top = super::super::top_k::TopK::new(max_results);
        super::super::eval_overlay_relevance(
            read,
            &mut top,
            NameSignature::default(),
            filter.allow_dirs(),
            false,
            rank_ctx,
            |_name_id, name, _folded| Some(BaseNameScore::for_exact_fast_path(name)),
            |ordinal, hot, name| {
                passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(name))
            },
        );
        super::super::rank_ordered_slice_relevance(
            read,
            &ranked,
            ranked.ordered_all(),
            Some(top),
            max_results,
            NameSignature::default(),
            filter.allow_dirs(),
            false,
            true,
            rank_ctx,
            |meta| {
                let (hidden_demoted, adj) = meta.static_exact_key();
                RankScore::assemble_with_ctx(
                    MatchTier::FullExact,
                    0,
                    adj + dyn_bonus,
                    hidden_demoted,
                    rank_ctx,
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
}

/// 三阶段不相交上界分桶与精确早停：
/// Stage 1: Exact / StemExact 桶直达；
/// Stage 2: 首字节前缀桶（及 case_sensitive 特例表）上界剪枝；
/// Stage 3: 剩余词边界/子串/拼音上界剪枝并在阈值满足时立即停扫。
#[allow(clippy::too_many_arguments)]
fn scan_keyword_matches_relevance(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    rank_ctx: &RecordRankContext,
    req: NameSignature,
    keywords: &[String],
    raw_keywords: &[String],
    all_ascii: bool,
    case_sensitive: bool,
    explicit_lock: bool,
) -> Vec<(usize, f64)> {
    let ranked = read.ranked_handle();
    let query_view = read.query_view();
    let store = read.record_store();
    let passthrough = filter.is_passthrough();
    let allow_dirs = filter.allow_dirs();
    let has_sig = req != NameSignature::default();
    let dyn_bonus = rank_ctx.max_dynamic_bonus();
    let k = keywords.len();
    let stage1_col_plan = has_sig
        .then(|| crate::compact_index::ColumnarQueryPlan::compile(ranked.col_sigs(), req));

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
        for kw in keywords {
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
    let mut top = super::super::top_k::TopK::new(max_results);
    super::super::eval_overlay_relevance(
        read,
        &mut top,
        req,
        allow_dirs,
        false,
        rank_ctx,
        |_name_id, name, folded| {
            score_name_rank(
                name,
                folded,
                keywords,
                raw_keywords,
                all_ascii,
                case_sensitive,
                explicit_lock,
            )
        },
        |ordinal, hot, n| passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n)),
    );
    for &name_id in exact_candidates {
        if has_overlay && query_view.is_overlay_name(name_id) {
            continue;
        }
        if has_sig && !query_view.matches_sig(name_id, req, stage1_col_plan.as_ref()) {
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
            keywords,
            raw_keywords,
            all_ascii,
            case_sensitive,
            explicit_lock,
        ) else {
            continue;
        };
        let exact_upper = super::super::exact_upper_with_meta(base, meta, allow_dirs, false, rank_ctx);
        if let Some(worst) = top.worst() {
            if exact_upper < worst.score || (exact_upper == worst.score && name > worst.name()) {
                continue;
            }
        }
        super::super::scan_csr_bucket_relevance(
            read,
            store,
            bucket,
            name,
            base,
            false,
            rank_ctx,
            &mut top,
            |ordinal, hot, n| {
                passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
            },
        );
    }

    // Stage 2: Prefix（按首字节去重扫描不相交 head_buckets，plus case_sensitive 特例名）
    let mut stage2_heads: Vec<u8> = Vec::with_capacity(k);
    for kw in keywords {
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
        RankScore::assemble_with_ctx(
            MatchTier::Prefix,
            max_prefix_sub,
            adj + max_prefix_bonus,
            hid,
            rank_ctx,
        )
    };

    for &h in &stage2_heads {
        let bucket_ids = ranked.head_bucket(h);
        if bucket_ids.is_empty() {
            continue;
        }
        if bucket_ids.len() >= super::super::pool::PAR_UNIQUE_NAMES_MIN
            && bucket_ids.len() * 4 >= ranked.len()
            && req != NameSignature::default()
        {
            top = super::super::rank_ranked_names_relevance_columnar(
                read,
                &ranked,
                Some(top),
                max_results,
                req,
                allow_dirs,
                false,
                true,
                rank_ctx,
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
                        keywords,
                        raw_keywords,
                        all_ascii,
                        case_sensitive,
                        explicit_lock,
                    )
                },
                |ordinal, hot, n| {
                    passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                },
            );
        } else {
            top = super::super::rank_ordered_slice_relevance(
                read,
                &ranked,
                crate::compact_index::OrderedNameIds::Slice(bucket_ids),
                Some(top),
                max_results,
                req,
                allow_dirs,
                false,
                true,
                rank_ctx,
                stage2_upper,
                |name_id, name, folded| {
                    if exact_candidates.binary_search(&name_id).is_ok() {
                        return None;
                    }
                    score_name_rank(
                        name,
                        folded,
                        keywords,
                        raw_keywords,
                        all_ascii,
                        case_sensitive,
                        explicit_lock,
                    )
                },
                |ordinal, hot, n| {
                    passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
                },
            );
        }
    }

    let anomalies = ranked.case_sensitive_head_anomalies();
    let mut sorted_anomalies: Vec<u32> = Vec::new();
    if case_sensitive && !anomalies.is_empty() {
        top = super::super::rank_ordered_slice_relevance(
            read,
            &ranked,
            crate::compact_index::OrderedNameIds::Slice(anomalies),
            Some(top),
            max_results,
            req,
            allow_dirs,
            false,
            true,
            rank_ctx,
            stage2_upper,
            |name_id, name, folded| {
                let head = ranked.name_meta(name_id).folded_head;
                if stage2_heads.contains(&head) || exact_candidates.binary_search(&name_id).is_ok() {
                    return None;
                }
                score_name_rank(
                    name,
                    folded,
                    keywords,
                    raw_keywords,
                    all_ascii,
                    case_sensitive,
                    explicit_lock,
                )
            },
            |ordinal, hot, n| {
                passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n))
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
        RankScore::assemble_with_ctx(
            MatchTier::WordBoundary,
            max_wb_sub,
            adj + max_wb_bonus,
            hid,
            rank_ctx,
        )
    };
    let check_anomalies = case_sensitive && !anomalies.is_empty();
    let use_anomaly_bs = !sorted_anomalies.is_empty();

    top = super::super::rank_ranked_names_relevance_columnar(
        read,
        &ranked,
        Some(top),
        max_results,
        req,
        allow_dirs,
        false,
        true,
        rank_ctx,
        stage3_upper,
        |name_id, name, folded| {
            let head = ranked.name_meta(name_id).folded_head;
            if stage2_heads.contains(&head) || exact_candidates.binary_search(&name_id).is_ok() {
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
                keywords,
                raw_keywords,
                all_ascii,
                case_sensitive,
                explicit_lock,
            )
        },
        |ordinal, hot, n| passthrough || filter.matches_hot_in(read, store, ordinal, hot, Some(n)),
    );

    top.finish()
        .into_iter()
        .map(|c| (c.ordinal, c.score.to_f64()))
        .collect()
}

fn materialize_substring_results(
    read: &CompactIndex,
    matches: Vec<(usize, f64)>,
    has_extension: bool,
    keywords: &[String],
) -> (Vec<AdvancedSearchResult>, Vec<usize>) {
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
            let match_positions = if has_extension || keywords.is_empty() {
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
