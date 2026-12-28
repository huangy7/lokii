use super::multi::cmp_score_desc;
use super::super::*;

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
pub(crate) fn routes_to_disjunction(query: &str, tokens: &[QueryToken], mode: SearchMode) -> bool {
    mode == SearchMode::Auto && !is_top_level_regex(tokens, mode) && has_unescaped_pipe(query)
}

/// 单子句模式裁决与 Smart Case 联合判定，供并集子句构建与预览共用。
pub(crate) fn resolve_clause_mode_and_case(
    content_tokens: &[QueryToken],
    case_setting: CaseSensitivity,
) -> (SearchMode, bool) {
    let mode = detect_mode_from_tokens(content_tokens);
    let case_sensitive = resolve_case_sensitive_tokens(content_tokens, case_setting, mode);
    (mode, case_sensitive)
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

/// 单子句模式裁决与三级大小写仲裁结果，供 `preview_query_flags` 与 `QueryPlan` 共用。
pub(super) struct SingleClauseSemantics {
    pub(super) effective_mode: SearchMode,
    pub(super) regex_pattern: Option<String>,
    pub(super) is_case_sensitive: bool,
}

pub(super) fn resolve_single_clause_semantics(
    tokens: &[QueryToken],
    mode: SearchMode,
    case_sensitivity: CaseSensitivity,
) -> SingleClauseSemantics {
    let regex_sugar = if mode == SearchMode::Auto {
        extract_regex_sugar_from_tokens(tokens)
    } else {
        None
    };
    let effective_mode = resolve_effective_mode(tokens, mode);
    let (regex_pattern, is_case_sensitive) = if effective_mode == SearchMode::Regex {
        if let Some(sugar) = regex_sugar {
            let case_sens = if sugar.case_insensitive {
                false
            } else {
                resolve_case_sensitive(&sugar.pattern, case_sensitivity, SearchMode::Regex)
            };
            (Some(sugar.pattern), case_sens)
        } else {
            let raw = extract_content_terms_from_tokens(tokens, SearchMode::Regex).join(" ");
            let case_sens =
                resolve_case_sensitive_tokens(tokens, case_sensitivity, SearchMode::Regex);
            (Some(raw), case_sens)
        }
    } else {
        let case_sens = resolve_case_sensitive_tokens(tokens, case_sensitivity, effective_mode);
        (None, case_sens)
    };
    SingleClauseSemantics {
        effective_mode,
        regex_pattern,
        is_case_sensitive,
    }
}

/// 不依赖具体分片索引的完整查询计划：每次检索请求仅构造一次，复用至预览与所有分片执行。
pub(crate) struct QueryPlan {
    pub(crate) parsed: ParsedQuery,
    pub(crate) disjunction: Option<DisjunctionQuery>,
    pub(crate) single_extension_exists: Option<bool>,
    pub(crate) case_sensitivity: CaseSensitivity,
    pub(crate) explicit_lock: bool,
    pub(crate) effective_mode: SearchMode,
    pub(crate) is_case_sensitive: bool,
    pub(crate) effective_sort: SearchSort,
    pub(crate) base_filter: QueryFilter,
    pub(crate) effective_filter: QueryFilter,
    pub(crate) full_path_active: bool,
    pub(crate) raw_scope_candidates: Vec<path_query::PathCandidate>,
    pub(crate) root_scope_candidates: Vec<path_query::PathCandidate>,
    pub(crate) base_path_query: Option<path_query::PathQuery>,
    pub(crate) compiled_regex: Option<Result<Option<super::super::regex::UserRegex>, String>>,
    pub(crate) fuzzy_tokens: Option<Vec<QueryToken>>,
}

impl QueryPlan {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        query: &str,
        mode: SearchMode,
        filter: &QueryFilter,
        case_sensitivity: CaseSensitivity,
        requested_sort: SearchSort,
        match_path: bool,
        across_shards: bool,
        has_extension: impl Fn(&str) -> bool,
    ) -> Self {
        let mut parsed = parse_query_structured(query);
        let explicit_lock = case_sensitivity == CaseSensitivity::Sensitive;
        let disjunction = if routes_to_disjunction(query, &parsed.positive_tokens, mode) {
            let global_case = match case_sensitivity {
                CaseSensitivity::Auto => None,
                CaseSensitivity::Sensitive => Some(true),
                CaseSensitivity::Insensitive => Some(false),
            };
            let clauses = split_query_pipes(query)
                .into_iter()
                .map(|raw| {
                    let mut clause = parse_query_structured(&raw);
                    super::super::dispatch::resolve_inferred_exts(&mut clause, &has_extension);
                    DisjunctionQuery::build_clause_with_extension_check(
                        raw,
                        clause,
                        global_case,
                        &has_extension,
                    )
                })
                .collect();
            Some(DisjunctionQuery { clauses })
        } else {
            super::super::dispatch::resolve_inferred_exts(&mut parsed, &has_extension);
            None
        };
        let single_extension_exists = if across_shards && disjunction.is_none() {
            substring::single_inferred_extension(&parsed.positive_tokens)
                .map(|ext| has_extension(&ext))
        } else {
            None
        };

        let base_filter = filter.clone();
        let root_scope_candidates = base_filter
            .scope_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| path_query::build_dir_candidates(raw, true))
            .unwrap_or_default();
        if let Some(ref dis) = disjunction {
            let is_case_sensitive = if dis.is_empty() {
                false
            } else {
                match case_sensitivity {
                    CaseSensitivity::Sensitive => true,
                    CaseSensitivity::Insensitive => false,
                    CaseSensitivity::Auto => dis.clauses.iter().any(|c| c.is_case_sensitive),
                }
            };
            let effective_sort = if requested_sort != SearchSort::Relevance {
                requested_sort
            } else {
                SearchSort::Relevance
            };
            return Self {
                parsed,
                disjunction,
                single_extension_exists,
                case_sensitivity,
                explicit_lock,
                effective_mode: SearchMode::Auto,
                is_case_sensitive,
                effective_sort,
                effective_filter: base_filter.clone(),
                base_filter,
                full_path_active: match_path,
                raw_scope_candidates: Vec::new(),
                root_scope_candidates,
                base_path_query: None,
                compiled_regex: None,
                fuzzy_tokens: None,
            };
        }

        let effective_filter = parsed.filter.merged_with(&base_filter);
        let is_star_wildcard = parsed.clean_query.trim() == "*"
            && (mode == SearchMode::Wildcard
                || (mode == SearchMode::Auto
                    && detect_mode_from_tokens(&parsed.positive_tokens) == SearchMode::Wildcard));
        let has_content_terms = super::super::dispatch::has_content_terms_for_sort(&parsed, mode);
        let effective_sort = resolve_effective_sort(
            requested_sort,
            has_content_terms,
            is_star_wildcard,
            &effective_filter,
        );

        let semantics =
            resolve_single_clause_semantics(&parsed.positive_tokens, mode, case_sensitivity);
        let effective_mode = semantics.effective_mode;
        let is_case_sensitive = semantics.is_case_sensitive;

        let has_unquoted_slash = parsed.positive_tokens.iter().any(|t| {
            !t.negated && !t.quoted && !t.text.starts_with("in:") && t.text.contains('/')
        });
        let full_path_active = match_path && effective_mode != SearchMode::Fuzzy;
        let raw_scope_candidates = if full_path_active
            || effective_mode == SearchMode::Regex
            || (effective_mode == SearchMode::Fuzzy && !has_unquoted_slash)
        {
            path_query::build_scope_candidates_from_tokens(&parsed.positive_tokens)
        } else {
            Vec::new()
        };
        let bypass_path_query = full_path_active
            || effective_mode == SearchMode::Regex
            || (effective_mode == SearchMode::Fuzzy
                && !has_unquoted_slash
                && !raw_scope_candidates.is_empty());
        let base_path_query = if bypass_path_query {
            None
        } else {
            path_query::PathQuery::parse_from_tokens(&parsed.positive_tokens, is_case_sensitive)
        };
        let compiled_regex = if effective_mode == SearchMode::Regex {
            let pattern = semantics
                .regex_pattern
                .as_deref()
                .unwrap_or(&parsed.clean_query);
            Some(super::super::regex::compile_user_regex(pattern, is_case_sensitive).map_err(|e| e.to_string()))
        } else {
            None
        };
        let fuzzy_tokens = if effective_mode == SearchMode::Fuzzy && !raw_scope_candidates.is_empty()
        {
            Some(
                parsed
                    .positive_tokens
                    .iter()
                    .filter(|t| t.quoted || !t.text.starts_with("in:"))
                    .cloned()
                    .collect(),
            )
        } else {
            None
        };

        Self {
            parsed,
            disjunction,
            single_extension_exists,
            case_sensitivity,
            explicit_lock,
            effective_mode,
            is_case_sensitive,
            effective_sort,
            base_filter,
            effective_filter,
            full_path_active,
            raw_scope_candidates,
            root_scope_candidates,
            base_path_query,
            compiled_regex,
            fuzzy_tokens,
        }
    }

    pub(crate) fn fuzzy_tokens(&self) -> &[QueryToken] {
        self.fuzzy_tokens
            .as_deref()
            .unwrap_or(&self.parsed.positive_tokens)
    }
}

