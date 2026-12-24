use super::*;
use crate::scanner::{self, PathResolution};
use std::path::{Path, PathBuf};

/// 校验证伪隐式扩展名（含正/负向长扩展名候选）在当前索引中是否存在；
/// 若不存在则移出扩展名过滤并归还至正向检索词元或否定排除词元。
pub(super) fn resolve_inferred_exts(parsed: &mut ParsedQuery, has_extension: impl Fn(&str) -> bool) {
    if !parsed.filter.inferred_exts.is_empty() {
        let inferred = std::mem::take(&mut parsed.filter.inferred_exts);
        let mut restored_tokens = false;
        for (inferred_ext, raw_token) in inferred {
            if !has_extension(&inferred_ext) {
                parsed.filter.custom_exts.retain(|e| e != &inferred_ext);
                if parsed.filter.custom_ext.as_deref() == Some(inferred_ext.as_str()) {
                    parsed.filter.custom_ext = parsed.filter.custom_exts.first().cloned();
                }
                if parsed.clean_query.is_empty() {
                    parsed.clean_query = raw_token.clone();
                } else {
                    parsed.clean_query.push(' ');
                    parsed.clean_query.push_str(&raw_token);
                }
                parsed.positive_tokens.push(QueryToken {
                    text: raw_token.clone(),
                    quoted: false,
                    negated: false,
                    raw: raw_token,
                    had_escaped_meta: false,
                    was_sanitized_pasted_path: false,
                });
                restored_tokens = true;
            } else {
                parsed.filter.inferred_exts.push((inferred_ext, raw_token));
            }
        }
        if restored_tokens {
            parsed.clean_query = parsed
                .positive_tokens
                .iter()
                .map(|t| t.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
        }
    }

    if !parsed.filter.inferred_exclude_exts.is_empty() {
        let inferred_neg = std::mem::take(&mut parsed.filter.inferred_exclude_exts);
        for (inferred_ext, raw_token) in inferred_neg {
            if !has_extension(&inferred_ext) {
                parsed.filter.exclude_exts.retain(|e| e != &inferred_ext);
                if !parsed.filter.exclude_terms.contains(&raw_token) {
                    parsed.filter.exclude_terms.push(raw_token);
                }
            } else {
                parsed
                    .filter
                    .inferred_exclude_exts
                    .push((inferred_ext, raw_token));
            }
        }
    }
}

/// 当仅含单个 `/` 的未加引号普通路径词元未能命中路径索引时，按 macOS Finder/POSIX 冒号转义规则回退为 `:` 检索（如 `AC/DC` -> `AC:DC`）。
#[allow(clippy::too_many_arguments)]
pub(super) fn try_posix_colon_fallback(
    read: &crate::compact_index::CompactIndex,
    tokens: &[QueryToken],
    path_query: &path_query::PathQuery,
    effective_filter: &QueryFilter,
    compiled_filter: &CompiledRecordFilter,
    case_sensitivity: CaseSensitivity,
    base_case_sensitive: bool,
    explicit_lock: bool,
    effective_mode: SearchMode,
    max_results: usize,
    sort: SearchSort,
    rank_ctx: ranking::RecordRankContext,
) -> Option<(Vec<AdvancedSearchResult>, bool)> {
    if effective_mode == SearchMode::Regex
        || path_query.scope_prefix.is_some()
        || path_query.is_dir_only
        || path_query.is_absolute_prefix
    {
        return None;
    }

    let mut slash_idx = None;
    for (idx, tok) in tokens.iter().enumerate() {
        if !tok.quoted && tok.text.contains('/') {
            if slash_idx.is_some() {
                return None;
            }
            slash_idx = Some(idx);
        }
    }
    let idx = slash_idx?;
    let target = &tokens[idx];
    if target.quoted
        || target.was_sanitized_pasted_path
        || target.text.starts_with('/')
        || target.text.starts_with("~/")
        || target.text.ends_with('/')
        || target.text.matches('/').count() != 1
    {
        return None;
    }

    let mut colon_tokens = tokens.to_vec();
    colon_tokens[idx].text = target.text.replacen('/', ":", 1);
    colon_tokens[idx].raw = colon_tokens[idx].text.clone();

    // `/` 替换为 `:` 后，原先处于目录段的大写字母转为文件名词元，需重算 Smart Case 判定。
    let fallback_cs = resolve_case_sensitive_tokens(&colon_tokens, case_sensitivity, effective_mode);
    let recompiled;
    let filter_ref = if fallback_cs == base_case_sensitive {
        compiled_filter
    } else {
        recompiled = CompiledRecordFilter::compile_with_case(read, effective_filter, fallback_cs);
        &recompiled
    };

    let results = substring::search_index_tokens_with_sort_and_ctx(
        read,
        &colon_tokens,
        filter_ref,
        max_results,
        fallback_cs,
        explicit_lock,
        None,
        sort,
        rank_ctx,
    );
    (!results.is_empty()).then_some((results, fallback_cs))
}

fn resolve_live_fallback_dir(
    dir: &Path,
    all_protected: &[PathBuf],
    active_protected: impl FnOnce() -> Vec<PathBuf>,
) -> Option<PathBuf> {
    match scanner::resolve_path_for_access(dir, all_protected) {
        PathResolution::Resolved(path) => Some(path),
        PathResolution::Protected => {
            match scanner::resolve_path_for_access(dir, &active_protected()) {
                PathResolution::Resolved(path) => Some(path),
                _ => None,
            }
        }
        PathResolution::Missing | PathResolution::Inaccessible | PathResolution::SymlinkLoop => None,
    }
}

/// 未索引绝对路径目录的单层实时兜底列举（`std::fs::read_dir`），仅用于补齐系统目录或外挂卷等尚未建库路径。
#[allow(clippy::too_many_arguments)]
pub(super) fn fallback_read_dir(
    path_query: &path_query::PathQuery,
    compiled_filter: &CompiledRecordFilter,
    max_results: usize,
    is_case_sensitive: bool,
    explicit_lock: bool,
    effective_mode: SearchMode,
    sort: SearchSort,
) -> Vec<AdvancedSearchResult> {
    if max_results == 0
        || effective_mode == SearchMode::Regex
        || effective_mode == SearchMode::Fuzzy
        || !path_query.is_absolute_prefix
        || !path_query.is_dir_only
    {
        return Vec::new();
    }
    let Some(raw_dir) = path_query.raw_dir_pattern.as_deref() else {
        return Vec::new();
    };

    let dir_disk = if raw_dir == "/" {
        raw_dir
    } else {
        raw_dir.trim_end_matches('/')
    };
    let parent = format!("{}/", dir_disk.trim_end_matches('/'));

    if !path_query.scope_candidates.is_empty() {
        let parent_folded = crate::cjk::fold_cow(&parent);
        if path_search::match_scope_candidates(&parent_folded, &path_query.scope_candidates)
            .is_none()
        {
            return Vec::new();
        }
    }

    let Some(dir_path) =
        resolve_live_fallback_dir(Path::new(dir_disk), scanner::all_protected_paths(), || {
            let access = crate::permissions::check_disk_access();
            scanner::active_protected_paths(access.has_fda, &access.granted_protected_dirs())
        })
    else {
        return Vec::new();
    };

    let Ok(read_dir) = std::fs::read_dir(&dir_path) else {
        return Vec::new();
    };

    let limit = max_results.min(500);
    let targets_hidden = path_search::path_query_targets_hidden(path_query);
    let rank_ctx = ranking::RecordRankContext::default();
    let has_wildcard = path_query
        .name_terms
        .iter()
        .any(|t| t.contains('*') || t.contains('?'));
    let all_terms_ascii = path_query.name_terms.iter().all(|t| t.is_ascii());
    let mut ascii_buf = Vec::new();

    let kw_prepared: Vec<(&str, String)> = path_query
        .name_terms
        .iter()
        .map(|t| (t.as_str(), crate::cjk::fold_str(t)))
        .collect();
    let kw_refs: Vec<(&str, &str)> = kw_prepared
        .iter()
        .map(|(raw, lower)| (*raw, lower.as_str()))
        .collect();
    let parent_highlight_end = parent.trim_end_matches('/').len();
    let parent_match_positions = if parent_highlight_end > 0 {
        vec![(0, parent_highlight_end)]
    } else {
        Vec::new()
    };

    let mut matched: Vec<(ranking::RankScore, AdvancedSearchResult)> = Vec::new();
    for dir_entry in read_dir.flatten() {
        let raw_name = dir_entry.file_name().to_string_lossy().into_owned();
        if crate::filter::is_system_noise_name(&raw_name) {
            continue;
        }
        let Ok(metadata) = dir_entry
            .metadata()
            .or_else(|_| std::fs::symlink_metadata(dir_entry.path()))
        else {
            continue;
        };

        let is_dir = metadata.is_dir();
        let size = if is_dir { 0 } else { metadata.len() };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let created_at = metadata
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let extension = if is_dir {
            String::new()
        } else {
            std::path::Path::new(&raw_name)
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };

        let view = crate::compact_index::EntryView::from_parts(
            &raw_name,
            &parent,
            &extension,
            is_dir,
            size,
            modified,
            created_at,
        );
        if !compiled_filter.matches_view(&view) {
            continue;
        }
        if let Some(ref expected_ext) = path_query.extension {
            if !filter::ext_matches_folded(&extension, expected_ext) {
                continue;
            }
        }

        let base_score = if path_query.name_terms.is_empty() {
            ranking::BaseNameScore::for_tier_only(&raw_name, ranking::MatchTier::Prefix, 0)
        } else {
            // 磁盘实时读取的条目可能含繁体中文、非 ASCII 大写或 NFD 组合字符，
            // 在不区分大小写时须与已折叠的查询词保持一致预处理，避免 score_name 误将其视为已折叠。
            let folded_buf = (!is_case_sensitive
                && !raw_name.is_ascii()
                && crate::cjk::needs_fold(&raw_name))
                .then(|| crate::cjk::fold_str(&raw_name));
            let Some(score) = path_search::score_name(
                &raw_name,
                folded_buf.as_deref(),
                path_query,
                has_wildcard,
                all_terms_ascii,
                &mut ascii_buf,
                is_case_sensitive,
                explicit_lock,
            ) else {
                continue;
            };
            score
        };

        let rank_score = ranking::score_record_with_extra(
            base_score,
            is_dir,
            &parent,
            &rank_ctx,
            targets_hidden,
            ranking::PATH_BONUS_DIRECT,
        );
        let match_positions = if path_query.name_terms.is_empty() {
            Vec::new()
        } else {
            let name_folded = crate::cjk::fold_cow(&raw_name);
            find_positions(&raw_name, name_folded.as_ref(), &kw_refs)
        };

        matched.push((
            rank_score,
            AdvancedSearchResult {
                entry: view.materialize(),
                score: rank_score.to_f64(),
                match_positions,
                parent_match_positions: parent_match_positions.clone(),
                search_mode: SearchMode::Substring,
            },
        ));
    }

    if sort != SearchSort::Relevance {
        matched.sort_by(|(_, ra), (_, rb)| cmp_advanced_by_sort(ra, rb, sort));
    } else {
        matched.sort_by(|(sa, ra), (sb, rb)| sb.cmp(sa).then_with(|| ra.entry.name.cmp(&rb.entry.name)));
    }
    matched.truncate(limit);
    matched.into_iter().map(|(_, res)| res).collect()
}

/// 携带过滤条件的通用检索分发入口。
///
/// 优先级与作用域机制：
/// 1. 在自动模式下先判断顶层是否正则，否则按引号与转义感知的状态机在最高层以未转义 `|` 切分并集子句，使每个子句各自解析 `type:` / `ext:` / `!exclude` 并继承外层默认条件；
/// 2. 单子句路径下先提取结构化词元与过滤规则，随后核验隐式 `.ext` 并决定生效模式；
/// 3. 依据子句或全句的 Smart Case 状态编译含否定掩码的 `CompiledRecordFilter`，派发至对应的子检索引擎。
pub fn dispatch_with_filter(
    store: &IndexStore,
    query: &str,
    mode: SearchMode,
    filter: QueryFilter,
    case_sensitivity: CaseSensitivity,
    max_results: usize,
) -> (Vec<AdvancedSearchResult>, bool, Option<String>, SearchMode) {
    dispatch_with_filter_and_sort(
        store,
        query,
        mode,
        filter,
        case_sensitivity,
        max_results,
        SearchSort::Relevance,
    )
}

pub fn dispatch_with_filter_and_sort(
    store: &IndexStore,
    query: &str,
    mode: SearchMode,
    filter: QueryFilter,
    case_sensitivity: CaseSensitivity,
    max_results: usize,
    sort: SearchSort,
) -> (Vec<AdvancedSearchResult>, bool, Option<String>, SearchMode) {
    search_store(
        store,
        &SearchRequest {
            query,
            mode,
            filter,
            case_sensitivity,
            max_results,
            sort,
            match_path: false,
        },
    )
    .into_parts()
}

/// 一次检索请求的全部意图。界面、命令行与卷协调器都以同一个请求类型进入检索，
/// 新增检索维度时只需在此登记，不必再为每种组合新增一个分发入口。
#[derive(Debug, Clone)]
pub struct SearchRequest<'a> {
    pub query: &'a str,
    pub mode: SearchMode,
    pub filter: QueryFilter,
    pub case_sensitivity: CaseSensitivity,
    pub max_results: usize,
    pub sort: SearchSort,
    pub match_path: bool,
}

