use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::compact_index::split_path;
use crate::indexer::IndexStore;
use crate::path_utils::{normalize_lexical, path_starts_with_ci};
use crate::search::filter::FileType;
use crate::volume_manager::{VolumeCoordinator, VolumeShardSnapshot};

#[cfg(test)]
mod tests;

/// 大文件清理查询请求参数：支持整卷多选或限定目录范围，按最小体积与文件分类过滤，并仅在内存中聚合 Top-K 结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeFilesRequest {
    pub include_primary: bool,
    pub volume_ids: Vec<String>,
    /// 指定目录范围；非空时优先生效，覆盖 `include_primary` 与 `volume_ids` 卷范围选择。
    pub scope_path: Option<String>,
    pub min_size_bytes: u64,
    pub category: Option<String>,
    pub max_results: u32,
}

/// 单个大文件条目（直接由内存索引条目物化，零磁盘 I/O）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeFileItem {
    pub path: String,
    pub name: String,
    pub parent: String,
    pub extension: String,
    pub size: u64,
    pub modified: u64,
    pub created_at: u64,
    pub volume_id: Option<String>,
    pub volume_name: Option<String>,
}

/// 单个文件分类下的数量与总字节数统计。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LargeFilesCategoryStat {
    pub count: u64,
    pub bytes: u64,
}

/// 当前作用域与最小体积阈值下各分类的文件数及空间占用分布。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LargeFilesCategoryBreakdown {
    pub all: LargeFilesCategoryStat,
    pub video: LargeFilesCategoryStat,
    pub audio: LargeFilesCategoryStat,
    pub image: LargeFilesCategoryStat,
    pub document: LargeFilesCategoryStat,
    pub archive: LargeFilesCategoryStat,
    pub code: LargeFilesCategoryStat,
    pub other: LargeFilesCategoryStat,
}

/// 大文件查询统计汇总。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LargeFilesStats {
    pub matched_files: u64,
    pub matched_bytes: u64,
    pub truncated_count: u64,
    pub skipped_offline_volumes: u64,
    pub duration_ms: u64,
    pub categories: LargeFilesCategoryBreakdown,
}

/// 大文件纯内存查询结果报告。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeFilesReport {
    pub items: Vec<LargeFileItem>,
    pub stats: LargeFilesStats,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LargeFilesError {
    InvalidCategory(String),
    ScopeVolumeOffline(String),
}

impl std::fmt::Display for LargeFilesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCategory(cat) => write!(f, "不支持的大文件分类：{cat}"),
            Self::ScopeVolumeOffline(path) => {
                write!(f, "目标目录所在卷当前处于离线或未挂载状态，无法查询：{path}")
            }
        }
    }
}

struct QuerySource<'a> {
    store: &'a IndexStore,
    volume_id: Option<&'a str>,
    volume_name: Option<&'a str>,
    is_primary: bool,
}

/// 在最小堆 `BinaryHeap<Reverse<RankedLargeFile>>` 中维持更优排序：
/// `size` 越大越靠前；同体积下 `path` 字典序越小越靠前，因此堆顶始终是待淘汰的最弱条目。
#[derive(Clone, Debug, Eq, PartialEq)]
struct RankedLargeFile {
    item: LargeFileItem,
}

impl Ord for RankedLargeFile {
    fn cmp(&self, other: &Self) -> Ordering {
        self.item
            .size
            .cmp(&other.item.size)
            .then_with(|| other.item.path.cmp(&self.item.path))
    }
}

