use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};


use super::super::disjunction::merge_highlight_spans;
use super::super::ranking::{
    self, is_app_bundle_name, BaseNameScore, MatchTier, RankScore, RecordRankContext, PATH_BONUS_DIRECT,
};
use super::super::text_match::text_starts_with_needle;
use super::super::top_k::TopK;
use super::super::{
    sort_key_for_store, AdvancedSearchResult, CompiledRecordFilter,
    SearchMode, SearchSort,
};
use crate::compact_index::{split_path, CompactIndex, EntryId};
use super::channel::*;

/// 严格证明正则绝不可能匹配 `/`、起止锚点或跨边界字符类，方可安全走目录树 DFS 分离通道；
/// 任何包含 `.`、`/`、`[...]`、`^`、`$` 或 `\S`/`\W`/`\D`/`\x..` 等可跨 `/` 模式的正则统一走完整路径并行扫描。
#[inline]
fn regex_cannot_match_slash(raw_pat: &str) -> bool {
    let mut chars = raw_pat.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' | '.' | '^' | '$' | '[' => return false,
            '\\' => {
                let Some(next) = chars.next() else {
                    return false;
                };
                let safe_escape = matches!(next, 'd' | 'w' | 's' | 'b' | 'B')
                    || (next.is_ascii_punctuation() && next != '/');
                if !safe_escape {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// 检测正则在字符类 `[...]` 之外是否包含起止位置锚点（`^`、`$`、`\A`、`\z`、`\Z`）。
#[inline]
fn has_top_level_regex_anchor(raw_pat: &str) -> bool {
    let mut chars = raw_pat.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                if !in_class && matches!(next, 'A' | 'z' | 'Z') {
                    return true;
                }
            }
            continue;
        }
        if in_class {
            if c == ']' {
                in_class = false;
            }
            continue;
        }
        match c {
            '[' => in_class = true,
            '^' | '$' => return true,
            _ => {}
        }
    }
    false
}

/// 从起始锚定且无顶层 `|` 分支的正则中提取必含字面首前缀，返回 `(prefix, case_insensitive)`。
/// 仅供完整路径正则引擎在目录树或父目录层 O(1) 剪枝，绝不过度剪枝含 `?`/`*`/`{` 或顶层 `|` 的表达式。
fn anchored_start_literal_prefix(raw_pat: &str, base_case_sensitive: bool) -> Option<(String, bool)> {
    let mut s = raw_pat.trim();
    let mut ci = !base_case_sensitive;
    while let Some(rest) = s.strip_prefix("(?") {
        let Some(close_idx) = rest.find(')') else {
            return None;
        };
        let flags = &rest[..close_idx];
        // 若包含捕获组/非纯旗标（含 `:`, `<`, `=`, `!`, `P`）或多行/空白模式（`m`, `x`），直接放弃静态提取
        if flags.contains(':')
            || flags.contains('<')
            || flags.contains('=')
            || flags.contains('!')
            || flags.contains('P')
            || flags.contains('m')
            || flags.contains('x')
        {
            return None;
        }
        let mut neg = false;
        for ch in flags.chars() {
            match ch {
                '-' => neg = true,
                'i' => ci = !neg,
                'u' | 's' | 'U' => {}
                _ => return None,
            }
        }
        s = &rest[close_idx + 1..];
    }

    let after_anchor = if let Some(rest) = s.strip_prefix('^') {
        rest
    } else if let Some(rest) = s.strip_prefix(r"\A") {
        rest
    } else {
        return None;
    };

    // 检查剩余模式是否存在顶层 `|` 分支，若存在则无法抽出单一必选首前缀
    {
        let mut chars = after_anchor.chars();
        let mut paren_depth = 0usize;
        let mut in_class = false;
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                let _ = chars.next();
                continue;
            }
            if in_class {
                if ch == ']' {
                    in_class = false;
                }
                continue;
            }
            match ch {
                '[' => in_class = true,
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                '|' if paren_depth == 0 => return None,
                _ => {}
            }
        }
    }

    let mut prefix = String::new();
    let mut chars = after_anchor.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let Some(next) = chars.next() else {
                    break;
                };
                if matches!(next, '/' | '.' | '-' | '_' | '\\' | '+' | '*') {
                    prefix.push(next);
                } else {
                    break;
                }
            }
            '?' | '*' | '{' => {
                prefix.pop();
                break;
            }
            '.' | '+' | '(' | ')' | '[' | ']' | '|' | '$' | '^' => break,
            c => prefix.push(c),
        }
    }

    (!prefix.is_empty()).then_some((prefix, ci))
}

