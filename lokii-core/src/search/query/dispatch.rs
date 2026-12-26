use super::multi::shard_allows_live_fallback;
use super::plan::QueryPlan;
use super::super::*;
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
    scope_groups: &[Vec<path_query::PathCandidate>],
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
        recompiled = CompiledRecordFilter::compile_with_case_and_scope_groups(
            read,
            effective_filter,
            fallback_cs,
            scope_groups,
        );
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
        if path_query::match_scope_candidates(&parent_folded, &path_query.scope_candidates)
            .is_none()
        {
            return Vec::new();
        }
    }

    let Some(dir_path) =
        resolve_live_fallback_dir(
            Path::new(dir_disk),
            crate::permissions::all_protected_paths(),
            || crate::permissions::check_disk_access().active_protected_paths(),
        )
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
            AdvancedSearchResult::from_disk_hit(
                view.materialize(),
                rank_score.to_f64(),
                match_positions,
                parent_match_positions.clone(),
                SearchMode::Substring,
            ),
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
    let plan = QueryPlan::build(
        query,
        mode,
        filter,
        case_sensitivity,
        sort,
        match_path,
        false,
        |ext| read.extension_id(ext).is_some(),
    );
    let (results, is_case_sensitive, error) =
        execute_plan_on_shard(&read, &plan, max_results, None, true);
    SearchOutcome {
        results,
        is_case_sensitive,
        error,
        effective_mode: plan.effective_mode,
    }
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

fn shard_drift_rewrite(
    shard_context: Option<(&SearchShard<'_>, &[SearchShard<'_>])>,
) -> Option<path_query::DriftRewrite> {
    shard_context
        .and_then(|(shard, _)| shard.configured_path.zip(shard.active_path))
        .and_then(|(configured, active)| path_query::DriftRewrite::new(configured, active))
}

fn scope_candidates_for_shard(
    raw: &[path_query::PathCandidate],
    drift: Option<&path_query::DriftRewrite>,
) -> Vec<path_query::PathCandidate> {
    match drift {
        Some(drift) => drift.rewrite_candidates(raw),
        None => raw.to_vec(),
    }
}

#[allow(clippy::too_many_arguments)]
fn try_path_fallbacks(
    read: &CompactIndex,
    plan: &QueryPlan,
    path_query: &path_query::PathQuery,
    compiled_filter: &CompiledRecordFilter,
    scope_groups: &[Vec<path_query::PathCandidate>],
    max_results: usize,
    shard_context: Option<(&SearchShard<'_>, &[SearchShard<'_>])>,
    rank_ctx: ranking::RecordRankContext,
) -> Option<(Vec<AdvancedSearchResult>, bool)> {
    if let Some((colon_results, fallback_cs)) = try_posix_colon_fallback(
        read,
        &plan.parsed.positive_tokens,
        path_query,
        &plan.effective_filter,
        compiled_filter,
        scope_groups,
        plan.case_sensitivity,
        plan.is_case_sensitive,
        plan.explicit_lock,
        plan.effective_mode,
        max_results,
        plan.effective_sort,
        rank_ctx,
    ) {
        return Some((colon_results, fallback_cs));
    }
    if shard_context
        .is_some_and(|(shard, shards)| !shard_allows_live_fallback(shard, shards, path_query))
    {
        return Some((Vec::new(), plan.is_case_sensitive));
    }
    let read_dir_results = fallback_read_dir(
        path_query,
        compiled_filter,
        max_results,
        plan.is_case_sensitive,
        plan.explicit_lock,
        plan.effective_mode,
        plan.effective_sort,
    );
    (!read_dir_results.is_empty()).then_some((read_dir_results, plan.is_case_sensitive))
}

