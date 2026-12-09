//! 完整路径匹配模式（`match_path = true`）双通道检索引擎。
//!
//! 在不改动 `v7` 磁盘格式与默认文件名快速路径的前提下，结合目录树并行 DFS 评估与惰性 `ParentCsr`：
//! 1. 通道 1 沿用既有 `RankedIndex`/列式签名文件名引擎，保障文件名命中优先与广匹配亚毫秒早停；
//! 2. 通道 2 在目录树上以子树继承方式一次评估全部唯一目录，经 `ParentCsr` 定向收获多词跨路径+文件名联合命中
//!    与纯父路径展开条目，按 `MatchTier::PathOnly` 与目录深度上界提前剪枝，兼顾百万级索引毫秒级响应与高亮准确性。

use std::collections::{HashMap, HashSet};

use glob_match::glob_match;
use regex::RegexBuilder;

use super::disjunction::{merge_highlight_spans, DisjunctionQuery};
use super::filter::QueryToken;
use super::ranking::{
    self, is_app_bundle_name, BaseNameScore, MatchTier, RankScore, RecordRankContext,
    PATH_BONUS_ANCESTOR, PATH_BONUS_DIRECT,
};
use super::top_k::TopK;
use super::{
    cmp_advanced_by_sort, map_norm_span_to_orig, sort_key_for_store, AdvancedSearchResult,
    CompiledRecordFilter, SearchMode, SearchSort,
};
use crate::compact_index::{split_path, CompactIndex, EntryId};
use crate::string_pool::find_ascii_ignore_case;

const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
struct TermSpec {
    raw: String,
    needle: String,
    is_ascii: bool,
    has_slash: bool,
    /// 对含 `/` 的词元按最后一个 `/` 拆分为 `(dir_prefix_with_slash, name_suffix)`。
    /// 当 `full = parent + name` 跨斜杠命中该词元时，必等价于 `parent` 以 `dir_prefix` 结尾且 `name` 以 `name_suffix` 开头。
    slash_dir_suffix: String,
    slash_name_prefix: String,
}

impl TermSpec {
    fn from_token(token: &QueryToken, case_sensitive: bool) -> Option<Self> {
        let clean = token.text.as_str();
        if clean.is_empty() {
            return None;
        }
        let raw = crate::cjk::normalize_nfc_cow(clean).into_owned();
        let needle = if case_sensitive {
            crate::cjk::normalize_and_simplify_cow(clean).into_owned()
        } else {
            crate::cjk::fold_str(clean)
        };
        let is_ascii = needle.is_ascii();
        let has_slash = needle.contains('/');
        let (slash_dir_suffix, slash_name_prefix) = if let Some(pos) = needle.rfind('/') {
            (needle[..=pos].to_string(), needle[pos + 1..].to_string())
        } else {
            (String::new(), String::new())
        };
        Some(Self {
            raw,
            needle,
            is_ascii,
            has_slash,
            slash_dir_suffix,
            slash_name_prefix,
        })
    }
}

#[inline]
fn parent_display(parent: &str) -> &str {
    if parent.len() > 1 {
        parent.strip_suffix('/').unwrap_or(parent)
    } else {
        parent
    }
}

#[inline]
fn last_segment(parent: &str) -> &str {
    let disp = parent_display(parent);
    disp.rsplit('/').next().unwrap_or(disp)
}

#[inline]
fn text_contains_needle(text: &str, needle: &str, needle_ascii: bool, case_sensitive: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_ascii {
        if case_sensitive {
            return text.contains(needle);
        }
        return find_ascii_ignore_case(text.as_bytes(), needle.as_bytes()).is_some();
    }
    if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(text).contains(needle)
    } else {
        crate::cjk::fold_cow(text).contains(needle)
    }
}

#[inline]
fn text_ends_with_needle(text: &str, needle: &str, needle_ascii: bool, case_sensitive: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_ascii {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        if tb.len() < nb.len() {
            return false;
        }
        let tail = &tb[tb.len() - nb.len()..];
        return if case_sensitive {
            tail == nb
        } else {
            tail.eq_ignore_ascii_case(nb)
        };
    }
    if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(text).ends_with(needle)
    } else {
        crate::cjk::fold_cow(text).ends_with(needle)
    }
}

#[inline]
fn text_starts_with_needle(text: &str, needle: &str, needle_ascii: bool, case_sensitive: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_ascii {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        if tb.len() < nb.len() {
            return false;
        }
        let head = &tb[..nb.len()];
        return if case_sensitive {
            head == nb
        } else {
            head.eq_ignore_ascii_case(nb)
        };
    }
    if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(text).starts_with(needle)
    } else {
        crate::cjk::fold_cow(text).starts_with(needle)
    }
}

/// 在原始文本中定位一组子串词元的 UTF-8 字节高亮区间（自动处理 ASCII 大小写无关与 CJK 折叠偏移映射）。
fn find_substring_spans(text: &str, terms: &[TermSpec], case_sensitive: bool) -> Vec<(usize, usize)> {
    if text.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let text_ascii = text.is_ascii();
    let norm_buf = (!text_ascii || !case_sensitive).then(|| {
        if case_sensitive {
            crate::cjk::normalize_and_simplify_cow(text)
        } else {
            crate::cjk::fold_cow(text)
        }
    });

    for term in terms {
        if term.needle.is_empty() {
            continue;
        }
        if text_ascii && term.is_ascii {
            let tb = text.as_bytes();
            let nb = term.needle.as_bytes();
            let mut offset = 0usize;
            while offset + nb.len() <= tb.len() {
                let rel = if case_sensitive {
                    text[offset..].find(&term.needle)
                } else {
                    find_ascii_ignore_case(&tb[offset..], nb)
                };
                let Some(pos) = rel else {
                    break;
                };
                let start = offset + pos;
                let end = start + nb.len();
                spans.push((start, end));
                offset = end;
            }
        } else if let Some(norm) = norm_buf.as_deref() {
            let mut offset = 0usize;
            while let Some(pos) = norm[offset..].find(&term.needle) {
                let n_start = offset + pos;
                let n_end = n_start + term.needle.len();
                if let Some(orig) = map_norm_span_to_orig(text, norm, n_start, n_end) {
                    spans.push(orig);
                }
                offset = n_end;
            }
        }
    }
    merge_highlight_spans(spans, text.len())
}