/// 判定单个父目录路径是否仍有机会匹配起始锚定前缀 `pref`：
/// 当 `parent.len() >= pref.len()` 时直接要求以 `pref` 开头；当 `parent` 仍短于 `pref` 时要求 `pref` 以 `parent` 开头。
#[inline]
fn parent_can_match_anchor_prefix(
    parent: &str,
    pref: &str,
    pref_folded: &str,
    pref_ascii: bool,
    ci: bool,
) -> bool {
    if !ci {
        let p_norm = crate::cjk::normalize_nfc_cow(parent);
        if p_norm.len() >= pref.len() {
            p_norm.starts_with(pref)
        } else {
            pref.starts_with(p_norm.as_ref())
        }
    } else if parent.is_ascii() && pref_ascii {
        if parent.len() >= pref.len() {
            text_starts_with_needle(parent, pref_folded, true, false)
        } else {
            let p_fold = crate::cjk::fold_cow(parent);
            pref_folded.starts_with(p_fold.as_ref())
        }
    } else {
        let p_fold = crate::cjk::fold_cow(parent);
        if p_fold.len() >= pref_folded.len() {
            p_fold.starts_with(pref_folded)
        } else {
            pref_folded.starts_with(p_fold.as_ref())
        }
    }
}

/// 完整路径正则 `raw_paths` 补扫（供目录树 DFS 与跨边界并行父目录扫描共用）。
#[allow(clippy::too_many_arguments)]
fn eval_regex_raw_paths<'a>(
    read: &'a CompactIndex,
    re: &regex::Regex,
    filter: &CompiledRecordFilter,
    seen_paths: &HashSet<String>,
    sort: SearchSort,
    targets_hidden: bool,
    skip_channel1: bool,
    rank_ctx: &RecordRankContext,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
) {
    let store = read.record_store();
    let pcsr = read.parent_csr();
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
        let raw_nfc = crate::cjk::normalize_nfc_cow(raw_path);
        let matched_raw = re.is_match(&raw_nfc);
        let matched_name = if matched_raw {
            false
        } else {
            let name_nfc = crate::cjk::normalize_nfc_cow(view.name);
            re.is_match(&name_nfc)
        };
        if !matched_raw && !matched_name {
            continue;
        }
        if !seen_paths.is_empty() && seen_paths.contains(raw_path) {
            continue;
        }
        if sort == SearchSort::Relevance {
            let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
            let overlaps_name = matched_name || {
                let raw_parent = split_path(raw_path).0;
                let parent_nfc_len = crate::cjk::normalize_nfc_cow(raw_parent).len();
                re.find_iter(&raw_nfc).any(|m| m.end() > parent_nfc_len)
            };
            let score = if overlaps_name {
                let base = if skip_channel1 {
                    BaseNameScore::for_tier_only(view.name, MatchTier::Substring, 0)
                } else {
                    BaseNameScore::for_hybrid_parent_name(view.name, true, 0)
                };
                ranking::score_record_with_meta(
                    base,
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
            top_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
        }
    }
}

/// 复用已编译 `UserRegex` 执行完整路径正则检索，消除双通道重复编译并统一捕获组高亮。
pub(in super::super) fn search_compiled_regex_full_path(
    read: &CompactIndex,
    compiled: &super::super::regex::UserRegex,
    filter: &CompiledRecordFilter,
    max_results: usize,
    sort: SearchSort,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }
    let raw_pat = compiled.pattern.as_str();
    let re = &compiled.regex;

    let rank_ctx = RecordRankContext::full_path();
    let skip_channel1 = raw_pat.contains('/') || has_top_level_regex_anchor(raw_pat);
    let mut channel1 = if !skip_channel1 {
        super::super::regex_search::search_compiled_with_sort_and_ctx(
            read,
            compiled,
            filter,
            max_results,
            sort,
            rank_ctx,
        )
    } else {
        Vec::new()
    };

    for res in &mut channel1 {
        if res.parent_match_positions.is_empty() {
            let parent = split_path(&res.entry.path).0;
            res.parent_match_positions = compiled.highlight_spans(parent_display(parent));
        }
    }

    let seen_paths: HashSet<String> = channel1.iter().map(|r| r.entry.path.clone()).collect();
    let targets_hidden = raw_pat.starts_with(r"\.")
        || raw_pat.contains(r"/\.")
        || filter.targets_hidden_scope();
    let store = read.record_store();
    let can_use_dir_dfs = regex_cannot_match_slash(raw_pat);

    if can_use_dir_dfs {
        return scan_regex_dir_dfs(
            read,
            store,
            compiled,
            filter,
            channel1,
            &seen_paths,
            max_results,
            sort,
            targets_hidden,
            skip_channel1,
            &rank_ctx,
        );
    }

    // 含 `/`、字符类、`.` 或锚点的跨边界正则：按父目录桶并行评估（先裁剪起始锚定前缀与 `in:` 作用域），
    // 每个目录只格式化一次父路径，大幅降低全路径重构与正则匹配开销。
    let anchor_prefix = anchored_start_literal_prefix(raw_pat, compiled.case_sensitive);
    let anchor_folded: Option<(String, String, bool, bool)> = anchor_prefix.map(|(pref, ci)| {
        let pf = crate::cjk::fold_str(&pref);
        let ascii = pf.is_ascii();
        (pref, pf, ascii, ci)
    });
    let candidate_pids = collect_regex_candidate_pids(read, filter, anchor_folded.as_ref());

    let mut top_rel: TopK<'_, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'_, u64> = TopK::new(max_results);
    scan_regex_cross_boundary_parallel(
        read,
        store,
        re,
        filter,
        &candidate_pids,
        anchor_folded.as_ref(),
        &seen_paths,
        max_results,
        sort,
        targets_hidden,
        skip_channel1,
        &rank_ctx,
        &mut top_rel,
        &mut top_sort,
    );

    eval_regex_raw_paths(
        read,
        re,
        filter,
        &seen_paths,
        sort,
        targets_hidden,
        skip_channel1,
        &rank_ctx,
        &mut top_rel,
        &mut top_sort,
    );

    let ch2_ordinals = finish_channel2_top_k(sort, top_rel, top_sort);
    let mut ch2 = Vec::with_capacity(ch2_ordinals.len());
    for (ord, score) in ch2_ordinals {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let (parent, name) = split_path(&entry.path);
        let p_len = parent.len();
        let p_disp_len = parent_display(parent).len();
        let mut match_positions = Vec::new();
        let mut parent_match_positions = Vec::new();
        for (os, oe) in compiled.highlight_spans(&entry.path) {
            if os < p_disp_len {
                let pe = oe.min(p_disp_len);
                if os < pe {
                    parent_match_positions.push((os, pe));
                }
            }
            if oe > p_len {
                let ns = os.saturating_sub(p_len);
                let ne = oe - p_len;
                if ns < ne && ne <= entry.name.len() && name == entry.name {
                    match_positions.push((ns, ne));
                }
            }
        }
        if name != entry.name {
            match_positions = compiled.highlight_spans(&entry.name);
        }
        let name_len = entry.name.len();
        ch2.push(AdvancedSearchResult {
            entry,
            score,
            match_positions: merge_highlight_spans(match_positions, name_len),
            parent_match_positions: merge_highlight_spans(parent_match_positions, p_disp_len),
            search_mode: SearchMode::Regex,
        });
    }
    merge_channel_results(channel1, ch2, max_results, sort)
}

