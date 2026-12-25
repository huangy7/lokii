use std::collections::HashMap;


use super::super::disjunction::merge_highlight_spans;
use super::super::filter::QueryToken;
use super::super::path_query::{
    build_dir_candidates, collapse_consecutive_slashes, expand_tilde, lookup_dir_alias, DriftRewrite,
};
use super::super::ranking::{
    self, BaseNameScore, MatchTier, RankScore, RecordRankContext,
    PATH_BONUS_ANCESTOR, PATH_BONUS_DIRECT,
};
use super::super::text_match::{
    find_needle_spans, folded, text_contains_needle, text_ends_with_needle, text_equals_needle,
    text_starts_with_needle,
};
use super::super::top_k::TopK;
use super::super::{
    cmp_advanced_by_sort, AdvancedSearchResult, SearchSort,
};
use crate::compact_index::{CompactIndex, HotRecord};

#[derive(Debug, Clone)]
pub(super) struct SlashVariant {
    pub(super) full_needle: String,
    pub(super) full_ascii: bool,
    /// 以 `/` 结尾的目录尾部模式。
    pub(super) dir_suffix: String,
    pub(super) dir_ascii: bool,
    /// 相对段边界锚定模式（`"/{full_needle}"` 与 `"/{dir_suffix}"`）。
    pub(super) slashed_full: String,
    pub(super) slashed_dir: String,
    /// 最后一个 `/` 之后的文件名前缀（按 `name_cs` 折叠）。
    pub(super) name_prefix: String,
    pub(super) name_ascii: bool,
    pub(super) is_absolute: bool,
    pub(super) require_segment_boundary: bool,
    pub(super) parent_cs: bool,
    pub(super) name_cs: bool,
    /// 由末尾目录段中英别名展开（如 `~/桌面` -> `~/desktop`）生成的候选要求整段边界精确匹配。
    pub(super) exact_name_alias: bool,
    /// 若 `exact_name_alias` 为 true，在父路径全量匹配时附加末尾 `/` 以防误命中前缀重合目录。
    pub(super) full_with_trailing_slash: String,
}

