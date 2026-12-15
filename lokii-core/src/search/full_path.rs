//! 完整路径匹配模式（`match_path = true`）双通道检索引擎。
//!
//! 在不改动 `v7` 磁盘格式与默认文件名快速路径的前提下，结合目录树并行 DFS 评估与惰性 `ParentCsr`：
//! 1. 通道 1 沿用既有 `RankedIndex`/列式签名文件名引擎，保障文件名命中优先与广匹配亚毫秒早停；
//! 2. 通道 2 在目录树上以子树继承方式一次评估全部唯一目录，低扇出目录直接经 `ParentCsr` 扫描，
//!    高扇出目录自动切换为基于唯一名表与列式签名的自适应并发逆向筛选，并复用 `PathQuery` 的
//!    `~` 展开、中英系统目录别名、前导 `/` 根锚定及挂载卷漂移重写语义；
//! 3. 全链路统一注入 `RecordRankContext::full_path()`，在打分与上界剪枝阶段严格执行隐藏降权，
//!    保证可见文件名命中 > 可见跨路径联合命中 > 可见纯父路径展开 > 全部隐藏项。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};

use glob_match::glob_match;
use regex::RegexBuilder;

use super::disjunction::{merge_highlight_spans, DisjunctionQuery};
use super::filter::QueryToken;
use super::path_query::{
    build_dir_candidates, collapse_consecutive_slashes, expand_tilde, lookup_dir_alias,
    rewrite_scope_candidates_drift_alias,
};
use super::ranking::{
    self, is_app_bundle_name, BaseNameScore, MatchTier, RankScore, RecordRankContext,
    PATH_BONUS_ANCESTOR, PATH_BONUS_DIRECT,
};
use super::top_k::TopK;
use super::{
    cmp_advanced_by_sort, map_norm_span_to_orig, sort_key_for_store, AdvancedSearchResult,
    CompiledRecordFilter, SearchMode, SearchSort,
};
use crate::compact_index::{split_path, ColumnarQueryPlan, CompactIndex, EntryId, HotRecord};
use crate::string_pool::{find_ascii_ignore_case, NameSignature};

const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;
const ADAPTIVE_NAME_FIRST_THRESHOLD: usize = 8_192;
const PAR_DIR_RECORDS_THRESHOLD: usize = 32_768;
const SCOPED_DIRECT_SCAN_THRESHOLD: usize = 16_384;

/// 查询串与索引文本共用的折叠口径：大小写敏感时仅做 NFC 归一化与繁简转换，否则再统一小写。
#[inline]
fn folded<'a>(text: &'a str, case_sensitive: bool) -> std::borrow::Cow<'a, str> {
    if case_sensitive {
        crate::cjk::normalize_and_simplify_cow(text)
    } else {
        crate::cjk::fold_cow(text)
    }
}

#[derive(Debug, Clone)]
struct SlashVariant {
    full_needle: String,
    full_ascii: bool,
    /// 以 `/` 结尾的目录尾部模式。
    dir_suffix: String,
    dir_ascii: bool,
    /// 相对段边界锚定模式（`"/{full_needle}"` 与 `"/{dir_suffix}"`）。
    slashed_full: String,
    slashed_dir: String,
    /// 最后一个 `/` 之后的文件名前缀（按 `name_cs` 折叠）。
    name_prefix: String,
    name_ascii: bool,
    is_absolute: bool,
    require_segment_boundary: bool,
    parent_cs: bool,
    name_cs: bool,
    /// 由末尾目录段中英别名展开（如 `~/桌面` -> `~/desktop`）生成的候选要求整段边界精确匹配。
    exact_name_alias: bool,
    /// 若 `exact_name_alias` 为 true，在父路径全量匹配时附加末尾 `/` 以防误命中前缀重合目录。
    full_with_trailing_slash: String,
}