#[allow(clippy::too_many_arguments)]
fn scan_regex_dir_dfs<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    compiled: &super::super::regex::UserRegex,
    filter: &CompiledRecordFilter,
    channel1: Vec<AdvancedSearchResult>,
    seen_paths: &HashSet<String>,
    max_results: usize,
    sort: SearchSort,
    targets_hidden: bool,
    skip_channel1: bool,
    rank_ctx: &RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let re = &compiled.regex;
    if sort == SearchSort::Relevance && channel1.len() >= max_results && read.pool_counts().3 == 0 {
        let ch1_worst_f64 = channel1.last().map_or(0.0, |r| r.score);
        let ch2_max_score =
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true, rank_ctx)
                .to_f64();
        if ch1_worst_f64 > ch2_max_score {
            return channel1;
        }
    }
    // 0 = 未命中, 1 = 祖先命中, 2 = 末段直接命中
    let dir_hits = eval_dirs_parallel(
        read,
        |q: u8| q != 0,
        |parent| {
            let disp = parent_display(parent);
            let last = last_segment(parent);
            if !last.is_empty() {
                let last_nfc = crate::cjk::normalize_nfc_cow(last);
                if re.is_match(&last_nfc) {
                    return (2u8, false);
                }
            }
            let disp_nfc = crate::cjk::normalize_nfc_cow(disp);
            if re.is_match(&disp_nfc) {
                return (1u8, false);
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

    let pcsr = read.parent_csr();
    let has_raw_paths = !pcsr.raw_path_ordinals.is_empty();
    if full_dirs.is_empty() && !has_raw_paths {
        return channel1;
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
                rank_ctx,
            );
            (dir_upper, pid, is_direct, depth, is_hidden_parent)
        })
        .collect();
    if sort == SearchSort::Relevance {
        full_dirs_ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }

    let mut top_rel: TopK<'_, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'_, u64> = TopK::new(max_results);
    let mut path_buf = String::with_capacity(256);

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
                    rank_ctx,
                );
                if let Some(worst) = top_rel.worst() {
                    if score < worst.score {
                        continue;
                    }
                }
                let Some(view) = read.view(EntryId(ord)) else {
                    continue;
                };
                if !seen_paths.is_empty() {
                    view.path_into(&mut path_buf);
                    if seen_paths.contains(path_buf.as_str()) {
                        continue;
                    }
                }
                top_rel.offer_path(ord, score, view);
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
                if !seen_paths.is_empty() {
                    view.path_into(&mut path_buf);
                    if seen_paths.contains(path_buf.as_str()) {
                        continue;
                    }
                }
                top_sort.offer_path(ord, key, view);
            }
        }
    }

    // 原始路径项补扫
    eval_regex_raw_paths(
        read,
        re,
        filter,
        seen_paths,
        sort,
        targets_hidden,
        skip_channel1,
        rank_ctx,
        &mut top_rel,
        &mut top_sort,
    );

    let ch2_ordinals = finish_channel2_top_k(sort, top_rel, top_sort);
    let mut channel2 = Vec::with_capacity(ch2_ordinals.len());
    for (ord, score) in ch2_ordinals {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let parent = split_path(&entry.path).0;
        let match_positions = compiled.highlight_spans(&entry.name);
        let parent_match_positions = compiled.highlight_spans(parent_display(parent));
        channel2.push(AdvancedSearchResult {
            entry,
            score,
            match_positions,
            parent_match_positions,
            search_mode: SearchMode::Regex,
        });
    }
    merge_channel_results(channel1, channel2, max_results, sort)
}