impl SlashVariant {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        dir_suffix: String,
        name_prefix: String,
        is_absolute: bool,
        require_segment_boundary: bool,
        parent_cs: bool,
        name_cs: bool,
        exact_name_alias: bool,
    ) -> Self {
        // `full_needle` 在父路径上按 `parent_cs` 校验，因此其名片段必须依 `parent_cs` 折叠，
        // 避免 Smart Case 下 `name_cs = true` 保留的大写字母在与非 ASCII 父路径小写折叠比较时恒不匹配。
        let full_name_part = if parent_cs {
            name_prefix.clone()
        } else {
            crate::cjk::fold_cow(&name_prefix).into_owned()
        };
        let full_needle = if full_name_part.is_empty() {
            dir_suffix.clone()
        } else {
            format!("{dir_suffix}{full_name_part}")
        };
        let slashed_full = if !is_absolute && require_segment_boundary {
            format!("/{full_needle}")
        } else {
            String::new()
        };
        let slashed_dir = if !is_absolute && require_segment_boundary {
            format!("/{dir_suffix}")
        } else {
            String::new()
        };
        let full_with_trailing_slash = if exact_name_alias {
            format!("{full_needle}/")
        } else {
            String::new()
        };
        let full_ascii = full_needle.is_ascii();
        let dir_ascii = dir_suffix.is_ascii();
        let name_ascii = name_prefix.is_ascii();
        Self {
            full_needle,
            full_ascii,
            dir_suffix,
            dir_ascii,
            slashed_full,
            slashed_dir,
            name_prefix,
            name_ascii,
            is_absolute,
            require_segment_boundary,
            parent_cs,
            name_cs,
            exact_name_alias,
            full_with_trailing_slash,
        }
    }

    #[inline]
    pub(super) fn effective_full_pattern(&self) -> &str {
        if self.exact_name_alias {
            &self.full_with_trailing_slash
        } else {
            &self.full_needle
        }
    }

    /// 校验父路径是否已完整覆盖本含 `/` 变体（含根前缀、段边界与大小写策略）。
    #[inline]
    pub(super) fn matches_parent_full(&self, parent: &str) -> bool {
        let pat = self.effective_full_pattern();
        let pat_ascii = pat.is_ascii();
        if self.is_absolute {
            return text_starts_with_needle(parent, pat, pat_ascii, self.parent_cs);
        }
        if self.require_segment_boundary {
            if text_starts_with_needle(parent, pat, pat_ascii, self.parent_cs) {
                return true;
            }
            if self.exact_name_alias {
                let mut slashed = String::with_capacity(pat.len() + 1);
                slashed.push('/');
                slashed.push_str(pat);
                return text_contains_needle(parent, &slashed, slashed.is_ascii(), self.parent_cs);
            }
            return text_contains_needle(
                parent,
                &self.slashed_full,
                self.slashed_full.is_ascii(),
                self.parent_cs,
            );
        }
        text_contains_needle(parent, pat, pat_ascii, self.parent_cs)
    }

    /// 判断父路径是否以当前变体直属目录结尾（用于区分 `PATH_BONUS_DIRECT` 与更深层后代）。
    #[inline]
    pub(super) fn is_direct_in_parent(&self, parent: &str) -> bool {
        let trim_pat = self.full_needle.trim_end_matches('/');
        if trim_pat.is_empty() {
            return parent == "/";
        }
        let disp = parent_display(parent);
        let trim_ascii = trim_pat.is_ascii();
        if self.is_absolute {
            return text_equals_needle(disp, trim_pat, trim_ascii, self.parent_cs);
        }
        if self.require_segment_boundary {
            if text_equals_needle(disp, trim_pat, trim_ascii, self.parent_cs) {
                return true;
            }
            let slashed_trim = format!("/{trim_pat}");
            return text_ends_with_needle(disp, &slashed_trim, slashed_trim.is_ascii(), self.parent_cs);
        }
        text_ends_with_needle(disp, trim_pat, trim_ascii, self.parent_cs)
    }

    /// 校验父路径尾部是否满足跨 `/` 边界所需的目录段。
    #[inline]
    pub(super) fn matches_parent_boundary(&self, parent: &str) -> bool {
        if self.name_prefix.is_empty() {
            return false;
        }
        if self.is_absolute {
            return text_equals_needle(parent, &self.dir_suffix, self.dir_ascii, self.parent_cs);
        }
        if self.require_segment_boundary {
            return text_equals_needle(parent, &self.dir_suffix, self.dir_ascii, self.parent_cs)
                || text_ends_with_needle(
                    parent,
                    &self.slashed_dir,
                    self.slashed_dir.is_ascii(),
                    self.parent_cs,
                );
        }
        text_ends_with_needle(parent, &self.dir_suffix, self.dir_ascii, self.parent_cs)
    }

    /// 校验文件名头部是否衔接跨 `/` 边界所需的名片段。
    #[inline]
    pub(super) fn matches_name_boundary(&self, name: &str) -> bool {
        if self.name_prefix.is_empty() {
            return false;
        }
        if self.exact_name_alias {
            return text_equals_needle(name, &self.name_prefix, self.name_ascii, self.name_cs);
        }
        text_starts_with_needle(name, &self.name_prefix, self.name_ascii, self.name_cs)
    }
}

#[derive(Debug, Clone)]
pub(super) struct TermSpec {
    pub(super) needle: String,
    pub(super) is_ascii: bool,
    pub(super) has_slash: bool,
    pub(super) slash_variants: Vec<SlashVariant>,
}