/// 针对跨 `parent + name` 边界命中的含 `/` 词元，拆出父路径尾部与文件名头部的高亮区间。
fn compute_full_path_highlights(
    parent: &str,
    name: &str,
    terms: &[TermSpec],
    case_sensitive: bool,
) -> (Vec<(usize, usize)>, Vec<(usize, usize)>) {
    let p_disp = parent_display(parent);
    let mut name_spans = find_substring_spans(name, terms, case_sensitive);
    let mut parent_spans = find_substring_spans(p_disp, terms, case_sensitive);

    if terms.iter().any(|t| t.has_slash) {
        let mut full = String::with_capacity(parent.len() + name.len());
        full.push_str(parent);
        full.push_str(name);
        let slash_terms: Vec<TermSpec> = terms.iter().filter(|t| t.has_slash).cloned().collect();
        let full_spans = find_substring_spans(&full, &slash_terms, case_sensitive);
        let p_len = parent.len();
        let p_disp_len = p_disp.len();
        for (s, e) in full_spans {
            if s < p_disp_len {
                let pe = e.min(p_disp_len);
                if s < pe {
                    parent_spans.push((s, pe));
                }
            }
            if e > p_len {
                let ns = s.saturating_sub(p_len);
                let ne = e - p_len;
                if ns < ne && ne <= name.len() {
                    name_spans.push((ns, ne));
                }
            }
        }
        name_spans = merge_highlight_spans(name_spans, name.len());
        parent_spans = merge_highlight_spans(parent_spans, p_disp.len());
    }

    (name_spans, parent_spans)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirTermEval {
    /// 已在父路径中命中的词元位图（仅覆盖前 64 个词元）。
    matched_mask: u64,
    /// 对含 `/` 的词元：父路径尾部满足 `slash_dir_suffix`，待在通道 2 验证文件名以 `slash_name_prefix` 开头。
    boundary_mask: u64,
    /// 末尾目录段是否直接命中词元（用于区分直接子项 `PATH_BONUS_DIRECT` 与更深层后代 `PATH_BONUS_ANCESTOR`）。
    is_direct: bool,
}

/// 在 `DirTree` 上并行 DFS 评估唯一父目录集合。
fn eval_dirs_parallel<T: Copy + Send>(
    read: &CompactIndex,
    keep: impl Fn(T) -> bool + Sync,
    eval: impl Fn(&str) -> (T, bool) + Sync,
) -> Vec<(u32, T)> {
    let parent_slots = read.parent_slot_len();
    if parent_slots == 0 {
        return Vec::new();
    }
    if parent_slots >= super::pool::PAR_PARENTS_MIN {
        use rayon::prelude::*;
        let max_chunk = (parent_slots / (rayon::current_num_threads().max(2) * 4)).max(2_048);
        let chunks = read.dfs_subtree_chunks(max_chunk);
        let chunk_hits: Vec<Vec<(u32, T)>> = super::pool::search_pool().install(|| {
            chunks
                .into_par_iter()
                .map(|(s, e)| {
                    let mut local = Vec::new();
                    let mut eval_ref = |p: &str| eval(p);
                    read.eval_dfs_collect_chunk(s, e, &keep, &mut eval_ref, &mut local);
                    local
                })
                .collect()
        });
        let total: usize = chunk_hits.iter().map(Vec::len).sum();
        let mut merged = Vec::with_capacity(total);
        for part in chunk_hits {
            merged.extend(part);
        }
        merged
    } else {
        let mut hits = Vec::new();
        let chunks = read.dfs_subtree_chunks(parent_slots.max(1));
        let mut eval_ref = |p: &str| eval(p);
        for (s, e) in chunks {
            read.eval_dfs_collect_chunk(s, e, &keep, &mut eval_ref, &mut hits);
        }
        hits
    }
}

#[inline]
fn eval_parent_against_terms(
    parent: &str,
    terms: &[TermSpec],
    all_mask: u64,
    case_sensitive: bool,
) -> (DirTermEval, bool) {
    let mut matched_mask = 0u64;
    let mut boundary_mask = 0u64;
    let last_seg = last_segment(parent);
    let mut direct_hit = false;

    for (idx, term) in terms.iter().enumerate() {
        if idx >= 64 {
            break;
        }
        let bit = 1u64 << idx;
        if text_contains_needle(parent, &term.needle, term.is_ascii, case_sensitive) {
            matched_mask |= bit;
            if !term.has_slash {
                if text_contains_needle(last_seg, &term.needle, term.is_ascii, case_sensitive) {
                    direct_hit = true;
                }
            } else {
                let trim_pat = term.needle.trim_end_matches('/');
                if text_ends_with_needle(parent_display(parent), trim_pat, term.is_ascii, case_sensitive)
                {
                    direct_hit = true;
                }
            }
        } else if term.has_slash
            && !term.slash_name_prefix.is_empty()
            && text_ends_with_needle(parent, &term.slash_dir_suffix, term.is_ascii, case_sensitive)
        {
            boundary_mask |= bit;
            direct_hit = true;
        }
    }

    let full_hit = matched_mask == all_mask && all_mask != 0;
    // 全词元已在祖先段命中且当前末段未再直接命中时，所有更深后代均为祖先命中，可直接整棵子树 O(1) 继承。
    let inherit_subtree = full_hit && !direct_hit && parent.len() > 1;
    (
        DirTermEval {
            matched_mask,
            boundary_mask,
            is_direct: direct_hit,
        },
        inherit_subtree,
    )
}

#[inline]
fn strip_scope_tokens(tokens: &[QueryToken]) -> Vec<QueryToken> {
    tokens
        .iter()
        .filter(|t| !(!t.quoted && t.text.starts_with("in:")))
        .cloned()
        .collect()
}

/// 将通道 2 命中的有序候选物化为 `AdvancedSearchResult` 并计算高亮，再与通道 1 结果归并排序。
fn merge_channel_results(
    mut channel1: Vec<AdvancedSearchResult>,
    channel2: Vec<AdvancedSearchResult>,
    max_results: usize,
    sort: SearchSort,
) -> Vec<AdvancedSearchResult> {
    if channel2.is_empty() {
        if channel1.len() > max_results {
            channel1.truncate(max_results);
        }
        return channel1;
    }
    channel1.extend(channel2);
    channel1.sort_by(|a, b| cmp_advanced_by_sort(a, b, sort));
    channel1.truncate(max_results);
    channel1
}

/// 在完整路径模式下将隐藏文件或隐藏目录祖先的通道 1 命中整体降权至 `[0.10, 0.30]`，
/// 保持隐藏项内部原有的精确/前缀/词边界/子串顺序不变，同时严格低于可见跨路径命中（`~0.40`）
/// 与可见纯父路径展开（`~0.35`），避免隐藏目录中的文件名命中越级排在可见直属子项之前。
fn demote_hidden_channel1_results(
    channel1: &mut [AdvancedSearchResult],
    targets_hidden: bool,
    sort: SearchSort,
) {
    if targets_hidden || sort != SearchSort::Relevance {
        return;
    }
    let mut demoted_any = false;
    for res in channel1.iter_mut() {
        let parent = split_path(&res.entry.path).0;
        if ranking::is_record_hidden(&res.entry.name, parent) {
            res.score = 0.10 + res.score.clamp(0.0, 1.0) * 0.20;
            demoted_any = true;
        }
    }
    if demoted_any {
        channel1.sort_by(|a, b| cmp_advanced_by_sort(a, b, sort));
    }
}

/// 完整路径子串 / 多词检索（支持普通词、多词跨路径与文件名联合、含 `/` 词元展开与 `in:` 正交叠加）。
#[allow(clippy::too_many_arguments)]
pub(super) fn search_substring_full_path(
    read: &CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    single_extension_exists: Option<bool>,
    sort: SearchSort,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }
    let content_tokens = strip_scope_tokens(tokens);
    if content_tokens.is_empty() {
        return super::substring::search_index_tokens_with_sort(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
        );
    }

    let terms: Vec<TermSpec> = content_tokens
        .iter()
        .filter_map(|t| TermSpec::from_token(t, is_case_sensitive))
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }

    let has_any_slash = terms.iter().any(|t| t.has_slash);
    let targets_hidden = terms
        .iter()
        .any(|t| t.raw.starts_with('.') || t.raw.contains("/."));

    // 1. 通道 1：无含 `/` 词元时先走纯文件名亚毫秒引擎，召回全部全词元均在文件名命中的条目。
    let mut channel1 = if !has_any_slash {
        super::substring::search_index_tokens_with_sort(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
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
    demote_hidden_channel1_results(&mut channel1, targets_hidden, sort);

    // 广匹配精确早停：相关度排序下若通道 1 已填满 max_results，且最差项严格优于通道 2 的理论最高分，
    // 直接跳过目录树 DFS 与 ParentCsr 构建（例如搜 `test` 时维持亚毫秒级延迟）。
    if sort == SearchSort::Relevance && channel1.len() >= max_results && !has_any_slash {
        let ch1_worst_f64 = channel1
            .last()
            .map_or(0.0, |r| r.score);
        let ch2_max_score = if terms.len() == 1 {
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true).to_f64()
        } else {
            // 多词场景下通道 2a 可产生混合父+名命中（MatchTier::Fuzzy, sub_tier = 2）
            RankScore::assemble(MatchTier::Fuzzy, 2, 59_999, false).to_f64()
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
        );
    }

    let all_mask: u64 = if terms.len() == 64 {
        u64::MAX
    } else {
        (1u64 << terms.len()) - 1
    };

    // 2. 并行 DFS 评估全部唯一父目录
    let dir_hits = eval_dirs_parallel(
        read,
        |ev: DirTermEval| ev.matched_mask != 0 || ev.boundary_mask != 0,
        |parent| eval_parent_against_terms(parent, &terms, all_mask, is_case_sensitive),
    );

    let mut full_dirs: Vec<(u32, bool, usize, bool)> = Vec::new();
    let mut partial_dirs: Vec<(u32, DirTermEval, usize, bool)> = Vec::new();
    for (pid, ev) in dir_hits {
        if !filter.allows_parent_id(pid) || read.parent_ref_count(pid) == 0 {
            continue;
        }
        let (depth, is_hidden_parent) = read.parent_meta(pid);
        if ev.matched_mask == all_mask {
            full_dirs.push((pid, ev.is_direct, depth, is_hidden_parent));
        } else if (ev.matched_mask | ev.boundary_mask) != 0 {
            // 仅当缺失的非斜杠词元有希望由文件名补齐、或存在跨斜杠边界候选时才保留该部分命中目录
            let missing_mask = all_mask & !ev.matched_mask;
            let unresolvable_slash = (0..terms.len()).any(|i| {
                let bit = 1u64 << i;
                (missing_mask & bit) != 0
                    && terms[i].has_slash
                    && (ev.boundary_mask & bit) == 0
            });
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
    let rank_ctx = RecordRankContext::default();
    let ch1_worst_score_f64 = if sort == SearchSort::Relevance && channel1.len() >= max_results {
        Some(channel1.last().map_or(0.0, |r| r.score))
    } else {
        None
    };

    let mut top_rel: TopK<'_, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'_, u64> = TopK::new(max_results);
    let mut best_scores: HashMap<usize, RankScore> = HashMap::new();

    // 3a. 通道 2a：多词跨路径+文件名联合命中 & 含 `/` 跨父目录/文件名边界命中
    for &(pid, ev, depth, is_hidden_parent) in &partial_dirs {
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
            let mut matched_all_missing = true;
            let mut name_match_len = 0usize;
            for (i, term) in terms.iter().enumerate() {
                let bit = 1u64 << i;
                if (missing_mask & bit) == 0 {
                    continue;
                }
                let ok = if term.has_slash {
                    (ev.boundary_mask & bit) != 0
                        && text_starts_with_needle(
                            name,
                            &term.slash_name_prefix,
                            term.is_ascii,
                            is_case_sensitive,
                        )
                } else {
                    text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive)
                };
                if !ok {
                    matched_all_missing = false;
                    break;
                }
                name_match_len += if term.has_slash {
                    term.slash_name_prefix.len()
                } else {
                    term.needle.len()
                };
            }
            if !matched_all_missing {
                continue;
            }
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            if !seen_paths.is_empty() && seen_paths.contains(view.materialize().path.as_str()) {
                continue;
            }

            if sort == SearchSort::Relevance {
                let extra = if ev.is_direct {
                    PATH_BONUS_DIRECT
                } else {
                    PATH_BONUS_ANCESTOR
                };
                let base = if terms.len() == 1 && terms[0].has_slash {
                    // 单含 `/` 跨边界命中（如 `lokii/src` 命中文件夹 `lokii/src` 自身）
                    let exact = name.len() == terms[0].slash_name_prefix.len();
                    BaseNameScore::for_tier_only(
                        name,
                        if exact {
                            MatchTier::FullExact
                        } else {
                            MatchTier::Prefix
                        },
                        0,
                    )
                } else {
                    let coverage_bonus = (name_match_len.min(64) as i64) * 120;
                    BaseNameScore::for_hybrid_parent_name(name, ev.is_direct, coverage_bonus)
                };
                let score = ranking::score_record_with_meta(
                    base,
                    hot.is_dir,
                    depth,
                    is_hidden_parent,
                    &rank_ctx,
                    targets_hidden,
                    extra,
                );
                if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                    continue;
                }
                let (inserted, evicted) = top_rel.offer_path_tracked(ord, score, view);
                if inserted {
                    best_scores.insert(ord, score);
                    if let Some(ev_ord) = evicted {
                        best_scores.remove(&ev_ord);
                    }
                }
            } else {
                let key = sort_key_for_store(store, ord, sort);
                top_sort.offer_path(ord, key, view);
            }
        }
    }

    // 3b. 通道 2b：全词元已在父路径命中的目录展开（按目录理论分上界单调降序排列，严格支持早停）。
    // 多词场景下（如 `thinkpad t23`），父目录已包含全部词元时，若子项文件名本身也命中了部分词元（如 `T23W2KGR1.iso`），
    // 按跨路径+文件名混合档位给分，使其自然排在纯父路径后代（如 `modified packages.txt`）之前。
    let multi_term = terms.len() > 1;
    let mut full_dirs_ranked: Vec<(RankScore, u32, bool, usize, bool)> = full_dirs
        .into_iter()
        .map(|(pid, is_direct, depth, is_hidden_parent)| {
            let dir_upper = if multi_term {
                let extra = if is_direct {
                    PATH_BONUS_DIRECT
                } else {
                    PATH_BONUS_ANCESTOR
                };
                ranking::score_record_with_meta(
                    BaseNameScore::for_hybrid_parent_name("a", is_direct, 64 * 120),
                    true,
                    depth,
                    is_hidden_parent,
                    &rank_ctx,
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
                )
            };
            (dir_upper, pid, is_direct, depth, is_hidden_parent)
        })
        .collect();
    if sort == SearchSort::Relevance {
        full_dirs_ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }

    for &(dir_upper, pid, is_direct, depth, is_hidden_parent) in &full_dirs_ranked {
        if sort == SearchSort::Relevance {
            if ch1_worst_score_f64.is_some_and(|w| dir_upper.to_f64() < w) {
                break;
            }
            if let Some(worst) = top_rel.worst() {
                if dir_upper < worst.score {
                    break;
                }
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
            if sort == SearchSort::Relevance {
                let is_hidden = is_hidden_parent || name.starts_with('.');
                let mut partial_name_match_len = 0usize;
                if multi_term {
                    for term in &terms {
                        if !term.has_slash
                            && text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive)
                        {
                            partial_name_match_len += term.needle.len();
                        }
                    }
                }
                let score = if partial_name_match_len > 0 {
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
                        &rank_ctx,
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
                    )
                };
                if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                    continue;
                }
                if let Some(worst) = top_rel.worst() {
                    if score < worst.score {
                        continue;
                    }
                }
                let Some(view) = read.view(EntryId(ord)) else {
                    continue;
                };
                if !seen_paths.is_empty() && seen_paths.contains(view.materialize().path.as_str()) {
                    continue;
                }
                let (inserted, evicted) = top_rel.offer_path_tracked(ord, score, view);
                if inserted {
                    best_scores.insert(ord, score);
                    if let Some(ev_ord) = evicted {
                        best_scores.remove(&ev_ord);
                    }
                }
            } else {
                let key = sort_key_for_store(store, ord, sort);
                if let Some(worst) = top_sort.worst() {
                    if key < worst.score {
                        continue;
                    }
                }
                let Some(view) = read.view(EntryId(ord)) else {
                    continue;
                };
                if !seen_paths.is_empty() && seen_paths.contains(view.materialize().path.as_str()) {
                    continue;
                }
                top_sort.offer_path(ord, key, view);
            }
        }
    }

    // 3c. 少量原始路径记录（如根目录 `"/"` 或 `name != basename(path)` 的原始路径项）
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
        if !terms.iter().all(|t| {
            text_contains_needle(raw_path, &t.needle, t.is_ascii, is_case_sensitive)
                || (!t.has_slash
                    && text_contains_needle(view.name, &t.needle, t.is_ascii, is_case_sensitive))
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
                    &rank_ctx,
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
                )
            };
            let (inserted, evicted) = top_rel.offer_path_tracked(ord, score, view);
            if inserted {
                best_scores.insert(ord, score);
                if let Some(ev_ord) = evicted {
                    best_scores.remove(&ev_ord);
                }
            }
        } else {
            let key = sort_key_for_store(store, ord, sort);
            top_sort.offer_path(ord, key, view);
        }
    }

    // 4. 仅对通道 2 最终胜出项物化与计算高亮，再与通道 1 归并
    let ch2_ordinals: Vec<(usize, f64)> = if sort == SearchSort::Relevance {
        top_rel
            .finish()
            .into_iter()
            .map(|c| {
                let s = best_scores.get(&c.ordinal).copied().unwrap_or(c.score);
                (c.ordinal, s.to_f64())
            })
            .collect()
    } else {
        top_sort
            .finish()
            .into_iter()
            .map(|c| (c.ordinal, 0.5))
            .collect()
    };

    let mut channel2 = Vec::with_capacity(ch2_ordinals.len());
    for (ord, score) in ch2_ordinals {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let parent = split_path(&entry.path).0;
        let (match_positions, parent_match_positions) =
            compute_full_path_highlights(parent, &entry.name, &terms, is_case_sensitive);
        channel2.push(AdvancedSearchResult {
            entry,
            score,
            match_positions,
            parent_match_positions,
            search_mode: SearchMode::Substring,
        });
    }

    merge_channel_results(channel1, channel2, max_results, sort)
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
        if !terms
            .iter()
            .all(|t| text_contains_needle(&entry.path, &t.needle, t.is_ascii, is_case_sensitive))
        {
            continue;
        }
        let (parent, name) = split_path(&entry.path);
        let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
        let score = ranking::score_path_only_record(
            hot.is_dir,
            is_app_bundle_name(name),
            depth,
            is_hidden_parent || name.starts_with('.'),
            targets_hidden,
            false,
        )
        .to_f64();
        let (match_positions, parent_match_positions) =
            compute_full_path_highlights(parent, name, terms, is_case_sensitive);
        channel2.push(AdvancedSearchResult {
            entry,
            score,
            match_positions,
            parent_match_positions,
            search_mode: SearchMode::Substring,
        });
    }
    merge_channel_results(channel1, channel2, max_results, sort)
}

