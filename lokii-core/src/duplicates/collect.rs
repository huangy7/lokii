use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::compact_index::split_path;
use crate::indexer::IndexStore;
use crate::path_utils::{normalize_lexical, path_starts_with_ci};
use crate::search::filter::FileType;
use crate::volume_manager::DuplicateShardSnapshot;

use super::DuplicateScanRequest;

#[derive(Clone, Debug)]
pub(crate) struct CandidateEntry {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) parent: String,
    pub(crate) size: u64,
    pub(crate) modified: u64,
    pub(crate) created_at: u64,
    pub(crate) volume_id: Option<String>,
    pub(crate) volume_name: Option<String>,
    pub(crate) is_external_or_network: bool,
}

#[derive(Debug)]
pub(crate) struct CollectedCandidates {
    pub(crate) buckets: HashMap<u64, Vec<CandidateEntry>>,
    pub(crate) total_candidates: u64,
    pub(crate) skipped_offline_volumes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CollectError {
    InvalidCategory(String),
    ScopeVolumeOffline(String),
}

impl std::fmt::Display for CollectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCategory(cat) => write!(f, "不支持的查重文件分类：{cat}"),
            Self::ScopeVolumeOffline(path) => {
                write!(f, "目标目录所在卷当前处于离线或未挂载状态，无法查重：{path}")
            }
        }
    }
}

struct CollectScope<'a> {
    min_size_bytes: u64,
    file_type: Option<FileType>,
    scope_prefix: Option<&'a Path>,
    volume_id: Option<&'a str>,
    volume_name: Option<&'a str>,
    is_external_or_network: bool,
}

impl<'a> CollectScope<'a> {
    fn primary(
        min_size_bytes: u64,
        file_type: Option<FileType>,
        scope_prefix: Option<&'a Path>,
    ) -> Self {
        Self {
            min_size_bytes,
            file_type,
            scope_prefix,
            volume_id: None,
            volume_name: None,
            is_external_or_network: false,
        }
    }

    fn shard(
        min_size_bytes: u64,
        file_type: Option<FileType>,
        scope_prefix: Option<&'a Path>,
        shard: &'a DuplicateShardSnapshot,
    ) -> Self {
        Self {
            min_size_bytes,
            file_type,
            scope_prefix,
            volume_id: Some(&shard.volume_id),
            volume_name: Some(&shard.display_name),
            is_external_or_network: true,
        }
    }
}

fn parse_file_category(category: Option<&str>) -> Result<Option<FileType>, CollectError> {
    let Some(raw) = category.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed = FileType::from_category(raw)
        .ok_or_else(|| CollectError::InvalidCategory(raw.to_string()))?;
    match parsed {
        FileType::All => Ok(None),
        // 目录自身不具备文件内容实体，不能作为内容查重对象。
        FileType::Folder => Err(CollectError::InvalidCategory(raw.to_string())),
        other => Ok(Some(other)),
    }
}

fn clean_scope_prefix(raw: &str) -> PathBuf {
    normalize_lexical(Path::new(raw.trim()))
}

fn effective_shard_root(shard: &DuplicateShardSnapshot) -> Option<PathBuf> {
    // 在线分片优先使用当前实际挂载路径（处理重挂载漂移），离线或未设活跃路径时回退配置路径。
    let raw = if !shard.is_offline && !shard.active_configured_path.is_empty() {
        shard.active_configured_path.as_str()
    } else if !shard.configured_path.is_empty() {
        shard.configured_path.as_str()
    } else {
        shard.active_configured_path.as_str()
    };
    if raw.is_empty() {
        None
    } else {
        Some(normalize_lexical(Path::new(raw)))
    }
}

fn extension_matches_file_type(file_type: FileType, ext: &str) -> bool {
    if ext.bytes().any(|b| b.is_ascii_uppercase()) {
        file_type.matches(false, &ext.to_ascii_lowercase())
    } else {
        file_type.matches(false, ext)
    }
}

fn normalize_parent_dir(raw_parent: &str) -> &str {
    if raw_parent.len() > 1 {
        raw_parent.strip_suffix('/').unwrap_or(raw_parent)
    } else {
        raw_parent
    }
}

