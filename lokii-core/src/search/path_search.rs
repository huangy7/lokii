use std::cmp::Ordering;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use crate::compact_index::{split_path, CompactIndex, CompactRecord, EntryId};
use crate::indexer::IndexStore;
use crate::search::path_query::{PathCandidate, PathQuery};
use crate::search::ranking::{
    self, BaseNameScore, MatchTier, RankScore, RecordRankContext, PATH_BONUS_ANCESTOR,
    PATH_BONUS_DIRECT,
};
use crate::search::top_k::TopK;
use crate::search::{find_positions, AdvancedSearchResult, CompiledRecordFilter, SearchMode};
use crate::string_pool::{find_ascii_ignore_case, NameSignature};

#[inline]
fn starts_with_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack.len() >= needle_lower.len()
        && haystack[..needle_lower.len()].eq_ignore_ascii_case(needle_lower)
}

#[inline]
fn ends_with_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack.len() >= needle_lower.len()
        && haystack[haystack.len() - needle_lower.len()..].eq_ignore_ascii_case(needle_lower)
}

#[inline]
fn cmp_folded_with_folded(parent: &str, pat_folded: &str) -> Ordering {
    if parent.is_ascii() && pat_folded.is_ascii() {
        return parent
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(pat_folded.bytes());
    }
    let parent_folded = crate::cjk::fold_cow(parent);
    parent_folded.as_ref().cmp(pat_folded)
}

#[inline]
fn folded_starts_with(parent: &str, pat_folded: &str) -> bool {
    if parent.is_ascii() {
        return pat_folded.is_ascii()
            && starts_with_ascii_ci(parent.as_bytes(), pat_folded.as_bytes());
    }
    crate::cjk::fold_cow(parent).starts_with(pat_folded)
}

#[inline]
fn folded_eq(parent: &str, pat_folded: &str) -> bool {
    if parent.is_ascii() {
        return pat_folded.is_ascii() && parent.eq_ignore_ascii_case(pat_folded);
    }
    crate::cjk::fold_cow(parent).as_ref() == pat_folded
}

/// 零分配快速匹配 `in:` 作用域候选：纯 ASCII 父路径直接按大小写无关字节匹配，免除 `fold_cow` 堆分配。
#[inline]
pub(crate) fn match_scope_candidates_raw(
    parent: &str,
    scope_candidates: &[PathCandidate],
) -> bool {
    if parent.is_ascii() {
        let pb = parent.as_bytes();
        for cand in scope_candidates {
            if !cand.pattern.is_ascii() {
                continue;
            }
            let pat = cand.pattern.as_bytes();
            if cand.is_absolute || starts_with_ascii_ci(pb, pat) {
                if starts_with_ascii_ci(pb, pat) {
                    return true;
                }
            } else if find_ascii_ignore_case(pb, cand.slashed_pattern.as_bytes()).is_some() {
                return true;
            }
        }
        return false;
    }
    let parent_folded = crate::cjk::fold_cow(parent);
    match_scope_candidates(&parent_folded, scope_candidates).is_some()
}

#[inline]
fn any_segment_starts_with_dot(s: &str) -> bool {
    s.split(['/', '\\']).any(|seg| seg.starts_with('.'))
}

#[inline]
pub(crate) fn path_query_targets_hidden(query: &PathQuery) -> bool {
    query.name_terms.iter().any(|t| t.starts_with('.'))
        || query
            .path_pattern
            .as_deref()
            .is_some_and(any_segment_starts_with_dot)
        || query
            .scope_prefix
            .as_deref()
            .is_some_and(any_segment_starts_with_dot)
        || query
            .path_candidates
            .iter()
            .any(|c| any_segment_starts_with_dot(&c.pattern))
        || query
            .scope_candidates
            .iter()
            .any(|c| any_segment_starts_with_dot(&c.pattern))
}

/// 标识父路径匹配的质量层级。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParentQuality {
    None = 0,
    Ancestor = 1,
    Direct = 2,
}

/// 匹配 `in:` 作用域候选：绝对路径走前缀匹配，相对路径严格要求段边界命中（禁止 `/mydownloads/` 误命中）。
/// 直接借用预拼接的 `cand.slashed_pattern`（`"/{pat}"`），消除父目录池评估期间的数万次 `format!` 堆分配。
pub(crate) fn match_scope_candidates(
    parent_folded: &str,
    scope_candidates: &[PathCandidate],
) -> Option<(usize, usize)> {
    for cand in scope_candidates {
        let pat = cand.pattern.as_str();
        if cand.is_absolute || parent_folded.starts_with(pat) {
            if parent_folded.starts_with(pat) {
                return Some((0, pat.len()));
            }
        } else if let Some(pos) = parent_folded.find(cand.slashed_pattern.as_str()) {
            let start = pos + 1;
            return Some((start, start + pat.len()));
        }
    }
    None
}

/// 针对 `in:<scope>` 作用域计算父路径高亮区间（并剪裁尾随 `/` 以匹配展示串），
/// 供正则、模糊、并集等正交复用 `in:` 作用域的检索模式展示父路径命中段。
pub(crate) fn find_scope_highlight_range(
    parent: &str,
    scope_candidates: &[PathCandidate],
) -> Option<(usize, usize)> {
    if scope_candidates.is_empty() || parent.is_empty() {
        return None;
    }
    let parent_folded = crate::cjk::fold_cow(parent);
    let (norm_start, norm_end) = match_scope_candidates(&parent_folded, scope_candidates)?;
    let (start, mut end) =
        super::map_norm_span_to_orig(parent, &parent_folded, norm_start, norm_end)?;
    while end > start && parent.as_bytes().get(end - 1) == Some(&b'/') {
        end -= 1;
    }
    (start < end).then_some((start, end))
}

/// 在父目录上判定约束，同时产出质量层级与高亮区间。
///
/// 绝对路径按前缀命中；相对路径优先取结尾命中的直接父级，其次取中段命中的祖先。
/// 高亮字节区间严格使用最终命中的候选模式字节长度，避免别名长度差异造成 UTF-8 区间越界。
/// 依据 macOS APFS 特性与 Smart Case 设计，父目录恒定保持大小写无关及 Unicode NFC 等价匹配。
fn match_parent(parent: &str, query: &PathQuery) -> Option<(usize, usize)> {
    let parent_folded = crate::cjk::fold_cow(parent);

    let scope_norm_span = if !query.scope_candidates.is_empty() {
        Some(match_scope_candidates(&parent_folded, &query.scope_candidates)?)
    } else {
        None
    };

    if query.path_candidates.is_empty() {
        // 无父目录模式：作用域本身即直接命中；无约束时为零长区间（不高亮）。
        let span = scope_norm_span
            .and_then(|(s, e)| super::map_norm_span_to_orig(parent, &parent_folded, s, e))
            .unwrap_or((0, 0));
        return Some(span);
    }

    let mut best: Option<(ParentQuality, usize, usize)> = None;
    for cand in &query.path_candidates {
        let pat = cand.pattern.as_str();
        let matched = if cand.is_absolute {
            if !parent_folded.starts_with(pat) {
                continue;
            }
            let quality = if parent_folded.as_ref() == pat {
                ParentQuality::Direct
            } else {
                ParentQuality::Ancestor
            };
            (quality, 0, pat.len())
        } else if cand.require_segment_boundary {
            let boundary_suffix = cand.slashed_pattern.as_str();
            if parent_folded.as_ref() == pat || parent_folded.ends_with(boundary_suffix) {
                (
                    ParentQuality::Direct,
                    parent_folded.len() - pat.len(),
                    parent_folded.len(),
                )
            } else if parent_folded.starts_with(pat) {
                (ParentQuality::Ancestor, 0, pat.len())
            } else if let Some(pos) = parent_folded.find(boundary_suffix) {
                let start = pos + 1;
                (ParentQuality::Ancestor, start, start + pat.len())
            } else {
                continue;
            }
        } else if parent_folded.ends_with(pat) {
            (
                ParentQuality::Direct,
                parent_folded.len() - pat.len(),
                parent_folded.len(),
            )
        } else if let Some(start) = parent_folded.find(pat) {
            (ParentQuality::Ancestor, start, start + pat.len())
        } else {
            continue;
        };

        let replace = match best {
            None => true,
            Some((prev_q, _, _)) => (matched.0 as u8) > (prev_q as u8),
        };
        if replace {
            best = Some(matched);
            if matched.0 == ParentQuality::Direct {
                break;
            }
        }
    }

    let (_quality, norm_start, norm_end) = best?;
    super::map_norm_span_to_orig(parent, &parent_folded, norm_start, norm_end)
}