/// 将单通配符模式规范化为用于完整路径/目录段匹配的模式。
fn prepare_wildcard_pattern(raw: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(raw).into_owned()
    } else {
        crate::cjk::fold_str(raw)
    }
}

/// 判断通配符模式是否为纯文件名后缀约束（如 `*.rs`）：无 `/` 且仅首部 `*`，文件名匹配已等价覆盖完整路径。
fn is_pure_suffix_glob(pat: &str) -> bool {
    if !pat.starts_with('*') || pat.contains('/') {
        return false;
    }
    let rest = pat.trim_start_matches('*');
    !rest.is_empty() && !super::wildcard::has_glob_meta(rest) && rest.starts_with('.')
}

/// 构造含 `/` 通配符的完整路径 glob（无前导 `/` 或 `**` 时补全 `**/`；尾随 `/` 自动补全 `**` 以匹配子项）。
fn to_full_path_slash_glob(pat: &str) -> String {
    let with_prefix = if pat.starts_with('/') || pat.starts_with("**") {
        pat.to_string()
    } else {
        format!("**/{pat}")
    };
    if with_prefix.ends_with('/') {
        format!("{with_prefix}**")
    } else {
        with_prefix
    }
}

/// 将含 `/` 或 `**` 的路径 glob 翻译为线性时间正则，避免外部 glob 引擎在 `**/*...` 遇到前缀重合目录时的回溯漏匹配。
fn glob_body_to_regex(pat: &str, out: &mut String) {
    let chars: Vec<char> = pat.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                out.push_str(&regex::escape(&chars[i + 1].to_string()));
                i += 2;
            }
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    while i + 1 < chars.len() && chars[i + 1] == '*' {
                        i += 1;
                    }
                    if i + 1 < chars.len() && chars[i + 1] == '/' {
                        out.push_str("(?:.*/)?");
                        i += 2;
                    } else {
                        out.push_str(".*");
                        i += 1;
                    }
                } else {
                    out.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                out.push_str("[^/]");
                i += 1;
            }
            '[' => {
                if let Some(close_rel) = chars[i + 1..].iter().position(|&c| c == ']') {
                    let close = i + 1 + close_rel;
                    out.push('[');
                    let mut j = i + 1;
                    if j < close && (chars[j] == '!' || chars[j] == '^') {
                        out.push('^');
                        j += 1;
                    }
                    while j < close {
                        if chars[j] == '\\' && j + 1 < close {
                            out.push('\\');
                            out.push(chars[j + 1]);
                            j += 2;
                        } else {
                            out.push(chars[j]);
                            j += 1;
                        }
                    }
                    out.push(']');
                    i = close + 1;
                } else {
                    out.push_str(r"\[");
                    i += 1;
                }
            }
            '{' => {
                if let Some(close_rel) = chars[i + 1..].iter().position(|&c| c == '}') {
                    let close = i + 1 + close_rel;
                    let inner: String = chars[i + 1..close].iter().collect();
                    out.push_str("(?:");
                    for (idx, part) in inner.split(',').enumerate() {
                        if idx > 0 {
                            out.push('|');
                        }
                        glob_body_to_regex(part, out);
                    }
                    out.push(')');
                    i = close + 1;
                } else {
                    out.push_str(r"\{");
                    i += 1;
                }
            }
            c => {
                let mut buf = [0u8; 4];
                out.push_str(&regex::escape(c.encode_utf8(&mut buf)));
                i += 1;
            }
        }
    }
}