impl<'a> SearchRequest<'a> {
    /// 自动模式、智能大小写、无附加过滤、按相关度排序、默认仅匹配文件名
    pub fn new(query: &'a str, max_results: usize) -> Self {
        Self {
            query,
            mode: SearchMode::Auto,
            filter: QueryFilter::default(),
            case_sensitivity: CaseSensitivity::Auto,
            max_results,
            sort: SearchSort::Relevance,
            match_path: false,
        }
    }
}

/// 检索结果与核心对本次查询的权威裁决（实际生效的大小写策略与检索模式）。
#[derive(Debug, Clone)]
pub struct SearchOutcome<R> {
    pub results: Vec<R>,
    pub is_case_sensitive: bool,
    pub error: Option<String>,
    pub effective_mode: SearchMode,
}

impl<R> SearchOutcome<R> {
    pub(super) fn from_parts(parts: (Vec<R>, bool, Option<String>, SearchMode)) -> Self {
        let (results, is_case_sensitive, error, effective_mode) = parts;
        Self {
            results,
            is_case_sensitive,
            error,
            effective_mode,
        }
    }

    pub fn into_parts(self) -> (Vec<R>, bool, Option<String>, SearchMode) {
        (self.results, self.is_case_sensitive, self.error, self.effective_mode)
    }
}