#[inline]
fn evaluate_path_candidates_fast(
    parent: &str,
    path_candidates: &[PathCandidate],
) -> ParentQuality {
    if path_candidates.is_empty() {
        return ParentQuality::Direct;
    }
    let mut best = ParentQuality::None;
    if parent.is_ascii() {
        let pb = parent.as_bytes();
        for cand in path_candidates {
            if !cand.pattern.is_ascii() || cand.pattern.is_empty() {
                continue;
            }
            let pat = cand.pattern.as_bytes();
            let quality = if cand.is_absolute {
                if !starts_with_ascii_ci(pb, pat) {
                    continue;
                }
                if pb.len() == pat.len() {
                    ParentQuality::Direct
                } else {
                    ParentQuality::Ancestor
                }
            } else if cand.require_segment_boundary {
                let sb = cand.slashed_pattern.as_bytes();
                if pb.eq_ignore_ascii_case(pat) || ends_with_ascii_ci(pb, sb) {
                    ParentQuality::Direct
                } else if starts_with_ascii_ci(pb, pat) || find_ascii_ignore_case(pb, sb).is_some()
                {
                    ParentQuality::Ancestor
                } else {
                    continue;
                }
            } else if ends_with_ascii_ci(pb, pat) {
                ParentQuality::Direct
            } else if find_ascii_ignore_case(pb, pat).is_some() {
                ParentQuality::Ancestor
            } else {
                continue;
            };
            if (quality as u8) > (best as u8) {
                best = quality;
                if best == ParentQuality::Direct {
                    break;
                }
            }
        }
        return best;
    }

    let parent_folded = crate::cjk::fold_cow(parent);
    let pf = parent_folded.as_ref();
    for cand in path_candidates {
        let pat = cand.pattern.as_str();
        if pat.is_empty() {
            continue;
        }
        let quality = if cand.is_absolute {
            if !pf.starts_with(pat) {
                continue;
            }
            if pf == pat {
                ParentQuality::Direct
            } else {
                ParentQuality::Ancestor
            }
        } else if cand.require_segment_boundary {
            let sb = cand.slashed_pattern.as_str();
            if pf == pat || pf.ends_with(sb) {
                ParentQuality::Direct
            } else if pf.starts_with(pat) || pf.contains(sb) {
                ParentQuality::Ancestor
            } else {
                continue;
            }
        } else if pf.ends_with(pat) {
            ParentQuality::Direct
        } else if pf.contains(pat) {
            ParentQuality::Ancestor
        } else {
            continue;
        };
        if (quality as u8) > (best as u8) {
            best = quality;
            if best == ParentQuality::Direct {
                break;
            }
        }
    }
    best
}

/// 预判单个父目录的约束质量（零分配 ASCII 快路径且省去高亮区间映射）。
pub(crate) fn evaluate_parent_quality(
    parent_str: &str,
    query: &PathQuery,
) -> ParentQuality {
    if !query.scope_candidates.is_empty()
        && !match_scope_candidates_raw(parent_str, &query.scope_candidates)
    {
        return ParentQuality::None;
    }
    evaluate_path_candidates_fast(parent_str, &query.path_candidates)
}

/// 当前目录实体是否正是查询的目标目录（如 "Desktop/" 或 "桌面/"）。
/// 先以零分配大小写比对筛选末级目录名再延迟折叠父路径，过滤 99.9%+ 无关目录。
pub(crate) fn is_target_directory_self(
    parent: &str,
    name: &str,
    query: &PathQuery,
) -> bool {
    if !query.is_dir_only || query.path_candidates.is_empty() {
        return false;
    }
    if name.is_ascii() {
        let any_ascii_leaf = query.path_candidates.iter().any(|cand| {
            let pat_clean = cand.pattern.trim_end_matches('/');
            let target = split_path(pat_clean).1;
            target.is_ascii() && name.eq_ignore_ascii_case(target)
        });
        if !any_ascii_leaf {
            return false;
        }
    }
    let name_folded = crate::cjk::fold_cow(name);
    if !name.is_ascii() {
        let any_name_match = query.path_candidates.iter().any(|cand| {
            let pat_clean = cand.pattern.trim_end_matches('/');
            split_path(pat_clean).1 == name_folded.as_ref()
        });
        if !any_name_match {
            return false;
        }
    }

    if !query.scope_candidates.is_empty()
        && !match_scope_candidates_raw(parent, &query.scope_candidates)
    {
        return false;
    }
    let parent_folded = crate::cjk::fold_cow(parent);

    for cand in &query.path_candidates {
        let pat = cand.pattern.as_str();
        let pat_clean = pat.trim_end_matches('/');
        let (dir_part, target_name) = split_path(pat_clean);
        // 目录名匹配恒定大小写无关且 NFC 等价
        if name_folded.as_ref() != target_name {
            continue;
        }
        if cand.is_absolute {
            if parent_folded.len() >= pat.len() {
                if parent_folded.starts_with(pat) {
                    return true;
                }
            } else if let Some(rest) = pat.strip_prefix(parent_folded.as_ref()) {
                if rest == name_folded.as_ref() || rest.strip_suffix('/') == Some(name_folded.as_ref()) {
                    return true;
                }
            }
        } else {
            if dir_part.is_empty() {
                return true;
            }
            if cand.require_segment_boundary {
                // 多段相对别名须在路径段边界匹配，避免 "my/桌面/" 误命中 ".../dummy/Desktop"
                if parent_folded
                    .strip_suffix(dir_part)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
                {
                    return true;
                }
            } else if parent_folded.ends_with(dir_part) {
                return true;
            }
        }
    }
    false
}

/// 计算父目录高亮区间，并剪裁末尾 '/' 以匹配前端展示串。
pub(crate) fn find_parent_highlight_range(
    parent: &str,
    query: &PathQuery,
) -> Option<(usize, usize)> {
    let (start, mut end) = match_parent(parent, query)?;

    // 前端展示串不含末尾 '/'，区间若含之会越界并丢失整段高亮，故剪裁。
    while end > start && parent.as_bytes().get(end - 1) == Some(&b'/') {
        end -= 1;
    }
    (start < end).then_some((start, end))
}

/// 对单个文件名打分，返回文件名级复合排序基分；未命中返回 `None`。
#[allow(clippy::too_many_arguments)]
pub(crate) fn score_name(
    name: &str,
    folded: Option<&str>,
    query: &PathQuery,
    has_wildcard: bool,
    all_terms_ascii: bool,
    ascii_buf: &mut Vec<u8>,
    case_sensitive: bool,
    explicit_lock: bool,
) -> Option<BaseNameScore> {
    if has_wildcard {
        let name_lower_cow: std::borrow::Cow<'_, str> = if case_sensitive {
            crate::cjk::normalize_and_simplify_cow(name)
        } else if let Some(f) = folded {
            std::borrow::Cow::Borrowed(f)
        } else if name.is_ascii() {
            ascii_buf.clear();
            ascii_buf.extend(name.bytes().map(|b| b.to_ascii_lowercase()));
            std::borrow::Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(ascii_buf) })
        } else {
            crate::cjk::fold_cow(name)
        };
        let all_matched = query.name_terms.iter().all(|term| {
            if term.contains('*') || term.contains('?') {
                glob_match::glob_match(term, &name_lower_cow)
            } else {
                name_lower_cow.contains(term.as_str())
            }
        });
        return all_matched.then(|| BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0));
    }
    ranking::score_name_rank(
        name,
        folded,
        &query.name_terms,
        &query.raw_name_terms,
        all_terms_ascii,
        case_sensitive,
        explicit_lock,
    )
}

/// 执行路径感知流式检索。
pub fn search(
    store: &IndexStore,
    query: &PathQuery,
    filter: &CompiledRecordFilter,
    max_results: usize,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }
    let read = store.read();
    search_index(&read, query, filter, max_results, false, false)
}

/// 接收统一快照读锁的路径检索实现，杜绝锁重入与快照位掩码漂移。
pub fn search_index(
    read: &CompactIndex,
    query: &PathQuery,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    explicit_lock: bool,
) -> Vec<AdvancedSearchResult> {
    search_index_with_sort(
        read,
        query,
        filter,
        max_results,
        case_sensitive,
        explicit_lock,
        super::SearchSort::Relevance,
    )
}

enum ParentMatchPlan {
    Sparse(Vec<(u32, ParentQuality)>),
    Dense {
        status: Vec<ParentQuality>,
        matched_list: Vec<(u32, ParentQuality)>,
    },
}

impl ParentMatchPlan {
    fn into_status_vec(self, parent_slots: usize) -> Vec<ParentQuality> {
        match self {
            Self::Dense { status, .. } => status,
            Self::Sparse(matched_list) => {
                let mut status = vec![ParentQuality::None; parent_slots];
                for (pid, quality) in matched_list {
                    if let Some(slot) = status.get_mut(pid as usize) {
                        *slot = quality;
                    }
                }
                status
            }
        }
    }
}

