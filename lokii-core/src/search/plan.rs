use super::*;

/// 检索结果服务端全量排序策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchSort {
    #[default]
    Relevance,
    SizeDesc,
    SizeAsc,
    ModifiedDesc,
    ModifiedAsc,
    CreatedDesc,
    CreatedAsc,
}

#[inline]
pub(crate) fn sort_key_for_store(
    store: crate::compact_index::RecordStore<'_>,
    ordinal: usize,
    sort: SearchSort,
) -> u64 {
    match sort {
        SearchSort::SizeDesc => store.size(ordinal),
        SearchSort::SizeAsc => u64::MAX - store.size(ordinal),
        SearchSort::ModifiedDesc => store.modified(ordinal),
        SearchSort::ModifiedAsc => u64::MAX - store.modified(ordinal),
        SearchSort::CreatedDesc => store.created_at(ordinal),
        SearchSort::CreatedAsc => u64::MAX - store.created_at(ordinal),
        SearchSort::Relevance => 0,
    }
}

#[inline]
pub(crate) fn sort_key_for_entry(entry: &FileEntry, sort: SearchSort) -> u64 {
    match sort {
        SearchSort::SizeDesc => entry.size,
        SearchSort::SizeAsc => u64::MAX - entry.size,
        SearchSort::ModifiedDesc => entry.modified,
        SearchSort::ModifiedAsc => u64::MAX - entry.modified,
        SearchSort::CreatedDesc => entry.created_at,
        SearchSort::CreatedAsc => u64::MAX - entry.created_at,
        SearchSort::Relevance => 0,
    }
}

pub(crate) fn cmp_advanced_by_sort(
    a: &AdvancedSearchResult,
    b: &AdvancedSearchResult,
    sort: SearchSort,
) -> std::cmp::Ordering {
    if sort == SearchSort::Relevance {
        return b
            .score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.entry.name.cmp(&b.entry.name))
            .then_with(|| a.entry.path.cmp(&b.entry.path));
    }
    let ka = sort_key_for_entry(&a.entry, sort);
    let kb = sort_key_for_entry(&b.entry, sort);
    kb.cmp(&ka)
        .then_with(|| a.entry.name.cmp(&b.entry.name))
        .then_with(|| a.entry.path.cmp(&b.entry.path))
}

pub(crate) fn cmp_multi_by_sort(
    a: &MultiSearchResult,
    b: &MultiSearchResult,
    sort: SearchSort,
) -> std::cmp::Ordering {
    if sort == SearchSort::Relevance {
        return cmp_score_desc(a, b);
    }
    let ka = sort_key_for_entry(&a.result.entry, sort);
    let kb = sort_key_for_entry(&b.result.entry, sort);
    kb.cmp(&ka)
}

pub(crate) fn resolve_effective_sort(
    requested: SearchSort,
    has_content_terms: bool,
    is_star_wildcard: bool,
    filter: &QueryFilter,
) -> SearchSort {
    if requested != SearchSort::Relevance {
        return requested;
    }
    if is_star_wildcard {
        return SearchSort::ModifiedDesc;
    }
    if !has_content_terms {
        if !filter.size_filter.is_unconstrained() {
            return SearchSort::SizeDesc;
        }
        if !filter.modified_filter.is_unconstrained() {
            return SearchSort::ModifiedDesc;
        }
    }
    SearchSort::Relevance
}

/// Search mode per D-01, D-02, D-04.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Auto,
    Substring,
    Wildcard,
    Regex,
    Fuzzy,
}

/// 大小写匹配策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CaseSensitivity {
    /// 自动启发式判定：仅当目标词元包含有效大写字符时启用敏感匹配
    #[default]
    Auto,
    /// 强制区分大小写
    Sensitive,
    /// 强制忽略大小写
    Insensitive,
}