/// 检索单个索引。
pub fn search_store(store: &IndexStore, request: &SearchRequest<'_>) -> SearchOutcome<AdvancedSearchResult> {
    let SearchRequest {
        query,
        mode,
        ref filter,
        case_sensitivity,
        max_results,
        sort,
        match_path,
    } = *request;
    let read = store.read();
    let prepared = prepare_search(query, mode, case_sensitivity, false, |ext| {
        read.extension_id(ext).is_some()
    });
    let effective_sort = resolve_prepared_sort(&prepared, mode, filter, sort);
    SearchOutcome::from_parts(dispatch_with_filter_inner(
        &read,
        &prepared,
        mode,
        filter,
        case_sensitivity,
        max_results,
        None,
        FuzzyPass::Both,
        effective_sort,
        match_path,
    ))
}

pub(super) fn has_content_terms_for_sort(parsed: &ParsedQuery, mode: SearchMode) -> bool {
    if mode == SearchMode::Regex {
        return !extract_content_terms_from_tokens(&parsed.positive_tokens, SearchMode::Regex)
            .is_empty();
    }
    parsed.positive_tokens.iter().any(|t| {
        if t.negated || t.text.is_empty() {
            return false;
        }
        if t.quoted {
            return true;
        }
        let text = t.text.as_str();
        if text.starts_with("in:") {
            return false;
        }
        !(text.contains('/') && text.ends_with('/'))
    })
}