#[inline]
fn build_sorted_matched_pids(matched_list: &[(u32, ParentQuality)]) -> Vec<u32> {
    let mut pids: Vec<u32> = matched_list.iter().map(|&(pid, _)| pid).collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

fn evaluate_stage0_parents(read: &CompactIndex, query: &PathQuery) -> (ParentMatchPlan, usize) {
    let all_scope_abs =
        !query.scope_candidates.is_empty() && query.scope_candidates.iter().all(|c| c.is_absolute);
    if all_scope_abs {
        let pcsr = read.parent_csr();
        let sorted = &pcsr.sorted_parent_ids;
        let mut pids: Vec<u32> = Vec::new();
        for cand in &query.scope_candidates {
            let pat = cand.pattern.as_str();
            let start = sorted.partition_point(|&pid| {
                let parent = read.parent_text(pid).unwrap_or("");
                cmp_folded_with_folded(parent, pat) == Ordering::Less
            });
            let end = start
                + sorted[start..].partition_point(|&pid| {
                    let parent = read.parent_text(pid).unwrap_or("");
                    folded_starts_with(parent, pat)
                });
            pids.extend_from_slice(&sorted[start..end]);
        }
        if query.scope_candidates.len() > 1 {
            pids.sort_unstable();
            pids.dedup();
        }
        let mut matched_list = Vec::with_capacity(pids.len());
        let mut matched_entry_count = 0usize;
        for pid in pids {
            let quality = if query.path_candidates.is_empty() {
                ParentQuality::Direct
            } else {
                let Some(parent) = read.parent_text(pid) else {
                    continue;
                };
                evaluate_path_candidates_fast(parent, &query.path_candidates)
            };
            if quality != ParentQuality::None {
                matched_list.push((pid, quality));
                matched_entry_count += read.parent_ref_count(pid);
            }
        }
        return (ParentMatchPlan::Sparse(matched_list), matched_entry_count);
    }

    let all_path_abs = query.scope_candidates.is_empty()
        && !query.path_candidates.is_empty()
        && query.path_candidates.iter().all(|c| c.is_absolute);
    if all_path_abs {
        let pcsr = read.parent_csr();
        let sorted = &pcsr.sorted_parent_ids;
        let mut pairs: Vec<(u32, ParentQuality)> = Vec::new();
        for cand in &query.path_candidates {
            let pat = cand.pattern.as_str();
            if pat.is_empty() {
                continue;
            }
            let start = sorted.partition_point(|&pid| {
                let parent = read.parent_text(pid).unwrap_or("");
                cmp_folded_with_folded(parent, pat) == Ordering::Less
            });
            let end = start
                + sorted[start..].partition_point(|&pid| {
                    let parent = read.parent_text(pid).unwrap_or("");
                    folded_starts_with(parent, pat)
                });
            for &pid in &sorted[start..end] {
                let parent = read.parent_text(pid).unwrap_or("");
                let quality = if folded_eq(parent, pat) {
                    ParentQuality::Direct
                } else {
                    ParentQuality::Ancestor
                };
                pairs.push((pid, quality));
            }
        }
        if query.path_candidates.len() > 1 {
            pairs.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| (b.1 as u8).cmp(&(a.1 as u8))));
            pairs.dedup_by(|a, b| a.0 == b.0);
        }
        let matched_entry_count: usize = pairs
            .iter()
            .map(|&(pid, _)| read.parent_ref_count(pid))
            .sum();
        return (ParentMatchPlan::Sparse(pairs), matched_entry_count);
    }

    let parent_slots = read.parent_slot_len();
    let status: Vec<ParentQuality> = if parent_slots >= crate::search::pool::PAR_PARENTS_MIN {
        use rayon::prelude::*;
        let mut out = vec![ParentQuality::None; parent_slots];
        crate::search::pool::search_pool().install(|| {
            out.par_chunks_mut(4_096)
                .enumerate()
                .for_each(|(chunk_idx, slice)| {
                    let base = chunk_idx * 4_096;
                    for (offset, slot) in slice.iter_mut().enumerate() {
                        let pid = (base + offset) as u32;
                        if let Some(parent) = read.parent_text(pid) {
                            *slot = evaluate_parent_quality(parent, query);
                        }
                    }
                });
        });
        out
    } else {
        read.evaluate_parents(ParentQuality::None, |parent| {
            evaluate_parent_quality(parent, query)
        })
    };

    let mut matched_list = Vec::new();
    let mut matched_entry_count = 0usize;
    for (pid_usize, &quality) in status.iter().enumerate() {
        if quality != ParentQuality::None {
            let pid = pid_usize as u32;
            matched_list.push((pid, quality));
            matched_entry_count += read.parent_ref_count(pid);
        }
    }
    (
        ParentMatchPlan::Dense {
            status,
            matched_list,
        },
        matched_entry_count,
    )
}

#[inline]
fn target_dir_leaves(query: &PathQuery) -> Vec<&str> {
    let mut leaves: Vec<&str> = query
        .path_candidates
        .iter()
        .filter_map(|cand| {
            let leaf = split_path(cand.pattern.trim_end_matches('/')).1;
            (!leaf.is_empty()).then_some(leaf)
        })
        .collect();
    leaves.sort_unstable();
    leaves.dedup();
    leaves
}

#[inline]
fn name_matches_target_leaves(name: &str, folded_opt: Option<&str>, leaves: &[&str]) -> bool {
    if name.is_ascii() {
        leaves
            .iter()
            .any(|t| t.is_ascii() && name.eq_ignore_ascii_case(t))
    } else if let Some(folded) = folded_opt {
        leaves.binary_search(&folded).is_ok()
    } else {
        let folded = crate::cjk::fold_cow(name);
        leaves.binary_search(&folded.as_ref()).is_ok()
    }
}

#[inline]
fn dir_candidate_name_ids(read: &CompactIndex, query: &PathQuery, leaves: &[&str]) -> Vec<u32> {
    let ranked = read.ranked_index();
    let qi = read.query_index();
    let mut ids = Vec::new();
    let has_overlay = qi.has_overlay();
    for &leaf in leaves {
        let h = if leaf.is_ascii() {
            crate::string_pool::hash_ascii_lower_64(leaf.as_bytes())
        } else {
            crate::string_pool::hash_str_64(leaf)
        };
        for &name_id in ranked.exact_bucket(h) {
            if has_overlay && qi.is_overlay_name(name_id) {
                continue;
            }
            if !ranked.name_meta[name_id as usize].has_dir() {
                continue;
            }
            if let Some(name) = read.name_text(name_id) {
                let folded_opt = if name.is_ascii() { None } else { qi.folded(name_id) };
                if name_matches_target_leaves(name, folded_opt, leaves) {
                    ids.push(name_id);
                }
            }
        }
    }
    if has_overlay {
        for &name_id in qi.overlay_names() {
            if !qi.is_ready(name_id) || qi.entries(name_id).is_empty() {
                continue;
            }
            if let Some(name) = read.name_text(name_id) {
                let folded_opt = if name.is_ascii() { None } else { qi.folded(name_id) };
                if name_matches_target_leaves(name, folded_opt, leaves) {
                    ids.push(name_id);
                }
            }
        }
    }
    let _ = query;
    ids.sort_unstable();
    ids.dedup();
    ids
}

#[allow(clippy::too_many_arguments)]
fn scan_raw_path_stage1a<'a>(
    read: &'a CompactIndex,
    ordinal: usize,
    record: &CompactRecord,
    query: &PathQuery,
    filter: &CompiledRecordFilter,
    passthrough: bool,
    ext_matcher: Option<&super::substring::ExtMatcher>,
    has_wildcard: bool,
    all_terms_ascii: bool,
    case_sensitive: bool,
    explicit_lock: bool,
    targets_hidden: bool,
    rank_ctx: &RecordRankContext,
    use_custom_sort: bool,
    sort: super::SearchSort,
    top_k: &mut TopK<'a, RankScore>,
    sorted_top_k: &mut TopK<'a, u64>,
    ascii_buf: &mut Vec<u8>,
) {
    let (parent, name) = read.split_record(record);
    if use_custom_sort {
        let key = super::sort_key_for_record(record, sort);
        if let Some(worst) = sorted_top_k.worst() {
            if key < worst.score || (key == worst.score && name > worst.name()) {
                return;
            }
        }
    }
    let parent_quality = evaluate_parent_quality(parent, query);
    let is_dir_self =
        query.is_dir_only && record.is_dir && is_target_directory_self(parent, name, query);
    if !is_dir_self && parent_quality == ParentQuality::None {
        return;
    }
    if let Some(matcher) = ext_matcher {
        if !matcher.matches(record.extension) {
            return;
        }
    }
    if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
        return;
    }
    let raw_folded =
        (!name.is_ascii() && crate::cjk::needs_fold(name)).then(|| crate::cjk::fold_str(name));
    let Some(base_score) = score_name(
        name,
        raw_folded.as_deref(),
        query,
        has_wildcard,
        all_terms_ascii,
        ascii_buf,
        case_sensitive,
        explicit_lock,
    ) else {
        return;
    };
    if use_custom_sort {
        let key = super::sort_key_for_record(record, sort);
        if let Some(view) = read.view(EntryId(ordinal)) {
            sorted_top_k.offer_path(ordinal, key, view);
        }
    } else {
        let path_bonus = match parent_quality {
            ParentQuality::Direct => PATH_BONUS_DIRECT,
            ParentQuality::Ancestor => PATH_BONUS_ANCESTOR,
            ParentQuality::None => 0,
        };
        let final_score = ranking::score_record_with_extra(
            base_score,
            record.is_dir,
            parent,
            rank_ctx,
            targets_hidden,
            path_bonus,
        );
        top_k.offer(ordinal, final_score, name);
    }
}