impl SlashVariant {
    #[allow(clippy::too_many_arguments)]
    fn new(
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
    fn effective_full_pattern(&self) -> &str {
        if self.exact_name_alias {
            &self.full_with_trailing_slash
        } else {
            &self.full_needle
        }
    }

    /// 校验父路径是否已完整覆盖本含 `/` 变体（含根前缀、段边界与大小写策略）。
    #[inline]
    fn matches_parent_full(&self, parent: &str) -> bool {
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
    fn is_direct_in_parent(&self, parent: &str) -> bool {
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
    fn matches_parent_boundary(&self, parent: &str) -> bool {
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
    fn matches_name_boundary(&self, name: &str) -> bool {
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
struct TermSpec {
    needle: String,
    is_ascii: bool,
    has_slash: bool,
    slash_variants: Vec<SlashVariant>,
}

impl TermSpec {
    fn from_token(
        token: &QueryToken,
        case_sensitive: bool,
        explicit_lock: bool,
        shard_drift: Option<(&str, &str)>,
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
                if let Some((cfg, act)) = shard_drift {
                    dir_norm = rewrite_exact_case_drift_prefix(&dir_norm, cfg, act);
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
            if let Some((cfg, act)) = shard_drift {
                dir_cands = rewrite_scope_candidates_drift_alias(&dir_cands, cfg, act);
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

    fn from_plain_text(text: &str, case_sensitive: bool) -> Option<Self> {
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

/// 在显式锁定大小写敏感的模式下，若绝对目录前缀命中挂载漂移配置路径，保留后缀原始大小写并替换激活前缀。
fn rewrite_exact_case_drift_prefix(dir_norm: &str, configured: &str, active: &str) -> String {
    let mut dummy = vec![super::path_query::PathCandidate::new(
        crate::cjk::fold_str(dir_norm),
        true,
        false,
    )];
    let folded_orig = dummy[0].pattern.clone();
    dummy = rewrite_scope_candidates_drift_alias(&dummy, configured, active);
    let rewritten_folded = &dummy[0].pattern;
    if rewritten_folded == &folded_orig {
        return dir_norm.to_string();
    }
    let act_clean = collapse_consecutive_slashes(active.trim_end_matches('/'));
    let cfg_clean = collapse_consecutive_slashes(configured.trim_end_matches('/'));
    let mut cfg_segs: Vec<&str> = cfg_clean.split('/').filter(|s| !s.is_empty()).collect();
    let mut act_segs: Vec<&str> = act_clean.split('/').filter(|s| !s.is_empty()).collect();
    while cfg_segs.len() > 2 && act_segs.len() > 2 {
        let Some(ct) = cfg_segs.last().copied() else {
            break;
        };
        let Some(at) = act_segs.last().copied() else {
            break;
        };
        if crate::cjk::fold_cow(ct) != crate::cjk::fold_cow(at) {
            break;
        }
        cfg_segs.pop();
        act_segs.pop();
    }
    let cfg_prefix_folded = if cfg_clean.starts_with('/') {
        crate::cjk::fold_str(&format!("/{}/", cfg_segs.join("/")))
    } else {
        crate::cjk::fold_str(&format!("{}/", cfg_segs.join("/")))
    };
    let dir_folded = crate::cjk::fold_cow(dir_norm);
    if dir_folded.starts_with(&cfg_prefix_folded) {
        if let Some((_, end)) =
            map_norm_span_to_orig(dir_norm, &dir_folded, 0, cfg_prefix_folded.len())
        {
            return format!("/{}/{}", act_segs.join("/"), &dir_norm[end..]);
        }
    }
    dir_norm.to_string()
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
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).contains(needle);
    }
    find_ascii_ignore_case(text.as_bytes(), needle.as_bytes()).is_some()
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
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).ends_with(needle);
    }
    let tb = text.as_bytes();
    let nb = needle.as_bytes();
    tb.len() >= nb.len() && tb[tb.len() - nb.len()..].eq_ignore_ascii_case(nb)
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
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).starts_with(needle);
    }
    let tb = text.as_bytes();
    let nb = needle.as_bytes();
    tb.len() >= nb.len() && tb[..nb.len()].eq_ignore_ascii_case(nb)
}

#[inline]
fn text_equals_needle(text: &str, needle: &str, needle_ascii: bool, case_sensitive: bool) -> bool {
    if text.is_ascii() && needle_ascii {
        return if case_sensitive {
            text == needle
        } else {
            text.eq_ignore_ascii_case(needle)
        };
    }
    if case_sensitive || !text.is_ascii() {
        return folded(text, case_sensitive).as_ref() == needle;
    }
    text.eq_ignore_ascii_case(needle)
}

/// 区分“显式瞄准隐藏点文件/隐藏目录”与“仅查询 `.ext` 或复合后缀”的词元，避免 `.rs`/`.tar.gz` 意外豁免隐藏降权。
#[inline]
fn is_effective_dot_target(token: &QueryToken, read: &CompactIndex) -> bool {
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
    if super::filter::is_dotfile_query(text) {
        return true;
    }
    if ext_raw.is_empty() || ext_raw.contains('.') {
        return false;
    }
    read.extension_id(&crate::cjk::fold_str(ext_raw)).is_none()
}

/// 通配符模式下判定模式是否显式瞄准隐藏路径或隐藏点文件。
#[inline]
fn is_effective_wildcard_dot_target(pattern: &str, read: &CompactIndex) -> bool {
    if pattern.contains("/.") {
        return true;
    }
    if ranking::is_compound_extension_suffix(pattern) {
        return false;
    }
    let Some(rest) = pattern.strip_prefix('.') else {
        return false;
    };
    if super::filter::is_dotfile_query(pattern) {
        return true;
    }
    if rest.is_empty() || rest.contains('.') {
        return false;
    }
    super::wildcard::has_glob_meta(pattern) || read.extension_id(&crate::cjk::fold_str(rest)).is_none()
}

/// 在原始文本中定位单个子串的 UTF-8 字节高亮区间（自动处理 ASCII 大小写无关与 CJK 折叠偏移映射）。
fn find_single_needle_spans(text: &str, needle: &str, needle_ascii: bool, case_sensitive: bool) -> Vec<(usize, usize)> {
    if text.is_empty() || needle.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let text_ascii = text.is_ascii();
    if text_ascii && needle_ascii {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        let mut offset = 0usize;
        while offset + nb.len() <= tb.len() {
            let rel = if case_sensitive {
                text[offset..].find(needle)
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
    } else {
        let norm = folded(text, case_sensitive);
        let mut offset = 0usize;
        while let Some(pos) = norm[offset..].find(needle) {
            let n_start = offset + pos;
            let n_end = n_start + needle.len();
            if let Some(orig) = map_norm_span_to_orig(text, &norm, n_start, n_end) {
                spans.push(orig);
            }
            offset = n_end;
        }
    }
    spans
}

/// 在原始文本中定位一组子串词元的 UTF-8 字节高亮区间。
fn find_substring_spans(text: &str, terms: &[TermSpec], case_sensitive: bool) -> Vec<(usize, usize)> {
    if text.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    for term in terms {
        if term.needle.is_empty() {
            continue;
        }
        spans.extend(find_single_needle_spans(
            text,
            &term.needle,
            term.is_ascii,
            case_sensitive,
        ));
    }
    merge_highlight_spans(spans, text.len())
}

/// 针对普通词元与含 `/` 跨边界变体，分别提取父路径与文件名的 UTF-8 安全高亮区间。
fn compute_full_path_highlights(
    parent: &str,
    name: &str,
    terms: &[TermSpec],
    case_sensitive: bool,
) -> (Vec<(usize, usize)>, Vec<(usize, usize)>) {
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
                        find_single_needle_spans(&full, &v.full_needle, v.full_ascii, v.name_cs);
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
                            if let Some(last_span) = find_single_needle_spans(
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
                            if let Some(first_span) = find_single_needle_spans(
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
                    let spans_ci = find_single_needle_spans(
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
struct DirTermEval {
    /// 已在父路径中命中的词元位图（仅覆盖前 64 个词元）。
    matched_mask: u64,
    /// 对含 `/` 的词元：父路径尾部满足至少一个 `SlashVariant` 的 `dir_suffix`，待通道 2 验证文件名。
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
fn strip_scope_tokens(tokens: &[QueryToken]) -> Vec<QueryToken> {
    tokens
        .iter()
        .filter(|t| !(!t.quoted && t.text.starts_with("in:")))
        .cloned()
        .collect()
}

/// 通道 2 Top-K 结果统一收尾提取，消除子串、通配符与正则三分支重复逻辑。
#[inline]
fn finish_channel2_top_k(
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

/// 检查单条记录在通道 2a 中是否补齐 `missing_mask` 所需的全部词元，并返回 `(name_match_len, single_slash_exact)`。
#[inline]
fn check_missing_terms_in_name(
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
fn score_channel2a_hit(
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

enum GroupParentLookup {
    /// 当缺失词元均不含 `/` 时，用紧凑字节表存 `0 = 不在组内, 1 = 祖先命中, 2 = 直接命中`。
    Dense(Vec<u8>),
    /// 缺失词元不含 `/` 且组内目录稀疏时的哈希表：`pid -> is_direct`。
    Sparse(HashMap<u32, bool>),
    /// 缺失词元含 `/` 边界位时需保留完整 `DirTermEval`。
    WithBoundary(HashMap<u32, DirTermEval>),
}

impl GroupParentLookup {
    #[inline]
    fn get(&self, pid: u32) -> Option<(bool, u64)> {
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

/// 高扇出 `partial_dirs` 分组自适应名表优先扫描：利用唯一名表 + 128 位列式签名过滤 + Rayon 并行，
/// 规避宽泛父目录词（如 `Users <rare>`）下的单线程百万记录全扫悬崖，同时保持与 `MmapV7` 增量层完全等价。
#[allow(clippy::too_many_arguments)]
fn scan_partial_group_name_first<'a>(
    read: &'a CompactIndex,
    group_dirs: &[(u32, DirTermEval, usize, bool)],
    missing_mask: u64,
    slash_mask: u64,
    terms: &[TermSpec],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    ch1_worst_score_f64: Option<f64>,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
) {
    let needs_boundary = (missing_mask & slash_mask) != 0;
    let lookup = if needs_boundary {
        let mut map = HashMap::with_capacity(group_dirs.len());
        for &(pid, ev, _, _) in group_dirs {
            map.insert(pid, ev);
        }
        GroupParentLookup::WithBoundary(map)
    } else {
        let slot_len = read.parent_slot_len();
        if group_dirs.len().saturating_mul(16) >= slot_len && slot_len > 0 {
            let mut table = vec![0u8; slot_len];
            for &(pid, ev, _, _) in group_dirs {
                if let Some(slot) = table.get_mut(pid as usize) {
                    *slot = if ev.is_direct { 2 } else { 1 };
                }
            }
            GroupParentLookup::Dense(table)
        } else {
            let mut map = HashMap::with_capacity(group_dirs.len());
            for &(pid, ev, _, _) in group_dirs {
                map.insert(pid, ev.is_direct);
            }
            GroupParentLookup::Sparse(map)
        }
    };

    let mut req = NameSignature::default();
    for (i, term) in terms.iter().enumerate() {
        let bit = 1u64 << i;
        if (missing_mask & bit) == 0 {
            continue;
        }
        if !term.has_slash {
            req = req.union(NameSignature::from_substring_query(&term.needle));
        } else if term.slash_variants.len() == 1 && !term.slash_variants[0].name_prefix.is_empty() {
            req = req.union(NameSignature::from_substring_query(
                &term.slash_variants[0].name_prefix,
            ));
        }
    }

    let ranked = read.ranked_handle();
    let query_view = read.query_view();
    let store = read.record_store();
    let has_sig = req != NameSignature::default();
    let col_plan = has_sig.then(|| ColumnarQueryPlan::compile(ranked.col_sigs(), req));
    let has_overlay = query_view.has_overlay();
    let allow_dirs = filter.allow_dirs();

    let eval_name_bucket = |name_id: u32,
                            local_rel: &mut TopK<'a, RankScore>,
                            local_sort: &mut TopK<'a, u64>,
                            rel_floor: Option<&AtomicI64>,
                            sort_floor: Option<&AtomicU64>,
                            rel_cache: &mut i64,
                            sort_cache: &mut u64,
                            path_buf: &mut String| {
        let entries = query_view.entries(name_id);
        if entries.is_empty() {
            return;
        }
        let Some(name) = read.name_text(name_id) else {
            return;
        };

        // 对不含 `/` 缺失词元先行在唯一名粒度预评估，直接淘汰绝大部分无关文件名桶
        let prechecked = if !needs_boundary {
            let mut m_len = 0usize;
            let mut ok = true;
            for (i, term) in terms.iter().enumerate() {
                if (missing_mask & (1u64 << i)) == 0 {
                    continue;
                }
                if !text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive) {
                    ok = false;
                    break;
                }
                m_len += term.needle.len();
            }
            if !ok {
                return;
            }
            if sort == SearchSort::Relevance {
                let coverage_bonus = (m_len.min(64) as i64) * 120;
                let ub = BaseNameScore::for_hybrid_parent_name(name, true, coverage_bonus)
                    .upper_bound_with_extra(rank_ctx, allow_dirs, targets_hidden, PATH_BONUS_DIRECT);
                if ub.0 < *rel_cache {
                    return;
                }
                if ch1_worst_score_f64.is_some_and(|w| ub.to_f64() < w) {
                    return;
                }
                if let Some(worst) = local_rel.worst() {
                    if ub < worst.score || (ub == worst.score && name > worst.name()) {
                        return;
                    }
                }
            }
            Some(m_len)
        } else {
            // 含 `/` 缺失词元时先预检非斜杠缺失词元，同时若仅单个含 `/` 词元且未命中任一 name_prefix 则整体跳过
            for (i, term) in terms.iter().enumerate() {
                if (missing_mask & (1u64 << i)) == 0 {
                    continue;
                }
                if !term.has_slash {
                    if !text_contains_needle(name, &term.needle, term.is_ascii, is_case_sensitive) {
                        return;
                    }
                } else if !term.slash_variants.iter().any(|v| v.matches_name_boundary(name)) {
                    return;
                }
            }
            None
        };

        for &ord_u32 in entries {
            let ord = ord_u32 as usize;
            let Some(hot) = store.get_hot(ord) else {
                continue;
            };
            if hot.raw_path {
                continue;
            }
            let Some((is_direct, boundary_mask)) = lookup.get(hot.path) else {
                continue;
            };
            if !filter.matches_hot_in(read, store, ord, hot, Some(name)) {
                continue;
            }

            let (name_match_len, single_slash_exact) = if let Some(len) = prechecked {
                (len, false)
            } else {
                let Some(pair) = check_missing_terms_in_name(
                    read,
                    hot,
                    name,
                    terms,
                    missing_mask,
                    boundary_mask,
                    is_case_sensitive,
                ) else {
                    continue;
                };
                pair
            };

            if sort == SearchSort::Relevance {
                let (depth, is_hidden_parent) = read.parent_meta(hot.path);
                let score = score_channel2a_hit(
                    terms,
                    name,
                    hot,
                    depth,
                    is_hidden_parent,
                    is_direct,
                    name_match_len,
                    single_slash_exact,
                    targets_hidden,
                    rank_ctx,
                );
                if score.0 < *rel_cache {
                    continue;
                }
                if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                    continue;
                }
                if let Some(worst) = local_rel.worst() {
                    if score < worst.score || (score == worst.score && name > worst.name()) {
                        continue;
                    }
                }
                let Some(view) = read.view(EntryId(ord)) else {
                    continue;
                };
                if !seen_paths.is_empty() {
                    view.path_into(path_buf);
                    if seen_paths.contains(path_buf.as_str()) {
                        continue;
                    }
                }
                local_rel.offer_path(ord, score, view);
                if let (Some(worst), Some(rf)) = (local_rel.worst(), rel_floor) {
                    if worst.score.0 > *rel_cache {
                        rf.fetch_max(worst.score.0, AtomicOrdering::Relaxed);
                    }
                    *rel_cache = rf.load(AtomicOrdering::Relaxed);
                }
            } else {
                let key = sort_key_for_store(store, ord, sort);
                if key < *sort_cache {
                    continue;
                }
                if let Some(worst) = local_sort.worst() {
                    if key < worst.score || (key == worst.score && name > worst.name()) {
                        continue;
                    }
                }
                let Some(view) = read.view(EntryId(ord)) else {
                    continue;
                };
                if !seen_paths.is_empty() {
                    view.path_into(path_buf);
                    if seen_paths.contains(path_buf.as_str()) {
                        continue;
                    }
                }
                local_sort.offer_path(ord, key, view);
                if let (Some(worst), Some(sf)) = (local_sort.worst(), sort_floor) {
                    if worst.score > *sort_cache {
                        sf.fetch_max(worst.score, AtomicOrdering::Relaxed);
                    }
                    *sort_cache = sf.load(AtomicOrdering::Relaxed);
                }
            }
        }
    };

    // 1. 增量覆盖名集合
    if has_overlay {
        let mut path_buf = String::with_capacity(256);
        let mut rel_cache = top_rel.worst().map_or(i64::MIN, |w| w.score.0);
        let mut sort_cache = top_sort.worst().map_or(0, |w| w.score);
        for &name_id in query_view.overlay_names() {
            if !query_view.is_ready(name_id) {
                continue;
            }
            if has_sig && !query_view.matches_sig(name_id, req, col_plan.as_ref()) {
                continue;
            }
            eval_name_bucket(
                name_id,
                top_rel,
                top_sort,
                None,
                None,
                &mut rel_cache,
                &mut sort_cache,
                &mut path_buf,
            );
        }
    }

    // 2. 静态基线唯一名表（按列式签名预筛并在达到规模阈值时自动升级 Rayon 并发）
    let col_sigs = ranked.col_sigs();
    let total_names = ranked.len();
    let words = col_sigs.words;
    let unconstrained = col_plan.as_ref().is_none();

    let scan_word_range = |w_start: usize,
                           w_end: usize,
                           rel_floor: Option<&AtomicI64>,
                           sort_floor: Option<&AtomicU64>|
     -> (TopK<'a, RankScore>, TopK<'a, u64>) {
        let mut local_rel = TopK::new(max_results);
        let mut local_sort = TopK::new(max_results);
        let mut rel_cache = rel_floor.map_or(i64::MIN, |f| f.load(AtomicOrdering::Relaxed));
        let mut sort_cache = sort_floor.map_or(0, |f| f.load(AtomicOrdering::Relaxed));
        let mut path_buf = String::with_capacity(256);

        for w in w_start..w_end {
            let rem = total_names.saturating_sub(w * 64);
            let valid = if rem >= 64 {
                u64::MAX
            } else if rem == 0 {
                0
            } else {
                (1u64 << rem) - 1
            };
            let mut mask = if let Some(plan) = col_plan.as_ref() {
                plan.match_word(col_sigs, w, valid)
            } else if unconstrained {
                valid
            } else {
                0
            };
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let name_id = ranked.rank_name_id(w * 64 + bit);
                if has_overlay && query_view.is_overlay_name(name_id) {
                    continue;
                }
                eval_name_bucket(
                    name_id,
                    &mut local_rel,
                    &mut local_sort,
                    rel_floor,
                    sort_floor,
                    &mut rel_cache,
                    &mut sort_cache,
                    &mut path_buf,
                );
            }
        }
        (local_rel, local_sort)
    };

    if words >= super::pool::PAR_UNIQUE_NAMES_MIN / 64 {
        use rayon::prelude::*;
        let rel_floor = (sort == SearchSort::Relevance)
            .then(|| AtomicI64::new(top_rel.worst().map_or(i64::MIN, |w| w.score.0)));
        let sort_floor = (sort != SearchSort::Relevance)
            .then(|| AtomicU64::new(top_sort.worst().map_or(0, |w| w.score)));
        let chunk_words = (super::pool::PAR_UNIQUE_NAMES_CHUNK / 64).max(1);
        let num_chunks = words.div_ceil(chunk_words);
        let parts: Vec<(TopK<'a, RankScore>, TopK<'a, u64>)> =
            super::pool::search_pool().install(|| {
                (0..num_chunks)
                    .into_par_iter()
                    .map(|ci| {
                        let w_start = ci * chunk_words;
                        let w_end = (w_start + chunk_words).min(words);
                        scan_word_range(w_start, w_end, rel_floor.as_ref(), sort_floor.as_ref())
                    })
                    .collect()
            });
        for (lr, ls) in parts {
            top_rel.merge(lr);
            top_sort.merge(ls);
        }
    } else {
        let (lr, ls) = scan_word_range(0, words, None, None);
        top_rel.merge(lr);
        top_sort.merge(ls);
    }
}

/// `in:<scope>` 纯作用域查询的完整路径子树直扫：仅遍历作用域覆盖的父目录与 `raw_paths`。
fn search_scoped_empty_tokens_full_path<'a>(
    read: &'a CompactIndex,
    scoped_dirs: Vec<(u32, bool)>,
    filter: &CompiledRecordFilter,
    max_results: usize,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let store = read.record_store();
    let pcsr = read.parent_csr();
    let targets_hidden = filter
        .scope_candidates()
        .iter()
        .any(|c| c.pattern.split('/').any(|seg| seg.starts_with('.')));
    let mut top_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'a, u64> = TopK::new(max_results);

    for (pid, is_direct) in scoped_dirs {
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
            if sort == SearchSort::Relevance {
                let name = read.record_name_hot(hot);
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
                    if score < worst.score || (score == worst.score && name > worst.name()) {
                        continue;
                    }
                }
                if let Some(view) = read.view(EntryId(ord)) {
                    top_rel.offer_path(ord, score, view);
                }
            } else {
                let key = sort_key_for_store(store, ord, sort);
                if let Some(worst) = top_sort.worst() {
                    if key < worst.score {
                        continue;
                    }
                }
                if let Some(view) = read.view(EntryId(ord)) {
                    top_sort.offer_path(ord, key, view);
                }
            }
        }
    }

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
        if sort == SearchSort::Relevance {
            let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
            let score = ranking::score_path_only_record(
                hot.is_dir,
                is_app_bundle_name(view.name),
                depth,
                is_hidden_parent || view.name.starts_with('.'),
                targets_hidden,
                true,
                rank_ctx,
            );
            top_rel.offer_path(ord, score, view);
        } else {
            top_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
        }
    }

    let winners = finish_channel2_top_k(sort, top_rel, top_sort);
    let mut out = Vec::with_capacity(winners.len());
    for (ord, score) in winners {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let parent = split_path(&entry.path).0;
        let parent_match_positions =
            super::path_search::find_scope_highlight_range(parent, filter.scope_candidates())
                .into_iter()
                .collect();
        out.push(AdvancedSearchResult {
            entry,
            score,
            match_positions: Vec::new(),
            parent_match_positions,
            search_mode: SearchMode::Substring,
        });
    }
    out
}

/// 轻量 `in:<scope>` + 关键词的完整路径子树直扫：单次遍历作用域父目录完成通道 1 与通道 2。
#[allow(clippy::too_many_arguments)]
fn search_scoped_tokens_full_path<'a>(
    read: &'a CompactIndex,
    scoped_dirs: &[(u32, bool)],
    content_tokens: &[QueryToken],
    terms: &[TermSpec],
    has_any_slash: bool,
    targets_hidden: bool,
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
) -> Vec<AdvancedSearchResult> {
    let store = read.record_store();
    let pcsr = read.parent_csr();
    let all_mask: u64 = if terms.len() == 64 {
        u64::MAX
    } else {
        (1u64 << terms.len()) - 1
    };
    let slash_mask: u64 = terms
        .iter()
        .enumerate()
        .filter(|(_, t)| t.has_slash)
        .fold(0, |mask, (i, _)| mask | (1u64 << i));

    let ch1_keywords: Vec<String> = content_tokens
        .iter()
        .filter(|t| !t.text.is_empty())
        .map(|t| {
            if is_case_sensitive {
                crate::cjk::normalize_and_simplify_cow(&t.text).into_owned()
            } else {
                crate::cjk::fold_str(&t.text)
            }
        })
        .collect();
    let ch1_raw_keywords: Vec<String> = content_tokens
        .iter()
        .filter(|t| !t.text.is_empty())
        .map(|t| crate::cjk::normalize_nfc_cow(&t.text).into_owned())
        .collect();
    let ch1_all_ascii = ch1_keywords.iter().all(|k| k.is_ascii());
    let ch1_targets_hidden =
        ranking::keywords_target_hidden(false, &ch1_keywords) || filter.targets_hidden_scope();

    let ch1_kw_folded: Vec<String> = ch1_keywords
        .iter()
        .map(|k| crate::cjk::fold_str(k))
        .collect();
    let ch1_kw_pairs: Vec<(&str, &str)> = ch1_keywords
        .iter()
        .zip(ch1_kw_folded.iter())
        .map(|(k, f)| (k.as_str(), f.as_str()))
        .collect();

    let mut ch1_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut ch1_sort: TopK<'a, u64> = TopK::new(max_results);
    let mut ch2_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut ch2_sort: TopK<'a, u64> = TopK::new(max_results);
    let mut parent_buf = String::with_capacity(256);

    for &(pid, _) in scoped_dirs {
        if !read.parent_into(pid, &mut parent_buf) {
            continue;
        }
        let (ev, _) = eval_parent_against_terms(&parent_buf, terms, all_mask, is_case_sensitive);
        let (depth, is_hidden_parent) = read.parent_meta(pid);
        let is_full_parent = ev.matched_mask == all_mask;
        let can_partial_parent = if !is_full_parent && (ev.matched_mask | ev.boundary_mask) != 0 {
            let missing_mask = all_mask & !ev.matched_mask;
            (missing_mask & slash_mask & !ev.boundary_mask) == 0
        } else {
            false
        };
        let (base_s, ov_s) = pcsr.parent_slices(pid);
        for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
            let ord = ord_u32 as usize;
            let Some(hot) = store.get_hot(ord) else {
                continue;
            };
            let Some((name, folded)) = read.name_entry(hot.name) else {
                continue;
            };
            if !filter.matches_hot_in(read, store, ord, hot, Some(name)) {
                continue;
            }

            if !has_any_slash && !ch1_keywords.is_empty() {
                if let Some(base) = ranking::score_name_rank(
                    name,
                    folded,
                    &ch1_keywords,
                    &ch1_raw_keywords,
                    ch1_all_ascii,
                    is_case_sensitive,
                    explicit_lock,
                ) {
                    if sort == SearchSort::Relevance {
                        let score = ranking::score_record_with_meta(
                            base,
                            hot.is_dir,
                            depth,
                            is_hidden_parent,
                            rank_ctx,
                            ch1_targets_hidden,
                            0,
                        );
                        if ch1_rel.worst().is_none_or(|w| {
                            score > w.score || (score == w.score && name <= w.name())
                        }) {
                            if let Some(view) = read.view(EntryId(ord)) {
                                ch1_rel.offer_path(ord, score, view);
                            }
                        }
                    } else {
                        let key = sort_key_for_store(store, ord, sort);
                        if ch1_sort.worst().is_none_or(|w| key >= w.score) {
                            if let Some(view) = read.view(EntryId(ord)) {
                                ch1_sort.offer_path(ord, key, view);
                            }
                        }
                    }
                    continue;
                }
            }

            if is_full_parent {
                if sort == SearchSort::Relevance {
                    let mut partial_len = 0usize;
                    if terms.len() > 1 {
                        for t in terms {
                            if !t.has_slash
                                && text_contains_needle(name, &t.needle, t.is_ascii, is_case_sensitive)
                            {
                                partial_len += t.needle.len();
                            }
                        }
                    }
                    let score = if partial_len > 0 {
                        let coverage_bonus = (partial_len.min(64) as i64) * 120;
                        let extra = if ev.is_direct {
                            PATH_BONUS_DIRECT
                        } else {
                            PATH_BONUS_ANCESTOR
                        };
                        ranking::score_record_with_meta(
                            BaseNameScore::for_hybrid_parent_name(name, ev.is_direct, coverage_bonus),
                            hot.is_dir,
                            depth,
                            is_hidden_parent,
                            rank_ctx,
                            targets_hidden,
                            extra,
                        )
                    } else {
                        ranking::score_path_only_record(
                            hot.is_dir,
                            is_app_bundle_name(name),
                            depth,
                            is_hidden_parent || name.starts_with('.'),
                            targets_hidden,
                            ev.is_direct,
                            rank_ctx,
                        )
                    };
                    if ch2_rel.worst().is_none_or(|w| {
                        score > w.score || (score == w.score && name <= w.name())
                    }) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_rel.offer_path(ord, score, view);
                        }
                    }
                } else {
                    let key = sort_key_for_store(store, ord, sort);
                    if ch2_sort.worst().is_none_or(|w| key >= w.score) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_sort.offer_path(ord, key, view);
                        }
                    }
                }
            } else if can_partial_parent {
                let missing_mask = all_mask & !ev.matched_mask;
                let Some((name_match_len, single_slash_exact)) = check_missing_terms_in_name(
                    read,
                    hot,
                    name,
                    terms,
                    missing_mask,
                    ev.boundary_mask,
                    is_case_sensitive,
                ) else {
                    continue;
                };
                if sort == SearchSort::Relevance {
                    let score = score_channel2a_hit(
                        terms,
                        name,
                        hot,
                        depth,
                        is_hidden_parent,
                        ev.is_direct,
                        name_match_len,
                        single_slash_exact,
                        targets_hidden,
                        rank_ctx,
                    );
                    if ch2_rel.worst().is_none_or(|w| {
                        score > w.score || (score == w.score && name <= w.name())
                    }) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_rel.offer_path(ord, score, view);
                        }
                    }
                } else {
                    let key = sort_key_for_store(store, ord, sort);
                    if ch2_sort.worst().is_none_or(|w| key >= w.score) {
                        if let Some(view) = read.view(EntryId(ord)) {
                            ch2_sort.offer_path(ord, key, view);
                        }
                    }
                }
            }
        }
    }

    // 作用域内的 raw_paths 补扫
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
        let folded = read.name_entry(hot.name).and_then(|(_, f)| f);
        let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);

