use super::dispatch::{execute_fuzzy_jump_on_shard, execute_plan_on_shard};
use super::plan::QueryPlan;
use super::super::*;

/// 单个分片达到该条目阈值且至少存在两个大盘分片时，才启用跨分片并发检索；
/// 常规场景直接在常驻并行池外串行执行，避免小分片同步调度开销。
pub(super) const PARALLEL_SHARD_MIN_ENTRIES: usize = 10_000;

pub(super) fn run_parallel_map<T: Send>(
    active_shards: &[&SearchShard<'_>],
    f: impl Fn(&SearchShard<'_>) -> T + Sync,
) -> Vec<T> {
    if active_shards.len() <= 1 {
        return active_shards.iter().map(|shard| f(shard)).collect();
    }

    let large_shard_count = active_shards
        .iter()
        .filter(|shard| shard.index.len() >= PARALLEL_SHARD_MIN_ENTRIES)
        .count();
    if large_shard_count < 2 {
        return active_shards.iter().map(|shard| f(shard)).collect();
    }

    use rayon::prelude::*;
    super::super::pool::search_pool().install(|| active_shards.par_iter().map(|shard| f(shard)).collect())
}

pub(super) fn wrap_shard_results(
    results: Vec<AdvancedSearchResult>,
    shard: &SearchShard<'_>,
) -> Vec<MultiSearchResult> {
    results
        .into_iter()
        .map(|result| MultiSearchResult {
            result,
            volume_name: shard.volume_name.map(|v| v.to_string()),
            is_offline: shard.is_offline,
        })
        .collect()
}

pub(super) fn merge_shard_results_by(
    shard_results: Vec<Vec<MultiSearchResult>>,
    max_results: usize,
    mut cmp: impl FnMut(&MultiSearchResult, &MultiSearchResult) -> std::cmp::Ordering,
) -> Vec<MultiSearchResult> {
    if shard_results.is_empty() || max_results == 0 {
        return Vec::new();
    }
    let total_count: usize = shard_results.iter().map(|v| v.len()).sum();
    let mut all = Vec::with_capacity(total_count);
    for list in shard_results {
        all.extend(list);
    }
    all.sort_by(|a, b| {
        cmp(a, b)
            .then_with(|| a.result.entry.name.cmp(&b.result.entry.name))
            .then_with(|| a.result.entry.path.cmp(&b.result.entry.path))
    });
    all.truncate(max_results);
    all
}

pub(super) fn cmp_score_desc(a: &MultiSearchResult, b: &MultiSearchResult) -> std::cmp::Ordering {
    b.result
        .score
        .partial_cmp(&a.result.score)
        .unwrap_or(std::cmp::Ordering::Equal)
}

pub(super) fn shard_allows_live_fallback(
    shard: &SearchShard<'_>,
    shards: &[SearchShard<'_>],
    query: &path_query::PathQuery,
) -> bool {
    use crate::path_utils::path_starts_with_ci;
    use std::path::Path;

    let Some(dir) = query.raw_dir_pattern.as_deref().map(Path::new) else {
        return false;
    };
    if shard.is_offline {
        return false;
    }
    if let Some(active) = shard.active_path {
        return path_starts_with_ci(dir, Path::new(active));
    }
    // 主索引分片严禁对 /Volumes/... 命名空间做同步 read_dir 兜底，防止未配置或父级失联网络挂载点卡死搜索线程
    if path_starts_with_ci(dir, Path::new("/Volumes")) {
        return false;
    }
    !shards.iter().any(|other| {
        [other.active_path, other.configured_path]
            .into_iter()
            .flatten()
            .any(|root| path_starts_with_ci(dir, Path::new(root)))
    })
}

/// 检索活跃分片的快照，卷间共享查询解析与隐式扩展名裁决，卷内独立编译记录过滤器。
pub fn dispatch_multi(
    shards: &[SearchShard<'_>],
    query: &str,
    mode: SearchMode,
    filter: QueryFilter,
    case_sensitivity: CaseSensitivity,
    max_results: usize,
    include_offline: bool,
) -> (Vec<MultiSearchResult>, bool, Option<String>, SearchMode) {
    dispatch_multi_with_sort(
        shards,
        query,
        mode,
        filter,
        case_sensitivity,
        max_results,
        include_offline,
        SearchSort::Relevance,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn dispatch_multi_with_sort(
    shards: &[SearchShard<'_>],
    query: &str,
    mode: SearchMode,
    filter: QueryFilter,
    case_sensitivity: CaseSensitivity,
    max_results: usize,
    include_offline: bool,
    sort: SearchSort,
) -> (Vec<MultiSearchResult>, bool, Option<String>, SearchMode) {
    search_shards(
        shards,
        &SearchRequest {
            query,
            mode,
            filter,
            case_sensitivity,
            max_results,
            sort,
            match_path: false,
        },
        include_offline,
    )
    .into_parts()
}

/// 检索主索引与全部卷分片：卷间共享查询解析与隐式扩展名裁决，卷内独立编译记录过滤器。
/// `include_offline` 为 false 时跳过已断开卷的离线缓存分片。
pub fn search_shards(
    shards: &[SearchShard<'_>],
    request: &SearchRequest<'_>,
    include_offline: bool,
) -> SearchOutcome<MultiSearchResult> {
    SearchOutcome::from_parts(search_shards_parts(shards, request.clone(), include_offline))
}

/// 复用已构建的 `QueryPlan` 执行多片检索，避免上层枚举或分页路径重复解析查询。
pub(crate) fn search_shards_with_plan(
    shards: &[SearchShard<'_>],
    plan: &QueryPlan,
    max_results: usize,
    include_offline: bool,
) -> SearchOutcome<MultiSearchResult> {
    SearchOutcome::from_parts(search_shards_with_plan_parts(
        shards,
        plan,
        max_results,
        include_offline,
    ))
}

pub(super) fn search_shards_parts(
    shards: &[SearchShard<'_>],
    request: SearchRequest<'_>,
    include_offline: bool,
) -> (Vec<MultiSearchResult>, bool, Option<String>, SearchMode) {
    let SearchRequest {
        query,
        mode,
        filter,
        case_sensitivity,
        max_results,
        sort,
        match_path,
    } = request;
    let active_shards: Vec<_> = shards
        .iter()
        .filter(|s| include_offline || !s.is_offline)
        .collect();
    let plan = QueryPlan::build(
        query,
        mode,
        &filter,
        case_sensitivity,
        sort,
        match_path,
        true,
        |ext| {
            active_shards
                .iter()
                .any(|shard| shard.index.extension_id(ext).is_some())
        },
    );
    search_shards_with_plan_on_active(&active_shards, shards, &plan, max_results)
}

pub(super) fn search_shards_with_plan_parts(
    shards: &[SearchShard<'_>],
    plan: &QueryPlan,
    max_results: usize,
    include_offline: bool,
) -> (Vec<MultiSearchResult>, bool, Option<String>, SearchMode) {
    let active_shards: Vec<_> = shards
        .iter()
        .filter(|s| include_offline || !s.is_offline)
        .collect();
    search_shards_with_plan_on_active(&active_shards, shards, plan, max_results)
}

fn search_shards_with_plan_on_active(
    active_shards: &[&SearchShard<'_>],
    shards: &[SearchShard<'_>],
    plan: &QueryPlan,
    max_results: usize,
) -> (Vec<MultiSearchResult>, bool, Option<String>, SearchMode) {
    let effective_sort = plan.effective_sort;
    let is_case_sensitive = plan.is_case_sensitive;
    let effective_mode = plan.effective_mode;
    if active_shards.is_empty() || max_results == 0 {
        let error = match &plan.compiled_regex {
            Some(Err(err)) => Some(err.clone()),
            _ => None,
        };
        return (Vec::new(), is_case_sensitive, error, effective_mode);
    }

    let per_shard = run_parallel_map(active_shards, |shard| {
        let (results, shard_cs, error) =
            execute_plan_on_shard(shard.index, plan, max_results, Some((shard, shards)), false);
        (wrap_shard_results(results, shard), shard_cs, error)
    });
    let is_case_sensitive = per_shard.iter().any(|p| p.1);
    let mut shard_results = Vec::with_capacity(per_shard.len());
    let mut error = None;
    for (results, _, shard_error) in per_shard {
        error = error.or(shard_error);
        shard_results.push(results);
    }
    let mut merged = merge_shard_results_by(shard_results, max_results, |a, b| {
        cmp_multi_by_sort(a, b, effective_sort)
    });

    let remaining = if effective_sort != SearchSort::Relevance {
        max_results
    } else {
        max_results - merged.len()
    };
    if effective_mode == SearchMode::Fuzzy && remaining > 0 {
        let mut seen: std::collections::HashSet<String> = merged
            .iter()
            .map(|res| res.result.entry.path.clone())
            .collect();
        let mut candidates: Vec<_> = run_parallel_map(active_shards, |shard| {
            execute_fuzzy_jump_on_shard(
                shard.index,
                plan,
                remaining,
                Some((shard, shards)),
                &seen,
            )
            .into_iter()
            .map(|(result, score)| {
                (
                    MultiSearchResult {
                        result,
                        volume_name: shard.volume_name.map(str::to_owned),
                        is_offline: shard.is_offline,
                    },
                    score,
                )
            })
            .collect::<Vec<_>>()
        })
        .into_iter()
        .flatten()
        .collect();
        if effective_sort != SearchSort::Relevance {
            merged.extend(
                candidates
                    .into_iter()
                    .map(|(res, _)| res)
                    .filter(|res| seen.insert(res.result.entry.path.clone())),
            );
            merged.sort_by(|a, b| {
                cmp_multi_by_sort(a, b, effective_sort)
                    .then_with(|| a.result.entry.name.cmp(&b.result.entry.name))
                    .then_with(|| a.result.entry.path.cmp(&b.result.entry.path))
            });
            merged.truncate(max_results);
        } else {
            candidates.sort_by(|(left, left_score), (right, right_score)| {
                right_score
                    .cmp(left_score)
                    .then_with(|| left.result.entry.name.cmp(&right.result.entry.name))
                    .then_with(|| left.result.entry.path.cmp(&right.result.entry.path))
            });
            merged.extend(
                candidates
                    .into_iter()
                    .map(|(res, _)| res)
                    .filter(|res| seen.insert(res.result.entry.path.clone()))
                    .take(remaining),
            );
        }
    }
    (merged, is_case_sensitive, error, effective_mode)
}