impl PartialOrd for RankedLargeFile {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConcreteCategory {
    Video,
    Audio,
    Image,
    Document,
    Archive,
    Code,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CategoryFilter {
    Video,
    Audio,
    Media,
    Image,
    Document,
    Archive,
    Code,
    Other,
}

fn parse_category_filter(category: Option<&str>) -> Result<Option<CategoryFilter>, LargeFilesError> {
    let Some(raw) = category.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.eq_ignore_ascii_case("all") {
        Ok(None)
    } else if raw.eq_ignore_ascii_case("video") {
        Ok(Some(CategoryFilter::Video))
    } else if raw.eq_ignore_ascii_case("audio") {
        Ok(Some(CategoryFilter::Audio))
    } else if raw.eq_ignore_ascii_case("media") {
        Ok(Some(CategoryFilter::Media))
    } else if raw.eq_ignore_ascii_case("img")
        || raw.eq_ignore_ascii_case("image")
        || raw.eq_ignore_ascii_case("pic")
    {
        Ok(Some(CategoryFilter::Image))
    } else if raw.eq_ignore_ascii_case("doc") || raw.eq_ignore_ascii_case("document") {
        Ok(Some(CategoryFilter::Document))
    } else if raw.eq_ignore_ascii_case("archive") || raw.eq_ignore_ascii_case("zip") {
        Ok(Some(CategoryFilter::Archive))
    } else if raw.eq_ignore_ascii_case("code") || raw.eq_ignore_ascii_case("dev") {
        Ok(Some(CategoryFilter::Code))
    } else if raw.eq_ignore_ascii_case("other") {
        Ok(Some(CategoryFilter::Other))
    } else {
        // 包含 folder / dir 以及未知标识均视为非法文件分类。
        Err(LargeFilesError::InvalidCategory(raw.to_string()))
    }
}

fn clean_scope_prefix(raw: &str) -> PathBuf {
    normalize_lexical(Path::new(raw.trim()))
}

fn effective_shard_root(shard: &VolumeShardSnapshot) -> Option<PathBuf> {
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

fn normalize_parent_dir(raw_parent: &str) -> &str {
    if raw_parent.len() > 1 {
        raw_parent.strip_suffix('/').unwrap_or(raw_parent)
    } else {
        raw_parent
    }
}

fn classify_extension_lowercase(ext_lower: &str) -> ConcreteCategory {
    if matches!(
        ext_lower,
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "flv" | "wmv" | "ts"
    ) {
        ConcreteCategory::Video
    } else if matches!(
        ext_lower,
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "aiff" | "wma"
    ) {
        ConcreteCategory::Audio
    } else if FileType::Image.matches(false, ext_lower) {
        ConcreteCategory::Image
    } else if FileType::Document.matches(false, ext_lower) {
        ConcreteCategory::Document
    } else if FileType::Archive.matches(false, ext_lower) {
        ConcreteCategory::Archive
    } else if FileType::Code.matches(false, ext_lower) {
        ConcreteCategory::Code
    } else {
        ConcreteCategory::Other
    }
}

fn classify_extension(ext: &str) -> ConcreteCategory {
    if !ext.bytes().any(|b| b.is_ascii_uppercase()) {
        return classify_extension_lowercase(ext);
    }
    if ext.len() <= 16 {
        let mut stack = [0u8; 16];
        for (dst, src) in stack.iter_mut().zip(ext.bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&stack[..ext.len()]) {
            return classify_extension_lowercase(lower);
        }
    }
    classify_extension_lowercase(&ext.to_ascii_lowercase())
}

fn category_matches(matched: ConcreteCategory, filter: CategoryFilter) -> bool {
    match filter {
        CategoryFilter::Video => matched == ConcreteCategory::Video,
        CategoryFilter::Audio => matched == ConcreteCategory::Audio,
        CategoryFilter::Media => {
            matches!(matched, ConcreteCategory::Video | ConcreteCategory::Audio)
        }
        CategoryFilter::Image => matched == ConcreteCategory::Image,
        CategoryFilter::Document => matched == ConcreteCategory::Document,
        CategoryFilter::Archive => matched == ConcreteCategory::Archive,
        CategoryFilter::Code => matched == ConcreteCategory::Code,
        CategoryFilter::Other => matched == ConcreteCategory::Other,
    }
}

fn add_category_stat(stat: &mut LargeFilesCategoryStat, bytes: u64) {
    stat.count += 1;
    stat.bytes = stat.bytes.saturating_add(bytes);
}

fn record_category_stat(
    breakdown: &mut LargeFilesCategoryBreakdown,
    cat: ConcreteCategory,
    bytes: u64,
) {
    add_category_stat(&mut breakdown.all, bytes);
    match cat {
        ConcreteCategory::Video => add_category_stat(&mut breakdown.video, bytes),
        ConcreteCategory::Audio => add_category_stat(&mut breakdown.audio, bytes),
        ConcreteCategory::Image => add_category_stat(&mut breakdown.image, bytes),
        ConcreteCategory::Document => add_category_stat(&mut breakdown.document, bytes),
        ConcreteCategory::Archive => add_category_stat(&mut breakdown.archive, bytes),
        ConcreteCategory::Code => add_category_stat(&mut breakdown.code, bytes),
        ConcreteCategory::Other => add_category_stat(&mut breakdown.other, bytes),
    }
}

struct ResolvedSources<'a> {
    scope_prefix: Option<PathBuf>,
    sources: Vec<QuerySource<'a>>,
    collected_shard_roots: Vec<PathBuf>,
    skipped_offline_volumes: u64,
}

fn resolve_sources<'a>(
    primary: &'a IndexStore,
    shards: &'a [VolumeShardSnapshot],
    request: &LargeFilesRequest,
) -> Result<ResolvedSources<'a>, LargeFilesError> {
    let mut sources = Vec::new();
    let mut collected_shard_roots = Vec::new();
    let mut skipped_offline_volumes = 0u64;