/// 在剥离否定词与未加引号的 `in:<scope>` 词元后，提取行内正则语法糖 `/pattern/[i]`。
/// 使 `in:src /^test_.*\.rs/`、`in:"/My Docs" /(foo|bar)/i` 等正交组合都能被稳定识别为正则模式。
pub(super) fn extract_regex_sugar_from_tokens(tokens: &[QueryToken]) -> Option<RegexSugar> {
    let mut non_scope = Vec::new();
    for token in tokens {
        if token.negated || token.text.is_empty() {
            continue;
        }
        if !token.quoted && token.text.starts_with("in:") {
            continue;
        }
        if token.quoted || token.had_escaped_meta || token.was_sanitized_pasted_path {
            return None;
        }
        non_scope.push(token.text.as_str());
    }
    if non_scope.is_empty() {
        return None;
    }
    if non_scope.len() == 1 {
        parse_regex_sugar(non_scope[0])
    } else {
        parse_regex_sugar(&non_scope.join(" "))
    }
}

/// 基于结构化正向词元提取参与 Smart Case 判定的有效文件名词元。
///
/// 跳过否定排除词（`!Test` / `!"Test"`）、`in:` 作用域与父路径前缀，
/// 对被成对双引号保护的正向词元（如 `"Test"` / `"type:PDF"`）保留原始内容参与大写判定。
pub(crate) fn extract_content_terms_from_tokens(
    tokens: &[QueryToken],
    search_mode: SearchMode,
) -> Vec<String> {
    if search_mode == SearchMode::Regex {
        let mut raw_terms = Vec::new();
        for token in tokens {
            if token.negated || token.text.is_empty() {
                continue;
            }
            if !token.quoted && token.text.starts_with("in:") {
                continue;
            }
            let raw = if raw_terms.is_empty() {
                token.text.strip_prefix("regex:").unwrap_or(&token.text)
            } else {
                token.text.as_str()
            };
            if !raw.is_empty() {
                raw_terms.push(raw.to_string());
            }
        }
        if raw_terms.len() == 1 {
            if let Some(sugar) = parse_regex_sugar(&raw_terms[0]) {
                raw_terms[0] = sugar.pattern;
            }
        }
        return raw_terms;
    }

    let mut terms = Vec::new();
    for token in tokens {
        if token.negated {
            continue;
        }
        let word = token.text.as_str();
        if word.is_empty() {
            continue;
        }
        if token.quoted {
            terms.push(word.to_string());
            continue;
        }
        if word.starts_with("in:") {
            continue;
        }
        if word.contains('/') {
            if word.ends_with('/') {
                continue;
            }
            if let Some((_, name_part)) = word.rsplit_once('/') {
                if !name_part.is_empty() {
                    terms.push(name_part.to_string());
                }
            }
            continue;
        }
        if word.starts_with('.') && !is_dotfile_query(word) {
            continue;
        }
        terms.push(word.to_string());
    }
    terms
}

/// 提取参与 Smart Case 判定的有效文件名词元。
///
/// 先解析引号与 `!exclude` 排除语法，过滤否定词、`type:`/`ext:`/`size:`/`in:` 修饰词与路径前缀，
/// 避免排除词或路径大写误触发文件名大小写敏感匹配。
pub fn extract_content_terms_for_smart_case(
    query: &str,
    search_mode: SearchMode,
) -> Vec<String> {
    let parsed = parse_query_structured(query);
    extract_content_terms_from_tokens(&parsed.positive_tokens, search_mode)
}

/// 检测词元是否包含有效大写字符。正则模式下跳过 `\D`、`\S` 等反斜杠转义元字符。
pub fn has_effective_uppercase(term: &str, is_regex: bool) -> bool {
    if !is_regex {
        return term.chars().any(|c| c.is_uppercase());
    }
    let mut chars = term.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            chars.next();
            continue;
        }
        if c.is_uppercase() {
            return true;
        }
    }
    false
}