        if !has_any_slash && !ch1_keywords.is_empty() {
            if let Some(base) = ranking::score_name_rank(
                view.name,
                folded,
                &ch1_keywords,
                &ch1_raw_keywords,
                ch1_all_ascii,
                is_case_sensitive,
                explicit_lock,
            ) {
                if sort == SearchSort::Relevance {
                    let score = ranking::score_record_with_meta(
                        base,
                        hot.is_dir,
                        depth,
                        is_hidden_parent,
                        rank_ctx,
                        ch1_targets_hidden,
                        0,
                    );
                    ch1_rel.offer_path(ord, score, view);
                } else {
                    ch1_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
                }
                continue;
            }
        }

        let (r_parent, r_name) = split_path(raw_path);
        if !terms.iter().all(|t| {
            if !t.has_slash {
                text_contains_needle(r_parent, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(r_name, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(view.name, &t.needle, t.is_ascii, is_case_sensitive)
            } else {
                t.slash_variants.iter().any(|v| {
                    v.matches_parent_full(r_parent)
                        || (v.matches_parent_boundary(r_parent)
                            && (v.matches_name_boundary(r_name)
                                || v.matches_name_boundary(view.name)))
                })
            }
        }) {
            continue;
        }
        if sort == SearchSort::Relevance {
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
            ch2_rel.offer_path(ord, score, view);
        } else {
            ch2_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
        }
    }

    let materialize_scoped = |pairs: Vec<(usize, f64)>| -> Vec<AdvancedSearchResult> {
        let mut out = Vec::with_capacity(pairs.len());
        for (ord, score) in pairs {
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            let entry = view.materialize();
            let parent = split_path(&entry.path).0;
            let (mut match_positions, mut parent_match_positions) =
                compute_full_path_highlights(parent, &entry.name, terms, is_case_sensitive);
            if !has_any_slash && match_positions.is_empty() && !ch1_kw_pairs.is_empty() {
                let name_folded = crate::cjk::fold_cow(&entry.name);
                match_positions =
                    super::find_positions(&entry.name, name_folded.as_ref(), &ch1_kw_pairs);
            }
            if parent_match_positions.is_empty() {
                parent_match_positions = super::path_search::find_scope_highlight_range(
                    parent,
                    filter.scope_candidates(),
                )
                .into_iter()
                .collect();
            }
            out.push(AdvancedSearchResult {
                entry,
                score,
                match_positions,
                parent_match_positions,
                search_mode: SearchMode::Substring,
            });
        }
        out
    };

    let ch1_list = materialize_scoped(finish_channel2_top_k(sort, ch1_rel, ch1_sort));
    if sort == SearchSort::Relevance && ch1_list.len() >= max_results && !has_any_slash {
        let ch1_worst_f64 = ch1_list.last().map_or(0.0, |r| r.score);
        let ch2_max_score = if terms.len() == 1 {
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true, rank_ctx)
                .to_f64()
        } else {
            RankScore::assemble_with_ctx(MatchTier::Fuzzy, 2, 59_999, false, rank_ctx).to_f64()
        };
        if ch1_worst_f64 > ch2_max_score {
            return ch1_list;
        }
    }
    let ch2_list = materialize_scoped(finish_channel2_top_k(sort, ch2_rel, ch2_sort));
    merge_channel_results(ch1_list, ch2_list, max_results, sort)
}