    if let Some(raw_scope) = request
        .scope_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let scope_prefix = clean_scope_prefix(raw_scope);
        let mut matched_offline_covering_shard = false;
        let mut covered_by_online_shard = false;

        // 优先收集卷分片再扫描主索引，确保重叠挂载路径优先保留外置/网络卷归属元数据且不重复统计。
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
                    collected_shard_roots.push(shard_root);
                    sources.push(QuerySource {
                        store: &shard.store,
                        volume_id: Some(&shard.volume_id),
                        volume_name: Some(&shard.display_name),
                        is_primary: false,
                    });
                }
            } else if shard_within_scope {
                if shard.is_offline {
                    skipped_offline_volumes += 1;
                } else {
                    collected_shard_roots.push(shard_root);
                    sources.push(QuerySource {
                        store: &shard.store,
                        volume_id: Some(&shard.volume_id),
                        volume_name: Some(&shard.display_name),
                        is_primary: false,
                    });
                }
            }
        }

        if matched_offline_covering_shard && !covered_by_online_shard {
            return Err(LargeFilesError::ScopeVolumeOffline(
                scope_prefix.to_string_lossy().into_owned(),
            ));
        }

        if !covered_by_online_shard {
            sources.push(QuerySource {
                store: primary,
                volume_id: None,
                volume_name: None,
                is_primary: true,
            });
        }

        Ok(ResolvedSources {
            scope_prefix: Some(scope_prefix),
            sources,
            collected_shard_roots,
            skipped_offline_volumes,
        })
    } else {
        let requested: HashSet<&str> = request.volume_ids.iter().map(String::as_str).collect();
        for shard in shards {
            if !requested.contains(shard.volume_id.as_str()) {
                continue;
            }
            if shard.is_offline {
                skipped_offline_volumes += 1;
                continue;
            }
            if let Some(root) = effective_shard_root(shard) {
                collected_shard_roots.push(root);
            }
            sources.push(QuerySource {
                store: &shard.store,
                volume_id: Some(&shard.volume_id),
                volume_name: Some(&shard.display_name),
                is_primary: false,
            });
        }

        if request.include_primary {
            sources.push(QuerySource {
                store: primary,
                volume_id: None,
                volume_name: None,
                is_primary: true,
            });
        }

        Ok(ResolvedSources {
            scope_prefix: None,
            sources,
            collected_shard_roots,
            skipped_offline_volumes,
        })
    }
}

/// 从主索引与已启用卷分片纯内存聚合体积最大的文件列表，全程零磁盘 I/O、零内容读取。
pub fn query_large_files(
    primary: &IndexStore,
    volumes: &VolumeCoordinator,
    request: &LargeFilesRequest,
) -> Result<LargeFilesReport, String> {
    let shards = volumes.volume_shard_snapshots();
    query_large_files_with_inputs(primary, &shards, request).map_err(|err| err.to_string())
}