impl TermSpec {
    pub(super) fn from_token(
        token: &QueryToken,
        case_sensitive: bool,
        explicit_lock: bool,
        shard_drift: Option<&DriftRewrite>,
    ) -> Option<Self> {
        if token.text.is_empty() {
            return None;
        }
        if !token.text.contains('/') {
            return Self::from_plain_text(&token.text, case_sensitive);
        }

        if token.quoted {
            let needle = folded(&token.text, case_sensitive).into_owned();
            let is_ascii = needle.is_ascii();
            let (dir_suffix, name_prefix) = if let Some(pos) = needle.rfind('/') {
                (needle[..=pos].to_string(), needle[pos + 1..].to_string())
            } else {
                (String::new(), String::new())
            };
            let variant = SlashVariant::new(
                dir_suffix,
                name_prefix,
                false,
                false,
                case_sensitive,
                case_sensitive,
                false,
            );
            return Some(Self {
                needle,
                is_ascii,
                has_slash: true,
                slash_variants: vec![variant],
            });
        }

        let collapsed = collapse_consecutive_slashes(&token.text);
        let slash_pos = collapsed.rfind('/')?;
        let raw_dir_with_slash = &collapsed[..=slash_pos];
        let raw_name_part = &collapsed[slash_pos + 1..];

        let primary_name = folded(raw_name_part, case_sensitive).into_owned();
        let alias_name = (!raw_name_part.is_empty())
            .then(|| lookup_dir_alias(&crate::cjk::fold_str(raw_name_part)))
            .flatten();

        let mut slash_variants = Vec::new();
        if explicit_lock {
            let exp_dir = collapse_consecutive_slashes(&expand_tilde(raw_dir_with_slash));
            let dir_with_slash = if exp_dir.ends_with('/') {
                exp_dir
            } else {
                format!("{exp_dir}/")
            };
            let is_abs = dir_with_slash.starts_with('/');
            let mut dir_norm = folded(&dir_with_slash, true).into_owned();
            if is_abs {
                if let Some(drift) = shard_drift {
                    dir_norm = drift.rewrite_exact_case(&dir_norm);
                }
            }
            slash_variants.push(SlashVariant::new(
                dir_norm,
                primary_name.clone(),
                is_abs,
                false,
                true,
                case_sensitive,
                false,
            ));
        } else {
            let mut dir_cands = build_dir_candidates(raw_dir_with_slash, true);
            if let Some(drift) = shard_drift {
                drift.rewrite_candidates_in_place(&mut dir_cands);
            }
            for cand in dir_cands {
                // 主目录与主文件名变体
                slash_variants.push(SlashVariant::new(
                    cand.pattern.clone(),
                    primary_name.clone(),
                    cand.is_absolute,
                    cand.require_segment_boundary,
                    false,
                    case_sensitive,
                    false,
                ));
                // 若尾部片段自身也是标准系统目录别名（如 `~/桌面`），附加对应别名精确段变体
                if let Some(alt_name) = alias_name {
                    slash_variants.push(SlashVariant::new(
                        cand.pattern,
                        alt_name.to_string(),
                        cand.is_absolute,
                        true,
                        false,
                        false,
                        true,
                    ));
                }
            }
        }

        if slash_variants.is_empty() {
            return None;
        }
        let needle = slash_variants[0].full_needle.clone();
        let is_ascii = needle.is_ascii();
        Some(Self {
            needle,
            is_ascii,
            has_slash: true,
            slash_variants,
        })
    }

    pub(super) fn from_plain_text(text: &str, case_sensitive: bool) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let needle = folded(text, case_sensitive).into_owned();
        let is_ascii = needle.is_ascii();
        Some(Self {
            needle,
            is_ascii,
            has_slash: false,
            slash_variants: Vec::new(),
        })
    }
}

#[inline]
pub(super) fn parent_display(parent: &str) -> &str {
    if parent.len() > 1 {
        parent.strip_suffix('/').unwrap_or(parent)
    } else {
        parent
    }
}

#[inline]
pub(super) fn last_segment(parent: &str) -> &str {
    let disp = parent_display(parent);
    disp.rsplit('/').next().unwrap_or(disp)
}

/// 区分“显式瞄准隐藏点文件/隐藏目录”与“仅查询 `.ext` 或复合后缀”的词元，避免 `.rs`/`.tar.gz` 意外豁免隐藏降权。
#[inline]
pub(super) fn is_effective_dot_target(token: &QueryToken, read: &CompactIndex) -> bool {
    let text = token.text.as_str();
    if token.quoted && text.starts_with('.') {
        return true;
    }
    if text.contains("/.") {
        return true;
    }
    if ranking::is_compound_extension_suffix(text) {
        return false;
    }
    let Some(ext_raw) = text.strip_prefix('.') else {
        return false;
    };
    if super::super::filter::is_dotfile_query(text) {
        return true;
    }
    if ext_raw.is_empty() || ext_raw.contains('.') {
        return false;
    }
    read.extension_id(&crate::cjk::fold_str(ext_raw)).is_none()
}

