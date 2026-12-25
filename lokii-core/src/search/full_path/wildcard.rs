use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering as AtomicOrdering};

use glob_match::glob_match;
use regex::RegexBuilder;

use super::super::filter::QueryToken;
use super::super::limits::REGEX_SIZE_LIMIT;
use super::super::path_query::{
    build_dir_candidates, collapse_consecutive_slashes, expand_tilde, DriftRewrite,
};
use super::super::ranking::{
    self, is_app_bundle_name, BaseNameScore, MatchTier, RankScore, RecordRankContext,
    PATH_BONUS_ANCESTOR, PATH_BONUS_DIRECT,
};
use super::super::text_match::{
    folded, text_contains_needle,
};
use super::super::top_k::TopK;
use super::super::{
    sort_key_for_store, AdvancedSearchResult, CompiledRecordFilter,
    SearchMode, SearchSort,
};
use crate::compact_index::{split_path, CompactIndex, EntryId};
use super::channel::*;
use super::PAR_DIR_RECORDS_THRESHOLD;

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
    !rest.is_empty() && !super::super::wildcard::has_glob_meta(rest) && rest.starts_with('.')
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
    shard_drift: Option<&DriftRewrite>,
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

    if !super::super::wildcard::has_glob_meta(raw_dir_with_slash) && !explicit_lock {
        let mut dir_cands = build_dir_candidates(raw_dir_with_slash, true);
        if let Some(drift) = shard_drift {
            drift.rewrite_candidates_in_place(&mut dir_cands);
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
        if let Some(drift) = shard_drift {
            prepared = drift.rewrite_exact_case(&prepared);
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
        shard_drift: Option<&DriftRewrite>,
    ) -> Option<Self> {
        let raw_trimmed = token.text.trim();
        if raw_trimmed.is_empty() {
            return None;
        }
        if raw_trimmed.contains('/') && (token.quoted || !super::super::wildcard::has_glob_meta(raw_trimmed)) {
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
        let has_glob = super::super::wildcard::has_glob_meta(&first_pat);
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
pub(in super::super) fn search_wildcard_full_path<'a>(
    read: &'a CompactIndex,
    tokens: &[QueryToken],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    sort: SearchSort,
    shard_drift: Option<&DriftRewrite>,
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
        return super::super::wildcard::search_index_tokens_with_sort_and_ctx(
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
        super::super::wildcard::search_index_tokens_with_sort_and_ctx(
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
        scan_wildcard_pruned_dirs(
            read,
            store,
            pcsr,
            &wild_terms,
            all_mask,
            slash_mask,
            filter,
            max_results,
            is_case_sensitive,
            targets_hidden,
            sort,
            &rank_ctx,
            &seen_paths,
            &mut top_rel,
            &mut top_sort,
            &mut path_buf,
        );
    } else {
        scan_wildcard_cross_level_parallel(
            read,
            store,
            &wild_terms,
            filter,
            max_results,
            is_case_sensitive,
            targets_hidden,
            sort,
            &rank_ctx,
            &seen_paths,
            &mut top_rel,
            &mut top_sort,
        );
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

#[allow(clippy::too_many_arguments)]
fn scan_wildcard_pruned_dirs<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    wild_terms: &[WildTerm],
    all_mask: u64,
    slash_mask: u64,
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
    path_buf: &mut String,
) {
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

    scan_wildcard_partial_dirs(
        read,
        store,
        pcsr,
        &partial_dirs,
        wild_terms,
        all_mask,
        filter,
        max_results,
        is_case_sensitive,
        targets_hidden,
        sort,
        rank_ctx,
        seen_paths,
        top_rel,
        top_sort,
        path_buf,
    );
    scan_wildcard_full_dirs(
        read,
        store,
        pcsr,
        full_dirs,
        filter,
        targets_hidden,
        sort,
        rank_ctx,
        seen_paths,
        top_rel,
        top_sort,
        path_buf,
    );
    scan_wildcard_raw_paths(
        read,
        store,
        pcsr,
        wild_terms,
        filter,
        is_case_sensitive,
        targets_hidden,
        sort,
        rank_ctx,
        seen_paths,
        top_rel,
        top_sort,
    );
}

#[allow(clippy::too_many_arguments)]
fn scan_wildcard_partial_dirs<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    partial_dirs: &[(u32, DirTermEval, usize, bool)],
    wild_terms: &[WildTerm],
    all_mask: u64,
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
    path_buf: &mut String,
) {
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
                        rank_ctx,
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
            super::super::pool::search_pool().install(|| {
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
        eval_wild_partial_chunk(partial_dirs, top_rel, top_sort, path_buf);
    }
}

/// 全命中目录（纯父路径展开，按目录上界单调降序排列以支持严格早停）。
#[allow(clippy::too_many_arguments)]
fn scan_wildcard_full_dirs<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    full_dirs: Vec<(u32, bool, usize, bool)>,
    filter: &CompiledRecordFilter,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
    path_buf: &mut String,
) {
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
                    view.path_into(path_buf);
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
                    view.path_into(path_buf);
                    if seen_paths.contains(path_buf.as_str()) {
                        continue;
                    }
                }
                top_sort.offer_path(ord, key, view);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_wildcard_raw_paths<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    pcsr: &crate::compact_index::ParentCsr,
    wild_terms: &[WildTerm],
    filter: &CompiledRecordFilter,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
) {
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
                rank_ctx,
                targets_hidden,
                PATH_BONUS_DIRECT,
            );
            top_rel.offer_path(ord, score, view);
        } else {
            top_sort.offer_path(ord, sort_key_for_store(store, ord, sort), view);
        }
    }
}

/// 含 `**` 或尾随 `/` 的跨层级通配符：Rayon 分块并发扫描完整路径。
#[allow(clippy::too_many_arguments)]
fn scan_wildcard_cross_level_parallel<'a>(
    read: &'a CompactIndex,
    store: crate::compact_index::RecordStore<'a>,
    wild_terms: &[WildTerm],
    filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    targets_hidden: bool,
    sort: SearchSort,
    rank_ctx: &RecordRankContext,
    seen_paths: &HashSet<String>,
    top_rel: &mut TopK<'a, RankScore>,
    top_sort: &mut TopK<'a, u64>,
) {
    use rayon::prelude::*;
    let total = store.len();
    let chunk_size = 4_096usize;
    let chunk_count = total.div_ceil(chunk_size);
    let rel_floor = (sort == SearchSort::Relevance).then(|| AtomicI64::new(i64::MIN));
    let sort_floor = (sort != SearchSort::Relevance).then(|| AtomicU64::new(0));

    let parts: Vec<(TopK<'_, RankScore>, TopK<'_, u64>)> =
        super::super::pool::search_pool().install(|| {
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
                            if w.matches_full_path(&full_buf, r_name, r_parent, is_case_sensitive) {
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
                                rank_ctx,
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
}