pub(super) fn resolve_prepared_sort(
    prepared: &PreparedSearch,
    mode: SearchMode,
    caller_filter: &QueryFilter,
    requested_sort: SearchSort,
) -> SearchSort {
    if requested_sort != SearchSort::Relevance {
        return requested_sort;
    }
    if prepared.disjunction.is_some() {
        return SearchSort::Relevance;
    }
    let effective_filter = prepared.parsed.filter.merged_with(caller_filter);
    let is_star_wildcard = prepared.parsed.clean_query.trim() == "*"
        && (mode == SearchMode::Wildcard
            || (mode == SearchMode::Auto
                && detect_mode_from_tokens(&prepared.parsed.positive_tokens) == SearchMode::Wildcard));
    let has_content_terms = has_content_terms_for_sort(&prepared.parsed, mode);
    resolve_effective_sort(requested_sort, has_content_terms, is_star_wildcard, &effective_filter)
}

pub(super) struct PreparedSearch {
    pub(super) parsed: ParsedQuery,
    pub(super) disjunction: Option<DisjunctionQuery>,
    pub(super) single_extension_exists: Option<bool>,
}

pub(super) fn prepare_search(
    query: &str,
    mode: SearchMode,
    case_sensitivity: CaseSensitivity,
    across_shards: bool,
    has_extension: impl Fn(&str) -> bool,
) -> PreparedSearch {
    let mut parsed = parse_query_structured(query);

    // 并集检索（OR 查询）路由：在自动且非顶层正则模式下，先按双引号/转义感知的 `|` 切分，再逐子句解析过滤器。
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
                resolve_inferred_exts(&mut clause, &has_extension);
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
        resolve_inferred_exts(&mut parsed, &has_extension);
        None
    };
    let single_extension_exists = if across_shards && disjunction.is_none() {
        substring::single_inferred_extension(&parsed.positive_tokens).map(|ext| has_extension(&ext))
    } else {
        None
    };
    PreparedSearch {
        parsed,
        disjunction,
        single_extension_exists,
    }
}