/// 通配符模式下判定模式是否显式瞄准隐藏路径或隐藏点文件。
#[inline]
pub(super) fn is_effective_wildcard_dot_target(pattern: &str, read: &CompactIndex) -> bool {
    if pattern.contains("/.") {
        return true;
    }
    if ranking::is_compound_extension_suffix(pattern) {
        return false;
    }
    let Some(rest) = pattern.strip_prefix('.') else {
        return false;
    };
    if super::super::filter::is_dotfile_query(pattern) {
        return true;
    }
    if rest.is_empty() || rest.contains('.') {
        return false;
    }
    super::super::wildcard::has_glob_meta(pattern) || read.extension_id(&crate::cjk::fold_str(rest)).is_none()
}

/// 在原始文本中定位一组子串词元的 UTF-8 字节高亮区间。
pub(super) fn find_substring_spans(text: &str, terms: &[TermSpec], case_sensitive: bool) -> Vec<(usize, usize)> {
    if text.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    for term in terms {
        if term.needle.is_empty() {
            continue;
        }
        spans.extend(find_needle_spans(
            text,
            &term.needle,
            term.is_ascii,
            case_sensitive,
        ));
    }
    merge_highlight_spans(spans, text.len())
}

pub(super) type HighlightSpanPair = (Vec<(usize, usize)>, Vec<(usize, usize)>);