fn compile_path_glob_regex(pat: &str, case_sensitive: bool) -> Option<regex::Regex> {
    let mut re_str = String::with_capacity(pat.len() * 2 + 2);
    re_str.push('^');
    glob_body_to_regex(pat, &mut re_str);
    re_str.push('$');
    RegexBuilder::new(&re_str)
        .case_insensitive(!case_sensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .ok()
}

#[inline]
fn regex_glob_matches_text(re: &regex::Regex, text: &str, case_sensitive: bool) -> bool {
    if text.is_ascii() {
        return re.is_match(text);
    }
    if case_sensitive {
        re.is_match(crate::cjk::normalize_and_simplify_cow(text).as_ref())
    } else {
        re.is_match(crate::cjk::fold_cow(text).as_ref())
    }
}

#[inline]
fn glob_matches_text(pattern: &str, text: &str, case_sensitive: bool) -> bool {
    if text.is_ascii() && pattern.is_ascii() {
        if case_sensitive || !text.bytes().any(|b| b.is_ascii_uppercase()) {
            return glob_match(pattern, text);
        }
        let lower = text.to_ascii_lowercase();
        return glob_match(pattern, &lower);
    }
    if case_sensitive {
        glob_match(pattern, crate::cjk::normalize_and_simplify_cow(text).as_ref())
    } else {
        glob_match(pattern, crate::cjk::fold_cow(text).as_ref())
    }
}

/// 判断无 `/` 通配符（如 `*docs*`、`docs*`、`a?b`）是否命中父路径的某个目录段。
#[inline]
fn parent_segment_matches_glob(pattern: &str, parent: &str, case_sensitive: bool) -> (bool, bool) {
    let disp = parent_display(parent);
    let mut matched = false;
    let mut direct = false;
    let last = last_segment(parent);
    if !last.is_empty() && glob_matches_text(pattern, last, case_sensitive) {
        return (true, true);
    }
    for seg in disp.split('/') {
        if !seg.is_empty() && glob_matches_text(pattern, seg, case_sensitive) {
            matched = true;
            direct = false;
            break;
        }
    }
    (matched, direct)
}

/// 提取通配符中的所有非通配字面量片段用于高亮显示。
fn wildcard_highlight_terms(patterns: &[String], case_sensitive: bool) -> Vec<TermSpec> {
    let mut out = Vec::new();
    for pat in patterns {
        for seg in pat.split(['*', '?', '[', ']', '{', '}', '/']) {
            if !seg.is_empty() {
                let raw = crate::cjk::normalize_nfc_cow(seg).into_owned();
                let needle = if case_sensitive {
                    crate::cjk::normalize_and_simplify_cow(seg).into_owned()
                } else {
                    crate::cjk::fold_str(seg)
                };
                let is_ascii = needle.is_ascii();
                out.push(TermSpec {
                    raw,
                    needle,
                    is_ascii,
                    has_slash: false,
                    slash_dir_suffix: String::new(),
                    slash_name_prefix: String::new(),
                });
            }
        }
    }
    out
}

/// 完整路径通配符检索：纯后缀通配符（`*.rs`）走既有快速路径；其余通配符结合目录树 DFS 与 `ParentCsr` 评估完整路径。
pub(super) fn search_wildcard_full_path(
    read: &CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    sort: SearchSort,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }
    let content_tokens = strip_scope_tokens(tokens);
    if content_tokens.is_empty() {
        return Vec::new();
    }

    let patterns: Vec<String> = content_tokens
        .iter()
        .map(|t| prepare_wildcard_pattern(&t.text, is_case_sensitive))
        .filter(|p| !p.is_empty())
        .collect();
    if patterns.is_empty() {
        return Vec::new();
    }

    // 快速直通：仅单个纯扩展名通配符（如 `*.rs`）或纯 `*` 通配符，文件名通道已 100% 覆盖
    if patterns.len() == 1 && (patterns[0] == "*" || is_pure_suffix_glob(&patterns[0])) {
        return super::wildcard::search_index_tokens_with_sort(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            sort,
        );
    }

    let has_slash_pat = patterns.iter().any(|p| p.contains('/'));
    let hl_terms = wildcard_highlight_terms(&patterns, is_case_sensitive);
    let targets_hidden = patterns.iter().any(|p| p.starts_with('.') || p.contains("/."));

    // 通道 1：无 `/` 通配符先运行既有文件名通配符引擎
    let mut channel1 = if !has_slash_pat {
        super::wildcard::search_index_tokens_with_sort(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            sort,
        )
    } else {
        Vec::new()
    };
    for res in &mut channel1 {
        if res.parent_match_positions.is_empty() {
            let parent = split_path(&res.entry.path).0;
            res.parent_match_positions =
                find_substring_spans(parent_display(parent), &hl_terms, is_case_sensitive);
        }
    }
    demote_hidden_channel1_results(&mut channel1, targets_hidden, sort);

    // 广匹配精确早停：单无 `/` 通配符（如 `test*`、`*button*`）在通道 1 已满且最差项严格高于 PathOnly 理论上限时直接返回
    if sort == SearchSort::Relevance
        && channel1.len() >= max_results
        && !has_slash_pat
        && patterns.len() == 1
    {
        let ch1_worst_f64 = channel1.last().map_or(0.0, |r| r.score);
        let ch2_max_score =
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true).to_f64();
        if ch1_worst_f64 > ch2_max_score {
            return channel1;
        }
    }

    let seen_paths: HashSet<String> = channel1.iter().map(|r| r.entry.path.clone()).collect();
    let store = read.record_store();
    let pcsr = read.parent_csr();
    let rank_ctx = RecordRankContext::default();

    // 为含 `/` 的单/多通配符预编译目录与文件名拆分视图；无 `/` 通配符提取最长必含字面量用于 O(1) 快速预筛
    struct WildTerm {
        pat: String,
        has_glob: bool,
        has_slash: bool,
        required_lit: Option<String>,
        full_glob_re: Option<regex::Regex>,
        dir_glob_re: Option<regex::Regex>,
        name_glob: Option<String>,
    }
    let wild_terms: Vec<WildTerm> = patterns
        .iter()
        .map(|p| {
            let has_glob = super::wildcard::has_glob_meta(p);
            let has_slash = p.contains('/');
            let required_lit = if !has_slash && has_glob && !p.contains(['[', '{', '\\']) {
                p.split(['*', '?'])
                    .filter(|s| !s.is_empty())
                    .max_by_key(|s| s.len())
                    .map(ToString::to_string)
            } else {
                None
            };
            let full_glob = if has_slash {
                to_full_path_slash_glob(p)
            } else {
                p.clone()
            };
            let full_glob_re = if has_slash {
                compile_path_glob_regex(&full_glob, is_case_sensitive)
            } else {
                None
            };
            let (dir_glob_re, name_glob) = if has_slash && !p.contains("**") && !p.ends_with('/') {
                if let Some((d, n)) = full_glob.rsplit_once('/') {
                    (compile_path_glob_regex(d, is_case_sensitive), Some(n.to_string()))
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };
            WildTerm {
                pat: p.clone(),
                has_glob,
                has_slash,
                required_lit,
                full_glob_re,
                dir_glob_re,
                name_glob,
            }
        })
        .collect();

    if wild_terms.len() > 64 {
        return channel1;
    }
    let all_mask: u64 = if wild_terms.len() == 64 {
        u64::MAX
    } else {
        (1u64 << wild_terms.len()) - 1
    };

    // 并行 DFS 评估目录：无 `/` 通配符按目录段匹配（子树继承）；含 `/` 且无 `**` 按 `dir_glob_re` 预筛目录
    let can_prune_by_dir = wild_terms
        .iter()
        .all(|w| !w.has_slash || w.dir_glob_re.is_some());

    let mut top_rel: TopK<'_, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'_, u64> = TopK::new(max_results);
    let mut best_scores: HashMap<usize, RankScore> = HashMap::new();

    if can_prune_by_dir {
        let dir_hits = eval_dirs_parallel(
            read,
            |ev: DirTermEval| ev.matched_mask != 0 || ev.boundary_mask != 0,
            |parent| {
                let mut matched_mask = 0u64;
                let mut boundary_mask = 0u64;
                let mut direct = false;
                let disp = parent_display(parent);
                for (i, w) in wild_terms.iter().enumerate() {
                    let bit = 1u64 << i;
                    if !w.has_slash {
                        let (m, d) = if w.has_glob {
                            if let Some(ref lit) = w.required_lit {
                                if !text_contains_needle(
                                    parent,
                                    lit,
                                    lit.is_ascii(),
                                    is_case_sensitive,
                                ) {
                                    (false, false)
                                } else {
                                    parent_segment_matches_glob(&w.pat, parent, is_case_sensitive)
                                }
                            } else {
                                parent_segment_matches_glob(&w.pat, parent, is_case_sensitive)
                            }
                        } else {
                            let m = text_contains_needle(
                                parent,
                                &w.pat,
                                w.pat.is_ascii(),
                                is_case_sensitive,
                            );
                            let d = m
                                && text_contains_needle(
                                    last_segment(parent),
                                    &w.pat,
                                    w.pat.is_ascii(),
                                    is_case_sensitive,
                                );
                            (m, d)
                        };
                        if m {
                            matched_mask |= bit;
                            direct |= d;
                        }
                    } else if let Some(ref d_re) = w.dir_glob_re {
                        if regex_glob_matches_text(d_re, disp, is_case_sensitive) {
                            boundary_mask |= bit;
                            direct = true;
                        }
                    }
                }
                let full_hit = matched_mask == all_mask && all_mask != 0;
                let inherit = full_hit && !direct && parent.len() > 1 && !has_slash_pat;
                (
                    DirTermEval {
                        matched_mask,
                        boundary_mask,
                        is_direct: direct,
                    },
                    inherit,
                )
            },
        );

        let mut full_dirs: Vec<(u32, bool, usize, bool)> = Vec::new();
        let mut partial_dirs: Vec<(u32, DirTermEval, usize, bool)> = Vec::new();
        for (pid, ev) in dir_hits {
            if !filter.allows_parent_id(pid) || read.parent_ref_count(pid) == 0 {
                continue;
            }
            let (depth, is_hidden_parent) = read.parent_meta(pid);
            if ev.matched_mask == all_mask {
                full_dirs.push((pid, ev.is_direct, depth, is_hidden_parent));
            } else {
                let missing = all_mask & !ev.matched_mask;
                let unresolvable = (0..wild_terms.len()).any(|i| {
                    let bit = 1u64 << i;
                    (missing & bit) != 0
                        && wild_terms[i].has_slash
                        && (ev.boundary_mask & bit) == 0
                });
                if !unresolvable {
                    partial_dirs.push((pid, ev, depth, is_hidden_parent));
                }
            }
        }

        // 部分/跨斜杠目录
        for &(pid, ev, depth, is_hidden_parent) in &partial_dirs {
            let missing = all_mask & !ev.matched_mask;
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
                let mut ok_all = true;
                for (i, w) in wild_terms.iter().enumerate() {
                    let bit = 1u64 << i;
                    if (missing & bit) == 0 {
                        continue;
                    }
                    let ok = if w.has_slash {
                        w.name_glob
                            .as_deref()
                            .is_some_and(|ng| glob_matches_text(ng, name, is_case_sensitive))
                    } else if w.has_glob {
                        glob_matches_text(&w.pat, name, is_case_sensitive)
                    } else {
                        text_contains_needle(name, &w.pat, w.pat.is_ascii(), is_case_sensitive)
                    };
                    if !ok {
                        ok_all = false;
                        break;
                    }
                }
                if !ok_all {
                    continue;
                }
                let Some(view) = read.view(EntryId(ord)) else {
                    continue;
                };
                if !seen_paths.is_empty() && seen_paths.contains(view.materialize().path.as_str()) {
                    continue;
                }
                if sort == SearchSort::Relevance {
                    let base = BaseNameScore::for_tier_only(name, MatchTier::Substring, 0);
                    let score = ranking::score_record_with_meta(
                        base,
                        hot.is_dir,
                        depth,
                        is_hidden_parent,
                        &rank_ctx,
                        targets_hidden,
                        if ev.is_direct {
                            PATH_BONUS_DIRECT
                        } else {
                            PATH_BONUS_ANCESTOR
                        },
                    );
                    let (inserted, evicted) = top_rel.offer_path_tracked(ord, score, view);
                    if inserted {
                        best_scores.insert(ord, score);
                        if let Some(ev_ord) = evicted {
                            best_scores.remove(&ev_ord);
                        }
                    }
                } else {
                    top_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
                }
            }
        }

        // 全命中目录（纯父路径展开，按目录上界单调降序排列以支持严格早停）
        let mut full_dirs_ranked: Vec<(RankScore, u32, bool, usize, bool)> = full_dirs
            .into_iter()
            .map(|(pid, is_direct, depth, is_hidden_parent)| {
                let dir_upper = ranking::score_path_only_record(
                    true,
                    true,
                    depth,
                    is_hidden_parent,
                    targets_hidden,
                    is_direct,
                );
                (dir_upper, pid, is_direct, depth, is_hidden_parent)
            })
            .collect();
        if sort == SearchSort::Relevance {
            full_dirs_ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        }
        for &(dir_upper, pid, is_direct, depth, is_hidden_parent) in &full_dirs_ranked {
            if sort == SearchSort::Relevance {
                if let Some(worst) = top_rel.worst() {
                    if dir_upper < worst.score {
                        break;
                    }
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
                if sort == SearchSort::Relevance {
                    let score = ranking::score_path_only_record(
                        hot.is_dir,
                        is_app_bundle_name(name),
                        depth,
                        is_hidden_parent || name.starts_with('.'),
                        targets_hidden,
                        is_direct,
                    );
                    if let Some(worst) = top_rel.worst() {
                        if score < worst.score {
                            continue;
                        }
                    }
                    let Some(view) = read.view(EntryId(ord)) else {
                        continue;
                    };
                    if !seen_paths.is_empty()
                        && seen_paths.contains(view.materialize().path.as_str())
                    {
                        continue;
                    }
                    let (inserted, evicted) = top_rel.offer_path_tracked(ord, score, view);
                    if inserted {
                        best_scores.insert(ord, score);
                        if let Some(ev_ord) = evicted {
                            best_scores.remove(&ev_ord);
                        }
                    }
                } else {
                    let key = sort_key_for_store(store, ord, sort);
                    if let Some(worst) = top_sort.worst() {
                        if key < worst.score {
                            continue;
                        }
                    }
                    let Some(view) = read.view(EntryId(ord)) else {
                        continue;
                    };
                    if !seen_paths.is_empty()
                        && seen_paths.contains(view.materialize().path.as_str())
                    {
                        continue;
                    }
                    top_sort.offer_path(ord, key, view);
                }
            }
        }
    } else {
        // 含 `**` 的跨层级通配符（如 `**/docs/**/*.rs`）：扫描全部记录校验完整路径
        let mut path_buf = String::with_capacity(256);
        let total = store.len();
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
            path_buf.clear();
            if let Some(raw) = view.raw_path() {
                path_buf.push_str(raw);
            } else {
                let p = view.parent_cow();
                path_buf.push_str(&p);
                path_buf.push_str(view.name);
            }
            if !seen_paths.is_empty() && seen_paths.contains(path_buf.as_str()) {
                continue;
            }
            let matched = wild_terms.iter().all(|w| {
                if w.has_slash {
                    w.full_glob_re
                        .as_ref()
                        .is_some_and(|re| regex_glob_matches_text(re, &path_buf, is_case_sensitive))
                } else if w.has_glob {
                    glob_matches_text(&w.pat, view.name, is_case_sensitive)
                        || parent_segment_matches_glob(&w.pat, split_path(&path_buf).0, is_case_sensitive).0
                } else {
                    text_contains_needle(&path_buf, &w.pat, w.pat.is_ascii(), is_case_sensitive)
                }
            });
            if !matched {
                continue;
            }
            if sort == SearchSort::Relevance {
                let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
                let base = BaseNameScore::for_tier_only(view.name, MatchTier::Substring, 0);
                let score = ranking::score_record_with_meta(
                    base,
                    hot.is_dir,
                    depth,
                    is_hidden_parent,
                    &rank_ctx,
                    targets_hidden,
                    PATH_BONUS_ANCESTOR,
                );
                let (inserted, evicted) = top_rel.offer_path_tracked(ord, score, view);
                if inserted {
                    best_scores.insert(ord, score);
                    if let Some(ev_ord) = evicted {
                        best_scores.remove(&ev_ord);
                    }
                }
            } else {
                top_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
            }
        }
    }

    let ch2_ordinals: Vec<(usize, f64)> = if sort == SearchSort::Relevance {
        top_rel
            .finish()
            .into_iter()
            .map(|c| {
                let s = best_scores.get(&c.ordinal).copied().unwrap_or(c.score);
                (c.ordinal, s.to_f64())
            })
            .collect()
    } else {
        top_sort
            .finish()
            .into_iter()
            .map(|c| (c.ordinal, 0.5))
            .collect()
    };

    let mut channel2 = Vec::with_capacity(ch2_ordinals.len());
    for (ord, score) in ch2_ordinals {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let (parent, name) = split_path(&entry.path);
        let match_positions = find_substring_spans(name, &hl_terms, is_case_sensitive);
        let parent_match_positions =
            find_substring_spans(parent_display(parent), &hl_terms, is_case_sensitive);
        channel2.push(AdvancedSearchResult {
            entry,
            score,
            match_positions,
            parent_match_positions,
            search_mode: SearchMode::Wildcard,
        });
    }

    merge_channel_results(channel1, channel2, max_results, sort)
}