/// 在单个分片上执行已规划的查询计划（`run_fuzzy_jump = false` 时仅跑模糊精确通道）。
pub(super) fn execute_plan_on_shard(
    read: &CompactIndex,
    plan: &QueryPlan,
    max_results: usize,
    shard_context: Option<(&SearchShard<'_>, &[SearchShard<'_>])>,
    run_fuzzy_jump: bool,
) -> (Vec<AdvancedSearchResult>, bool, Option<String>) {
    let drift = shard_drift_rewrite(shard_context);
    let alias_overlay = super::localized_alias::AliasOverlay::new(read, shard_context);
    if let Some(disjunction_query) = &plan.disjunction {
        if disjunction_query.is_empty() {
            return (Vec::new(), false, None);
        }
        let clause_compiled_filters: Vec<_> = disjunction_query
            .clauses
            .iter()
            .map(|clause| {
                let clause_filter = clause.filter.merged_with(&plan.base_filter);
                let clause_scope_groups = path_query::build_shard_scope_groups(
                    &clause.scope_candidates,
                    &plan.root_scope_candidates,
                    drift.as_ref(),
                );
                CompiledRecordFilter::compile_with_case_and_scope_groups(
                    read,
                    &clause_filter,
                    clause.is_case_sensitive,
                    &clause_scope_groups,
                )
            })
            .collect();
        let fallback_scope_groups =
            path_query::build_shard_scope_groups(&[], &plan.root_scope_candidates, drift.as_ref());
        let fallback_filter = CompiledRecordFilter::compile_with_case_and_scope_groups(
            read,
            &plan.base_filter,
            plan.is_case_sensitive,
            &fallback_scope_groups,
        );
        let mut results = if plan.full_path_active {
            full_path::search_disjunction_full_path(
                read,
                disjunction_query,
                &clause_compiled_filters,
                max_results,
                plan.explicit_lock,
                plan.effective_sort,
                drift.as_ref(),
            )
        } else {
            substring::search_disjunction_with_filters_and_sort(
                read,
                disjunction_query,
                &fallback_filter,
                Some(&clause_compiled_filters),
                max_results,
                plan.explicit_lock,
                plan.effective_sort,
            )
        };
        alias_overlay.apply_disjunction(
            &mut results,
            plan,
            disjunction_query,
            &fallback_filter,
            &clause_compiled_filters,
            max_results,
        );
        return (results, plan.is_case_sensitive, None);
    }

    let filter_scope_candidates =
        scope_candidates_for_shard(&plan.raw_scope_candidates, drift.as_ref());
    let filter_scope_groups = path_query::build_shard_scope_groups(
        &plan.raw_scope_candidates,
        &plan.root_scope_candidates,
        drift.as_ref(),
    );
    let compiled_filter = CompiledRecordFilter::compile_with_case_and_scope_groups(
        read,
        &plan.effective_filter,
        plan.is_case_sensitive,
        &filter_scope_groups,
    );

    if let Some(base_path_query) = &plan.base_path_query {
        let path_query = match drift.as_ref() {
            Some(drift) => base_path_query.apply_drift(drift),
            None => base_path_query.clone(),
        };
        let mut results = path_search::search_index_with_sort(
            read,
            &path_query,
            &compiled_filter,
            max_results,
            plan.is_case_sensitive,
            plan.explicit_lock,
            plan.effective_sort,
        );
        alias_overlay.apply_path_query(
            &mut results,
            plan,
            &path_query,
            &compiled_filter,
            max_results,
        );
        if !results.is_empty() || max_results == 0 {
            return (results, plan.is_case_sensitive, None);
        }
        let (mut fallback, fallback_cs) = try_path_fallbacks(
            read,
            plan,
            &path_query,
            &compiled_filter,
            &filter_scope_groups,
            max_results,
            shard_context,
            ranking::RecordRankContext::default(),
        )
        .unwrap_or_else(|| (Vec::new(), plan.is_case_sensitive));
        alias_overlay.decorate(&mut fallback);
        return (fallback, fallback_cs, None);
    }

    let (mut results, error) = match plan.effective_mode {
        SearchMode::Auto | SearchMode::Substring => {
            let results = if plan.full_path_active {
                let mut res = full_path::search_substring_full_path(
                    read,
                    &plan.parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    plan.is_case_sensitive,
                    plan.explicit_lock,
                    plan.single_extension_exists,
                    plan.effective_sort,
                    drift.as_ref(),
                );
                if res.is_empty() && max_results > 0 {
                    if let Some(mut path_query) = path_query::PathQuery::parse_from_tokens(
                        &plan.parsed.positive_tokens,
                        plan.is_case_sensitive,
                    ) {
                        if let Some(drift) = drift.as_ref() {
                            path_query = path_query.apply_drift(drift);
                        }
                        if let Some((mut fallback_res, fallback_cs)) = try_path_fallbacks(
                            read,
                            plan,
                            &path_query,
                            &compiled_filter,
                            &filter_scope_groups,
                            max_results,
                            shard_context,
                            ranking::RecordRankContext::full_path(),
                        ) {
                            if fallback_cs != plan.is_case_sensitive {
                                alias_overlay.decorate(&mut fallback_res);
                                return (fallback_res, fallback_cs, None);
                            }
                            if !fallback_res.is_empty() {
                                res = fallback_res;
                            }
                        }
                    }
                }
                res
            } else {
                substring::search_index_tokens_with_sort(
                    read,
                    &plan.parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    plan.is_case_sensitive,
                    plan.explicit_lock,
                    plan.single_extension_exists,
                    plan.effective_sort,
                )
            };
            (results, None)
        }
        SearchMode::Wildcard => {
            let results = if plan.full_path_active {
                full_path::search_wildcard_full_path(
                    read,
                    &plan.parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    plan.is_case_sensitive,
                    plan.explicit_lock,
                    plan.effective_sort,
                    drift.as_ref(),
                )
            } else {
                wildcard::search_index_tokens_with_sort(
                    read,
                    &plan.parsed.positive_tokens,
                    &compiled_filter,
                    max_results,
                    plan.is_case_sensitive,
                    plan.effective_sort,
                )
            };
            (results, None)
        }
        SearchMode::Regex => match &plan.compiled_regex {
            Some(Err(err)) => (Vec::new(), Some(err.clone())),
            Some(Ok(None)) | None => (Vec::new(), None),
            Some(Ok(Some(compiled))) => {
                let results = if plan.full_path_active {
                    full_path::search_compiled_regex_full_path(
                        read,
                        compiled,
                        &compiled_filter,
                        max_results,
                        plan.effective_sort,
                    )
                } else {
                    regex_search::search_compiled_with_sort_and_ctx(
                        read,
                        compiled,
                        &compiled_filter,
                        max_results,
                        plan.effective_sort,
                        ranking::RecordRankContext::default(),
                    )
                };
                (results, None)
            }
        },
        SearchMode::Fuzzy => {
            let fuzzy_tokens = plan.fuzzy_tokens();
            let mut results = substring::search_index_tokens_with_sort(
                read,
                fuzzy_tokens,
                &compiled_filter,
                max_results,
                plan.is_case_sensitive,
                plan.explicit_lock,
                plan.single_extension_exists,
                plan.effective_sort,
            );
            let remaining = if plan.effective_sort != SearchSort::Relevance {
                max_results
            } else {
                max_results.saturating_sub(results.len())
            };
            if run_fuzzy_jump && remaining > 0 {
                let seen: std::collections::HashSet<String> =
                    results.iter().map(|r| r.entry.path.clone()).collect();
                results.extend(
                    fuzzy::search_index_tokens_with_sort(
                        read,
                        fuzzy_tokens,
                        &compiled_filter,
                        max_results,
                        plan.is_case_sensitive,
                        plan.effective_sort,
                    )
                    .into_iter()
                    .filter(|r| !seen.contains(&r.entry.path))
                    .take(remaining),
                );
                if plan.effective_sort != SearchSort::Relevance {
                    results.sort_by(|a, b| cmp_advanced_by_sort(a, b, plan.effective_sort));
                    results.truncate(max_results);
                }
            }
            (results, None)
        }
    };

    if error.is_none() {
        alias_overlay.apply_single_clause(
            &mut results,
            plan,
            &compiled_filter,
            max_results,
            run_fuzzy_jump,
        );
    }
    path_query::apply_scope_highlights(&mut results, &filter_scope_candidates);
    (results, plan.is_case_sensitive, error)
}