/// 基于结构化正向词元解析指定配置下的最终大小写敏感判定结果。
pub(crate) fn resolve_case_sensitive_tokens(
    tokens: &[QueryToken],
    setting: CaseSensitivity,
    search_mode: SearchMode,
) -> bool {
    match setting {
        CaseSensitivity::Sensitive => true,
        CaseSensitivity::Insensitive => false,
        CaseSensitivity::Auto => {
            let terms = extract_content_terms_from_tokens(tokens, search_mode);
            let is_regex = search_mode == SearchMode::Regex;
            terms
                .into_iter()
                .any(|term| has_effective_uppercase(&term, is_regex))
        }
    }
}

/// 解析查询语句在指定配置下的最终大小写敏感判定结果。
pub fn resolve_case_sensitive(
    clean_query: &str,
    setting: CaseSensitivity,
    search_mode: SearchMode,
) -> bool {
    match setting {
        CaseSensitivity::Sensitive => true,
        CaseSensitivity::Insensitive => false,
        CaseSensitivity::Auto => {
            let terms = extract_content_terms_for_smart_case(clean_query, search_mode);
            let is_regex = search_mode == SearchMode::Regex;
            terms
                .into_iter()
                .any(|term| has_effective_uppercase(&term, is_regex))
        }
    }
}

/// 未被否定、引号或粘贴路径清洗保护的 `regex:` 前缀词元：整句按正则派发。
pub(super) fn is_regex_prefix_token(token: &QueryToken) -> bool {
    !token.negated
        && !token.quoted
        && !token.was_sanitized_pasted_path
        && token.text.starts_with("regex:")
}

pub(super) fn has_regex_prefix(tokens: &[QueryToken]) -> bool {
    tokens.iter().any(is_regex_prefix_token)
}

/// 顶层正则：显式锁定 Regex、`regex:` 前缀或整句行内语法糖（`/pattern/flags`）。
/// 顶层正则优先于 `|` 并集切分，因为正则自身的 `|` 是交替而非子句分隔。
pub(super) fn is_top_level_regex(tokens: &[QueryToken], mode: SearchMode) -> bool {
    mode == SearchMode::Regex
        || has_regex_prefix(tokens)
        || extract_regex_sugar_from_tokens(tokens).is_some()
}

/// 并集检索仅在自动模式、非顶层正则且存在未转义 `|` 时启用。
pub(super) fn routes_to_disjunction(query: &str, tokens: &[QueryToken], mode: SearchMode) -> bool {
    mode == SearchMode::Auto && !is_top_level_regex(tokens, mode) && has_unescaped_pipe(query)
}

/// 单子句路径的权威生效模式：显式锁定直接生效；自动模式下语法糖或 `regex:` 前缀派发正则，
/// 否则按词元形态识别（单个词元的语法糖、通配符等）。
pub(super) fn resolve_effective_mode(tokens: &[QueryToken], mode: SearchMode) -> SearchMode {
    match mode {
        SearchMode::Auto if is_top_level_regex(tokens, mode) => SearchMode::Regex,
        SearchMode::Auto => detect_mode_from_tokens(tokens),
        other => other,
    }
}

/// 供前端工具栏实时预览的查询语义标志，与检索分发路径共用词法与模式裁决逻辑。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryPreview {
    pub has_effective_uppercase: bool,
    pub has_regex_sugar: bool,
    pub has_path_syntax: bool,
}