fn regex_spans_in_text(re: &regex::Regex, text: &str) -> Vec<(usize, usize)> {
    if text.is_empty() {
        return Vec::new();
    }
    let spans: Vec<(usize, usize)> = re
        .find_iter(text)
        .filter(|m| m.start() < m.end())
        .map(|m| (m.start(), m.end()))
        .collect();
    merge_highlight_spans(spans, text.len())
}

/// 完整路径正则检索：无 `/` 与行尾锚点时优先用目录树 DFS 剪枝展开；含 `/` 或跨边界正则在线程局部路径缓冲并行匹配。
pub(super) fn search_regex_full_path(
    read: &CompactIndex,
    pattern: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    sort: SearchSort,
) -> (Vec<AdvancedSearchResult>, Option<String>) {
    let raw_pat = pattern.strip_prefix("regex:").unwrap_or(pattern).trim();
    if raw_pat.is_empty() || max_results == 0 {
        return (Vec::new(), None);
    }
    let re = match RegexBuilder::new(raw_pat)
        .case_insensitive(!is_case_sensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
    {
        Ok(r) => r,
        Err(err) => return (Vec::new(), Some(format!("Invalid regex: {err}"))),
    };

    // 通道 1：沿用现有正则文件名引擎
    let (mut channel1, err) = super::regex_search::search_index_with_sort(
        read,
        pattern,
        filter,
        max_results,
        is_case_sensitive,
        sort,
    );
    if err.is_some() {
        return (Vec::new(), err);
    }
    for res in &mut channel1 {
        if res.parent_match_positions.is_empty() {
            let parent = split_path(&res.entry.path).0;
            res.parent_match_positions = regex_spans_in_text(&re, parent_display(parent));
        }
    }

    let seen_paths: HashSet<String> = channel1.iter().map(|r| r.entry.path.clone()).collect();
    let targets_hidden = raw_pat.starts_with(r"\.") || raw_pat.contains(r"/\.");
    demote_hidden_channel1_results(&mut channel1, targets_hidden, sort);
    let store = read.record_store();
    let can_use_dir_dfs = !raw_pat.contains('/')
        && !raw_pat.contains('$')
        && !raw_pat.contains(r"\z")
        && !raw_pat.contains(r"\Z");

    if can_use_dir_dfs {
        // 广匹配精确早停：无 `/` 正则下通道 2 仅产生 PathOnly，若通道 1 已满且最差项严格更高则直接返回
        if sort == SearchSort::Relevance && channel1.len() >= max_results {
            let ch1_worst_f64 = channel1.last().map_or(0.0, |r| r.score);
            let ch2_max_score =
                ranking::score_path_only_record(true, true, 0, false, targets_hidden, true)
                    .to_f64();
            if ch1_worst_f64 > ch2_max_score {
                return (channel1, None);
            }
        }
        let is_start_anchored = raw_pat.starts_with('^') || raw_pat.contains(r"\A");
        // 0 = 未命中, 1 = 祖先命中, 2 = 末段直接命中
        let dir_hits = eval_dirs_parallel(
            read,
            |q: u8| q != 0,
            |parent| {
                let disp = parent_display(parent);
                if is_start_anchored {
                    if re.is_match(disp) {
                        return (1u8, parent.len() > 1);
                    }
                    return (0u8, false);
                }
                let last = last_segment(parent);
                if !last.is_empty() && re.is_match(last) {
                    return (2u8, false);
                }
                if re.is_match(disp) {
                    return (1u8, parent.len() > 1);
                }
                (0u8, false)
            },
        );

        let mut full_dirs: Vec<(u32, bool, usize, bool)> = Vec::new();
        for (pid, q) in dir_hits {
            if !filter.allows_parent_id(pid) || read.parent_ref_count(pid) == 0 {
                continue;
            }
            let (depth, is_hidden_parent) = read.parent_meta(pid);
            full_dirs.push((pid, q == 2, depth, is_hidden_parent));
        }
        if full_dirs.is_empty() {
            return (channel1, None);
        }

        let mut full_dirs_ranked: Vec<(RankScore, u32, bool, usize, bool)> = full_dirs
            .into_iter()
            .map(|(pid, is_direct, depth, is_hidden_parent)| {
                let dir_upper = ranking::score_path_only_record(
                    true,
                    true,
                    depth,
                    is_hidden_parent,
                    targets_hidden,
                    is_direct,
                );
                (dir_upper, pid, is_direct, depth, is_hidden_parent)
            })
            .collect();
        if sort == SearchSort::Relevance {
            full_dirs_ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        }

        let pcsr = read.parent_csr();
        let mut top_rel: TopK<'_, RankScore> = TopK::new(max_results);
        let mut top_sort: TopK<'_, u64> = TopK::new(max_results);
        let mut best_scores: HashMap<usize, RankScore> = HashMap::new();

        for &(dir_upper, pid, is_direct, depth, is_hidden_parent) in &full_dirs_ranked {
            if sort == SearchSort::Relevance {
                if let Some(worst) = top_rel.worst() {
                    if dir_upper < worst.score {
                        break;
                    }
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
                if sort == SearchSort::Relevance {
                    let score = ranking::score_path_only_record(
                        hot.is_dir,
                        is_app_bundle_name(name),
                        depth,
                        is_hidden_parent || name.starts_with('.'),
                        targets_hidden,
                        is_direct,
                    );
                    if let Some(worst) = top_rel.worst() {
                        if score < worst.score {
                            continue;
                        }
                    }
                    let Some(view) = read.view(EntryId(ord)) else {
                        continue;
                    };
                    if !seen_paths.is_empty()
                        && seen_paths.contains(view.materialize().path.as_str())
                    {
                        continue;
                    }
                    let (inserted, evicted) = top_rel.offer_path_tracked(ord, score, view);
                    if inserted {
                        best_scores.insert(ord, score);
                        if let Some(ev_ord) = evicted {
                            best_scores.remove(&ev_ord);
                        }
                    }
                } else {
                    let key = sort_key_for_store(store, ord, sort);
                    if let Some(worst) = top_sort.worst() {
                        if key < worst.score {
                            continue;
                        }
                    }
                    let Some(view) = read.view(EntryId(ord)) else {
                        continue;
                    };
                    if !seen_paths.is_empty()
                        && seen_paths.contains(view.materialize().path.as_str())
                    {
                        continue;
                    }
                    top_sort.offer_path(ord, key, view);
                }
            }
        }

        let ch2_ordinals: Vec<(usize, f64)> = if sort == SearchSort::Relevance {
            top_rel
                .finish()
                .into_iter()
                .map(|c| {
                    let s = best_scores.get(&c.ordinal).copied().unwrap_or(c.score);
                    (c.ordinal, s.to_f64())
                })
                .collect()
        } else {
            top_sort
                .finish()
                .into_iter()
                .map(|c| (c.ordinal, 0.5))
                .collect()
        };

        let mut channel2 = Vec::with_capacity(ch2_ordinals.len());
        for (ord, score) in ch2_ordinals {
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            let entry = view.materialize();
            let (parent, name) = split_path(&entry.path);
            let match_positions = regex_spans_in_text(&re, name);
            let parent_match_positions = regex_spans_in_text(&re, parent_display(parent));
            channel2.push(AdvancedSearchResult {
                entry,
                score,
                match_positions,
                parent_match_positions,
                search_mode: SearchMode::Regex,
            });
        }
        return (merge_channel_results(channel1, channel2, max_results, sort), None);
    }

    // 含 `/` 或行尾锚点的跨边界正则（如 `docs/.*\.md`、`src/main\.rs$`）：并行按块复用线程局部路径缓冲匹配完整路径
    use rayon::prelude::*;
    let total = store.len();
    let chunk_size = 4_096usize;
    let rank_ctx = RecordRankContext::default();
    let chunk_count = total.div_ceil(chunk_size);
    let partial_hits: Vec<Vec<(usize, RankScore, u64)>> = super::pool::search_pool().install(|| {
        (0..chunk_count)
            .into_par_iter()
            .map(|chunk_idx| {
                let start = chunk_idx * chunk_size;
                let end = (start + chunk_size).min(total);
                let mut full_buf = String::with_capacity(256);
                let mut local_rel: TopK<'_, RankScore> = TopK::new(max_results);
                let mut local_sort: TopK<'_, u64> = TopK::new(max_results);
                let mut local_scores: HashMap<usize, RankScore> = HashMap::new();
                for ord in start..end {
                    let Some(hot) = store.get_hot(ord) else {
                        continue;
                    };
                    if !filter.matches_hot_in(read, store, ord, hot, None) {
                        continue;
                    }
                    let Some(view) = read.view(EntryId(ord)) else {
                        continue;
                    };
                    full_buf.clear();
                    let p_len = if let Some(raw) = view.raw_path() {
                        full_buf.push_str(raw);
                        split_path(raw).0.len()
                    } else {
                        let p = view.parent_cow();
                        full_buf.push_str(&p);
                        let pl = full_buf.len();
                        full_buf.push_str(view.name);
                        pl
                    };
                    let Some(m) = re.find(&full_buf) else {
                        continue;
                    };
                    if !seen_paths.is_empty() && seen_paths.contains(full_buf.as_str()) {
                        continue;
                    }
                    let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
                    let overlaps_name = m.end() > p_len;
                    let score = if overlaps_name {
                        let base = BaseNameScore::for_tier_only(view.name, MatchTier::Substring, 0);
                        ranking::score_record_with_meta(
                            base,
                            hot.is_dir,
                            depth,
                            is_hidden_parent,
                            &rank_ctx,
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
                            false,
                        )
                    };
                    if sort == SearchSort::Relevance {
                        let (ins, ev) = local_rel.offer_path_tracked(ord, score, view);
                        if ins {
                            local_scores.insert(ord, score);
                            if let Some(ev_ord) = ev {
                                local_scores.remove(&ev_ord);
                            }
                        }
                    } else {
                        let key = sort_key_for_store(store, ord, sort);
                        let (ins, ev) = local_sort.offer_path_tracked(ord, key, view);
                        if ins {
                            local_scores.insert(ord, score);
                            if let Some(ev_ord) = ev {
                                local_scores.remove(&ev_ord);
                            }
                        }
                    }
                }
                if sort == SearchSort::Relevance {
                    local_rel
                        .finish()
                        .into_iter()
                        .map(|c| (c.ordinal, c.score, 0))
                        .collect()
                } else {
                    local_sort
                        .finish()
                        .into_iter()
                        .map(|c| {
                            let rs = local_scores
                                .get(&c.ordinal)
                                .copied()
                                .unwrap_or(RankScore(0));
                            (c.ordinal, rs, c.score)
                        })
                        .collect()
                }
            })
            .collect()
    });

    let mut ch2 = Vec::new();
    for part in partial_hits {
        for (ord, rscore, _skey) in part {
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            let entry = view.materialize();
            let (parent, name) = split_path(&entry.path);
            let p_len = parent.len();
            let p_disp_len = parent_display(parent).len();
            let mut match_positions = Vec::new();
            let mut parent_match_positions = Vec::new();
            for m in re.find_iter(&entry.path) {
                if m.start() >= m.end() {
                    continue;
                }
                if m.start() < p_disp_len {
                    let pe = m.end().min(p_disp_len);
                    if m.start() < pe {
                        parent_match_positions.push((m.start(), pe));
                    }
                }
                if m.end() > p_len {
                    let ns = m.start().saturating_sub(p_len);
                    let ne = m.end() - p_len;
                    if ns < ne && ne <= name.len() {
                        match_positions.push((ns, ne));
                    }
                }
            }
            let name_len = name.len();
            ch2.push(AdvancedSearchResult {
                entry,
                score: rscore.to_f64(),
                match_positions: merge_highlight_spans(match_positions, name_len),
                parent_match_positions: merge_highlight_spans(parent_match_positions, p_disp_len),
                search_mode: SearchMode::Regex,
            });
        }
    }
    (merge_channel_results(channel1, ch2, max_results, sort), None)
}

/// 完整路径 OR 析取检索：各子句独立在 `match_path = true` 下求值，按路径去重并合并高亮区间。
pub(super) fn search_disjunction_full_path(
    read: &CompactIndex,
    disjunction: &DisjunctionQuery,
    clause_filters: &[CompiledRecordFilter],
    max_results: usize,
    explicit_lock: bool,
    sort: SearchSort,
) -> Vec<AdvancedSearchResult> {
    if disjunction.is_empty() || max_results == 0 {
        return Vec::new();
    }

    let mut merged: HashMap<String, AdvancedSearchResult> = HashMap::new();
    for (clause, cfilter) in disjunction.clauses.iter().zip(clause_filters) {
        let parsed = super::filter::parse_query_structured(&clause.raw_query);
        let clause_results = if clause.extension.is_some() {
            // 纯扩展名子句（如 `.rs`）直接走单子句析取/扩展名路径
            let single = DisjunctionQuery {
                clauses: vec![clause.clone()],
            };
            super::substring::search_disjunction_with_filters_and_sort(
                read,
                &single,
                cfilter,
                Some(std::slice::from_ref(cfilter)),
                max_results,
                explicit_lock,
                sort,
            )
        } else if clause.is_wildcard {
            search_wildcard_full_path(
                read,
                &parsed.positive_tokens,
                cfilter,
                max_results,
                clause.is_case_sensitive,
                sort,
            )
        } else {
            search_substring_full_path(
                read,
                &parsed.positive_tokens,
                cfilter,
                max_results,
                clause.is_case_sensitive,
                explicit_lock,
                None,
                sort,
            )
        };

        for mut res in clause_results {
            let name_len = res.entry.name.len();
            let p_disp_len = parent_display(split_path(&res.entry.path).0).len();
            if let Some(existing) = merged.get_mut(&res.entry.path) {
                let mut m = std::mem::take(&mut existing.match_positions);
                m.extend(res.match_positions);
                existing.match_positions = merge_highlight_spans(m, name_len);
                let mut pm = std::mem::take(&mut existing.parent_match_positions);
                pm.extend(res.parent_match_positions);
                existing.parent_match_positions = merge_highlight_spans(pm, p_disp_len);
                if res.score > existing.score {
                    existing.score = res.score;
                }
            } else {
                res.match_positions = merge_highlight_spans(res.match_positions, name_len);
                res.parent_match_positions =
                    merge_highlight_spans(res.parent_match_positions, p_disp_len);
                merged.insert(res.entry.path.clone(), res);
            }
        }
    }

    let mut out: Vec<AdvancedSearchResult> = merged.into_values().collect();
    out.sort_by(|a, b| cmp_advanced_by_sort(a, b, sort));
    out.truncate(max_results);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_suffix_glob_detection_matches_only_simple_ext_globs() {
        assert!(is_pure_suffix_glob("*.rs"));
        assert!(is_pure_suffix_glob("*.tar.gz"));
        assert!(!is_pure_suffix_glob("*docs*"));
        assert!(!is_pure_suffix_glob("*docs*/*.rs"));
        assert!(!is_pure_suffix_glob("docs*"));
    }

    #[test]
    fn find_substring_spans_merges_overlaps_and_handles_ascii_and_cjk() {
        let tok = QueryToken {
            text: "开发".into(),
            quoted: false,
            negated: false,
            raw: "开发".into(),
            had_escaped_meta: false,
            was_sanitized_pasted_path: false,
        };
        let spec = TermSpec::from_token(&tok, false).unwrap();
        let text = "/Users/dev/開發指南/文档";
        let spans = find_substring_spans(text, &[spec], false);
        assert_eq!(spans.len(), 1);
        assert_eq!(&text[spans[0].0..spans[0].1], "開發");
    }
}