fn collect_from_store(
    store: &IndexStore,
    scope: &CollectScope<'_>,
    buckets: &mut HashMap<u64, Vec<CandidateEntry>>,
) {
    let guard = store.read();
    // 复用单块路径缓冲完成作用域前缀过滤，仅在命中所有条件时才分配候选结构体。
    let mut full_path = String::new();
    for (_, view) in guard.iter() {
        if view.is_dir || view.size == 0 || view.size < scope.min_size_bytes {
            continue;
        }
        if let Some(ft) = scope.file_type {
            if !extension_matches_file_type(ft, view.extension) {
                continue;
            }
        }
        view.path_into(&mut full_path);
        if let Some(prefix) = scope.scope_prefix {
            if !path_starts_with_ci(Path::new(&full_path), prefix) {
                continue;
            }
        }
        let raw_parent = match view.raw_path() {
            Some(_) => split_path(&full_path).0,
            None => view.parent,
        };
        let parent = normalize_parent_dir(raw_parent);
        buckets.entry(view.size).or_default().push(CandidateEntry {
            path: full_path.clone(),
            name: view.name.to_string(),
            parent: parent.to_string(),
            size: view.size,
            modified: view.modified,
            created_at: view.created_at,
            volume_id: scope.volume_id.map(ToOwned::to_owned),
            volume_name: scope.volume_name.map(ToOwned::to_owned),
            is_external_or_network: scope.is_external_or_network,
        });
    }
}

/// 从主索引与卷分片快照按请求范围收集候选文件并按体积分桶，过滤零字节、目录与孤立体积。
pub(crate) fn collect_size_buckets(
    primary: &IndexStore,
    shards: &[DuplicateShardSnapshot],
    request: &DuplicateScanRequest,
) -> Result<CollectedCandidates, CollectError> {
    let file_type = parse_file_category(request.category.as_deref())?;
    let mut buckets: HashMap<u64, Vec<CandidateEntry>> = HashMap::new();
    let mut skipped_offline_volumes = 0u64;

    if let Some(raw_scope) = request
        .scope_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let scope_prefix = clean_scope_prefix(raw_scope);
        let mut matched_offline_covering_shard = false;
        let mut covered_by_online_shard = false;

        // 优先收集卷分片再收集主索引，保证重叠路径去重时保留外置/网络卷归属元数据。
        for shard in shards {
            let Some(shard_root) = effective_shard_root(shard) else {
                continue;
            };
            let scope_within_shard = path_starts_with_ci(&scope_prefix, &shard_root);
            let shard_within_scope =
                !scope_within_shard && path_starts_with_ci(&shard_root, &scope_prefix);

            if scope_within_shard {
                if shard.is_offline {
                    matched_offline_covering_shard = true;
                } else {
                    covered_by_online_shard = true;
                    let scope = CollectScope::shard(
                        request.min_size_bytes,
                        file_type,
                        Some(&scope_prefix),
                        shard,
                    );
                    collect_from_store(&shard.store, &scope, &mut buckets);
                }
            } else if shard_within_scope {
                if shard.is_offline {
                    skipped_offline_volumes += 1;
                } else {
                    let scope = CollectScope::shard(
                        request.min_size_bytes,
                        file_type,
                        Some(&scope_prefix),
                        shard,
                    );
                    collect_from_store(&shard.store, &scope, &mut buckets);
                }
            }
        }

        if matched_offline_covering_shard && !covered_by_online_shard {
            return Err(CollectError::ScopeVolumeOffline(
                scope_prefix.to_string_lossy().into_owned(),
            ));
        }

        if !covered_by_online_shard {
            let scope =
                CollectScope::primary(request.min_size_bytes, file_type, Some(&scope_prefix));
            collect_from_store(primary, &scope, &mut buckets);
        }
    } else {
        let requested: HashSet<&str> = request.volume_ids.iter().map(String::as_str).collect();
        // 先收外置/网络卷再收主索引，重叠路径去重时优先保留卷分片元数据；未请求的分片不计入离线跳过。
        for shard in shards {
            if !requested.contains(shard.volume_id.as_str()) {
                continue;
            }
            if shard.is_offline {
                skipped_offline_volumes += 1;
                continue;
            }
            let scope = CollectScope::shard(request.min_size_bytes, file_type, None, shard);
            collect_from_store(&shard.store, &scope, &mut buckets);
        }

        if request.include_primary {
            let scope = CollectScope::primary(request.min_size_bytes, file_type, None);
            collect_from_store(primary, &scope, &mut buckets);
        }
    }

    // 同一体积桶内按路径去重，避免主索引与外置挂载子路径重叠时重复计入同一文件；同时丢弃单文件桶。
    let mut total_candidates = 0u64;
    buckets.retain(|_, list| {
        if list.len() < 2 {
            return false;
        }
        let mut seen_paths = HashSet::with_capacity(list.len());
        list.retain(|item| seen_paths.insert(item.path.clone()));
        if list.len() >= 2 {
            total_candidates += list.len() as u64;
            true
        } else {
            false
        }
    });

    Ok(CollectedCandidates {
        buckets,
        total_candidates,
        skipped_offline_volumes,
    })
}