/// 基于核心词法与正则语法糖解析器预判查询的 Smart Case 与行内正则激活状态。
///
/// 预览与派发走同一组路由判定（顶层正则 → 并集切分 → 单子句生效模式），
/// 因此工具栏胶囊在发起检索前给出的提示与检索返回的实际生效模式一致。
pub fn preview_query_flags(query: &str, mode: SearchMode) -> QueryPreview {
    let parsed = parse_query_structured(query);
    let tokens = &parsed.positive_tokens;
    let regex_sugar = extract_regex_sugar_from_tokens(tokens);
    let auto_routes_regex = !routes_to_disjunction(query, tokens, SearchMode::Auto)
        && resolve_effective_mode(tokens, SearchMode::Auto) == SearchMode::Regex;
    let has_regex_sugar = auto_routes_regex;
    let is_regex = mode == SearchMode::Regex || has_regex_sugar;

    let has_effective_uppercase = if mode == SearchMode::Auto {
        if let Some(sugar) = regex_sugar {
            if sugar.case_insensitive {
                false
            } else {
                has_effective_uppercase(&sugar.pattern, true)
            }
        } else if auto_routes_regex {
            resolve_case_sensitive_tokens(tokens, CaseSensitivity::Auto, SearchMode::Regex)
        } else if routes_to_disjunction(query, tokens, SearchMode::Auto) {
            split_query_pipes(query).into_iter().any(|raw| {
                let clause = parse_query_structured(&raw);
                resolve_case_sensitive_tokens(
                    &clause.positive_tokens,
                    CaseSensitivity::Auto,
                    SearchMode::Auto,
                )
            })
        } else {
            resolve_case_sensitive_tokens(
                &parsed.positive_tokens,
                CaseSensitivity::Auto,
                SearchMode::Auto,
            )
        }
    } else {
        resolve_case_sensitive_tokens(
            &parsed.positive_tokens,
            CaseSensitivity::Auto,
            if is_regex { SearchMode::Regex } else { mode },
        )
    };

    let has_path_syntax = !is_regex
        && (if routes_to_disjunction(query, tokens, SearchMode::Auto) {
            split_query_pipes(query).into_iter().any(|raw| {
                let clause = parse_query_structured(&raw);
                path_query::PathQuery::is_path_query_tokens(&clause.positive_tokens)
            })
        } else {
            path_query::PathQuery::is_path_query_tokens(tokens)
        });

    QueryPreview {
        has_effective_uppercase,
        has_regex_sugar,
        has_path_syntax,
    }
}

/// Result from advanced search. Per D-06.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvancedSearchResult {
    pub entry: FileEntry,
    pub score: f64,
    pub match_positions: Vec<(usize, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_match_positions: Vec<(usize, usize)>,
    pub search_mode: SearchMode,
}

/// 基于结构化正向词元判断自动检索模式；被引号保护的词元不触发正则、通配符或管道语法。
pub(crate) fn detect_mode_from_tokens(tokens: &[QueryToken]) -> SearchMode {
    if tokens.is_empty() {
        return SearchMode::Auto;
    }

    if extract_regex_sugar_from_tokens(tokens).is_some() {
        return SearchMode::Regex;
    }

    if tokens.iter().any(|t| {
        is_regex_prefix_token(t)
            || (!t.negated
                && !t.quoted
                && !t.was_sanitized_pasted_path
                && parse_regex_sugar(&t.text).is_some())
    }) {
        return SearchMode::Regex;
    }

    if tokens
        .iter()
        .any(|t| !t.negated && !t.quoted && !t.had_escaped_meta && t.text.contains('|'))
    {
        return SearchMode::Auto;
    }

    if tokens
        .iter()
        .any(|t| !t.negated && !t.quoted && (t.text.contains('*') || t.text.contains('?')))
    {
        return SearchMode::Wildcard;
    }

    SearchMode::Auto
}

/// 参与多源检索的分片描述符。
#[derive(Clone, Copy)]
pub struct SearchShard<'a> {
    pub index: &'a CompactIndex,
    pub configured_path: Option<&'a str>,
    pub active_path: Option<&'a str>,
    pub volume_name: Option<&'a str>,
    pub is_offline: bool,
}

/// 携带来源分片元信息的高级检索结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiSearchResult {
    pub result: AdvancedSearchResult,
    pub volume_name: Option<String>,
    pub is_offline: bool,
}

/// Detect search mode from query string.
/// - Starts with `regex:` or matches regex sugar `/<pattern>/` (unquoted) -> Regex
/// - Contains unescaped `|` -> Auto (or disjunction)
/// - Contains unquoted `*` or `?` -> Wildcard
/// - Otherwise -> Auto
pub fn detect_mode(query: &str) -> SearchMode {
    let parsed = parse_query_structured(query);
    detect_mode_from_tokens(&parsed.positive_tokens)
}