pub(crate) fn query_large_files_with_inputs(
    primary: &IndexStore,
    shards: &[VolumeShardSnapshot],
    request: &LargeFilesRequest,
) -> Result<LargeFilesReport, LargeFilesError> {
    let started = Instant::now();
    let category_filter = parse_category_filter(request.category.as_deref())?;
    let ResolvedSources {
        scope_prefix,
        sources,
        collected_shard_roots,
        skipped_offline_volumes,
    } = resolve_sources(primary, shards, request)?;

    let limit = request.max_results as usize;
    let mut heap: BinaryHeap<Reverse<RankedLargeFile>> = if limit > 0 {
        BinaryHeap::with_capacity(limit)
    } else {
        BinaryHeap::new()
    };
    let mut unbounded: Vec<LargeFileItem> = Vec::new();

    let mut stats = LargeFilesStats {
        skipped_offline_volumes,
        ..LargeFilesStats::default()
    };

    let mut full_path = String::new();
    for source in sources {
        let need_overlap_check = source.is_primary && !collected_shard_roots.is_empty();
        let guard = source.store.read();

        for (_, view) in guard.iter() {
            if view.is_dir || view.size == 0 || view.size < request.min_size_bytes {
                continue;
            }

            let mut path_built = false;
            if scope_prefix.is_some() || need_overlap_check {
                view.path_into(&mut full_path);
                path_built = true;

                if let Some(prefix) = scope_prefix.as_deref() {
                    if !path_starts_with_ci(Path::new(&full_path), prefix) {
                        continue;
                    }
                }

                if need_overlap_check
                    && collected_shard_roots
                        .iter()
                        .any(|root| path_starts_with_ci(Path::new(&full_path), root))
                {
                    continue;
                }
            }

            let matched_cat = classify_extension(view.extension);
            record_category_stat(&mut stats.categories, matched_cat, view.size);

            if let Some(filter) = category_filter {
                if !category_matches(matched_cat, filter) {
                    continue;
                }
            }

            stats.matched_files += 1;
            stats.matched_bytes = stats.matched_bytes.saturating_add(view.size);

            if limit > 0 && heap.len() >= limit {
                let worst_size = heap.peek().expect("non-empty heap").0.item.size;
                if view.size < worst_size {
                    continue;
                }
                if view.size == worst_size {
                    if !path_built {
                        view.path_into(&mut full_path);
                        path_built = true;
                    }
                    let worst_path = heap.peek().expect("non-empty heap").0.item.path.as_str();
                    if full_path.as_str() >= worst_path {
                        continue;
                    }
                }
            }

            if !path_built {
                view.path_into(&mut full_path);
            }
            let parent_cow;
            let raw_parent = match view.raw_path() {
                Some(_) => split_path(&full_path).0,
                None => {
                    parent_cow = view.parent_cow();
                    parent_cow.as_ref()
                }
            };
            let parent = normalize_parent_dir(raw_parent);
            let item = LargeFileItem {
                path: full_path.clone(),
                name: view.name.to_string(),
                parent: parent.to_string(),
                extension: view.extension.to_string(),
                size: view.size,
                modified: view.modified,
                created_at: view.created_at,
                volume_id: source.volume_id.map(ToOwned::to_owned),
                volume_name: source.volume_name.map(ToOwned::to_owned),
            };

            if limit == 0 {
                unbounded.push(item);
            } else if heap.len() < limit {
                heap.push(Reverse(RankedLargeFile { item }));
            } else {
                let mut slot = heap.peek_mut().expect("non-empty heap");
                slot.0 = RankedLargeFile { item };
            }
        }
    }

    let mut items: Vec<LargeFileItem> = if limit == 0 {
        unbounded
    } else {
        heap.into_iter().map(|entry| entry.0.item).collect()
    };

    items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));

    // 防御多个自定义分片本身存在挂载嵌套时的极端重叠。
    if items.len() > 1 {
        let mut seen = HashSet::with_capacity(items.len());
        items.retain(|item| seen.insert(item.path.clone()));
    }

    stats.truncated_count = stats.matched_files.saturating_sub(items.len() as u64);
    stats.duration_ms = started.elapsed().as_millis() as u64;

    Ok(LargeFilesReport { items, stats })
}