pub(crate) fn search_index_with_sort(
    read: &CompactIndex,
    query: &PathQuery,
    filter: &CompiledRecordFilter,
    max_results: usize,
    case_sensitive: bool,
    explicit_lock: bool,
    sort: super::SearchSort,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }

    // 预编译扩展名槽位匹配器：若查询指定扩展名但索引池无对应槽位，直接短路返回空
    let ext_matcher = match query.extension.as_deref() {
        Some(ext) => match super::substring::ExtMatcher::compile(read, ext) {
            Some(m) => Some(m),
            None => return Vec::new(),
        },
        None => None,
    };

    // 阶段 0：全绝对路径走 sorted_parent_ids 二分快路径（零全父表扫描/状态数组分配），相对路径走零分配并行评估
    let (stage0_plan, matched_entry_count) = evaluate_stage0_parents(read, query);
    let has_raw_paths = read.pool_counts().3 > 0;
    let any_parent_hit = match &stage0_plan {
        ParentMatchPlan::Sparse(list) => !list.is_empty(),
        ParentMatchPlan::Dense { matched_list, .. } => !matched_list.is_empty(),
    };
    if !any_parent_hit && !query.is_dir_only && !has_raw_paths {
        return Vec::new();
    }

    // 通配符判定只依赖查询，提到循环外。
    let has_wildcard = query
        .name_terms
        .iter()
        .any(|term| term.contains('*') || term.contains('?'));
    let all_terms_ascii = query.name_terms.iter().all(|t| t.is_ascii());

    let use_custom_sort = sort != super::SearchSort::Relevance;
    let mut top_k = TopK::new(max_results);
    let mut sorted_top_k: TopK<'_, u64> = TopK::new(max_results);
    let mut ascii_buf = Vec::with_capacity(128);
    let rank_ctx = RecordRankContext::default();
    let targets_hidden = path_query_targets_hidden(query);
    let passthrough = filter.is_passthrough();
    let allow_dirs = filter.allow_dirs();
    let query_index = read.query_index();
    let records = read.records();

    if !query.name_terms.is_empty() {
        let required_signature = query.name_terms.iter().fold(NameSignature::default(), |sig, term| {
            sig.union(if term.contains('*') || term.contains('?') {
                crate::search::wildcard::required_signature_for_glob(term)
            } else {
                NameSignature::from_substring_query(term)
            })
        });

        let use_dir_driven = matched_entry_count <= 32_768
            && (matched_entry_count <= 2_048
                || matched_entry_count <= query_index.slot_count() / 4);

        if use_dir_driven {
            let pcsr = read.parent_csr();
            let matched_list = match &stage0_plan {
                ParentMatchPlan::Sparse(list) => list.as_slice(),
                ParentMatchPlan::Dense { matched_list, .. } => matched_list.as_slice(),
            };

            let mut cached_name_id = u32::MAX;
            let mut cached_base: Option<BaseNameScore> = None;

            // 通道 1：命中父目录在 ParentCsr 中的 !raw_path 条目
            for &(pid, parent_quality) in matched_list {
                let (base_slice, overflow_slice) = pcsr.parent_slices(pid);
                for &ordinal in base_slice.iter().chain(overflow_slice.iter()) {
                    let ord_usize = ordinal as usize;
                    let Some(record) = records.get(ord_usize) else {
                        continue;
                    };
                    if record.is_tombstone() {
                        continue;
                    }
                    let sig = query_index.signature_at(record.name);
                    if sig == NameSignature::default() && !query_index.is_ready(record.name) {
                        continue;
                    }
                    if !sig.contains(required_signature) {
                        continue;
                    }
                    if let Some(ref matcher) = ext_matcher {
                        if !matcher.matches(record.extension) {
                            continue;
                        }
                    }
                    let Some(name) = read.name_text(record.name) else {
                        continue;
                    };
                    if use_custom_sort {
                        let key = super::sort_key_for_record(record, sort);
                        if let Some(worst) = sorted_top_k.worst() {
                            if key < worst.score || (key == worst.score && name > worst.name()) {
                                continue;
                            }
                        }
                    }
                    if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                        continue;
                    }
                    let base_score = if record.name == cached_name_id {
                        cached_base
                    } else {
                        let folded_opt = if name.is_ascii() {
                            None
                        } else {
                            query_index.folded(record.name)
                        };
                        let scored = score_name(
                            name,
                            folded_opt,
                            query,
                            has_wildcard,
                            all_terms_ascii,
                            &mut ascii_buf,
                            case_sensitive,
                            explicit_lock,
                        );
                        cached_name_id = record.name;
                        cached_base = scored;
                        scored
                    };
                    let Some(base_score) = base_score else {
                        continue;
                    };
                    if use_custom_sort {
                        let key = super::sort_key_for_record(record, sort);
                        if let Some(view) = read.view(EntryId(ord_usize)) {
                            sorted_top_k.offer_path(ord_usize, key, view);
                        }
                    } else {
                        let path_bonus = match parent_quality {
                            ParentQuality::Direct => PATH_BONUS_DIRECT,
                            ParentQuality::Ancestor => PATH_BONUS_ANCESTOR,
                            ParentQuality::None => 0,
                        };
                        let (parent_depth, parent_hidden) =
                            read.record_parent_meta(record, query_index);
                        let final_score = ranking::score_record_with_meta(
                            base_score,
                            record.is_dir,
                            parent_depth,
                            parent_hidden,
                            &rank_ctx,
                            targets_hidden,
                            path_bonus,
                        );
                        top_k.offer(ord_usize, final_score, name);
                    }
                }
            }

            // 通道 2：`is_dir_only` 目标目录本体补扫（经 RankedIndex::exact_bucket O(log U) 定位且排除通道 1 父目录）
            if query.is_dir_only && !query.path_candidates.is_empty() {
                let leaves = target_dir_leaves(query);
                if !leaves.is_empty() {
                    let matched_pids_sorted = build_sorted_matched_pids(matched_list);
                    for name_id in dir_candidate_name_ids(read, query, &leaves) {
                        let sig = query_index.signature_at(name_id);
                        if sig == NameSignature::default() && !query_index.is_ready(name_id) {
                            continue;
                        }
                        if !sig.contains(required_signature) {
                            continue;
                        }
                        let Some(name) = read.name_text(name_id) else {
                            continue;
                        };
                        let folded_opt = if name.is_ascii() {
                            None
                        } else {
                            query_index.folded(name_id)
                        };
                        let entries = query_index.entries(name_id);
                        if entries.is_empty() {
                            continue;
                        }
                        let Some(base_score) = score_name(
                            name,
                            folded_opt,
                            query,
                            has_wildcard,
                            all_terms_ascii,
                            &mut ascii_buf,
                            case_sensitive,
                            explicit_lock,
                        ) else {
                            continue;
                        };
                        for &ordinal in entries {
                            let ord_usize = ordinal as usize;
                            let Some(record) = records.get(ord_usize) else {
                                continue;
                            };
                            if record.is_tombstone()
                                || record.raw_path
                                || !record.is_dir
                                || matched_pids_sorted.binary_search(&record.path).is_ok()
                            {
                                continue;
                            }
                            if let Some(ref matcher) = ext_matcher {
                                if !matcher.matches(record.extension) {
                                    continue;
                                }
                            }
                            if !is_target_directory_self(read.record_parent(record), name, query) {
                                continue;
                            }
                            if use_custom_sort {
                                let key = super::sort_key_for_record(record, sort);
                                if let Some(worst) = sorted_top_k.worst() {
                                    if key < worst.score
                                        || (key == worst.score && name > worst.name())
                                    {
                                        continue;
                                    }
                                }
                                if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                                    continue;
                                }
                                if let Some(view) = read.view(EntryId(ord_usize)) {
                                    sorted_top_k.offer_path(ord_usize, key, view);
                                }
                            } else {
                                if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                                    continue;
                                }
                                let (parent_depth, parent_hidden) =
                                    read.record_parent_meta(record, query_index);
                                let final_score = ranking::score_record_with_meta(
                                    base_score,
                                    record.is_dir,
                                    parent_depth,
                                    parent_hidden,
                                    &rank_ctx,
                                    targets_hidden,
                                    0,
                                );
                                top_k.offer(ord_usize, final_score, name);
                            }
                        }
                    }
                }
            }

            // 通道 3：`raw_path` 别名记录补扫（严禁用 signature_at(record.name) 预筛）
            for &ordinal in &pcsr.raw_path_ordinals {
                let ord_usize = ordinal as usize;
                if let Some(record) = records.get(ord_usize) {
                    if record.is_tombstone() {
                        continue;
                    }
                    scan_raw_path_stage1a(
                        read,
                        ord_usize,
                        record,
                        query,
                        filter,
                        passthrough,
                        ext_matcher.as_ref(),
                        has_wildcard,
                        all_terms_ascii,
                        case_sensitive,
                        explicit_lock,
                        targets_hidden,
                        &rank_ctx,
                        use_custom_sort,
                        sort,
                        &mut top_k,
                        &mut sorted_top_k,
                        &mut ascii_buf,
                    );
                }
            }
        } else {
            // 阶段 1A 宽路径回退：展开为 status 查表并在唯一名粒度扫描
            let parent_status = stage0_plan.into_status_vec(read.parent_slot_len());
            for name_id in 0..query_index.slot_count() as u32 {
                let sig = query_index.signature_at(name_id);
                if sig == NameSignature::default() && !query_index.is_ready(name_id) {
                    continue;
                }
                if !sig.contains(required_signature) {
                    continue;
                }
                let entries = query_index.entries(name_id);
                if entries.is_empty() {
                    continue;
                }
                let Some(name) = read.name_text(name_id) else {
                    continue;
                };
                let folded_opt = if name.is_ascii() {
                    None
                } else {
                    query_index.folded(name_id)
                };
                let Some(base_score) = score_name(
                    name,
                    folded_opt,
                    query,
                    has_wildcard,
                    all_terms_ascii,
                    &mut ascii_buf,
                    case_sensitive,
                    explicit_lock,
                ) else {
                    continue;
                };

                if use_custom_sort {
                    for &ordinal in entries {
                        let ord_usize = ordinal as usize;
                        let Some(record) = records.get(ord_usize) else {
                            continue;
                        };
                        if record.is_tombstone() || record.raw_path {
                            continue;
                        }
                        let key = super::sort_key_for_record(record, sort);
                        if let Some(worst) = sorted_top_k.worst() {
                            if key < worst.score || (key == worst.score && name > worst.name()) {
                                continue;
                            }
                        }
                        let parent_quality = parent_status
                            .get(record.path as usize)
                            .copied()
                            .unwrap_or(ParentQuality::None);
                        let is_dir_self = parent_quality == ParentQuality::None
                            && query.is_dir_only
                            && record.is_dir
                            && is_target_directory_self(read.record_parent(record), name, query);
                        if parent_quality == ParentQuality::None && !is_dir_self {
                            continue;
                        }
                        if let Some(ref matcher) = ext_matcher {
                            if !matcher.matches(record.extension) {
                                continue;
                            }
                        }
                        if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                            continue;
                        }
                        if let Some(view) = read.view(EntryId(ord_usize)) {
                            sorted_top_k.offer_path(ord_usize, key, view);
                        }
                    }
                    continue;
                }

                let upper = base_score.upper_bound_with_extra(
                    &rank_ctx,
                    allow_dirs,
                    targets_hidden,
                    PATH_BONUS_DIRECT,
                );
                if let Some(worst) = top_k.worst() {
                    if upper < worst.score || (upper == worst.score && name > worst.name()) {
                        continue;
                    }
                }

                for &ordinal in entries {
                    let ord_usize = ordinal as usize;
                    let Some(record) = records.get(ord_usize) else {
                        continue;
                    };
                    if record.is_tombstone() || record.raw_path {
                        continue;
                    }
                    let parent_quality = parent_status
                        .get(record.path as usize)
                        .copied()
                        .unwrap_or(ParentQuality::None);
                    let is_dir_self = parent_quality == ParentQuality::None
                        && query.is_dir_only
                        && record.is_dir
                        && is_target_directory_self(read.record_parent(record), name, query);
                    if parent_quality == ParentQuality::None && !is_dir_self {
                        continue;
                    }
                    if let Some(ref matcher) = ext_matcher {
                        if !matcher.matches(record.extension) {
                            continue;
                        }
                    }
                    if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                        continue;
                    }

                    let path_bonus = match parent_quality {
                        ParentQuality::Direct => PATH_BONUS_DIRECT,
                        ParentQuality::Ancestor => PATH_BONUS_ANCESTOR,
                        ParentQuality::None => 0,
                    };
                    let (parent_depth, parent_hidden) =
                        read.record_parent_meta(record, query_index);
                    let final_score = ranking::score_record_with_meta(
                        base_score,
                        record.is_dir,
                        parent_depth,
                        parent_hidden,
                        &rank_ctx,
                        targets_hidden,
                        path_bonus,
                    );
                    top_k.offer(ord_usize, final_score, name);
                }
            }

            if has_raw_paths {
                if let Some(pcsr) = read.parent_csr_if_ready() {
                    for &ordinal in &pcsr.raw_path_ordinals {
                        if let Some(record) = records.get(ordinal as usize) {
                            if record.is_tombstone() {
                                continue;
                            }
                            scan_raw_path_stage1a(
                                read,
                                ordinal as usize,
                                record,
                                query,
                                filter,
                                passthrough,
                                ext_matcher.as_ref(),
                                has_wildcard,
                                all_terms_ascii,
                                case_sensitive,
                                explicit_lock,
                                targets_hidden,
                                &rank_ctx,
                                use_custom_sort,
                                sort,
                                &mut top_k,
                                &mut sorted_top_k,
                                &mut ascii_buf,
                            );
                        }
                    }
                } else {
                    for (ordinal, record) in records.iter().enumerate() {
                        if !record.is_tombstone() && record.raw_path {
                            scan_raw_path_stage1a(
                                read,
                                ordinal,
                                record,
                                query,
                                filter,
                                passthrough,
                                ext_matcher.as_ref(),
                                has_wildcard,
                                all_terms_ascii,
                                case_sensitive,
                                explicit_lock,
                                targets_hidden,
                                &rank_ctx,
                                use_custom_sort,
                                sort,
                                &mut top_k,
                                &mut sorted_top_k,
                                &mut ascii_buf,
                            );
                        }
                    }
                }
            }
        }
    } else if matched_entry_count <= 65_536
        && (matched_entry_count <= 4_096 || matched_entry_count <= records.len() / 8)
    {
        // 阶段 1B 目录驱动快路径：三通道严格互斥直出小目录及目录本体，免除百万全记录扫描
        let pcsr = read.parent_csr();
        let matched_list = match &stage0_plan {
            ParentMatchPlan::Sparse(list) => list.as_slice(),
            ParentMatchPlan::Dense { matched_list, .. } => matched_list.as_slice(),
        };

        // 通道 1：命中父目录在 ParentCsr 中的 !raw_path 记录
        for &(pid, parent_quality) in matched_list {
            let (base_slice, overflow_slice) = pcsr.parent_slices(pid);
            for &ordinal in base_slice.iter().chain(overflow_slice.iter()) {
                let ord_usize = ordinal as usize;
                let Some(record) = records.get(ord_usize) else {
                    continue;
                };
                if record.is_tombstone() {
                    continue;
                }
                if use_custom_sort {
                    let key = super::sort_key_for_record(record, sort);
                    if let Some(worst) = sorted_top_k.worst() {
                        if key < worst.score {
                            continue;
                        }
                    }
                }
                if let Some(ref matcher) = ext_matcher {
                    if !matcher.matches(record.extension) {
                        continue;
                    }
                }
                let name = read.record_name(record);
                if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                    continue;
                }
                if use_custom_sort {
                    let key = super::sort_key_for_record(record, sort);
                    if let Some(view) = read.view(EntryId(ord_usize)) {
                        sorted_top_k.offer_path(ord_usize, key, view);
                    }
                } else {
                    let is_dir_self = query.is_dir_only && record.is_dir && {
                        let parent = read.parent_text(record.path).unwrap_or("");
                        is_target_directory_self(parent, name, query)
                    };
                    let base = if is_dir_self {
                        BaseNameScore::for_exact_fast_path(name)
                    } else if parent_quality == ParentQuality::Direct {
                        BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0)
                    } else {
                        BaseNameScore::for_tier_only(name, MatchTier::Substring, 0)
                    };
                    let (parent_depth, parent_hidden) = read.record_parent_meta(record, query_index);
                    let final_score = ranking::score_record_with_meta(
                        base,
                        record.is_dir,
                        parent_depth,
                        parent_hidden,
                        &rank_ctx,
                        targets_hidden,
                        0,
                    );
                    top_k.offer(ord_usize, final_score, name);
                }
            }
        }

        // 通道 2：`is_dir_only` 目标目录本体补扫（经 RankedIndex::exact_bucket O(log U) 定位）
        if query.is_dir_only && !query.path_candidates.is_empty() {
            let leaves = target_dir_leaves(query);
            if !leaves.is_empty() {
                let matched_pids_sorted = build_sorted_matched_pids(matched_list);
                for name_id in dir_candidate_name_ids(read, query, &leaves) {
                    let Some(name) = read.name_text(name_id) else {
                        continue;
                    };
                    let entries = query_index.entries(name_id);
                    if entries.is_empty() {
                        continue;
                    }
                    for &ordinal in entries {
                        let ord_usize = ordinal as usize;
                        let Some(record) = records.get(ord_usize) else {
                            continue;
                        };
                        if record.is_tombstone()
                            || record.raw_path
                            || !record.is_dir
                            || matched_pids_sorted.binary_search(&record.path).is_ok()
                        {
                            continue;
                        }
                        if use_custom_sort {
                            let key = super::sort_key_for_record(record, sort);
                            if let Some(worst) = sorted_top_k.worst() {
                                if key < worst.score || (key == worst.score && name > worst.name())
                                {
                                    continue;
                                }
                            }
                        }
                        if let Some(ref matcher) = ext_matcher {
                            if !matcher.matches(record.extension) {
                                continue;
                            }
                        }
                        if !is_target_directory_self(read.record_parent(record), name, query) {
                            continue;
                        }
                        if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                            continue;
                        }
                        if use_custom_sort {
                            let key = super::sort_key_for_record(record, sort);
                            if let Some(view) = read.view(EntryId(ord_usize)) {
                                sorted_top_k.offer_path(ord_usize, key, view);
                            }
                        } else {
                            let base = BaseNameScore::for_exact_fast_path(name);
                            let (parent_depth, parent_hidden) =
                                read.record_parent_meta(record, query_index);
                            let final_score = ranking::score_record_with_meta(
                                base,
                                record.is_dir,
                                parent_depth,
                                parent_hidden,
                                &rank_ctx,
                                targets_hidden,
                                0,
                            );
                            top_k.offer(ord_usize, final_score, name);
                        }
                    }
                }
            }
        }

        // 通道 3：`raw_path` 别名记录补扫
        for &ordinal in &pcsr.raw_path_ordinals {
            let ord_usize = ordinal as usize;
            let Some(record) = records.get(ord_usize) else {
                continue;
            };
            if record.is_tombstone() {
                continue;
            }
            if use_custom_sort {
                let key = super::sort_key_for_record(record, sort);
                if let Some(worst) = sorted_top_k.worst() {
                    if key < worst.score {
                        continue;
                    }
                }
            }
            let (parent, name) = read.split_record(record);
            let parent_quality = evaluate_parent_quality(parent, query);
            let is_dir_self = query.is_dir_only
                && record.is_dir
                && is_target_directory_self(parent, name, query);
            if !is_dir_self && parent_quality == ParentQuality::None {
                continue;
            }
            if let Some(ref matcher) = ext_matcher {
                if !matcher.matches(record.extension) {
                    continue;
                }
            }
            if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                continue;
            }
            if use_custom_sort {
                let key = super::sort_key_for_record(record, sort);
                if let Some(view) = read.view(EntryId(ord_usize)) {
                    sorted_top_k.offer_path(ord_usize, key, view);
                }
            } else {
                let base = if is_dir_self {
                    BaseNameScore::for_exact_fast_path(name)
                } else if parent_quality == ParentQuality::Direct {
                    BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0)
                } else {
                    BaseNameScore::for_tier_only(name, MatchTier::Substring, 0)
                };
                let (parent_depth, parent_hidden) = read.record_parent_meta(record, query_index);
                let final_score = ranking::score_record_with_meta(
                    base,
                    record.is_dir,
                    parent_depth,
                    parent_hidden,
                    &rank_ctx,
                    targets_hidden,
                    0,
                );
                top_k.offer(ord_usize, final_score, name);
            }
        }
    } else {
        // 阶段 1B 宽目录全记录扫描：命中占比 > 50% 时转全表扫，超阈值切入常驻并行池分块归并
        let parent_status = stage0_plan.into_status_vec(read.parent_slot_len());
        if records.len() >= crate::search::pool::PAR_RECORDS_MIN {
            use rayon::prelude::*;
            let chunk_size = crate::search::pool::PAR_RECORDS_CHUNK;
            if use_custom_sort {
                let global_floor = AtomicU64::new(0);
                let chunk_tops: Vec<TopK<'_, u64>> = crate::search::pool::search_pool().install(|| {
                    records
                        .par_chunks(chunk_size)
                        .enumerate()
                        .map(|(chunk_idx, slice)| {
                            let base_ord = chunk_idx * chunk_size;
                            let mut local = TopK::new(max_results);
                            let mut floor_cache = 0u64;
                            for (offset, record) in slice.iter().enumerate() {
                                if record.is_tombstone() {
                                    continue;
                                }
                                let ordinal = base_ord + offset;
                                let key = super::sort_key_for_record(record, sort);
                                if key < floor_cache {
                                    continue;
                                }
                                let parent_quality = if record.raw_path {
                                    let (parent, _) = read.split_record(record);
                                    evaluate_parent_quality(parent, query)
                                } else {
                                    parent_status
                                        .get(record.path as usize)
                                        .copied()
                                        .unwrap_or(ParentQuality::None)
                                };
                                let is_dir_self = query.is_dir_only && record.is_dir && {
                                    let (parent, name) = read.split_record(record);
                                    is_target_directory_self(parent, name, query)
                                };
                                if !is_dir_self && parent_quality == ParentQuality::None {
                                    continue;
                                }
                                if let Some(ref matcher) = ext_matcher {
                                    if !matcher.matches(record.extension) {
                                        continue;
                                    }
                                }
                                let name = read.record_name(record);
                                if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                                    continue;
                                }
                                if let Some(view) = read.view(EntryId(ordinal)) {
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
                for chunk_top in chunk_tops {
                    sorted_top_k.merge(chunk_top);
                }
            } else {
                let chunk_tops: Vec<TopK<'_, RankScore>> =
                    crate::search::pool::search_pool().install(|| {
                        records
                            .par_chunks(chunk_size)
                            .enumerate()
                            .map(|(chunk_idx, slice)| {
                                let base_ord = chunk_idx * chunk_size;
                                let mut local = TopK::new(max_results);
                                for (offset, record) in slice.iter().enumerate() {
                                    if record.is_tombstone() {
                                        continue;
                                    }
                                    let ordinal = base_ord + offset;
                                    let parent_quality = if record.raw_path {
                                        let (parent, _) = read.split_record(record);
                                        evaluate_parent_quality(parent, query)
                                    } else {
                                        parent_status
                                            .get(record.path as usize)
                                            .copied()
                                            .unwrap_or(ParentQuality::None)
                                    };
                                    let is_dir_self = query.is_dir_only && record.is_dir && {
                                        let (parent, name) = read.split_record(record);
                                        is_target_directory_self(parent, name, query)
                                    };
                                    if !is_dir_self && parent_quality == ParentQuality::None {
                                        continue;
                                    }
                                    if let Some(ref matcher) = ext_matcher {
                                        if !matcher.matches(record.extension) {
                                            continue;
                                        }
                                    }
                                    let name = read.record_name(record);
                                    if !passthrough
                                        && !filter.matches_record_in(read, record, Some(name))
                                    {
                                        continue;
                                    }
                                    let base = if is_dir_self {
                                        BaseNameScore::for_exact_fast_path(name)
                                    } else if parent_quality == ParentQuality::Direct {
                                        BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0)
                                    } else {
                                        BaseNameScore::for_tier_only(name, MatchTier::Substring, 0)
                                    };
                                    let (parent_depth, parent_hidden) =
                                        read.record_parent_meta(record, query_index);
                                    let final_score = ranking::score_record_with_meta(
                                        base,
                                        record.is_dir,
                                        parent_depth,
                                        parent_hidden,
                                        &rank_ctx,
                                        targets_hidden,
                                        0,
                                    );
                                    local.offer(ordinal, final_score, name);
                                }
                                local
                            })
                            .collect()
                    });
                for chunk_top in chunk_tops {
                    top_k.merge(chunk_top);
                }
            }
        } else {
            for (ordinal, record) in records.iter().enumerate() {
                if record.is_tombstone() {
                    continue;
                }
                if use_custom_sort {
                    let key = super::sort_key_for_record(record, sort);
                    if let Some(worst) = sorted_top_k.worst() {
                        if key < worst.score {
                            continue;
                        }
                    }
                }
                let parent_quality = if record.raw_path {
                    let (parent, _) = read.split_record(record);
                    evaluate_parent_quality(parent, query)
                } else {
                    parent_status
                        .get(record.path as usize)
                        .copied()
                        .unwrap_or(ParentQuality::None)
                };

                let is_dir_self = query.is_dir_only && record.is_dir && {
                    let (parent, name) = read.split_record(record);
                    is_target_directory_self(parent, name, query)
                };

                if !is_dir_self && parent_quality == ParentQuality::None {
                    continue;
                }
                if let Some(ref matcher) = ext_matcher {
                    if !matcher.matches(record.extension) {
                        continue;
                    }
                }
                let name = read.record_name(record);
                if !passthrough && !filter.matches_record_in(read, record, Some(name)) {
                    continue;
                }

                if use_custom_sort {
                    let key = super::sort_key_for_record(record, sort);
                    if let Some(view) = read.view(EntryId(ordinal)) {
                        sorted_top_k.offer_path(ordinal, key, view);
                    }
                } else {
                    let base = if is_dir_self {
                        BaseNameScore::for_exact_fast_path(name)
                    } else if parent_quality == ParentQuality::Direct {
                        BaseNameScore::for_tier_only(name, MatchTier::Prefix, 0)
                    } else {
                        BaseNameScore::for_tier_only(name, MatchTier::Substring, 0)
                    };
                    let (parent_depth, parent_hidden) =
                        read.record_parent_meta(record, query_index);
                    let final_score = ranking::score_record_with_meta(
                        base,
                        record.is_dir,
                        parent_depth,
                        parent_hidden,
                        &rank_ctx,
                        targets_hidden,
                        0,
                    );
                    top_k.offer(ordinal, final_score, name);
                }
            }
        }
    }

    // 阶段 2：仅对 Top-K 结果计算高亮区间
    let kw_prepared: Vec<(&str, String)> = query
        .name_terms
        .iter()
        .map(|t| (t.as_str(), crate::cjk::fold_str(t)))
        .collect();
    let kw_refs: Vec<(&str, &str)> = kw_prepared
        .iter()
        .map(|(raw, lower)| (*raw, lower.as_str()))
        .collect();
    let target_names: Vec<(&str, String)> = query
        .path_candidates
        .iter()
        .map(|cand| {
            let target = split_path(cand.pattern.trim_end_matches('/')).1;
            (target, crate::cjk::fold_str(target))
        })
        .collect();

    let chosen: Vec<(usize, f64)> = if use_custom_sort {
        sorted_top_k
            .finish()
            .into_iter()
            .map(|c| (c.ordinal, 1.0))
            .collect()
    } else {
        top_k
            .finish()
            .into_iter()
            .map(|c| (c.ordinal, c.score.to_f64()))
            .collect()
    };
    chosen
        .into_iter()
        .map(|(ordinal, base_f64)| {
            let view = read
                .view(EntryId(ordinal))
                .expect("valid compact reference");
            let (parent, name) = read.split_record(&read.records()[ordinal]);

            let is_dir_self = view.is_dir && is_target_directory_self(parent, name, query);
            let parent_match_positions = find_parent_highlight_range(parent, query)
                .into_iter()
                .collect();

            let name_folded = crate::cjk::fold_cow(name);
            let match_positions = if is_dir_self && query.name_terms.is_empty() {
                // 目标目录实体自身：优先匹配与真实目录名一致的候选别名并高亮其末级目录名
                match target_names
                    .iter()
                    .find(|(_, tl)| tl.as_str() == name_folded.as_ref())
                    .or_else(|| target_names.first())
                {
                    Some((target, target_lower)) => {
                        find_positions(view.name, &name_folded, &[(*target, target_lower.as_str())])
                    }
                    None => Vec::new(),
                }
            } else {
                find_positions(view.name, &name_folded, &kw_refs)
            };

            let score = if use_custom_sort
                || (query.name_terms.is_empty()
                    && is_dir_self
                    && (targets_hidden || !ranking::is_record_hidden(name, parent)))
            {
                1.0
            } else {
                base_f64
            };

            AdvancedSearchResult {
                entry: view.materialize(),
                score,
                match_positions,
                parent_match_positions,
                search_mode: SearchMode::Substring,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::{FileEntry, IndexStore};

    /// 同名记录分属不同目录：判定结果按唯一名复用后，命中与未命中都不能串到别的记录上。
    #[test]
    fn shared_names_keep_per_record_results() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/p/src/main.rs", false),
            make_entry("main.rs", "/p/lib/main.rs", false),
            make_entry("main.rs", "/q/src/main.rs", false),
            make_entry("other.rs", "/p/src/other.rs", false),
            make_entry("Main.RS", "/p/src/deep/Main.RS", false),
            make_entry("中文笔记.txt", "/p/src/中文笔记.txt", false),
            // 名字与路径末段不一致的原始路径记录：按路径末段搜索，不走按名缓存。
            make_entry("alias", "/p/src/alias", false),
            make_entry("alias", "/p/src/actual", false),
        ]);
        let run = |query: &str| {
            let query = PathQuery::parse(query).unwrap();
            let mut paths: Vec<_> = search(&store, &query, &CompiledRecordFilter::default(), 500)
                .into_iter()
                .map(|result| result.entry.path)
                .collect();
            paths.sort();
            paths
        };

        assert_eq!(
            run("src/main"),
            ["/p/src/deep/Main.RS", "/p/src/main.rs", "/q/src/main.rs"]
        );
        assert_eq!(run("lib/main"), ["/p/lib/main.rs"]);
        assert_eq!(run("src/ma*.rs"), ["/p/src/deep/Main.RS", "/p/src/main.rs", "/q/src/main.rs"]);
        assert_eq!(run("src/zhongwen"), ["/p/src/中文笔记.txt"]);
        assert_eq!(run("src/actual"), ["/p/src/actual"]);
        assert!(run("src/missing").is_empty());
    }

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

    fn test_store() -> IndexStore {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("main.rs", "/project/src/main.rs", false),
            make_entry("mod.rs", "/project/src/search/mod.rs", false),
            make_entry("mod.rs", "/project/src/watcher/mod.rs", false),
            make_entry("mod.rs", "/other/repo/src/mod.rs", false),
            make_entry("Desktop", "/Users/tester/Desktop", true),
            make_entry("Desktop", "/var/tmp/backup/Desktop", true),
            make_entry("notes.txt", "/Users/tester/Desktop/notes.txt", false),
            make_entry("deep.txt", "/Users/tester/Desktop/sub/deep.txt", false),
            make_entry("app.log", "/var/log/app.log", false),
            make_entry("app.log", "/opt/release/app.log", false),
        ]);
        store
    }

    #[test]
    fn test_parent_highlight_trailing_slash_trimmed() {
        let query = PathQuery::parse("src/main.rs").unwrap();
        let range = find_parent_highlight_range("/Users/tester/project/src/", &query);
        assert_eq!(range, Some((22, 25))); // 对应 "src"，不包含末尾斜杠
    }

    #[test]
    fn test_search_relative_path() {
        let store = test_store();
        let query = PathQuery::parse("src/main.rs").unwrap();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, &query, &filter, 10);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.name, "main.rs");
        assert_eq!(results[0].entry.path, "/project/src/main.rs");
        assert_eq!(results[0].parent_match_positions, vec![(9, 12)]); // "src" 长度为 3，不包含末尾斜杠
    }

    #[test]
    fn test_search_parent_filter_no_false_negatives() {
        let store = test_store();
        let query = PathQuery::parse("search/mod.rs").unwrap();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, &query, &filter, 10);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.path, "/project/src/search/mod.rs");
    }

    #[test]
    fn test_search_dir_trailing_slash() {
        let store = test_store();
        let query = PathQuery::parse("Desktop/").unwrap();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, &query, &filter, 10);

        // 应命中两个同名 Desktop 目录实体本身以及 Desktop 下的所有子孙文件
        assert_eq!(results.len(), 4);
        let paths: Vec<&str> = results.iter().map(|r| r.entry.path.as_str()).collect();
        assert!(paths.contains(&"/Users/tester/Desktop"));
        assert!(paths.contains(&"/var/tmp/backup/Desktop"));
        assert!(paths.contains(&"/Users/tester/Desktop/notes.txt"));
        assert!(paths.contains(&"/Users/tester/Desktop/sub/deep.txt"));

        // 目标目录本身得到最高分 500
        assert_eq!(results[0].score, 1.0);
    }

    #[test]
    fn test_search_dir_with_parent_prefix_no_false_positives() {
        let store = test_store();
        let query = PathQuery::parse("tester/Desktop/").unwrap();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, &query, &filter, 10);

        // 仅匹配 /Users/tester/Desktop 及其子项，不匹配 /var/tmp/backup/Desktop
        let paths: Vec<&str> = results.iter().map(|r| r.entry.path.as_str()).collect();
        assert!(paths.contains(&"/Users/tester/Desktop"));
        assert!(!paths.contains(&"/var/tmp/backup/Desktop"));
    }

    #[test]
    fn test_search_multi_word_with_extension() {
        let store = test_store();
        let query = PathQuery::parse("release/app .log").unwrap();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, &query, &filter, 10);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.path, "/opt/release/app.log");
    }

    #[test]
    fn test_search_scope_filter() {
        let store = test_store();
        let query = PathQuery::parse("in:/var/log/ app").unwrap();
        let filter = CompiledRecordFilter::default();
        let results = search(&store, &query, &filter, 10);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.path, "/var/log/app.log");
    }

    #[test]
    fn test_path_search_with_compiled_filter() {
        let store = test_store();
        let read = store.read();
        let query_filter = super::super::QueryFilter {
            file_type: super::super::FileType::Document,
            custom_ext: None,
            ..Default::default()
        };
        let filter = CompiledRecordFilter::compile(&read, &query_filter);
        drop(read);

        // Desktop/ 下包含目录 Desktop、notes.txt、deep.txt。Document 过滤下仅保留 notes.txt 与 deep.txt
        let query = PathQuery::parse("Desktop/").unwrap();
        let results = search(&store, &query, &filter, 10);
        assert_eq!(results.len(), 2);
        let names: Vec<&str> = results.iter().map(|r| r.entry.name.as_str()).collect();
        assert!(names.contains(&"notes.txt"));
        assert!(names.contains(&"deep.txt"));
    }

    #[test]
    fn test_cn_alias_parent_match_and_relative_in_scope_boundary() {
        let store = IndexStore::new();
        store.replace(vec![
            FileEntry {
                name: "Desktop".to_string(),
                path: "/Users/u/Desktop".to_string(),
                is_dir: true,
                size: 0,
                modified: 0,
                created_at: 0,
                extension: String::new(),
            },
            FileEntry {
                name: "周报.docx".to_string(),
                path: "/Users/u/Desktop/周报.docx".to_string(),
                is_dir: false,
                size: 100,
                modified: 0,
                created_at: 0,
                extension: "docx".to_string(),
            },
            FileEntry {
                name: "report.pdf".to_string(),
                path: "/Users/u/Downloads/report.pdf".to_string(),
                is_dir: false,
                size: 100,
                modified: 0,
                created_at: 0,
                extension: "pdf".to_string(),
            },
            FileEntry {
                name: "report.pdf".to_string(),
                path: "/Users/u/mydownloads/report.pdf".to_string(),
                is_dir: false,
                size: 100,
                modified: 0,
                created_at: 0,
                extension: "pdf".to_string(),
            },
        ]);
        let read = store.read();
        let filter = CompiledRecordFilter::compile(&read, &crate::search::filter::QueryFilter::default());
        drop(read);

        let q_alias = PathQuery::parse("桌面/周报").unwrap();
        let res_alias = search(&store, &q_alias, &filter, 10);
        assert_eq!(res_alias.len(), 1);
        assert_eq!(res_alias[0].entry.path, "/Users/u/Desktop/周报.docx");
        assert_eq!(res_alias[0].parent_match_positions, vec![(9, 16)]);

        let q_dir_self = PathQuery::parse("桌面/").unwrap();
        let res_self = search(&store, &q_dir_self, &filter, 10);
        let paths: Vec<&str> = res_self.iter().map(|r| r.entry.path.as_str()).collect();
        assert!(paths.contains(&"/Users/u/Desktop"));
        assert!(paths.contains(&"/Users/u/Desktop/周报.docx"));

        let q_scope = PathQuery::parse("in:下载 report").unwrap();
        let res_scope = search(&store, &q_scope, &filter, 10);
        let scope_paths: Vec<&str> = res_scope.iter().map(|r| r.entry.path.as_str()).collect();
        assert_eq!(scope_paths, vec!["/Users/u/Downloads/report.pdf"]);
    }

    #[test]
    fn test_directory_driven_boundaries_nested_empty_raw_and_custom_sort() {
        let mut entries = vec![
            make_entry("Desktop", "/Users/u/Desktop", true),
            make_entry("Desktop", "/Users/u/Desktop/Desktop", true),
            make_entry("desktop_note.txt", "/Users/u/Desktop/desktop_note.txt", false),
            make_entry("EmptyDir", "/Users/u/EmptyDir", true),
            // raw_path alias (name != basename)
            FileEntry {
                name: "alias_only".into(),
                path: "/Users/u/Desktop/actual_target.rs".into(),
                is_dir: false,
                size: 999_999,
                modified: 1_900_000_000,
                created_at: 100,
                extension: "rs".into(),
            },
        ];
        // 填充足够噪声目录保证目录驱动触发
        for i in 0..4000 {
            entries.push(FileEntry {
                name: format!("noise_{i:04}.txt"),
                path: format!("/synthetic/bucket_{:04}/noise_{i:04}.txt", i / 2),
                is_dir: false,
                size: i as u64,
                modified: 1_700_000_000 + i as u64,
                created_at: 100,
                extension: "txt".into(),
            });
        }
        let store = IndexStore::new();
        store.replace(entries);
        store.warm_query_index();
        let read = store.read();
        let filter = CompiledRecordFilter::default();

        // 1. Desktop/: 含独立本体、嵌套目录只出现一次且不重复
        let q_desktop = PathQuery::parse("Desktop/").unwrap();
        let res_desktop = search_index(&read, &q_desktop, &filter, 50, false, false);
        let desktop_paths: Vec<&str> = res_desktop.iter().map(|r| r.entry.path.as_str()).collect();
        assert!(desktop_paths.contains(&"/Users/u/Desktop"));
        assert_eq!(
            desktop_paths
                .iter()
                .filter(|&&p| p == "/Users/u/Desktop/Desktop")
                .count(),
            1
        );
        assert!(desktop_paths.contains(&"/Users/u/Desktop/actual_target.rs"));

        // 2. EmptyDir/: 空目录本体必须命中
        let q_empty = PathQuery::parse("EmptyDir/").unwrap();
        let res_empty = search_index(&read, &q_empty, &filter, 10, false, false);
        assert_eq!(res_empty.len(), 1);
        assert_eq!(res_empty[0].entry.path, "/Users/u/EmptyDir");

        // 3. Stage 1A + is_dir_only: "Desktop/ desktop"
        let q_stage1a_dir = PathQuery::parse("Desktop/ desktop").unwrap();
        let res_1a = search_index(&read, &q_stage1a_dir, &filter, 50, false, false);
        let paths_1a: Vec<&str> = res_1a.iter().map(|r| r.entry.path.as_str()).collect();
        assert!(paths_1a.contains(&"/Users/u/Desktop"));
        assert!(paths_1a.contains(&"/Users/u/Desktop/Desktop"));
        assert!(paths_1a.contains(&"/Users/u/Desktop/desktop_note.txt"));

        // 4. raw_path 别名按真实末段匹配
        let q_raw = PathQuery::parse("in:/Users/u/Desktop actual_target").unwrap();
        let res_raw = search_index(&read, &q_raw, &filter, 10, false, false);
        assert_eq!(res_raw.len(), 1);
        assert_eq!(res_raw[0].entry.path, "/Users/u/Desktop/actual_target.rs");

        // 5. in: + 自定义排序 ModifiedDesc / SizeDesc
        let q_scope = PathQuery::parse("in:/Users/u/Desktop").unwrap();
        let res_mod = search_index_with_sort(
            &read,
            &q_scope,
            &filter,
            10,
            false,
            false,
            super::super::SearchSort::ModifiedDesc,
        );
        assert_eq!(res_mod[0].entry.path, "/Users/u/Desktop/actual_target.rs");
        let res_size = search_index_with_sort(
            &read,
            &q_scope,
            &filter,
            10,
            false,
            false,
            super::super::SearchSort::SizeDesc,
        );
        assert_eq!(res_size[0].entry.path, "/Users/u/Desktop/actual_target.rs");

        // 6. in:个人（混合 $HOME 绝对候选与 个人/ 相对候选，不崩溃且正常评估）
        let q_home = PathQuery::parse("in:个人 desktop").unwrap();
        let _ = search_index(&read, &q_home, &filter, 10, false, false);
    }
}