/// 针对普通词元与含 `/` 跨边界变体，分别提取父路径与文件名的 UTF-8 安全高亮区间。
pub(super) fn compute_full_path_highlights(
    parent: &str,
    name: &str,
    terms: &[TermSpec],
    case_sensitive: bool,
) -> HighlightSpanPair {
    let p_disp = parent_display(parent);
    let plain_terms: Vec<TermSpec> = terms.iter().filter(|t| !t.has_slash).cloned().collect();
    let mut name_spans = find_substring_spans(name, &plain_terms, case_sensitive);
    let mut parent_spans = find_substring_spans(p_disp, &plain_terms, case_sensitive);

    if terms.iter().any(|t| t.has_slash) {
        let mut full = String::with_capacity(parent.len() + name.len());
        full.push_str(parent);
        full.push_str(name);
        let p_len = parent.len();
        let p_disp_len = p_disp.len();

        for term in terms.iter().filter(|t| t.has_slash) {
            for v in &term.slash_variants {
                if v.parent_cs == v.name_cs {
                    let full_spans =
                        find_needle_spans(&full, &v.full_needle, v.full_ascii, v.name_cs);
                    for (s, e) in full_spans {
                        if v.is_absolute && s != 0 {
                            continue;
                        }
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
                } else {
                    // APFS 父目录不敏感 + Smart Case 文件名敏感的混合口径高亮
                    if v.matches_parent_boundary(parent) && v.matches_name_boundary(name) {
                        let dir_trim = v.dir_suffix.trim_end_matches('/');
                        if !dir_trim.is_empty() {
                            if let Some(last_span) = find_needle_spans(
                                p_disp,
                                dir_trim,
                                dir_trim.is_ascii(),
                                v.parent_cs,
                            )
                            .into_iter()
                            .last()
                            {
                                parent_spans.push(last_span);
                            }
                        }
                        if !v.name_prefix.is_empty() {
                            if let Some(first_span) = find_needle_spans(
                                name,
                                &v.name_prefix,
                                v.name_ascii,
                                v.name_cs,
                            )
                            .into_iter()
                            .find(|&(s, _)| s == 0)
                            {
                                name_spans.push(first_span);
                            }
                        }
                    }
                    let lowered_full = crate::cjk::fold_str(&v.full_needle);
                    let spans_ci = find_needle_spans(
                        p_disp,
                        &lowered_full,
                        lowered_full.is_ascii(),
                        false,
                    );
                    for (s, e) in spans_ci {
                        if v.is_absolute && s != 0 {
                            continue;
                        }
                        parent_spans.push((s, e));
                    }
                }
            }
        }
        name_spans = merge_highlight_spans(name_spans, name.len());
        parent_spans = merge_highlight_spans(parent_spans, p_disp.len());
    }

    (name_spans, parent_spans)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DirTermEval {
    /// 已在父路径中命中的词元位图（仅覆盖前 64 个词元）。
    pub(super) matched_mask: u64,
    /// 对含 `/` 的词元：父路径尾部满足至少一个 `SlashVariant` 的 `dir_suffix`，待通道 2 验证文件名。
    pub(super) boundary_mask: u64,
    /// 末尾目录段是否直接命中词元（用于区分直接子项 `PATH_BONUS_DIRECT` 与更深层后代 `PATH_BONUS_ANCESTOR`）。
    pub(super) is_direct: bool,
}

/// 在 `DirTree` 上并行 DFS 评估唯一父目录集合。
pub(super) fn eval_dirs_parallel<T: Copy + Send>(
    read: &CompactIndex,
    keep: impl Fn(T) -> bool + Sync,
    eval: impl Fn(&str) -> (T, bool) + Sync,
) -> Vec<(u32, T)> {
    let parent_slots = read.parent_slot_len();
    if parent_slots == 0 {
        return Vec::new();
    }
    if parent_slots >= super::super::pool::PAR_PARENTS_MIN {
        use rayon::prelude::*;
        let max_chunk = (parent_slots / (rayon::current_num_threads().max(2) * 4)).max(2_048);
        let chunks = read.dfs_subtree_chunks(max_chunk);
        let chunk_hits: Vec<Vec<(u32, T)>> = super::super::pool::search_pool().install(|| {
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
pub(super) fn eval_parent_against_terms(
    parent: &str,
    terms: &[TermSpec],
    _all_mask: u64,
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
        if !term.has_slash {
            if text_contains_needle(parent, &term.needle, term.is_ascii, case_sensitive) {
                matched_mask |= bit;
                if text_contains_needle(last_seg, &term.needle, term.is_ascii, case_sensitive) {
                    direct_hit = true;
                }
            }
        } else {
            let mut full_matched = false;
            let mut full_direct = false;
            let mut boundary_matched = false;
            for v in &term.slash_variants {
                if v.matches_parent_full(parent) {
                    full_matched = true;
                    if v.is_direct_in_parent(parent) {
                        full_direct = true;
                    }
                }
                if v.matches_parent_boundary(parent) {
                    boundary_matched = true;
                }
            }
            if full_matched {
                matched_mask |= bit;
                if full_direct {
                    direct_hit = true;
                }
            }
            if boundary_matched {
                boundary_mask |= bit;
                direct_hit = true;
            }
        }
    }

    // 不对命中的父目录整棵子树做静态继承，确保同名嵌套目录与嵌套跨斜杠边界均按真实末段独立给分。
    (
        DirTermEval {
            matched_mask,
            boundary_mask,
            is_direct: direct_hit,
        },
        false,
    )
}

#[inline]
pub(super) fn strip_scope_tokens(tokens: &[QueryToken]) -> Vec<QueryToken> {
    tokens
        .iter()
        .filter(|t| !(!t.quoted && t.text.starts_with("in:")))
        .cloned()
        .collect()
}

/// 通道 2 Top-K 结果统一收尾提取，消除子串、通配符与正则三分支重复逻辑。
#[inline]
pub(super) fn finish_channel2_top_k(
    sort: SearchSort,
    top_rel: TopK<'_, RankScore>,
    top_sort: TopK<'_, u64>,
) -> Vec<(usize, f64)> {
    if sort == SearchSort::Relevance {
        top_rel
            .finish()
            .into_iter()
            .map(|c| (c.ordinal, c.score.to_f64()))
            .collect()
    } else {
        top_sort
            .finish()
            .into_iter()
            .map(|c| (c.ordinal, 0.5))
            .collect()
    }
}

/// 将通道 2 命中的有序候选与通道 1 结果归并排序并截断至 `max_results`。
pub(super) fn merge_channel_results(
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

/// 检查单条记录在通道 2a 中是否补齐 `missing_mask` 所需的全部词元，并返回 `(name_match_len, single_slash_exact)`。
#[inline]
pub(super) fn check_missing_terms_in_name(
    read: &CompactIndex,
    hot: HotRecord,
    name: &str,
    terms: &[TermSpec],
    missing_mask: u64,
    boundary_mask: u64,
    is_case_sensitive: bool,
) -> Option<(usize, bool)> {
    let mut name_match_len = 0usize;
    let mut single_slash_exact = false;
    let has_slash_missing = terms
        .iter()
        .enumerate()
        .any(|(i, t)| (missing_mask & (1u64 << i)) != 0 && t.has_slash);
    let parent_cow = has_slash_missing.then(|| read.record_parent_cow_hot(hot));

    for (i, term) in terms.iter().enumerate() {
        let bit = 1u64 << i;
        if (missing_mask & bit) == 0 {
            continue;
        }
        if !term.has_slash {
            if !text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive) {
                return None;
            }
            name_match_len += term.needle.len();
        } else {
            if (boundary_mask & bit) == 0 {
                return None;
            }
            let parent = parent_cow.as_deref().unwrap_or("");
            let matched_v = term
                .slash_variants
                .iter()
                .find(|v| v.matches_parent_boundary(parent) && v.matches_name_boundary(name))?;
            name_match_len += matched_v.name_prefix.len();
            if terms.len() == 1 {
                single_slash_exact = text_equals_needle(
                    name,
                    &matched_v.name_prefix,
                    matched_v.name_ascii,
                    matched_v.name_cs,
                );
            }
        }
    }
    Some((name_match_len, single_slash_exact))
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn score_channel2a_hit(
    terms: &[TermSpec],
    name: &str,
    hot: HotRecord,
    depth: usize,
    is_hidden_parent: bool,
    is_direct: bool,
    name_match_len: usize,
    single_slash_exact: bool,
    targets_hidden: bool,
    rank_ctx: &RecordRankContext,
) -> RankScore {
    let extra = if is_direct {
        PATH_BONUS_DIRECT
    } else {
        PATH_BONUS_ANCESTOR
    };
    let base = if terms.len() == 1 && terms[0].has_slash {
        BaseNameScore::for_tier_only(
            name,
            if single_slash_exact {
                MatchTier::FullExact
            } else {
                MatchTier::Prefix
            },
            0,
        )
    } else {
        let coverage_bonus = (name_match_len.min(64) as i64) * 120;
        BaseNameScore::for_hybrid_parent_name(name, is_direct, coverage_bonus)
    };
    ranking::score_record_with_meta(
        base,
        hot.is_dir,
        depth,
        is_hidden_parent,
        rank_ctx,
        targets_hidden,
        extra,
    )
}

pub(super) enum GroupParentLookup {
    /// 当缺失词元均不含 `/` 时，用紧凑字节表存 `0 = 不在组内, 1 = 祖先命中, 2 = 直接命中`。
    Dense(Vec<u8>),
    /// 缺失词元不含 `/` 且组内目录稀疏时的哈希表：`pid -> is_direct`。
    Sparse(HashMap<u32, bool>),
    /// 缺失词元含 `/` 边界位时需保留完整 `DirTermEval`。
    WithBoundary(HashMap<u32, DirTermEval>),
}

impl GroupParentLookup {
    #[inline]
    pub(super) fn get(&self, pid: u32) -> Option<(bool, u64)> {
        match self {
            Self::Dense(table) => match table.get(pid as usize).copied().unwrap_or(0) {
                0 => None,
                1 => Some((false, 0)),
                _ => Some((true, 0)),
            },
            Self::Sparse(map) => map.get(&pid).copied().map(|d| (d, 0)),
            Self::WithBoundary(map) => map.get(&pid).copied().map(|ev| (ev.is_direct, ev.boundary_mask)),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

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
        let spec = TermSpec::from_token(&tok, false, false, None).unwrap();
        let text = "/Users/dev/開發指南/文档";
        let spans = find_substring_spans(text, &[spec], false);
        assert_eq!(spans.len(), 1);
        assert_eq!(&text[spans[0].0..spans[0].1], "開發");
    }
}