/// 完整路径子串 / 多词检索（支持普通词、多词跨路径与文件名联合、含 `/` 词元展开与 `in:` 正交叠加）。
#[allow(clippy::too_many_arguments)]
pub(super) fn search_substring_full_path<'a>(
    read: &'a CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    single_extension_exists: Option<bool>,
    sort: SearchSort,
    shard_drift: Option<(&str, &str)>,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }
    let rank_ctx = RecordRankContext::full_path();
    let content_tokens = strip_scope_tokens(tokens);
    if content_tokens.is_empty() {
        if let Some(scoped_dirs) = filter.collect_scope_parent_ids(read) {
            return search_scoped_empty_tokens_full_path(
                read,
                scoped_dirs,
                filter,
                max_results,
                sort,
                &rank_ctx,
            );
        }
        return super::substring::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
            rank_ctx,
        );
    }

    // 单纯扩展名查询（如 `.rs`）语义已等价于完整路径，直接走亚毫秒扩展名快路径并维持严格隐藏降权。
    let single_ext_opt = super::substring::single_inferred_extension(&content_tokens);
    let is_single_ext = match single_extension_exists {
        Some(true) => single_ext_opt.is_some(),
        Some(false) => false,
        None => single_ext_opt.is_some_and(|ext| read.extension_id(&ext).is_some()),
    };
    if is_single_ext {
        return super::substring::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
            rank_ctx,
        );
    }

    let terms: Vec<TermSpec> = content_tokens
        .iter()
        .filter_map(|t| TermSpec::from_token(t, is_case_sensitive, explicit_lock, shard_drift))
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }

    let has_any_slash = terms.iter().any(|t| t.has_slash);
    let targets_hidden = content_tokens
        .iter()
        .any(|t| is_effective_dot_target(t, read))
        || filter.targets_hidden_scope();

    // 当存在 `in:<scope>` 作用域且子树记录数可控时，直接沿作用域父目录子树一次完成通道 1 与通道 2，
    // 免除全盘 16 万唯一名表与全盘目录树遍历。
    if terms.len() <= 64 {
        if let Some(scoped_dirs) = filter.collect_scope_parent_ids(read) {
            let scoped_records: usize = scoped_dirs
                .iter()
                .map(|&(pid, _)| read.parent_ref_count(pid))
                .sum();
            if scoped_records <= SCOPED_DIRECT_SCAN_THRESHOLD {
                return search_scoped_tokens_full_path(
                    read,
                    &scoped_dirs,
                    &content_tokens,
                    &terms,
                    has_any_slash,
                    targets_hidden,
                    filter,
                    max_results,
                    is_case_sensitive,
                    explicit_lock,
                    sort,
                    &rank_ctx,
                );
            }
        }
    }

    // 1. 通道 1：无含 `/` 词元时先走纯文件名亚毫秒引擎（内置严格隐藏降权，防止隐藏项挤掉可见项）。
    let mut channel1 = if !has_any_slash {
        super::substring::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            explicit_lock,
            single_extension_exists,
            sort,
            rank_ctx,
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

    // 广匹配精确早停：相关度排序下若通道 1 已填满 max_results，且最差项严格优于通道 2 的理论最高分，
    // 直接跳过目录树 DFS 与 ParentCsr 构建。
    if sort == SearchSort::Relevance && channel1.len() >= max_results && !has_any_slash {
        let ch1_worst_f64 = channel1.last().map_or(0.0, |r| r.score);
        let ch2_max_score = if terms.len() == 1 {
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true, &rank_ctx)
                .to_f64()
        } else {
            RankScore::assemble_with_ctx(MatchTier::Fuzzy, 2, 59_999, false, &rank_ctx).to_f64()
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
            &rank_ctx,
        );
    }

    let all_mask: u64 = if terms.len() == 64 {
        u64::MAX
    } else {
        (1u64 << terms.len()) - 1
    };
    let slash_mask: u64 = terms
        .iter()
        .enumerate()
        .filter(|(_, t)| t.has_slash)
        .fold(0, |mask, (i, _)| mask | (1u64 << i));

    // 2. 并行 DFS 评估全部唯一父目录
    let dir_hits = eval_dirs_parallel(
        read,
        |ev: DirTermEval| ev.matched_mask != 0 || ev.boundary_mask != 0,
        |parent| eval_parent_against_terms(parent, &terms, all_mask, is_case_sensitive),
    );

    let mut full_dirs: Vec<(u32, bool, u64, usize, bool)> = Vec::new();
    let mut partial_dirs: Vec<(u32, DirTermEval, usize, bool)> = Vec::new();
    for (pid, ev) in dir_hits {
        if !filter.allows_parent_id(pid) || read.parent_ref_count(pid) == 0 {
            continue;
        }
        let (depth, is_hidden_parent) = read.parent_meta(pid);
        if ev.matched_mask == all_mask {
            full_dirs.push((pid, ev.is_direct, ev.boundary_mask, depth, is_hidden_parent));
        } else if (ev.matched_mask | ev.boundary_mask) != 0 {
            let missing_mask = all_mask & !ev.matched_mask;
            let unresolvable_slash = (missing_mask & slash_mask & !ev.boundary_mask) != 0;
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
    let ch1_worst_score_f64 = if sort == SearchSort::Relevance && channel1.len() >= max_results {
        Some(channel1.last().map_or(0.0, |r| r.score))
    } else {
        None
    };
    let mut path_buf = String::with_capacity(256);

    let mut top_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'a, u64> = TopK::new(max_results);

    // 3a. 通道 2a：多词跨路径+文件名联合命中 & 含 `/` 跨父目录/文件名边界命中
    let partial_total_records: usize = partial_dirs
        .iter()
        .map(|&(pid, ..)| read.parent_ref_count(pid))
        .sum();
    let scan_partial_dir_driven =
        |dirs: &[(u32, DirTermEval, usize, bool)],
         top_rel: &mut TopK<'a, RankScore>,
         top_sort: &mut TopK<'a, u64>,
         path_buf: &mut String| {
            for &(pid, ev, depth, is_hidden_parent) in dirs {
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
                    let Some((name_match_len, single_slash_exact)) = check_missing_terms_in_name(
                        read,
                        hot,
                        name,
                        &terms,
                        missing_mask,
                        ev.boundary_mask,
                        is_case_sensitive,
                    ) else {
                        continue;
                    };

                    if sort == SearchSort::Relevance {
                        let score = score_channel2a_hit(
                            &terms,
                            name,
                            hot,
                            depth,
                            is_hidden_parent,
                            ev.is_direct,
                            name_match_len,
                            single_slash_exact,
                            targets_hidden,
                            &rank_ctx,
                        );
                        if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                            continue;
                        }
                        if let Some(worst) = top_rel.worst() {
                            if score < worst.score || (score == worst.score && name > worst.name()) {
                                continue;
                            }
                        }
                        let Some(view) = read.view(EntryId(ord)) else {
                            continue;
                        };
                        if !seen_paths.is_empty() {
                            view.path_into(path_buf);
                            if seen_paths.contains(path_buf.as_str()) {
                                continue;
                            }
                        }
                        top_rel.offer_path(ord, score, view);
                    } else {
                        let key = sort_key_for_store(store, ord, sort);
                        if let Some(worst) = top_sort.worst() {
                            if key < worst.score || (key == worst.score && name > worst.name()) {
                                continue;
                            }
                        }
                        let Some(view) = read.view(EntryId(ord)) else {
                            continue;
                        };
                        if !seen_paths.is_empty() {
                            view.path_into(path_buf);
                            if seen_paths.contains(path_buf.as_str()) {
                                continue;
                            }
                        }
                        top_sort.offer_path(ord, key, view);
                    }
                }
            }
        };

    if partial_total_records <= ADAPTIVE_NAME_FIRST_THRESHOLD {
        scan_partial_dir_driven(&partial_dirs, &mut top_rel, &mut top_sort, &mut path_buf);
    } else {
        let mut by_missing: HashMap<u64, (usize, Vec<(u32, DirTermEval, usize, bool)>)> =
            HashMap::new();
        for item in partial_dirs {
            let missing_mask = all_mask & !item.1.matched_mask;
            let cnt = read.parent_ref_count(item.0);
            let entry = by_missing.entry(missing_mask).or_insert_with(|| (0, Vec::new()));
            entry.0 += cnt;
            entry.1.push(item);
        }
        for (missing_mask, (group_records, group_dirs)) in by_missing {
            if group_records <= ADAPTIVE_NAME_FIRST_THRESHOLD {
                scan_partial_dir_driven(&group_dirs, &mut top_rel, &mut top_sort, &mut path_buf);
            } else {
                scan_partial_group_name_first(
                    read,
                    &group_dirs,
                    missing_mask,
                    slash_mask,
                    &terms,
                    filter,
                    max_results,
                    is_case_sensitive,
                    targets_hidden,
                    sort,
                    &rank_ctx,
                    ch1_worst_score_f64,
                    &seen_paths,
                    &mut top_rel,
                    &mut top_sort,
                );
            }
        }
    }

    // 3b. 通道 2b：全词元已在父路径命中的目录展开（按目录理论分上界单调降序排列，严格支持早停）。
    let multi_term = terms.len() > 1;
    let mut full_dirs_ranked: Vec<(RankScore, u32, bool, u64, usize, bool)> = full_dirs
        .into_iter()
        .map(|(pid, is_direct, boundary_mask, depth, is_hidden_parent)| {
            let dir_upper = if boundary_mask != 0 {
                let base_ub = if !multi_term {
                    BaseNameScore::for_tier_only("a.app", MatchTier::FullExact, 0)
                } else {
                    BaseNameScore::for_hybrid_parent_name_upper(true, 64 * 120)
                };
                ranking::score_record_with_meta(
                    base_ub,
                    true,
                    depth,
                    is_hidden_parent,
                    &rank_ctx,
                    targets_hidden,
                    PATH_BONUS_DIRECT,
                )
            } else if multi_term {
                let extra = if is_direct {
                    PATH_BONUS_DIRECT
                } else {
                    PATH_BONUS_ANCESTOR
                };
                ranking::score_record_with_meta(
                    BaseNameScore::for_hybrid_parent_name_upper(is_direct, 64 * 120),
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
                    &rank_ctx,
                )
            };
            (dir_upper, pid, is_direct, boundary_mask, depth, is_hidden_parent)
        })
        .collect();
    if sort == SearchSort::Relevance {
        full_dirs_ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }

    if sort != SearchSort::Relevance {
        let full_total_records: usize = full_dirs_ranked
            .iter()
            .map(|&(_, pid, ..)| read.parent_ref_count(pid))
            .sum();
        if full_total_records > PAR_DIR_RECORDS_THRESHOLD {
            use rayon::prelude::*;
            let global_floor = AtomicU64::new(top_sort.worst().map_or(0, |w| w.score));
            let chunk_size = (full_dirs_ranked.len() / (rayon::current_num_threads().max(2) * 4)).max(64);
            let parts: Vec<TopK<'_, u64>> = super::pool::search_pool().install(|| {
                full_dirs_ranked
                    .par_chunks(chunk_size)
                    .map(|chunk| {
                        let mut local = TopK::new(max_results);
                        let mut floor_cache = global_floor.load(AtomicOrdering::Relaxed);
                        let mut local_path = String::with_capacity(256);
                        for &(_, pid, ..) in chunk {
                            let (base_s, ov_s) = pcsr.parent_slices(pid);
                            for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
                                let ord = ord_u32 as usize;
                                let Some(hot) = store.get_hot(ord) else {
                                    continue;
                                };
                                if !filter.matches_hot_in(read, store, ord, hot, None) {
                                    continue;
                                }
                                let key = sort_key_for_store(store, ord, sort);
                                if key < floor_cache {
                                    continue;
                                }
                                if let Some(worst) = local.worst() {
                                    if key < worst.score {
                                        continue;
                                    }
                                }
                                let Some(view) = read.view(EntryId(ord)) else {
                                    continue;
                                };
                                if !seen_paths.is_empty() {
                                    view.path_into(&mut local_path);
                                    if seen_paths.contains(local_path.as_str()) {
                                        continue;
                                    }
                                }
                                local.offer_path(ord, key, view);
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
            for part in parts {
                top_sort.merge(part);
            }
        } else {
            for &(_, pid, ..) in &full_dirs_ranked {
                let (base_s, ov_s) = pcsr.parent_slices(pid);
                for &ord_u32 in base_s.iter().chain(ov_s.iter()) {
                    let ord = ord_u32 as usize;
                    let Some(hot) = store.get_hot(ord) else {
                        continue;
                    };
                    if !filter.matches_hot_in(read, store, ord, hot, None) {
                        continue;
                    }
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
    } else {
        for &(dir_upper, pid, is_direct, boundary_mask, depth, is_hidden_parent) in &full_dirs_ranked {
            if ch1_worst_score_f64.is_some_and(|w| dir_upper.to_f64() < w) {
                break;
            }
            if let Some(worst) = top_rel.worst() {
                if dir_upper < worst.score {
                    break;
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
                let boundary_hit = if boundary_mask != 0 {
                    check_missing_terms_in_name(
                        read,
                        hot,
                        name,
                        &terms,
                        boundary_mask,
                        boundary_mask,
                        is_case_sensitive,
                    )
                } else {
                    None
                };
                let score = if let Some((b_len, single_slash_exact)) = boundary_hit {
                    score_channel2a_hit(
                        &terms,
                        name,
                        hot,
                        depth,
                        is_hidden_parent,
                        true,
                        b_len + partial_name_match_len,
                        single_slash_exact,
                        targets_hidden,
                        &rank_ctx,
                    )
                } else if partial_name_match_len > 0 {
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
                        &rank_ctx,
                    )
                };
                if ch1_worst_score_f64.is_some_and(|w| score.to_f64() < w) {
                    continue;
                }
                if let Some(worst) = top_rel.worst() {
                    if score < worst.score || (score == worst.score && name > worst.name()) {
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
        let (r_parent, r_name) = split_path(raw_path);
        if !terms.iter().all(|t| {
            if !t.has_slash {
                text_contains_needle(r_parent, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(r_name, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(view.name, &t.needle, t.is_ascii, is_case_sensitive)
            } else {
                t.slash_variants.iter().any(|v| {
                    v.matches_parent_full(r_parent)
                        || (v.matches_parent_boundary(r_parent)
                            && (v.matches_name_boundary(r_name)
                                || v.matches_name_boundary(view.name)))
                })
            }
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
                    &rank_ctx,
                )
            };
            top_rel.offer_path(ord, score, view);
        } else {
            let key = sort_key_for_store(store, ord, sort);
            top_sort.offer_path(ord, key, view);
        }
    }

    // 4. 仅对通道 2 最终胜出项物化与计算高亮，再与通道 1 归并
    let ch2_ordinals = finish_channel2_top_k(sort, top_rel, top_sort);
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
    rank_ctx: &RecordRankContext,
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
        let (parent, name) = split_path(&entry.path);
        if !terms.iter().all(|t| {
            if !t.has_slash {
                text_contains_needle(&entry.path, &t.needle, t.is_ascii, is_case_sensitive)
                    || text_contains_needle(&entry.name, &t.needle, t.is_ascii, is_case_sensitive)
            } else {
                t.slash_variants.iter().any(|v| {
                    v.matches_parent_full(parent)
                        || (v.matches_parent_boundary(parent)
                            && (v.matches_name_boundary(name)
                                || v.matches_name_boundary(&entry.name)))
                })
            }
        }) {
            continue;
        }
        let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
        let score = ranking::score_path_only_record(
            hot.is_dir,
            is_app_bundle_name(&entry.name),
            depth,
            is_hidden_parent || entry.name.starts_with('.'),
            targets_hidden,
            false,
            rank_ctx,
        )
        .to_f64();
        let (match_positions, parent_match_positions) =
            compute_full_path_highlights(parent, &entry.name, terms, is_case_sensitive);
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
    folded(raw, case_sensitive).into_owned()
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

/// 将含 `/` 或 `**` 的路径 glob 翻译为线性时间正则，避免前缀重合目录触发回溯漏匹配。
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

/// 分别为父目录段与文件名段应用独立大小写策略编译完整路径通配符正则，
/// 避免 Smart Case 下目录段小写展开后被文件名敏感标志连带锁死。
fn compile_split_path_glob_regex(
    dir_glob: &str,
    name_glob: &str,
    dir_cs: bool,
    name_cs: bool,
) -> Option<(regex::Regex, bool)> {
    if dir_cs == name_cs {
        let joined = if dir_glob == "/" {
            format!("/{name_glob}")
        } else {
            format!("{dir_glob}/{name_glob}")
        };
        return compile_path_glob_regex(&joined, dir_cs).map(|re| (re, false));
    }
    let mut name_body = String::with_capacity(name_glob.len() * 2);
    glob_body_to_regex(name_glob, &mut name_body);
    let mut re_str = String::with_capacity(dir_glob.len() * 2 + name_body.len() + 24);
    re_str.push('^');
    if dir_glob == "/" {
        re_str.push('/');
    } else {
        // Translate the trailing `/` together with `dir_glob` so `**/src/**` compiles to `(?:.*/)?src/(?:.*/)?`
        // rather than `**/` followed by a mandatory literal `/`.
        let dir_with_slash = format!("{dir_glob}/");
        let mut dir_body = String::with_capacity(dir_with_slash.len() * 2);
        glob_body_to_regex(&dir_with_slash, &mut dir_body);
        if dir_cs {
            re_str.push_str(&dir_body);
        } else {
            re_str.push_str("(?i:");
            re_str.push_str(&dir_body);
            re_str.push(')');
        }
    }
    if name_cs {
        re_str.push_str(&name_body);
    } else {
        re_str.push_str("(?i:");
        re_str.push_str(&name_body);
        re_str.push(')');
    }
    re_str.push('$');
    RegexBuilder::new(&re_str)
        .case_insensitive(false)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .ok()
        .map(|re| (re, true))
}

fn compile_dir_subtree_glob_regex(dir_pat: &str, case_sensitive: bool) -> Option<regex::Regex> {
    if dir_pat == "/" {
        return compile_path_glob_regex("/**", case_sensitive);
    }
    let mut dir_body = String::with_capacity(dir_pat.len() * 2);
    glob_body_to_regex(dir_pat, &mut dir_body);
    let re_str = format!("^(?:{dir_body})(?:/.*)?$");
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
    re.is_match(folded(text, case_sensitive).as_ref())
}

#[inline]
fn glob_matches_text(pattern: &str, text: &str, case_sensitive: bool) -> bool {
    if case_sensitive || !text.is_ascii() || !pattern.is_ascii() {
        return glob_match(pattern, folded(text, case_sensitive).as_ref());
    }
    if !text.bytes().any(|b| b.is_ascii_uppercase()) {
        return glob_match(pattern, text);
    }
    let lower = text.to_ascii_lowercase();
    glob_match(pattern, &lower)
}

/// 判断无 `/` 通配符（如 `*docs*`、`docs*`、`a?b`）是否命中父路径的某个目录段。
#[inline]
fn parent_segment_matches_glob(pattern: &str, parent: &str, case_sensitive: bool) -> (bool, bool) {
    let disp = parent_display(parent);
    let mut matched = false;
    let last = last_segment(parent);
    if !last.is_empty() && glob_matches_text(pattern, last, case_sensitive) {
        return (true, true);
    }
    for seg in disp.split('/') {
        if !seg.is_empty() && glob_matches_text(pattern, seg, case_sensitive) {
            matched = true;
            break;
        }
    }
    (matched, false)
}

/// 提取通配符中的所有非通配字面量片段用于高亮显示。
fn wildcard_highlight_terms(patterns: &[String], case_sensitive: bool) -> Vec<TermSpec> {
    patterns
        .iter()
        .flat_map(|pat| pat.split(['*', '?', '[', ']', '{', '}', '/']))
        .filter_map(|seg| TermSpec::from_plain_text(seg, case_sensitive))
        .collect()
}

/// 对未加引号的含 `/` 通配符词元执行 `///` 规约、`~` 展开、漂移路径重写以及纯目录前缀的 CN/EN 别名展开。
fn expand_wildcard_token_patterns(
    token: &QueryToken,
    is_case_sensitive: bool,
    explicit_lock: bool,
    shard_drift: Option<(&str, &str)>,
) -> Vec<(String, bool)> {
    let raw = token.text.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    if token.quoted || !raw.contains('/') {
        return vec![(prepare_wildcard_pattern(raw, is_case_sensitive), is_case_sensitive)];
    }

    let collapsed = collapse_consecutive_slashes(raw);
    let Some(pos) = collapsed.rfind('/') else {
        return vec![(prepare_wildcard_pattern(&collapsed, is_case_sensitive), is_case_sensitive)];
    };
    let raw_dir_with_slash = &collapsed[..=pos];
    let raw_name_part = &collapsed[pos + 1..];
    let name_pat = prepare_wildcard_pattern(raw_name_part, is_case_sensitive);

    if !super::wildcard::has_glob_meta(raw_dir_with_slash) && !explicit_lock {
        let mut dir_cands = build_dir_candidates(raw_dir_with_slash, true);
        if let Some((cfg, act)) = shard_drift {
            dir_cands = rewrite_scope_candidates_drift_alias(&dir_cands, cfg, act);
        }
        return dir_cands
            .into_iter()
            .map(|c| {
                let pat = if c.is_absolute || !c.require_segment_boundary {
                    format!("{}{}", c.pattern, name_pat)
                } else {
                    format!("**/{}{}", c.pattern, name_pat)
                };
                (pat, false)
            })
            .collect();
    }

    let expanded = collapse_consecutive_slashes(&expand_tilde(&collapsed));
    let mut prepared = prepare_wildcard_pattern(&expanded, is_case_sensitive);
    if prepared.starts_with('/') {
        if let Some((cfg, act)) = shard_drift {
            prepared = rewrite_exact_case_drift_prefix(&prepared, cfg, act);
        }
    }
    vec![(prepared, if explicit_lock { true } else { false })]
}

struct WildTerm {
    /// `(full_glob_re, dir_glob_re, name_glob, dir_cs, full_re_exact_text)`，支持单通配符的多别名展开变体。
    variants: Vec<WildVariant>,
    /// 不含通配元字符或被引号保护的含 `/` 词元直接复用 `TermSpec` 语义。
    slash_spec: Option<TermSpec>,
    pat: String,
    has_glob: bool,
    has_slash: bool,
    required_lit: Option<String>,
}

struct WildVariant {
    full_glob_re: Option<regex::Regex>,
    dir_glob_re: Option<regex::Regex>,
    name_glob: Option<String>,
    dir_cs: bool,
    full_re_exact_text: bool,
}

impl WildTerm {
    fn from_token(
        token: &QueryToken,
        is_case_sensitive: bool,
        explicit_lock: bool,
        shard_drift: Option<(&str, &str)>,
    ) -> Option<Self> {
        let raw_trimmed = token.text.trim();
        if raw_trimmed.is_empty() {
            return None;
        }
        if raw_trimmed.contains('/') && (token.quoted || !super::wildcard::has_glob_meta(raw_trimmed)) {
            let spec = TermSpec::from_token(token, is_case_sensitive, explicit_lock, shard_drift)?;
            return Some(Self {
                variants: Vec::new(),
                slash_spec: Some(spec),
                pat: raw_trimmed.to_string(),
                has_glob: false,
                has_slash: true,
                required_lit: None,
            });
        }

        let expanded = expand_wildcard_token_patterns(token, is_case_sensitive, explicit_lock, shard_drift);
        let (first_pat, _) = expanded.first()?.clone();
        let has_slash = first_pat.contains('/');
        let has_glob = super::wildcard::has_glob_meta(&first_pat);
        let user_has_double_star = !token.quoted && raw_trimmed.contains("**");
        let required_lit = if !has_slash && has_glob && !first_pat.contains(['[', '{', '\\']) {
            first_pat
                .split(['*', '?'])
                .filter(|s| !s.is_empty())
                .max_by_key(|s| s.len())
                .map(ToString::to_string)
        } else {
            None
        };

        let mut variants = Vec::with_capacity(expanded.len());
        for (p, dir_cs) in expanded {
            if !has_slash {
                variants.push(WildVariant {
                    full_glob_re: None,
                    dir_glob_re: None,
                    name_glob: None,
                    dir_cs,
                    full_re_exact_text: false,
                });
                continue;
            }
            if !user_has_double_star && p.ends_with('/') {
                let dir_trimmed = p.trim_end_matches('/');
                let dir_pat = if dir_trimmed.is_empty() {
                    "/".to_string()
                } else if dir_trimmed.starts_with('/') || dir_trimmed.starts_with("**/") {
                    dir_trimmed.to_string()
                } else {
                    format!("**/{dir_trimmed}")
                };
                let full_glob = to_full_path_slash_glob(&p);
                let full_glob_re = compile_path_glob_regex(&full_glob, dir_cs);
                let dir_glob_re = compile_dir_subtree_glob_regex(&dir_pat, dir_cs);
                variants.push(WildVariant {
                    full_glob_re,
                    dir_glob_re,
                    name_glob: None,
                    dir_cs,
                    full_re_exact_text: false,
                });
            } else if !user_has_double_star {
                if let Some((d, n)) = p.rsplit_once('/') {
                    let dir_pat = if d.is_empty() {
                        "/".to_string()
                    } else if d.starts_with('/') || d.starts_with("**/") {
                        d.to_string()
                    } else {
                        format!("**/{d}")
                    };
                    let dir_glob_re = compile_path_glob_regex(&dir_pat, dir_cs);
                    let (full_glob_re, full_re_exact_text) =
                        match compile_split_path_glob_regex(&dir_pat, n, dir_cs, is_case_sensitive) {
                            Some((re, exact_text)) => (Some(re), exact_text),
                            None => (None, false),
                        };
                    variants.push(WildVariant {
                        full_glob_re,
                        dir_glob_re,
                        name_glob: Some(n.to_string()),
                        dir_cs,
                        full_re_exact_text,
                    });
                } else {
                    let full_glob = to_full_path_slash_glob(&p);
                    let full_glob_re = compile_path_glob_regex(
                        &full_glob,
                        if dir_cs { true } else { is_case_sensitive },
                    );
                    variants.push(WildVariant {
                        full_glob_re,
                        dir_glob_re: None,
                        name_glob: None,
                        dir_cs,
                        full_re_exact_text: false,
                    });
                }
            } else {
                let full_glob = to_full_path_slash_glob(&p);
                let (full_glob_re, full_re_exact_text) = if !full_glob.ends_with('/') {
                    if let Some((d, n)) = full_glob.rsplit_once('/') {
                        let dir_pat = if d.is_empty() { "/" } else { d };
                        match compile_split_path_glob_regex(dir_pat, n, dir_cs, is_case_sensitive) {
                            Some((re, exact_text)) => (Some(re), exact_text),
                            None => (None, false),
                        }
                    } else {
                        (
                            compile_path_glob_regex(
                                &full_glob,
                                if dir_cs { true } else { is_case_sensitive },
                            ),
                            false,
                        )
                    }
                } else {
                    (compile_path_glob_regex(&full_glob, dir_cs), false)
                };
                variants.push(WildVariant {
                    full_glob_re,
                    dir_glob_re: None,
                    name_glob: None,
                    dir_cs,
                    full_re_exact_text,
                });
            }
        }

        Some(Self {
            variants,
            slash_spec: None,
            pat: first_pat,
            has_glob,
            has_slash,
            required_lit,
        })
    }

    #[inline]
    fn can_prune_by_dir(&self) -> bool {
        !self.has_slash
            || self.slash_spec.is_some()
            || self.variants.iter().all(|v| v.dir_glob_re.is_some())
    }

    #[inline]
    fn matches_full_path(&self, full_path: &str, name: &str, parent: &str, is_case_sensitive: bool) -> bool {
        if let Some(ref spec) = self.slash_spec {
            return spec.slash_variants.iter().any(|v| {
                v.matches_parent_full(parent)
                    || (v.matches_parent_boundary(parent) && v.matches_name_boundary(name))
            });
        }
        if self.has_slash {
            self.variants.iter().any(|v| {
                v.full_glob_re.as_ref().is_some_and(|re| {
                    regex_glob_matches_text(
                        re,
                        full_path,
                        v.full_re_exact_text || v.dir_cs || is_case_sensitive,
                    )
                })
            })
        } else if self.has_glob {
            glob_matches_text(&self.pat, name, is_case_sensitive)
                || parent_segment_matches_glob(&self.pat, parent, is_case_sensitive).0
        } else {
            text_contains_needle(full_path, &self.pat, self.pat.is_ascii(), is_case_sensitive)
                || text_contains_needle(name, &self.pat, self.pat.is_ascii(), is_case_sensitive)
        }
    }
}

/// 完整路径通配符检索：纯后缀通配符（`*.rs`）走既有快速路径；其余通配符结合目录树 DFS 与并行全路径评估。
#[allow(clippy::too_many_arguments)]
pub(super) fn search_wildcard_full_path<'a>(
    read: &'a CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    sort: SearchSort,
    shard_drift: Option<(&str, &str)>,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0 {
        return Vec::new();
    }
    let rank_ctx = RecordRankContext::full_path();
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
        return super::wildcard::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            sort,
            rank_ctx,
        );
    }

    let has_slash_pat = patterns.iter().any(|p| p.contains('/'));
    let targets_hidden = content_tokens.iter().any(|t| {
        (t.quoted && t.text.starts_with('.'))
            || is_effective_wildcard_dot_target(
                &prepare_wildcard_pattern(&t.text, is_case_sensitive),
                read,
            )
    }) || filter.targets_hidden_scope();

    let wild_terms: Vec<WildTerm> = content_tokens
        .iter()
        .filter_map(|t| WildTerm::from_token(t, is_case_sensitive, explicit_lock, shard_drift))
        .collect();
    if wild_terms.is_empty() || wild_terms.len() > 64 {
        return Vec::new();
    }

    let mut hl_patterns = patterns.clone();
    for t in &content_tokens {
        for (ep, _) in expand_wildcard_token_patterns(t, is_case_sensitive, explicit_lock, shard_drift) {
            if !hl_patterns.contains(&ep) {
                hl_patterns.push(ep);
            }
        }
    }
    let hl_terms = wildcard_highlight_terms(&hl_patterns, is_case_sensitive);

    // 通道 1：无 `/` 通配符先运行既有文件名通配符引擎（内置严格隐藏降权）
    let mut channel1 = if !has_slash_pat {
        super::wildcard::search_index_tokens_with_sort_and_ctx(
            read,
            &content_tokens,
            filter,
            max_results,
            is_case_sensitive,
            sort,
            rank_ctx,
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

    // 广匹配精确早停：单无 `/` 通配符在通道 1 已满且最差项严格高于 PathOnly 理论上限时直接返回
    if sort == SearchSort::Relevance
        && channel1.len() >= max_results
        && !has_slash_pat
        && patterns.len() == 1
    {
        let ch1_worst_f64 = channel1.last().map_or(0.0, |r| r.score);
        let ch2_max_score =
            ranking::score_path_only_record(true, true, 0, false, targets_hidden, true, &rank_ctx)
                .to_f64();
        if ch1_worst_f64 > ch2_max_score {
            return channel1;
        }
    }

    let seen_paths: HashSet<String> = channel1.iter().map(|r| r.entry.path.clone()).collect();
    let store = read.record_store();
    let pcsr = read.parent_csr();
    let mut path_buf = String::with_capacity(256);

    let all_mask: u64 = if wild_terms.len() == 64 {
        u64::MAX
    } else {
        (1u64 << wild_terms.len()) - 1
    };
    let slash_mask: u64 = wild_terms
        .iter()
        .enumerate()
        .filter(|(_, w)| w.has_slash)
        .fold(0, |mask, (i, _)| mask | (1u64 << i));

    let can_prune_by_dir = wild_terms.iter().all(WildTerm::can_prune_by_dir);
    let mut top_rel: TopK<'a, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'a, u64> = TopK::new(max_results);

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
                    if let Some(ref spec) = w.slash_spec {
                        let mut full_matched = false;
                        let mut full_direct = false;
                        let mut boundary_matched = false;
                        for v in &spec.slash_variants {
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
                            direct |= full_direct;
                        }
                        if boundary_matched {
                            boundary_mask |= bit;
                            direct = true;
                        }
                    } else if !w.has_slash {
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
                    } else if w.variants.iter().any(|v| {
                        v.dir_glob_re
                            .as_ref()
                            .is_some_and(|d_re| regex_glob_matches_text(d_re, disp, v.dir_cs))
                    }) {
                        if w.variants.iter().any(|v| v.name_glob.is_none()) {
                            matched_mask |= bit;
                            direct = true;
                        } else {
                            boundary_mask |= bit;
                            direct = true;
                        }
                    }
                }
                (
                    DirTermEval {
                        matched_mask,
                        boundary_mask,
                        is_direct: direct,
                    },
                    false,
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
                let unresolvable = (missing & slash_mask & !ev.boundary_mask) != 0;
                if !unresolvable {
                    partial_dirs.push((pid, ev, depth, is_hidden_parent));
                }
            }
        }

        // 部分/跨斜杠目录
        let partial_total_records: usize = partial_dirs
            .iter()
            .map(|&(pid, ..)| read.parent_ref_count(pid))
            .sum();
        let eval_wild_partial_chunk = |dirs: &[(u32, DirTermEval, usize, bool)],
                                       local_rel: &mut TopK<'a, RankScore>,
                                       local_sort: &mut TopK<'a, u64>,
                                       local_path: &mut String| {
            for &(pid, ev, depth, is_hidden_parent) in dirs {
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
                        let ok = if let Some(ref spec) = w.slash_spec {
                            (ev.boundary_mask & bit) != 0 && {
                                let p_cow = read.record_parent_cow_hot(hot);
                                spec.slash_variants.iter().any(|v| {
                                    v.matches_parent_boundary(p_cow.as_ref())
                                        && v.matches_name_boundary(name)
                                })
                            }
                        } else if w.has_slash {
                            let disp = if w.variants.len() > 1 {
                                Some(read.record_parent_cow_hot(hot))
                            } else {
                                None
                            };
                            w.variants.iter().any(|v| {
                                let dir_ok = match disp.as_deref() {
                                    Some(p) => v.dir_glob_re.as_ref().is_some_and(|re| {
                                        regex_glob_matches_text(re, parent_display(p), v.dir_cs)
                                    }),
                                    None => true,
                                };
                                dir_ok
                                    && v.name_glob
                                        .as_deref()
                                        .is_some_and(|ng| glob_matches_text(ng, name, is_case_sensitive))
                            })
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
                        if let Some(worst) = local_rel.worst() {
                            if score < worst.score || (score == worst.score && name > worst.name()) {
                                continue;
                            }
                        }
                        if !seen_paths.is_empty() {
                            view.path_into(local_path);
                            if seen_paths.contains(local_path.as_str()) {
                                continue;
                            }
                        }
                        local_rel.offer_path(ord, score, view);
                    } else {
                        let key = sort_key_for_store(store, ord, sort);
                        if let Some(worst) = local_sort.worst() {
                            if key < worst.score {
                                continue;
                            }
                        }
                        if !seen_paths.is_empty() {
                            view.path_into(local_path);
                            if seen_paths.contains(local_path.as_str()) {
                                continue;
                            }
                        }
                        local_sort.offer_path(ord, key, view);
                    }
                }
            }
        };

        if partial_total_records > PAR_DIR_RECORDS_THRESHOLD {
            use rayon::prelude::*;
            let chunk_size = (partial_dirs.len() / (rayon::current_num_threads().max(2) * 4)).max(64);
            let parts: Vec<(TopK<'_, RankScore>, TopK<'_, u64>)> =
                super::pool::search_pool().install(|| {
                    partial_dirs
                        .par_chunks(chunk_size)
                        .map(|chunk| {
                            let mut lr = TopK::new(max_results);
                            let mut ls = TopK::new(max_results);
                            let mut lp = String::with_capacity(256);
                            eval_wild_partial_chunk(chunk, &mut lr, &mut ls, &mut lp);
                            (lr, ls)
                        })
                        .collect()
                });
            for (lr, ls) in parts {
                top_rel.merge(lr);
                top_sort.merge(ls);
            }
        } else {
            eval_wild_partial_chunk(&partial_dirs, &mut top_rel, &mut top_sort, &mut path_buf);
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
                    &rank_ctx,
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
                        &rank_ctx,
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
            let (r_parent, r_name) = split_path(raw_path);
            let mut alias_full_buf: Option<String> = None;
            if !wild_terms.iter().all(|w| {
                if w.matches_full_path(raw_path, r_name, r_parent, is_case_sensitive) {
                    return true;
                }
                if view.name != r_name {
                    if !w.has_slash {
                        return w.matches_full_path(raw_path, view.name, r_parent, is_case_sensitive);
                    }
                    let alt = alias_full_buf.get_or_insert_with(|| format!("{r_parent}{}", view.name));
                    return w.matches_full_path(alt, view.name, r_parent, is_case_sensitive);
                }
                false
            }) {
                continue;
            }
            if !seen_paths.is_empty() && seen_paths.contains(raw_path) {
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
                    PATH_BONUS_DIRECT,
                );
                top_rel.offer_path(ord, score, view);
            } else {
                top_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
            }
        }
    } else {
        // 含 `**` 或尾随 `/` 的跨层级通配符：Rayon 分块并发扫描完整路径
        use rayon::prelude::*;
        let total = store.len();
        let chunk_size = 4_096usize;
        let chunk_count = total.div_ceil(chunk_size);
        let rel_floor = (sort == SearchSort::Relevance).then(|| AtomicI64::new(i64::MIN));
        let sort_floor = (sort != SearchSort::Relevance).then(|| AtomicU64::new(0));

        let parts: Vec<(TopK<'_, RankScore>, TopK<'_, u64>)> =
            super::pool::search_pool().install(|| {
                (0..chunk_count)
                    .into_par_iter()
                    .map(|chunk_idx| {
                        let start = chunk_idx * chunk_size;
                        let end = (start + chunk_size).min(total);
                        let mut full_buf = String::with_capacity(256);
                        let mut local_rel: TopK<'_, RankScore> = TopK::new(max_results);
                        let mut local_sort: TopK<'_, u64> = TopK::new(max_results);
                        let mut rel_cache = rel_floor
                            .as_ref()
                            .map_or(i64::MIN, |f| f.load(AtomicOrdering::Relaxed));
                        let mut sort_cache = sort_floor
                            .as_ref()
                            .map_or(0, |f| f.load(AtomicOrdering::Relaxed));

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
                            view.path_into(&mut full_buf);
                            let (r_parent, r_name) = split_path(&full_buf);
                            let mut alias_full_buf: Option<String> = None;
                            if !wild_terms.iter().all(|w| {
                                if w.matches_full_path(&full_buf, r_name, r_parent, is_case_sensitive)
                                {
                                    return true;
                                }
                                if view.name != r_name {
                                    if !w.has_slash {
                                        return w.matches_full_path(
                                            &full_buf,
                                            view.name,
                                            r_parent,
                                            is_case_sensitive,
                                        );
                                    }
                                    let alt = alias_full_buf
                                        .get_or_insert_with(|| format!("{r_parent}{}", view.name));
                                    return w.matches_full_path(
                                        alt,
                                        view.name,
                                        r_parent,
                                        is_case_sensitive,
                                    );
                                }
                                false
                            }) {
                                continue;
                            }
                            if !seen_paths.is_empty() && seen_paths.contains(full_buf.as_str()) {
                                continue;
                            }
                            if sort == SearchSort::Relevance {
                                let (depth, is_hidden_parent) = read.record_parent_meta_hot(hot);
                                let base =
                                    BaseNameScore::for_tier_only(view.name, MatchTier::Substring, 0);
                                let score = ranking::score_record_with_meta(
                                    base,
                                    hot.is_dir,
                                    depth,
                                    is_hidden_parent,
                                    &rank_ctx,
                                    targets_hidden,
                                    PATH_BONUS_ANCESTOR,
                                );
                                if score.0 < rel_cache {
                                    continue;
                                }
                                if let Some(worst) = local_rel.worst() {
                                    if score < worst.score
                                        || (score == worst.score && view.name > worst.name())
                                    {
                                        continue;
                                    }
                                }
                                local_rel.offer_path(ord, score, view);
                                if let (Some(worst), Some(rf)) = (local_rel.worst(), rel_floor.as_ref()) {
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
                                if let (Some(worst), Some(sf)) = (local_sort.worst(), sort_floor.as_ref()) {
                                    if worst.score > sort_cache {
                                        sf.fetch_max(worst.score, AtomicOrdering::Relaxed);
                                    }
                                    sort_cache = sf.load(AtomicOrdering::Relaxed);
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

    let ch2_ordinals = finish_channel2_top_k(sort, top_rel, top_sort);
    let mut channel2 = Vec::with_capacity(ch2_ordinals.len());
    for (ord, score) in ch2_ordinals {
        let Some(view) = read.view(EntryId(ord)) else {
            continue;
        };
        let entry = view.materialize();
        let (parent, _) = split_path(&entry.path);
        let match_positions = find_substring_spans(&entry.name, &hl_terms, is_case_sensitive);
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
    if text.is_ascii() {
        let spans: Vec<(usize, usize)> = re
            .find_iter(text)
            .filter(|m| m.start() < m.end())
            .map(|m| (m.start(), m.end()))
            .collect();
        return merge_highlight_spans(spans, text.len());
    }
    let norm = crate::cjk::normalize_nfc_cow(text);
    let spans: Vec<(usize, usize)> = re
        .find_iter(&norm)
        .filter(|m| m.start() < m.end())
        .filter_map(|m| map_norm_span_to_orig(text, &norm, m.start(), m.end()))
        .collect();
    merge_highlight_spans(spans, text.len())
}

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

/// 完整路径正则检索：无 `/` 与跨边界风险时优先用目录树 DFS 剪枝展开；其余跨边界/锚点正则按块复用线程局部缓冲并行匹配。
pub(super) fn search_regex_full_path(
    read: &CompactIndex,
    pattern: &str,
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    sort: SearchSort,
) -> (Vec<AdvancedSearchResult>, Option<String>) {
    let raw_pat_cow = crate::cjk::normalize_nfc_cow(
        pattern.strip_prefix("regex:").unwrap_or(pattern).trim(),
    );
    let raw_pat = raw_pat_cow.as_ref();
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

    let rank_ctx = RecordRankContext::full_path();
    let skip_channel1 = raw_pat.contains('/') || has_top_level_regex_anchor(raw_pat);
    let mut channel1 = if !skip_channel1 {
        let (ch1, err) = super::regex_search::search_index_with_sort_and_ctx(
            read,
            pattern,
            filter,
            max_results,
            is_case_sensitive,
            sort,
            rank_ctx,
        );
        if err.is_some() {
            return (Vec::new(), err);
        }
        ch1
    } else {
        Vec::new()
    };

    for res in &mut channel1 {
        if res.parent_match_positions.is_empty() {
            let parent = split_path(&res.entry.path).0;
            res.parent_match_positions = regex_spans_in_text(&re, parent_display(parent));
        }
    }

    let seen_paths: HashSet<String> = channel1.iter().map(|r| r.entry.path.clone()).collect();
    let targets_hidden = raw_pat.starts_with(r"\.")
        || raw_pat.contains(r"/\.")
        || filter.targets_hidden_scope();
    let store = read.record_store();
    let can_use_dir_dfs = regex_cannot_match_slash(raw_pat);

    if can_use_dir_dfs {
        if sort == SearchSort::Relevance
            && channel1.len() >= max_results
            && read.pool_counts().3 == 0
        {
            let ch1_worst_f64 = channel1.last().map_or(0.0, |r| r.score);
            let ch2_max_score =
                ranking::score_path_only_record(true, true, 0, false, targets_hidden, true, &rank_ctx)
                    .to_f64();
            if ch1_worst_f64 > ch2_max_score {
                return (channel1, None);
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
                    &rank_ctx,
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
                        &rank_ctx,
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
            &re,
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
        let mut channel2 = Vec::with_capacity(ch2_ordinals.len());
        for (ord, score) in ch2_ordinals {
            let Some(view) = read.view(EntryId(ord)) else {
                continue;
            };
            let entry = view.materialize();
            let parent = split_path(&entry.path).0;
            let match_positions = regex_spans_in_text(&re, &entry.name);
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

    // 含 `/`、字符类、`.` 或锚点的跨边界正则：按父目录桶并行评估（先裁剪起始锚定前缀与 `in:` 作用域），
    // 每个目录只格式化一次父路径，大幅降低全路径重构与正则匹配开销。
    use rayon::prelude::*;
    let anchor_prefix = anchored_start_literal_prefix(raw_pat, is_case_sensitive);
    let anchor_folded: Option<(String, String, bool, bool)> = anchor_prefix.map(|(pref, ci)| {
        let pf = crate::cjk::fold_str(&pref);
        let ascii = pf.is_ascii();
        (pref, pf, ascii, ci)
    });

    let candidate_pids: Vec<u32> = if let Some(scoped) = filter.collect_scope_parent_ids(read) {
        scoped.into_iter().map(|(pid, _)| pid).collect()
    } else if let Some((ref pref, _, _, _)) = anchor_folded {
        if pref.starts_with('/') {
            if let Some(last_slash) = pref.rfind('/').filter(|&idx| idx > 0) {
                let dir_pref_folded = crate::cjk::fold_str(&pref[..=last_slash]);
                let mut pids = Vec::new();
                read.for_each_subtree_parent_folded(&dir_pref_folded, |pid, _| {
                    if filter.allows_parent_id(pid) && read.parent_ref_count(pid) > 0 {
                        pids.push(pid);
                    }
                });
                pids
            } else {
                let (ref raw_p, ref pf, p_ascii, ci) = *anchor_folded.as_ref().unwrap();
                let hits = eval_dirs_parallel(
                    read,
                    |keep: u8| keep != 0,
                    |parent| {
                        let ok = parent_can_match_anchor_prefix(parent, raw_p, pf, p_ascii, ci);
                        let longer = if ci {
                            if parent.is_ascii() && p_ascii {
                                parent.len() >= pf.len()
                            } else {
                                crate::cjk::fold_cow(parent).len() >= pf.len()
                            }
                        } else {
                            crate::cjk::normalize_nfc_cow(parent).len() >= raw_p.len()
                        };
                        if !ok && !parent.is_empty() {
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
        } else {
            let (ref raw_p, ref pf, p_ascii, ci) = *anchor_folded.as_ref().unwrap();
            let hits = eval_dirs_parallel(
                read,
                |keep: u8| keep != 0,
                |parent| {
                    if parent.is_empty() {
                        return (1u8, false);
                    }
                    let ok = parent_can_match_anchor_prefix(parent, raw_p, pf, p_ascii, ci);
                    let longer = if ci {
                        if parent.is_ascii() && p_ascii {
                            parent.len() >= pf.len()
                        } else {
                            crate::cjk::fold_cow(parent).len() >= pf.len()
                        }
                    } else {
                        crate::cjk::normalize_nfc_cow(parent).len() >= raw_p.len()
                    };
                    if !ok {
                        (0u8, true)
                    } else if longer {
                        (1u8, true)
                    } else {
                        (1u8, false)
                    }
                },
            );
            hits.into_iter()
                .filter_map(|(pid, _)| {
                    (filter.allows_parent_id(pid) && read.parent_ref_count(pid) > 0).then_some(pid)
                })
                .collect()
        }
    } else {
        (0..read.parent_slot_len() as u32)
            .filter(|&pid| filter.allows_parent_id(pid) && read.parent_ref_count(pid) > 0)
            .collect()
    };

    let pcsr = read.parent_csr();
    let mut top_rel: TopK<'_, RankScore> = TopK::new(max_results);
    let mut top_sort: TopK<'_, u64> = TopK::new(max_results);
    let rel_floor = (sort == SearchSort::Relevance).then(|| AtomicI64::new(i64::MIN));
    let sort_floor = (sort != SearchSort::Relevance).then(|| AtomicU64::new(0));

    let chunk_size = (candidate_pids.len() / (rayon::current_num_threads().max(2) * 4)).clamp(64, 2_048);
    let parts: Vec<(TopK<'_, RankScore>, TopK<'_, u64>)> = if candidate_pids.is_empty() {
        Vec::new()
    } else {
        super::pool::search_pool().install(|| {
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
                        if let Some((ref pref, ref pf, p_ascii, ci)) = anchor_folded {
                            if !parent_can_match_anchor_prefix(&full_buf, pref, pf, p_ascii, ci) {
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
                            let full_norm = (!full_is_ascii)
                                .then(|| crate::cjk::normalize_nfc_cow(&full_buf));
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
                                        &rank_ctx,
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
                                        &rank_ctx,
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
        })
    };
    for (lr, ls) in parts {
        top_rel.merge(lr);
        top_sort.merge(ls);
    }

    eval_regex_raw_paths(
        read,
        &re,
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
        if entry.path.is_ascii() {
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
                    if ns < ne && ne <= entry.name.len() && name == entry.name {
                        match_positions.push((ns, ne));
                    }
                }
            }
        } else {
            let path_nfc = crate::cjk::normalize_nfc_cow(&entry.path);
            for m in re.find_iter(&path_nfc) {
                if m.start() >= m.end() {
                    continue;
                }
                if let Some((os, oe)) = map_norm_span_to_orig(&entry.path, &path_nfc, m.start(), m.end()) {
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
            }
        }
        if name != entry.name {
            match_positions = regex_spans_in_text(&re, &entry.name);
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
    (merge_channel_results(channel1, ch2, max_results, sort), None)
}

/// 完整路径 OR 析取检索：各子句直接复用已完成隐式扩展名裁决的词元并在 `match_path = true` 下求值。
#[allow(clippy::too_many_arguments)]
pub(super) fn search_disjunction_full_path(
    read: &CompactIndex,
    disjunction: &DisjunctionQuery,
    clause_filters: &[CompiledRecordFilter],
    max_results: usize,
    explicit_lock: bool,
    sort: SearchSort,
    shard_drift: Option<(&str, &str)>,
) -> Vec<AdvancedSearchResult> {
    if disjunction.is_empty() || max_results == 0 {
        return Vec::new();
    }

    let rank_ctx = RecordRankContext::full_path();
    let mut merged: HashMap<String, AdvancedSearchResult> = HashMap::new();
    for (clause, cfilter) in disjunction.clauses.iter().zip(clause_filters) {
        let mut clause_results = if clause.extension.is_some() {
            let single = DisjunctionQuery {
                clauses: vec![clause.clone()],
            };
            super::substring::search_disjunction_with_filters_sort_and_ctx(
                read,
                &single,
                cfilter,
                Some(std::slice::from_ref(cfilter)),
                max_results,
                explicit_lock,
                sort,
                rank_ctx,
            )
        } else if clause.is_wildcard {
            search_wildcard_full_path(
                read,
                &clause.positive_tokens,
                cfilter,
                max_results,
                clause.is_case_sensitive,
                explicit_lock,
                sort,
                shard_drift,
            )
        } else {
            search_substring_full_path(
                read,
                &clause.positive_tokens,
                cfilter,
                max_results,
                clause.is_case_sensitive,
                explicit_lock,
                None,
                sort,
                shard_drift,
            )
        };

        if !clause.scope_candidates.is_empty() && clause.extension.is_none() {
            let scopes = if let Some((cfg, act)) = shard_drift {
                rewrite_scope_candidates_drift_alias(&clause.scope_candidates, cfg, act)
            } else {
                clause.scope_candidates.clone()
            };
            for res in &mut clause_results {
                if res.parent_match_positions.is_empty() {
                    let parent = split_path(&res.entry.path).0;
                    if let Some(span) = super::path_search::find_scope_highlight_range(parent, &scopes) {
                        res.parent_match_positions = vec![span];
                    }
                }
            }
        }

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