pub(super) enum FuzzyPass<'a> {
    Both,
    Precise,
    Jump {
        seen: &'a std::collections::HashSet<String>,
        output: &'a mut Vec<(AdvancedSearchResult, u32)>,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_with_filter_inner(
    read: &CompactIndex,
    prepared: &PreparedSearch,
    mode: SearchMode,
    filter: &QueryFilter,
    case_sensitivity: CaseSensitivity,
    max_results: usize,
    shard_context: Option<(&SearchShard<'_>, &[SearchShard<'_>])>,
    fuzzy_pass: FuzzyPass<'_>,
    effective_sort: SearchSort,
    match_path: bool,
) -> (Vec<AdvancedSearchResult>, bool, Option<String>, SearchMode) {
    let explicit_lock = case_sensitivity == CaseSensitivity::Sensitive;
    let shard_drift = shard_context
        .and_then(|(shard, _)| shard.configured_path.zip(shard.active_path));
    if let Some(disjunction_query) = &prepared.disjunction {
        if disjunction_query.is_empty() {
            return (Vec::new(), false, None, SearchMode::Auto);
        }
        let is_case_sensitive = match case_sensitivity {
            CaseSensitivity::Sensitive => true,
            CaseSensitivity::Insensitive => false,
            CaseSensitivity::Auto => disjunction_query
                .clauses
                .iter()
                .any(|c| c.is_case_sensitive),
        };
        let clause_compiled_filters: Vec<_> = disjunction_query
            .clauses
            .iter()
            .map(|clause| {
                let clause_filter = clause.filter.merged_with(filter);
                let clause_scopes = if let Some((shard, _)) = shard_context {
                    if let (Some(configured), Some(active)) =
                        (shard.configured_path, shard.active_path)
                    {
                        path_query::rewrite_scope_candidates_drift_alias(
                            &clause.scope_candidates,
                            configured,
                            active,
                        )
                    } else {
                        clause.scope_candidates.clone()
                    }
                } else {
                    clause.scope_candidates.clone()
                };
                CompiledRecordFilter::compile_with_case_and_scope(
                    read,
                    &clause_filter,
                    clause.is_case_sensitive,
                    &clause_scopes,
                )
            })
            .collect();
        let fallback_filter =
            CompiledRecordFilter::compile_with_case(read, filter, is_case_sensitive);
        let results = if match_path {
            full_path::search_disjunction_full_path(
                read,
                disjunction_query,
                &clause_compiled_filters,
                max_results,
                explicit_lock,
                effective_sort,
                shard_drift,
            )
        } else {
            substring::search_disjunction_with_filters_and_sort(
                read,
                disjunction_query,
                &fallback_filter,
                Some(&clause_compiled_filters),
                max_results,
                explicit_lock,
                effective_sort,
            )
        };
        return (results, is_case_sensitive, None, SearchMode::Auto);
    }

    let parsed = &prepared.parsed;
    let effective_filter = parsed.filter.merged_with(filter);

    // 识别行内正则语法糖（剥离 `in:<scope>` 后提取，支持 `in:src /^test_.*\.rs/` 正交组合）
    let regex_sugar = if mode == SearchMode::Auto {
        extract_regex_sugar_from_tokens(&parsed.positive_tokens)
    } else {
        None
    };

    // 权威裁决实际生效模式：显式 Regex 锁定或非引号正则语法糖命中均派发至 Regex 模式
    let effective_mode = resolve_effective_mode(&parsed.positive_tokens, mode);

    // 提取参与底层编译的纯模式文本与三级大小写仲裁策略：
    // 第 1 级（最高）：行内语法糖显式标志（如 /pattern/i 强制不敏感）
    // 第 2 级：全局显式锁定（Sensitive / Insensitive）
    // 第 3 级：Smart Case 启发式自适应推导（跳过 `!` 否定词与过滤标签）
    let (pattern_to_run, is_case_sensitive) = if effective_mode == SearchMode::Regex {
        if let Some(sugar) = regex_sugar {
            let case_sens = if sugar.case_insensitive {
                false
            } else {
                resolve_case_sensitive(&sugar.pattern, case_sensitivity, SearchMode::Regex)
            };
            (Some(sugar.pattern), case_sens)
        } else {
            let raw = extract_content_terms_from_tokens(&parsed.positive_tokens, SearchMode::Regex)
                .join(" ");
            let case_sens = resolve_case_sensitive_tokens(
                &parsed.positive_tokens,
                case_sensitivity,
                SearchMode::Regex,
            );
            (Some(raw), case_sens)
        }
    } else {
        let case_sens = resolve_case_sensitive_tokens(
            &parsed.positive_tokens,
            case_sensitivity,
            effective_mode,
        );
        (None, case_sens)
    };

    // 为正则模式、完整路径模式以及仅带 `in:<scope>`（无 `/` 路径段）的模糊模式编译父目录作用域掩码，
    // 确保 `in:` 作用域与正则、完整路径与模糊检索完全正交，且兼容挂载卷漂移别名重写。
    let has_unquoted_slash = parsed
        .positive_tokens
        .iter()
        .any(|t| !t.negated && !t.quoted && !t.text.starts_with("in:") && t.text.contains('/'));
    let full_path_active = match_path && effective_mode != SearchMode::Fuzzy;
    let filter_scope_candidates = if full_path_active
        || effective_mode == SearchMode::Regex
        || (effective_mode == SearchMode::Fuzzy && !has_unquoted_slash)
    {
        let raw_scopes = path_query::build_scope_candidates_from_tokens(&parsed.positive_tokens);
        if let Some((shard, _)) = shard_context {
            if let (Some(configured), Some(active)) = (shard.configured_path, shard.active_path) {
                path_query::rewrite_scope_candidates_drift_alias(&raw_scopes, configured, active)
            } else {
                raw_scopes
            }
        } else {
            raw_scopes
        }
    } else {
        Vec::new()
    };

    let compiled_filter = CompiledRecordFilter::compile_with_case_and_scope(
        read,
        &effective_filter,
        is_case_sensitive,
        &filter_scope_candidates,
    );

    // 含未加引号路径语法（'/' 或 'in:'）时交由路径检索器（正则、完整路径模式及纯 `in:` 模糊已通过作用域掩码正交处理）。
    let bypass_path_query = full_path_active
        || effective_mode == SearchMode::Regex
        || (effective_mode == SearchMode::Fuzzy && !has_unquoted_slash && !filter_scope_candidates.is_empty());
    if !bypass_path_query {
        if let Some(mut path_query) =
            path_query::PathQuery::parse_from_tokens(&parsed.positive_tokens, is_case_sensitive)
        {
            if matches!(fuzzy_pass, FuzzyPass::Jump { .. }) {
                return (Vec::new(), is_case_sensitive, None, effective_mode);
            }
            if let Some((shard, _)) = shard_context {
                if let (Some(configured), Some(active)) = (shard.configured_path, shard.active_path)
                {
                    path_query = path_query.rewrite_drift_alias(configured, active);
                }
            }
            let results = path_search::search_index_with_sort(
                read,
                &path_query,
                &compiled_filter,
                max_results,
                is_case_sensitive,
                explicit_lock,
                effective_sort,
            );
            if !results.is_empty() || max_results == 0 {
                return (results, is_case_sensitive, None, effective_mode);
            }

            if let Some((colon_results, fallback_cs)) = try_posix_colon_fallback(
                read,
                &parsed.positive_tokens,
                &path_query,
                &effective_filter,
                &compiled_filter,
                case_sensitivity,
                is_case_sensitive,
                explicit_lock,
                effective_mode,
                max_results,
                effective_sort,
                ranking::RecordRankContext::default(),
            ) {
                return (colon_results, fallback_cs, None, effective_mode);
            }

            if let Some((shard, shards)) = shard_context {
                if !shard_allows_live_fallback(shard, shards, &path_query) {
                    return (Vec::new(), is_case_sensitive, None, effective_mode);
                }
            }
            let read_dir_results = fallback_read_dir(
                &path_query,
                &compiled_filter,
                max_results,
                is_case_sensitive,
                explicit_lock,
                effective_mode,
                effective_sort,
            );
            return (read_dir_results, is_case_sensitive, None, effective_mode);
        }
    }

    // For Auto that detected as Auto (no special chars), run substring search.
    // 保持高确定性与精准度：普通文本输入严格按连续子串匹配，搜不到即返回空列表，避免无脑降级为模糊跳字匹配。
    let (mut results, error) = match effective_mode {
        SearchMode::Auto | SearchMode::Substring => {
            let results = if full_path_active {
                let mut res = full_path::search_substring_full_path(
                    read,
                    &parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    explicit_lock,
                    prepared.single_extension_exists,
                    effective_sort,
                    shard_drift,
                );
                if res.is_empty() && max_results > 0 {
                    if let Some(mut path_query) = path_query::PathQuery::parse_from_tokens(
                        &parsed.positive_tokens,
                        is_case_sensitive,
                    ) {
                        if let Some((configured, active)) = shard_drift {
                            path_query = path_query.rewrite_drift_alias(configured, active);
                        }
                        if let Some((colon_results, fallback_cs)) = try_posix_colon_fallback(
                            read,
                            &parsed.positive_tokens,
                            &path_query,
                            &effective_filter,
                            &compiled_filter,
                            case_sensitivity,
                            is_case_sensitive,
                            explicit_lock,
                            effective_mode,
                            max_results,
                            effective_sort,
                            ranking::RecordRankContext::full_path(),
                        ) {
                            return (colon_results, fallback_cs, None, effective_mode);
                        }
                        if shard_context
                            .is_none_or(|(shard, shards)| shard_allows_live_fallback(shard, shards, &path_query))
                        {
                            let read_dir_results = fallback_read_dir(
                                &path_query,
                                &compiled_filter,
                                max_results,
                                is_case_sensitive,
                                explicit_lock,
                                effective_mode,
                                effective_sort,
                            );
                            if !read_dir_results.is_empty() {
                                res = read_dir_results;
                            }
                        }
                    }
                }
                res
            } else {
                substring::search_index_tokens_with_sort(
                    read,
                    &parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    explicit_lock,
                    prepared.single_extension_exists,
                    effective_sort,
                )
            };
            (results, None)
        }
        SearchMode::Wildcard => {
            let results = if full_path_active {
                full_path::search_wildcard_full_path(
                    read,
                    &parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    explicit_lock,
                    effective_sort,
                    shard_drift,
                )
            } else {
                wildcard::search_index_tokens_with_sort(
                    read,
                    &parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    effective_sort,
                )
            };
            (results, None)
        }
        SearchMode::Regex => {
            let pattern = pattern_to_run.as_deref().unwrap_or(&parsed.clean_query);
            if full_path_active {
                full_path::search_regex_full_path(
                    read,
                    pattern,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    effective_sort,
                )
            } else {
                regex_search::search_index_with_sort(
                    read,
                    pattern,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    effective_sort,
                )
            }
        }
        SearchMode::Fuzzy => {
            let stripped_tokens: Vec<QueryToken>;
            let fuzzy_tokens: &[QueryToken] = if filter_scope_candidates.is_empty() {
                &parsed.positive_tokens
            } else {
                stripped_tokens = parsed
                    .positive_tokens
                    .iter()
                    .filter(|t| !(!t.quoted && t.text.starts_with("in:")))
                    .cloned()
                    .collect();
                &stripped_tokens
            };
            if let FuzzyPass::Jump { seen, output } = fuzzy_pass {
                if prepared.single_extension_exists == Some(true) {
                    return (Vec::new(), is_case_sensitive, None, effective_mode);
                }
                let mut raw = fuzzy::search_index_tokens_raw_with_sort(
                    read,
                    fuzzy_tokens,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    seen,
                    effective_sort,
                );
                if !filter_scope_candidates.is_empty() {
                    for (item, _) in &mut raw {
                        let parent = crate::compact_index::split_path(&item.entry.path).0;
                        if let Some(span) =
                            path_search::find_scope_highlight_range(parent, &filter_scope_candidates)
                        {
                            item.parent_match_positions = vec![span];
                        }
                    }
                }
                *output = raw;
                return (Vec::new(), is_case_sensitive, None, effective_mode);
            }
            // 模糊模式是 Auto 的放宽：纯文件名子串/拼音命中在前，跳字命中去重后补足剩余名额；
            // 指定非相关性全局排序时，精确命中与跳字命中各自取 Top-K 后按目标排序字段统一归并截断。
            let mut results = substring::search_index_tokens_with_sort(
                read,
                fuzzy_tokens,
                &compiled_filter,
                max_results,
                is_case_sensitive,
                explicit_lock,
                prepared.single_extension_exists,
                effective_sort,
            );
            let remaining = if effective_sort != SearchSort::Relevance {
                max_results
            } else {
                max_results.saturating_sub(results.len())
            };
            if remaining == 0 || matches!(fuzzy_pass, FuzzyPass::Precise) {
                if !filter_scope_candidates.is_empty() {
                    for item in &mut results {
                        if item.parent_match_positions.is_empty() {
                            let parent = crate::compact_index::split_path(&item.entry.path).0;
                            if let Some(span) = path_search::find_scope_highlight_range(
                                parent,
                                &filter_scope_candidates,
                            ) {
                                item.parent_match_positions = vec![span];
                            }
                        }
                    }
                }
                return (results, is_case_sensitive, None, effective_mode);
            }
            let seen: std::collections::HashSet<String> =
                results.iter().map(|r| r.entry.path.clone()).collect();
            results.extend(
                fuzzy::search_index_tokens_with_sort(
                    read,
                    fuzzy_tokens,
                    &compiled_filter,
                    max_results,
                    is_case_sensitive,
                    effective_sort,
                )
                .into_iter()
                .filter(|r| !seen.contains(&r.entry.path))
                .take(remaining),
            );
            if effective_sort != SearchSort::Relevance {
                results.sort_by(|a, b| cmp_advanced_by_sort(a, b, effective_sort));
                results.truncate(max_results);
            }
            (results, None)
        }
    };

    if !filter_scope_candidates.is_empty() {
        for item in &mut results {
            if item.parent_match_positions.is_empty() {
                let parent = crate::compact_index::split_path(&item.entry.path).0;
                if let Some(span) =
                    path_search::find_scope_highlight_range(parent, &filter_scope_candidates)
                {
                    item.parent_match_positions = vec![span];
                }
            }
        }
    }

    (results, is_case_sensitive, error, effective_mode)
}