fn collect_regex_candidate_pids(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    anchor_folded: Option<&(String, String, bool, bool)>,
) -> Vec<u32> {
    if let Some(scoped) = filter.collect_scope_parent_ids(read) {
        return scoped.into_iter().map(|(pid, _)| pid).collect();
    }
    let Some((raw_p, pf, p_ascii, ci)) = anchor_folded else {
        return (0..read.parent_slot_len() as u32)
            .filter(|&pid| filter.allows_parent_id(pid) && read.parent_ref_count(pid) > 0)
            .collect();
    };
    if raw_p.starts_with('/') {
        if let Some(last_slash) = raw_p.rfind('/').filter(|&idx| idx > 0) {
            let dir_pref_folded = crate::cjk::fold_str(&raw_p[..=last_slash]);
            let mut pids = Vec::new();
            read.for_each_subtree_parent_folded(&dir_pref_folded, |pid, _| {
                if filter.allows_parent_id(pid) && read.parent_ref_count(pid) > 0 {
                    pids.push(pid);
                }
            });
            return pids;
        }
    }
    let allow_empty_no_slash = !raw_p.starts_with('/');
    let hits = eval_dirs_parallel(
        read,
        |keep: u8| keep != 0,
        |parent| {
            if allow_empty_no_slash && parent.is_empty() {
                return (1u8, false);
            }
            let ok = parent_can_match_anchor_prefix(parent, raw_p, pf, *p_ascii, *ci);
            let longer = if *ci {
                if parent.is_ascii() && *p_ascii {
                    parent.len() >= pf.len()
                } else {
                    crate::cjk::fold_cow(parent).len() >= pf.len()
                }
            } else {
                crate::cjk::normalize_nfc_cow(parent).len() >= raw_p.len()
            };
            if !ok && (allow_empty_no_slash || !parent.is_empty()) {
                (0u8, true)
            } else if ok && longer {
                (1u8, true)
            } else {
                (if ok { 1u8 } else { 0u8 }, false)
            }
        },
    );
    hits.into_iter()
        .filter_map(|(pid, _)| {
            (filter.allows_parent_id(pid) && read.parent_ref_count(pid) > 0).then_some(pid)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn scan_regex_cross_boundary_parallel<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    re: &regex::Regex,
    filter: &CompiledRecordFilter,
    candidate_pids: &[u32],
    anchor_folded: Option<&(String, String, bool, bool)>,
    seen_paths: &HashSet<String>,
    max_results: usize,
    sort: SearchSort,
    targets_hidden: bool,
    skip_channel1: bool,
    rank_ctx: &RecordRankContext,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
) {
    if candidate_pids.is_empty() {
        return;
    }
    use rayon::prelude::*;
    let pcsr = read.parent_csr();
    let rel_floor = (sort == SearchSort::Relevance).then(|| AtomicI64::new(i64::MIN));
    let sort_floor = (sort != SearchSort::Relevance).then(|| AtomicU64::new(0));
    let chunk_size = (candidate_pids.len() / (rayon::current_num_threads().max(2) * 4)).clamp(64, 2_048);

    let parts: Vec<(TopK<'_, RankScore>, TopK<'_, u64>)> = super::super::pool::search_pool().install(|| {
        candidate_pids
            .par_chunks(chunk_size)
            .map(|chunk| {
                let mut full_buf = String::with_capacity(256);
                let mut local_rel: TopK<'_, RankScore> = TopK::new(max_results);
                let mut local_sort: TopK<'_, u64> = TopK::new(max_results);
                let mut rel_cache = rel_floor
                    .as_ref()
                    .map_or(i64::MIN, |f| f.load(AtomicOrdering::Relaxed));
                let mut sort_cache = sort_floor
                    .as_ref()
                    .map_or(0, |f| f.load(AtomicOrdering::Relaxed));

                for &pid in chunk {
                    if !read.parent_into(pid, &mut full_buf) {
                        continue;
                    }
                    if let Some((pref, pf, p_ascii, ci)) = anchor_folded {
                        if !parent_can_match_anchor_prefix(&full_buf, pref, pf, *p_ascii, *ci) {
                            continue;
                        }
                    }
                    let p_len = full_buf.len();
                    let p_nfc_len = if full_buf.is_ascii() {
                        p_len
                    } else {
                        crate::cjk::normalize_nfc_cow(&full_buf).len()
                    };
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
                        let name = read.record_name_hot(hot);
                        full_buf.truncate(p_len);
                        full_buf.push_str(name);
                        let full_is_ascii = full_buf.is_ascii();
                        let full_norm =
                            (!full_is_ascii).then(|| crate::cjk::normalize_nfc_cow(&full_buf));
                        let match_target = full_norm.as_deref().unwrap_or(full_buf.as_str());
                        let Some(first_m) = re.find(match_target) else {
                            continue;
                        };
                        if !seen_paths.is_empty() && seen_paths.contains(full_buf.as_str()) {
                            continue;
                        }
                        let Some(view) = read.view(EntryId(ord)) else {
                            continue;
                        };
                        if sort == SearchSort::Relevance {
                            let name_threshold = if full_is_ascii { p_len } else { p_nfc_len };
                            let overlaps_name = first_m.end() > name_threshold
                                || re.find_iter(match_target).any(|m| m.end() > name_threshold);
                            let score = if overlaps_name {
                                let base = if skip_channel1 {
                                    BaseNameScore::for_tier_only(name, MatchTier::Substring, 0)
                                } else {
                                    BaseNameScore::for_hybrid_parent_name(name, true, 0)
                                };
                                ranking::score_record_with_meta(
                                    base,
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
                                    is_app_bundle_name(name),
                                    depth,
                                    is_hidden_parent || name.starts_with('.'),
                                    targets_hidden,
                                    false,
                                    rank_ctx,
                                )
                            };
                            if score.0 < rel_cache {
                                continue;
                            }
                            if let Some(worst) = local_rel.worst() {
                                if score < worst.score
                                    || (score == worst.score && name > worst.name())
                                {
                                    continue;
                                }
                            }
                            local_rel.offer_path(ord, score, view);
                            if let (Some(worst), Some(rf)) =
                                (local_rel.worst(), rel_floor.as_ref())
                            {
                                if worst.score.0 > rel_cache {
                                    rf.fetch_max(worst.score.0, AtomicOrdering::Relaxed);
                                }
                                rel_cache = rf.load(AtomicOrdering::Relaxed);
                            }
                        } else {
                            let key = sort_key_for_store(store, ord, sort);
                            if key < sort_cache {
                                continue;
                            }
                            if let Some(worst) = local_sort.worst() {
                                if key < worst.score {
                                    continue;
                                }
                            }
                            local_sort.offer_path(ord, key, view);
                            if let (Some(worst), Some(sf)) =
                                (local_sort.worst(), sort_floor.as_ref())
                            {
                                if worst.score > sort_cache {
                                    sf.fetch_max(worst.score, AtomicOrdering::Relaxed);
                                }
                                sort_cache = sf.load(AtomicOrdering::Relaxed);
                            }
                        }
                    }
                }
                (local_rel, local_sort)
            })
            .collect()
    });
    for (lr, ls) in parts {
        top_rel.merge(lr);
        top_sort.merge(ls);
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_slash_safety_rejects_cross_boundary_constructs() {
        assert!(regex_cannot_match_slash("design"));
        assert!(regex_cannot_match_slash(r"test_\d+"));
        assert!(regex_cannot_match_slash(r"foo\.rs"));
        assert!(regex_cannot_match_slash("foo|bar"));

        assert!(!regex_cannot_match_slash("docs.*report"));
        assert!(!regex_cannot_match_slash("docs.+pdf"));
        assert!(!regex_cannot_match_slash(r"src\S+main"));
        assert!(!regex_cannot_match_slash(r"docs\Wreport"));
        assert!(!regex_cannot_match_slash(r"docs\D+report"));
        assert!(!regex_cannot_match_slash("[^a]"));
        assert!(!regex_cannot_match_slash("^docs"));
        assert!(!regex_cannot_match_slash("docs$"));
        assert!(!regex_cannot_match_slash(r"docs\A"));
        assert!(!regex_cannot_match_slash(r"docs\x2fbar"));
        assert!(!regex_cannot_match_slash("docs/main"));
    }
}