/// 在单个分片上执行多源模糊检索的跳字补齐阶段。
pub(super) fn execute_fuzzy_jump_on_shard(
    read: &CompactIndex,
    plan: &QueryPlan,
    max_results: usize,
    shard_context: Option<(&SearchShard<'_>, &[SearchShard<'_>])>,
    seen: &std::collections::HashSet<String>,
) -> Vec<(AdvancedSearchResult, u32)> {
    if plan.base_path_query.is_some() || plan.single_extension_exists == Some(true) {
        return Vec::new();
    }
    let drift = shard_drift_rewrite(shard_context);
    let alias_overlay = super::localized_alias::AliasOverlay::new(read, shard_context);
    let filter_scope_candidates =
        scope_candidates_for_shard(&plan.raw_scope_candidates, drift.as_ref());
    let filter_scope_groups = path_query::build_shard_scope_groups(
        &plan.raw_scope_candidates,
        &plan.root_scope_candidates,
        drift.as_ref(),
    );
    let compiled_filter = CompiledRecordFilter::compile_with_case_and_scope_groups(
        read,
        &plan.effective_filter,
        plan.is_case_sensitive,
        &filter_scope_groups,
    );
    let mut raw = fuzzy::search_index_tokens_raw_with_sort(
        read,
        plan.fuzzy_tokens(),
        &compiled_filter,
        max_results,
        plan.is_case_sensitive,
        seen,
        plan.effective_sort,
    );
    alias_overlay.apply_fuzzy_jump(
        &mut raw,
        plan,
        &compiled_filter,
        max_results,
        &filter_scope_candidates,
        seen,
    );
    raw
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
        let all = crate::permissions::active_protected_paths_with_home(false, &[], Some(&home));
        for path in ["Downloads", "alias", "hop/../../Downloads"] {
            assert_eq!(
                resolve_live_fallback_dir(&home.join(path), &all, || all.clone()),
                None
            );
            assert_eq!(
                resolve_live_fallback_dir(&home.join(path), &all, || {
                    crate::permissions::active_protected_paths_with_home(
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
