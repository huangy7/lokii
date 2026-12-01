use super::*;

/// 单个分片达到该条目阈值且至少存在两个大盘分片时，才启用跨分片并发检索；
/// 常规场景（主索引 + 若干中小容量挂载卷）直接在调用线程串行执行，避免每次按键反复创建和销毁 OS 线程。
pub(super) const PARALLEL_SHARD_MIN_ENTRIES: usize = 50_000;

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

    // 主调用线程直接承担首个分片，其余分片按 CPU 上限分组并发，避免多盘场景派生过多 OS 线程。
    let max_workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let extra_shards = &active_shards[1..];
    let worker_count = (max_workers - 1).min(extra_shards.len());
    let chunk_size = extra_shards.len().div_ceil(worker_count);

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for chunk in extra_shards.chunks(chunk_size) {
            let f_ref = &f;
            handles.push(scope.spawn(move || {
                chunk.iter().map(|shard| f_ref(shard)).collect::<Vec<_>>()
            }));
        }
        let first = f(active_shards[0]);
        let mut results = Vec::with_capacity(active_shards.len());
        results.push(first);
        for handle in handles {
            results.extend(handle.join().unwrap());
        }
        results
    })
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
    } = request;
    let active_shards: Vec<_> = shards
        .iter()
        .filter(|s| include_offline || !s.is_offline)
        .collect();
    let prepared = prepare_search(query, mode, case_sensitivity, true, |ext| {
        active_shards
            .iter()
            .any(|shard| shard.index.extension_id(ext).is_some())
    });
    let effective_sort = resolve_prepared_sort(&prepared, mode, &filter, sort);
    if active_shards.is_empty() || max_results == 0 {
        let empty = CompactIndex::default();
        let (_, is_case_sensitive, _, effective_mode) = dispatch_with_filter_inner(
            &empty,
            &prepared,
            mode,
            &filter,
            case_sensitivity,
            0,
            None,
            FuzzyPass::Precise,
            effective_sort,
        );
        return (Vec::new(), is_case_sensitive, None, effective_mode);
    }

    let per_shard = run_parallel_map(&active_shards, |shard| {
        let (results, is_case_sensitive, error, effective_mode) = dispatch_with_filter_inner(
            shard.index,
            &prepared,
            mode,
            &filter,
            case_sensitivity,
            max_results,
            Some((shard, shards)),
            FuzzyPass::Precise,
            effective_sort,
        );
        (
            wrap_shard_results(results, shard),
            is_case_sensitive,
            error,
            effective_mode,
        )
    });
    let is_case_sensitive = per_shard.iter().any(|p| p.1);
    let effective_mode = per_shard[0].3;
    let mut shard_results = Vec::with_capacity(per_shard.len());
    let mut error = None;
    for (results, _, shard_error, _) in per_shard {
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
        let mut candidates: Vec<_> = run_parallel_map(&active_shards, |shard| {
            let mut raw = Vec::new();
            dispatch_with_filter_inner(
                shard.index,
                &prepared,
                mode,
                &filter,
                case_sensitivity,
                remaining,
                Some((shard, shards)),
                FuzzyPass::Jump {
                    seen: &seen,
                    output: &mut raw,
                },
                effective_sort,
            );
            raw.into_iter()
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