/// 基于核心词法与正则语法糖解析器预判查询的 Smart Case 与行内正则激活状态。
///
/// 预览与派发走同一组路由判定（顶层正则 → 并集切分 → 单子句生效模式），
/// 因此工具栏胶囊在发起检索前给出的提示与检索返回的实际生效模式一致。
pub fn preview_query_flags(query: &str, mode: SearchMode) -> QueryPreview {
    let parsed = parse_query_structured(query);
    let tokens = &parsed.positive_tokens;
    let is_disjunction = routes_to_disjunction(query, tokens, SearchMode::Auto);
    let auto_semantics =
        resolve_single_clause_semantics(tokens, SearchMode::Auto, CaseSensitivity::Auto);
    let has_regex_sugar = !is_disjunction && auto_semantics.effective_mode == SearchMode::Regex;
    let is_regex = mode == SearchMode::Regex || has_regex_sugar;

    let has_effective_uppercase = if mode == SearchMode::Auto {
        if !is_disjunction {
            auto_semantics.is_case_sensitive
        } else {
            split_query_pipes(query).into_iter().any(|raw| {
                let clause = parse_query_structured(&raw);
                let content_tokens: Vec<_> = clause
                    .positive_tokens
                    .into_iter()
                    .filter(|t| t.quoted || !t.text.starts_with("in:"))
                    .collect();
                resolve_clause_mode_and_case(&content_tokens, CaseSensitivity::Auto).1
            })
        }
    } else {
        resolve_single_clause_semantics(
            tokens,
            if is_regex { SearchMode::Regex } else { mode },
            CaseSensitivity::Auto,
        )
        .is_case_sensitive
    };

    let has_path_syntax = !is_regex
        && (if routes_to_disjunction(query, tokens, mode) {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub display_match_positions: Vec<(usize, usize)>,
}

impl AdvancedSearchResult {
    /// 构建仅基于磁盘路径与文件名命中的检索结果，可选展示元数据默认留空。
    pub(crate) fn from_disk_hit(
        entry: FileEntry,
        score: f64,
        match_positions: Vec<(usize, usize)>,
        parent_match_positions: Vec<(usize, usize)>,
        search_mode: SearchMode,
    ) -> Self {
        Self {
            entry,
            score,
            match_positions,
            parent_match_positions,
            search_mode,
            display_name: None,
            display_match_positions: Vec::new(),
        }
    }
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

impl SearchShard<'_> {
    #[inline]
    pub(crate) fn supports_localized_aliases(&self) -> bool {
        self.volume_name.is_none() && !self.is_offline
    }
}

/// 单分片执行上下文：收敛挂载漂移改写、本地化别名能力判定与记录过滤器编译。
pub(crate) struct ShardContext<'a> {
    index: &'a CompactIndex,
    drift: Option<path_query::DriftRewrite>,
    localized_aliases: bool,
}

impl<'a> ShardContext<'a> {
    pub(crate) fn from_search_shard(
        index: &'a CompactIndex,
        shard: Option<&SearchShard<'_>>,
    ) -> Self {
        match shard {
            Some(s) => Self::from_parts(
                index,
                s.configured_path,
                s.active_path,
                s.supports_localized_aliases(),
            ),
            None => Self {
                index,
                drift: None,
                localized_aliases: true,
            },
        }
    }

    pub(crate) fn from_parts(
        index: &'a CompactIndex,
        configured_path: Option<&str>,
        active_path: Option<&str>,
        localized_aliases: bool,
    ) -> Self {
        let drift = configured_path
            .zip(active_path)
            .and_then(|(configured, active)| path_query::DriftRewrite::new(configured, active));
        Self {
            index,
            drift,
            localized_aliases,
        }
    }

    #[inline]
    pub(crate) fn index(&self) -> &'a CompactIndex {
        self.index
    }

    #[inline]
    pub(crate) fn drift(&self) -> Option<&path_query::DriftRewrite> {
        self.drift.as_ref()
    }

    #[inline]
    pub(crate) fn supports_localized_aliases(&self) -> bool {
        self.localized_aliases
    }

    pub(crate) fn scope_candidates(
        &self,
        raw: &[path_query::PathCandidate],
    ) -> Vec<path_query::PathCandidate> {
        match self.drift.as_ref() {
            Some(drift) => drift.rewrite_candidates(raw),
            None => raw.to_vec(),
        }
    }

    pub(crate) fn scope_groups(
        &self,
        inline: &[path_query::PathCandidate],
        root: &[path_query::PathCandidate],
    ) -> Vec<Vec<path_query::PathCandidate>> {
        path_query::build_shard_scope_groups(inline, root, self.drift.as_ref())
    }

    pub(crate) fn compile_filter_with_groups(
        &self,
        filter: &QueryFilter,
        case_sensitive: bool,
        scope_groups: &[Vec<path_query::PathCandidate>],
    ) -> CompiledRecordFilter {
        CompiledRecordFilter::compile_with_options(
            self.index,
            filter,
            case_sensitive,
            scope_groups,
            self.localized_aliases,
        )
    }

    pub(crate) fn compile_filter(
        &self,
        filter: &QueryFilter,
        case_sensitive: bool,
        inline_scopes: &[path_query::PathCandidate],
        root_scopes: &[path_query::PathCandidate],
    ) -> CompiledRecordFilter {
        let groups = self.scope_groups(inline_scopes, root_scopes);
        self.compile_filter_with_groups(filter, case_sensitive, &groups)
    }

    /// 使用已完成漂移改写的行内作用域候选编译过滤掩码，同时继续对根作用域应用 `self.drift` 与 `localized_aliases`。
    pub(crate) fn compile_filter_with_drifted_scope(
        &self,
        filter: &QueryFilter,
        case_sensitive: bool,
        drifted_inline_scope: &[path_query::PathCandidate],
        raw_root_scope: &[path_query::PathCandidate],
    ) -> CompiledRecordFilter {
        let mut groups = Vec::new();
        if !drifted_inline_scope.is_empty() {
            groups.push(drifted_inline_scope.to_vec());
        }
        groups.extend(self.scope_groups(&[], raw_root_scope));
        self.compile_filter_with_groups(filter, case_sensitive, &groups)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn build_plan(query: &str, mode: SearchMode, cs: CaseSensitivity, match_path: bool) -> QueryPlan {
        QueryPlan::build(
            query,
            mode,
            &QueryFilter::default(),
            cs,
            SearchSort::Relevance,
            match_path,
            false,
            |_| false,
        )
    }

    #[test]
    fn query_plan_matches_preview_flags_and_arbitrates_regex_sugar() {
        let sugar_i = build_plan("/Test_\\d+/i", SearchMode::Auto, CaseSensitivity::Auto, false);
        let preview_i = preview_query_flags("/Test_\\d+/i", SearchMode::Auto);
        assert_eq!(sugar_i.effective_mode, SearchMode::Regex);
        assert!(!sugar_i.is_case_sensitive);
        assert!(preview_i.has_regex_sugar);
        assert!(!preview_i.has_effective_uppercase);

        let sugar_cs = build_plan("/Test_\\d+/", SearchMode::Auto, CaseSensitivity::Auto, false);
        let preview_cs = preview_query_flags("/Test_\\d+/", SearchMode::Auto);
        assert_eq!(sugar_cs.effective_mode, SearchMode::Regex);
        assert!(sugar_cs.is_case_sensitive);
        assert!(preview_cs.has_regex_sugar);
        assert!(preview_cs.has_effective_uppercase);
    }

    #[test]
    fn query_plan_aggregates_disjunction_smart_case_and_preserves_invalid_regex() {
        let dis = build_plan("alpha | Beta", SearchMode::Auto, CaseSensitivity::Auto, false);
        assert!(dis.disjunction.is_some());
        assert_eq!(dis.effective_mode, SearchMode::Auto);
        assert!(dis.is_case_sensitive);
        assert!(preview_query_flags("alpha | Beta", SearchMode::Auto).has_effective_uppercase);

        let bad_re = build_plan("regex:[unclosed", SearchMode::Auto, CaseSensitivity::Auto, true);
        assert_eq!(bad_re.effective_mode, SearchMode::Regex);
        assert!(matches!(bad_re.compiled_regex, Some(Err(_))));
    }

    #[test]
    fn fuzzy_pure_scope_query_keeps_empty_fuzzy_tokens_and_lists_scope() {
        let plan = build_plan("in:Downloads", SearchMode::Fuzzy, CaseSensitivity::Auto, false);
        assert_eq!(plan.effective_mode, SearchMode::Fuzzy);
        assert!(!plan.raw_scope_candidates.is_empty());
        assert!(plan.fuzzy_tokens().is_empty());

        let store = crate::indexer::IndexStore::new();
        store.replace(vec![
            crate::indexer::FileEntry {
                name: "report.pdf".to_string(),
                path: "/Users/test/Downloads/report.pdf".to_string(),
                is_dir: false,
                size: 1024,
                modified: 1_700_000_000,
                created_at: 0,
                extension: "pdf".to_string(),
            },
            crate::indexer::FileEntry {
                name: "notes.txt".to_string(),
                path: "/Users/test/Documents/notes.txt".to_string(),
                is_dir: false,
                size: 128,
                modified: 1_700_000_000,
                created_at: 0,
                extension: "txt".to_string(),
            },
        ]);

        let (hits, _) = crate::search::dispatch(&store, "in:Downloads", SearchMode::Fuzzy, 20);
        let names: Vec<_> = hits.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(names, vec!["report.pdf"]);
    }
}