/// 支持指定大小写匹配策略的高级检索分发入口。
pub fn dispatch_with_options(
    store: &IndexStore,
    query: &str,
    mode: SearchMode,
    case_sensitivity: CaseSensitivity,
    max_results: usize,
) -> (Vec<AdvancedSearchResult>, bool, Option<String>) {
    let (results, is_case_sensitive, error, _) = dispatch_with_filter(
        store,
        query,
        mode,
        QueryFilter::default(),
        case_sensitivity,
        max_results,
    );
    (results, is_case_sensitive, error)
}

/// 支持指定大小写匹配策略的高级检索分发入口，附带权威生效模式反馈。
pub fn dispatch_with_details(
    store: &IndexStore,
    query: &str,
    mode: SearchMode,
    case_sensitivity: CaseSensitivity,
    max_results: usize,
) -> (Vec<AdvancedSearchResult>, bool, Option<String>, SearchMode) {
    dispatch_with_filter(
        store,
        query,
        mode,
        QueryFilter::default(),
        case_sensitivity,
        max_results,
    )
}

/// 主检索分发器包装入口。
///
/// 委托 `dispatch_with_options` 并传入默认 Auto 大小写策略与默认过滤器，保持向后兼容。
pub fn dispatch(
    store: &IndexStore,
    query: &str,
    mode: SearchMode,
    max_results: usize,
) -> (Vec<AdvancedSearchResult>, Option<String>) {
    let (results, _, error) =
        dispatch_with_options(store, query, mode, CaseSensitivity::Auto, max_results);
    (results, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn live_fallback_blocks_ungranted_protected_dirs_and_respects_grants() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let downloads = home.join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        fs::create_dir_all(home.join("Work/deep")).unwrap();
        symlink(&downloads, home.join("alias")).unwrap();
        symlink(home.join("Work/deep"), home.join("hop")).unwrap();
        let all = scanner::active_protected_paths_with_home(false, &[], Some(&home));
        for path in ["Downloads", "alias", "hop/../../Downloads"] {
            assert_eq!(
                resolve_live_fallback_dir(&home.join(path), &all, || all.clone()),
                None
            );
            assert_eq!(
                resolve_live_fallback_dir(&home.join(path), &all, || {
                    scanner::active_protected_paths_with_home(
                        false,
                        &[downloads.to_string_lossy().into_owned()],
                        Some(&home),
                    )
                }),
                Some(downloads.clone()),
            );
        }
        assert_eq!(
            resolve_live_fallback_dir(&home.join("hop/.."), &all, || panic!(
                "unexpected access probe"
            )),
            Some(home.join("Work"))
        );
        assert_eq!(
            resolve_live_fallback_dir(&home.join("missing"), &all, || panic!(
                "unexpected access probe"
            )),
            None
        );
    }

    #[test]
    fn live_fallback_lists_allowed_symlinks_and_physical_parents_under_the_requested_path() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let folder = root.join("target");
        fs::create_dir_all(folder.join("deep")).unwrap();
        fs::write(folder.join("note.txt"), "text").unwrap();
        symlink(&folder, root.join("alias")).unwrap();
        symlink(folder.join("deep"), root.join("hop")).unwrap();

        for relative in ["alias", "hop/.."] {
            let dir = root.join(relative);
            let query = path_query::PathQuery::parse(&format!("{}/", dir.display())).unwrap();
            let results = fallback_read_dir(
                &query,
                &CompiledRecordFilter::default(),
                20,
                false,
                false,
                SearchMode::Auto,
                SearchSort::Relevance,
            );
            assert!(results
                .iter()
                .any(|result| result.entry.path == dir.join("note.txt").to_string_lossy()));
        }
    }
}
