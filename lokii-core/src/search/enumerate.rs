//! CLI 分页、无状态 Keyset 游标与短读锁分块流式枚举通道。
//!
//! 将 CLI 的深翻页（`--cursor`）、全量流式导出（`--all`）与零物化计数（`--count`）
//! 隔离在此模块，复用既有的 `QueryPlan` 与 `CompiledRecordFilter`，同时避免修改 GUI
//! 首屏 Top-K 检索热路径的内部循环。

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::io;

use serde::{Deserialize, Serialize};

use crate::compact_index::{CompactIndex, EntryId};
use crate::indexer::{FileEntry, IndexStore};
use crate::search::filter::CompiledRecordFilter;
use crate::search::query::alias_index::localized_aliases_for;
use crate::search::query::path_query;
use crate::search::query::plan::{sort_key_for_entry, QueryPlan};
use crate::search::{
    search_shards, CaseSensitivity, QueryFilter, SearchMode, SearchRequest, SearchShard,
    SearchSort,
};
use crate::volume_manager::VolumeCoordinator;

/// 显式 `--limit` 允许的独立 CLI 单页上限，与 GUI `config.index.max_results` 解耦。
pub const CLI_MAX_PAGE_LIMIT: usize = 10_000;
/// 流式全量枚举默认安全保护上限；`max_results = Some(0)` 表示不设数量上限。
pub const DEFAULT_STREAM_MAX_RESULTS: usize = 1_000_000;
/// NDJSON 流式写回每批次条数，平衡吞吐、首包延迟与内存占用。
pub const STREAM_BATCH_SIZE: usize = 512;
/// 纯过滤流式枚举单轮持有索引读锁扫描的最大记录槽位数；到达后立刻放锁避免阻塞增量写入。
pub(crate) const CHUNK_SCAN_ORDINALS: usize = 8_192;
/// 带正文词元等复杂查询在服务端续页或流式收集时的最大扫描保护上限。
pub(crate) const COMPLEX_SCAN_CAP: usize = 500_000;

/// 专用于 `query.sock` 与 CLI 的排序策略，兼容既有的 7 种 `SearchSort` 并新增纯路径字典序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuerySort {
    #[default]
    Relevance,
    PathAsc,
    SizeDesc,
    SizeAsc,
    ModifiedDesc,
    ModifiedAsc,
    CreatedDesc,
    CreatedAsc,
}

impl QuerySort {
    #[inline]
    pub fn to_search_sort(self) -> Option<SearchSort> {
        match self {
            Self::Relevance => Some(SearchSort::Relevance),
            Self::PathAsc => None,
            Self::SizeDesc => Some(SearchSort::SizeDesc),
            Self::SizeAsc => Some(SearchSort::SizeAsc),
            Self::ModifiedDesc => Some(SearchSort::ModifiedDesc),
            Self::ModifiedAsc => Some(SearchSort::ModifiedAsc),
            Self::CreatedDesc => Some(SearchSort::CreatedDesc),
            Self::CreatedAsc => Some(SearchSort::CreatedAsc),
        }
    }

    #[inline]
    pub fn from_search_sort(sort: SearchSort) -> Self {
        match sort {
            SearchSort::Relevance => Self::Relevance,
            SearchSort::SizeDesc => Self::SizeDesc,
            SearchSort::SizeAsc => Self::SizeAsc,
            SearchSort::ModifiedDesc => Self::ModifiedDesc,
            SearchSort::ModifiedAsc => Self::ModifiedAsc,
            SearchSort::CreatedDesc => Self::CreatedDesc,
            SearchSort::CreatedAsc => Self::CreatedAsc,
        }
    }

    #[inline]
    pub fn sort_key_for_entry(self, entry: &FileEntry) -> u64 {
        match self.to_search_sort() {
            Some(sort) if sort != SearchSort::Relevance => sort_key_for_entry(entry, sort),
            _ => 0,
        }
    }
}

#[inline]
fn normalize_score_f64(score: f64) -> f64 {
    if score == 0.0 {
        0.0
    } else {
        score
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysetCursor {
    pub v: u8,
    pub query_hash: u64,
    pub sort: QuerySort,
    pub score_bits: u64,
    pub sort_key: u64,
    pub name: String,
    pub path: String,
}

impl KeysetCursor {
    pub const VERSION: u8 = 1;

    pub fn from_entry(entry: &FileEntry, score: f64, sort: QuerySort, query_hash: u64) -> Self {
        Self {
            v: Self::VERSION,
            query_hash,
            sort,
            score_bits: normalize_score_f64(score).to_bits(),
            sort_key: sort.sort_key_for_entry(entry),
            name: entry.name.clone(),
            path: entry.path.clone(),
        }
    }

    pub fn encode(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        base64url_encode(&bytes)
    }

    pub fn decode(token: &str) -> Result<Self, String> {
        let decoded = base64url_decode(token.trim())
            .map_err(|msg| format!("invalid cursor encoding: {msg}"))?;
        let cursor: Self = serde_json::from_slice(&decoded)
            .map_err(|err| format!("invalid cursor payload: {err}"))?;
        if cursor.v != Self::VERSION {
            return Err(format!("unsupported cursor version {}", cursor.v));
        }
        Ok(cursor)
    }

    #[inline]
    pub fn is_strictly_after(&self, entry: &FileEntry, score: f64) -> bool {
        let candidate_score_bits = normalize_score_f64(score).to_bits();
        let candidate_sort_key = self.sort.sort_key_for_entry(entry);
        cmp_key_parts(
            self.sort,
            self.score_bits,
            self.sort_key,
            &self.name,
            &self.path,
            candidate_score_bits,
            candidate_sort_key,
            &entry.name,
            &entry.path,
        ) == Ordering::Less
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn cmp_key_parts(
    sort: QuerySort,
    left_score_bits: u64,
    left_sort_key: u64,
    left_name: &str,
    left_path: &str,
    right_score_bits: u64,
    right_sort_key: u64,
    right_name: &str,
    right_path: &str,
) -> Ordering {
    match sort {
        QuerySort::PathAsc => left_path.cmp(right_path),
        QuerySort::Relevance => {
            let ls = normalize_score_f64(f64::from_bits(left_score_bits));
            let rs = normalize_score_f64(f64::from_bits(right_score_bits));
            rs.total_cmp(&ls)
                .then_with(|| left_name.cmp(right_name))
                .then_with(|| left_path.cmp(right_path))
        }
        QuerySort::SizeDesc
        | QuerySort::SizeAsc
        | QuerySort::ModifiedDesc
        | QuerySort::ModifiedAsc
        | QuerySort::CreatedDesc
        | QuerySort::CreatedAsc => right_sort_key
            .cmp(&left_sort_key)
            .then_with(|| left_name.cmp(right_name))
            .then_with(|| left_path.cmp(right_path)),
    }
}

/// 按规范化请求参数计算 64 位 FNV-1a 指纹；使用长度定界防止字段拼接歧义。
#[allow(clippy::too_many_arguments)]
pub fn compute_query_hash(
    query: &str,
    mode: SearchMode,
    case_sensitivity: CaseSensitivity,
    include_offline: bool,
    effective_sort: QuerySort,
    match_path: bool,
    scope: Option<&str>,
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed_bytes = |bytes: &[u8]| {
        for &b in &(bytes.len() as u64).to_le_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };

    feed_bytes(query.as_bytes());
    feed_bytes(enum_wire_tag(&mode).as_bytes());
    feed_bytes(enum_wire_tag(&case_sensitivity).as_bytes());
    feed_bytes(&[u8::from(include_offline)]);
    feed_bytes(enum_wire_tag(&effective_sort).as_bytes());
    feed_bytes(&[u8::from(match_path)]);
    let normalized_scope = scope.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("");
    feed_bytes(normalized_scope.as_bytes());
    hash
}

fn enum_wire_tag<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// 待扫描索引分片的轻量句柄：脱离 Coordinator 锁持有，按需短暂借用分片读锁。
#[derive(Clone)]
pub struct ShardHandle {
    pub store: IndexStore,
    pub configured_path: Option<String>,
    pub active_path: Option<String>,
    pub volume_name: Option<String>,
    pub is_offline: bool,
}

impl ShardHandle {
    pub fn primary(store: IndexStore) -> Self {
        Self {
            store,
            configured_path: None,
            active_path: None,
            volume_name: None,
            is_offline: false,
        }
    }

    fn supports_localized_aliases(&self) -> bool {
        self.volume_name.is_none() && !self.is_offline
    }

    fn context<'a>(&self, index: &'a CompactIndex) -> crate::search::query::plan::ShardContext<'a> {
        crate::search::query::plan::ShardContext::from_parts(
            index,
            self.configured_path.as_deref(),
            self.active_path.as_deref(),
            self.supports_localized_aliases(),
        )
    }
}

/// 收集本次检索需参与的活跃分片列表（无 Coordinator 锁长时间占用）。
pub fn collect_shards(
    primary: &IndexStore,
    coordinator: Option<&VolumeCoordinator>,
    include_offline: bool,
) -> Vec<ShardHandle> {
    let mut shards = vec![ShardHandle::primary(primary.clone())];
    if let Some(coord) = coordinator {
        for snap in coord.volume_shard_snapshots() {
            if !include_offline && snap.is_offline {
                continue;
            }
            shards.push(ShardHandle {
                store: snap.store,
                configured_path: Some(snap.configured_path),
                active_path: Some(snap.active_configured_path),
                volume_name: Some(snap.display_name),
                is_offline: snap.is_offline,
            });
        }
    }
    shards
}

#[derive(Debug, Clone)]
pub struct EnumerateRequest {
    pub q: String,
    pub mode: SearchMode,
    pub limit: usize,
    pub case_sensitivity: CaseSensitivity,
    pub include_offline: bool,
    pub sort: Option<QuerySort>,
    pub match_path: bool,
    pub scope: Option<String>,
    pub cursor: Option<String>,
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct PageOutcome {
    pub results: Vec<FileEntry>,
    pub offline_indices: Vec<usize>,
    pub display_names: HashMap<usize, String>,
    pub is_case_sensitive: bool,
    pub effective_mode: SearchMode,
    pub effective_sort: QuerySort,
    pub has_more: bool,
    pub truncated: bool,
    pub next_cursor: Option<String>,
    pub error: Option<String>,
}

impl PageOutcome {
    fn error(
        msg: String,
        effective_mode: SearchMode,
        effective_sort: QuerySort,
        is_case_sensitive: bool,
    ) -> Self {
        Self {
            results: Vec::new(),
            offline_indices: Vec::new(),
            display_names: HashMap::new(),
            is_case_sensitive,
            effective_mode,
            effective_sort,
            has_more: false,
            truncated: false,
            next_cursor: None,
            error: Some(msg),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CountOutcome {
    pub total_count: usize,
    pub truncated: bool,
    pub is_case_sensitive: bool,
    pub effective_mode: SearchMode,
    pub effective_sort: QuerySort,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StreamBatch {
    pub results: Vec<FileEntry>,
    pub offline_indices: Vec<usize>,
    pub display_names: HashMap<usize, String>,
}

#[derive(Debug, Clone)]
pub struct StreamSummary {
    pub emitted: usize,
    pub truncated: bool,
    pub has_more: bool,
    pub is_case_sensitive: bool,
    pub effective_mode: SearchMode,
    pub effective_sort: Option<QuerySort>,
    pub error: Option<String>,
}

#[derive(Clone)]
struct EnumeratedRow {
    entry: FileEntry,
    score: f64,
    is_offline: bool,
    display_name: Option<String>,
}

#[derive(Clone)]
struct HeapRow {
    sort: QuerySort,
    score_bits: u64,
    sort_key: u64,
    entry: FileEntry,
    is_offline: bool,
    display_name: Option<String>,
}

impl HeapRow {
    fn from_enumerated(sort: QuerySort, row: EnumeratedRow) -> Self {
        let score_bits = normalize_score_f64(row.score).to_bits();
        let sort_key = sort.sort_key_for_entry(&row.entry);
        Self {
            sort,
            score_bits,
            sort_key,
            entry: row.entry,
            is_offline: row.is_offline,
            display_name: row.display_name,
        }
    }

    fn into_enumerated(self) -> EnumeratedRow {
        EnumeratedRow {
            entry: self.entry,
            score: f64::from_bits(self.score_bits),
            is_offline: self.is_offline,
            display_name: self.display_name,
        }
    }
}

impl PartialEq for HeapRow {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for HeapRow {}

impl PartialOrd for HeapRow {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapRow {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap 为大顶堆：让页面靠后的元素为 Ordering::Greater，使其始终处于堆顶便于淘汰。
        cmp_key_parts(
            self.sort,
            self.score_bits,
            self.sort_key,
            &self.entry.name,
            &self.entry.path,
            other.score_bits,
            other.sort_key,
            &other.entry.name,
            &other.entry.path,
        )
    }
}

fn pack_enumerated_rows(
    rows: Vec<EnumeratedRow>,
) -> (Vec<FileEntry>, Vec<usize>, HashMap<usize, String>) {
    let mut results = Vec::with_capacity(rows.len());
    let mut offline_indices = Vec::new();
    let mut display_names = HashMap::new();
    for (idx, row) in rows.into_iter().enumerate() {
        if row.is_offline {
            offline_indices.push(idx);
        }
        if let Some(dn) = row.display_name {
            display_names.insert(idx, dn);
        }
        results.push(row.entry);
    }
    (results, offline_indices, display_names)
}

fn normalize_effective_query(q: &str, scope: Option<&str>) -> String {
    let trimmed_q = q.trim();
    if trimmed_q.is_empty() && scope.is_some_and(|s| !s.trim().is_empty()) {
        "*".to_string()
    } else {
        q.to_string()
    }
}

fn normalized_scope(scope: Option<&str>) -> Option<String> {
    scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn build_plan_for_shards(
    shards: &[ShardHandle],
    effective_q: &str,
    req: &EnumerateRequest,
    requested_query_sort: QuerySort,
    normalized_scope: Option<String>,
) -> (QueryPlan, QuerySort) {
    let filter = QueryFilter {
        scope_dir: normalized_scope,
        ..Default::default()
    };
    let search_sort = requested_query_sort.to_search_sort().unwrap_or_default();
    let plan = {
        let guards: Vec<_> = shards.iter().map(|s| s.store.read()).collect();
        QueryPlan::build(
            effective_q,
            req.mode,
            &filter,
            req.case_sensitivity,
            search_sort,
            req.match_path,
            true,
            |ext| guards.iter().any(|guard| guard.extension_id(ext).is_some()),
        )
    };
    let effective_sort = if requested_query_sort == QuerySort::PathAsc {
        QuerySort::PathAsc
    } else {
        QuerySort::from_search_sort(plan.effective_sort)
    };
    (plan, effective_sort)
}

/// 判定查询是否属于可直扫 `CompactIndex` + `CompiledRecordFilter` 的纯过滤 / `*` 枚举。
pub(crate) fn is_pure_filter_enumeration(plan: &QueryPlan) -> bool {
    if plan.disjunction.is_some()
        || matches!(plan.effective_mode, SearchMode::Regex | SearchMode::Fuzzy)
        || plan.full_path_active
    {
        return false;
    }
    if let Some(pq) = &plan.base_path_query {
        if !pq.path_candidates.is_empty()
            || pq.path_pattern.is_some()
            || !pq.name_terms.is_empty()
            || pq.raw_dir_pattern.is_some()
            || pq.extension.is_some()
            || pq.is_dir_only
            || pq.is_absolute_prefix
        {
            return false;
        }
    }
    let mut wildcard_count = 0usize;
    for tok in &plan.parsed.positive_tokens {
        if tok.negated || tok.text.is_empty() {
            continue;
        }
        if tok.quoted {
            return false;
        }
        if tok.text.starts_with("in:") {
            continue;
        }
        if tok.text == "*" && !tok.had_escaped_meta {
            wildcard_count += 1;
            if wildcard_count > 1 {
                return false;
            }
            continue;
        }
        return false;
    }
    wildcard_count == 1
        || plan.effective_filter.has_explicit_type_all
        || plan.effective_filter.has_positive_constraint()
        || !plan.root_scope_candidates.is_empty()
        || !path_query::build_scope_candidates_from_tokens(&plan.parsed.positive_tokens).is_empty()
}

fn compile_pure_filter_for_shard(
    read: &CompactIndex,
    plan: &QueryPlan,
    shard: &ShardHandle,
) -> CompiledRecordFilter {
    let inline_scopes = path_query::build_scope_candidates_from_tokens(&plan.parsed.positive_tokens);
    shard.context(read).compile_filter(
        &plan.effective_filter,
        plan.is_case_sensitive,
        &inline_scopes,
        &plan.root_scope_candidates,
    )
}

fn run_existing_search_shards(
    shards: &[ShardHandle],
    req: &EnumerateRequest,
    effective_q: &str,
    scope: Option<String>,
    sort: SearchSort,
    limit: usize,
) -> crate::search::SearchOutcome<crate::search::MultiSearchResult> {
    let filter = QueryFilter {
        scope_dir: scope,
        ..Default::default()
    };
    let search_req = SearchRequest {
        query: effective_q,
        mode: req.mode,
        filter,
        case_sensitivity: req.case_sensitivity,
        max_results: limit,
        sort,
        match_path: req.match_path,
    };
    let guards: Vec<_> = shards.iter().map(|s| s.store.read()).collect();
    let search_shards_vec: Vec<SearchShard<'_>> = shards
        .iter()
        .zip(guards.iter())
        .map(|(s, g)| SearchShard {
            index: g,
            configured_path: s.configured_path.as_deref(),
            active_path: s.active_path.as_deref(),
            volume_name: s.volume_name.as_deref(),
            is_offline: s.is_offline,
        })
        .collect();
    search_shards(&search_shards_vec, &search_req, req.include_offline)
}

fn for_each_matching_zone_ordinal(
    read: &CompactIndex,
    filter: &CompiledRecordFilter,
    mut on_match: impl FnMut(usize),
) {
    let store = read.record_store();
    let passthrough = filter.is_passthrough();
    let total = store.len();
    for (z_idx, zone) in read.record_zones().iter().enumerate() {
        if !zone.has_live || (!passthrough && !filter.may_match_zone(zone)) {
            continue;
        }
        for ordinal in crate::compact_index::RecordZone::ordinal_range(z_idx, total) {
            let Some(hot) = store.get_hot(ordinal) else {
                continue;
            };
            if passthrough || filter.matches_hot_in(read, store, ordinal, hot, None) {
                on_match(ordinal);
            }
        }
    }
}

fn scan_pure_filter_rows(
    shards: &[ShardHandle],
    plan: &QueryPlan,
    cursor: Option<&KeysetCursor>,
    mut on_row: impl FnMut(EnumeratedRow),
) {
    for shard in shards {
        let read = shard.store.read();
        let filter = compile_pure_filter_for_shard(&read, plan, shard);
        for_each_matching_zone_ordinal(&read, &filter, |ordinal| {
            let Some(row) = materialize_with_alias(&read, ordinal, shard) else {
                return;
            };
            if cursor.is_some_and(|c| !c.is_strictly_after(&row.entry, row.score)) {
                return;
            }
            on_row(row);
        });
    }
}

fn collect_pure_filter_top_k(
    shards: &[ShardHandle],
    plan: &QueryPlan,
    sort: QuerySort,
    cursor: Option<&KeysetCursor>,
    limit: usize,
) -> (Vec<EnumeratedRow>, bool) {
    let heap_cap = limit.saturating_add(1);
    let mut heap: BinaryHeap<HeapRow> = BinaryHeap::with_capacity(heap_cap.min(65_536));
    scan_pure_filter_rows(shards, plan, cursor, |row| {
        let heap_row = HeapRow::from_enumerated(sort, row);
        if heap.len() < heap_cap {
            heap.push(heap_row);
        } else if let Some(mut worst) = heap.peek_mut() {
            if heap_row < *worst {
                *worst = heap_row;
            }
        }
    });
    let sorted = heap.into_sorted_vec();
    let has_more = sorted.len() > limit;
    let rows = sorted
        .into_iter()
        .take(limit)
        .map(HeapRow::into_enumerated)
        .collect();
    (rows, has_more)
}

fn validate_and_decode_cursor(
    cursor_token: Option<&str>,
    query_hash: u64,
    effective_sort: QuerySort,
) -> Result<Option<KeysetCursor>, String> {
    let Some(raw) = cursor_token else {
        return Ok(None);
    };
    let cursor = KeysetCursor::decode(raw)?;
    if cursor.sort != effective_sort {
        return Err(format!(
            "cursor sort mismatch: cursor expects {:?}, request resolves to {:?}",
            cursor.sort, effective_sort
        ));
    }
    if cursor.query_hash != query_hash {
        return Err("cursor does not match current query parameters".to_string());
    }
    Ok(Some(cursor))
}

fn materialize_with_alias(
    read: &CompactIndex,
    ord: usize,
    shard: &ShardHandle,
) -> Option<EnumeratedRow> {
    let view = read.view(EntryId(ord))?;
    let entry = view.materialize();
    let display_name = if shard.supports_localized_aliases() {
        let alias_index = localized_aliases_for(read);
        alias_index
            .display_name_for_path(&entry.path)
            .map(str::to_owned)
    } else {
        None
    };
    Some(EnumeratedRow {
        entry,
        score: 0.0,
        is_offline: shard.is_offline,
        display_name,
    })
}

/// 分页查询统一入口（支持第 1 页快路径、`--cursor` 续取与 `path_asc` 排序）。
pub fn execute_page(shards: &[ShardHandle], req: &EnumerateRequest) -> PageOutcome {
    if req.limit == 0 {
        return PageOutcome::error(
            "limit must be >= 1".to_string(),
            req.mode,
            req.sort.unwrap_or_default(),
            false,
        );
    }

    let scope = normalized_scope(req.scope.as_deref());
    let effective_q = normalize_effective_query(&req.q, scope.as_deref());
    let requested_query_sort = req.sort.unwrap_or_default();
    let (plan, effective_sort) =
        build_plan_for_shards(shards, &effective_q, req, requested_query_sort, scope.clone());
    let query_hash = compute_query_hash(
        &effective_q,
        req.mode,
        req.case_sensitivity,
        req.include_offline,
        effective_sort,
        req.match_path,
        scope.as_deref(),
    );

    if let Some(Err(err)) = &plan.compiled_regex {
        return PageOutcome::error(
            err.clone(),
            plan.effective_mode,
            effective_sort,
            plan.is_case_sensitive,
        );
    }

    let decoded_cursor =
        match validate_and_decode_cursor(req.cursor.as_deref(), query_hash, effective_sort) {
            Ok(c) => c,
            Err(err) => {
                return PageOutcome::error(
                    err,
                    plan.effective_mode,
                    effective_sort,
                    plan.is_case_sensitive,
                );
            }
        };

    // 路径 1：非 PathAsc 的首页先请求 limit + 1 条，检查是否还有下一页。
    if decoded_cursor.is_none() && effective_sort != QuerySort::PathAsc {
        // 分片内部按索引序号截断同名同分项，合并结果和游标则按完整路径排序。
        // 仅在首屏边界出现并列时扩大候选集，避免下一页跳过路径靠前的文件。
        let mut probe_limit = req.limit.saturating_add(1);
        let outcome = loop {
            let outcome = run_existing_search_shards(
                shards,
                req,
                &effective_q,
                scope.clone(),
                plan.effective_sort,
                probe_limit,
            );
            if effective_sort != QuerySort::Relevance
                || outcome.error.is_some()
                || outcome.results.len() < probe_limit
                || probe_limit >= COMPLEX_SCAN_CAP
            {
                break outcome;
            }
            let boundary = &outcome.results[req.limit - 1].result;
            let last = &outcome.results[probe_limit - 1].result;
            if boundary.entry.name != last.entry.name
                || normalize_score_f64(boundary.score).to_bits()
                    != normalize_score_f64(last.score).to_bits()
            {
                break outcome;
            }
            probe_limit = probe_limit
                .saturating_mul(4)
                .clamp(64, COMPLEX_SCAN_CAP);
        };
        let hit_scan_cap =
            probe_limit >= COMPLEX_SCAN_CAP && outcome.results.len() >= COMPLEX_SCAN_CAP;
        if let Some(err) = outcome.error {
            return PageOutcome::error(
                err,
                outcome.effective_mode,
                effective_sort,
                outcome.is_case_sensitive,
            );
        }
        let mut rows: Vec<EnumeratedRow> = outcome
            .results
            .into_iter()
            .map(|r| EnumeratedRow {
                entry: r.result.entry,
                score: r.result.score,
                is_offline: r.is_offline,
                display_name: r.result.display_name,
            })
            .collect();
        let has_more = rows.len() > req.limit;
        if has_more {
            rows.truncate(req.limit);
        }
        let next_cursor = if has_more {
            rows.last()
                .map(|last| KeysetCursor::from_entry(&last.entry, last.score, effective_sort, query_hash).encode())
        } else {
            None
        };
        let (results, offline_indices, display_names) = pack_enumerated_rows(rows);
        return PageOutcome {
            results,
            offline_indices,
            display_names,
            is_case_sensitive: outcome.is_case_sensitive,
            effective_mode: outcome.effective_mode,
            effective_sort,
            has_more,
            truncated: has_more || hit_scan_cap,
            next_cursor,
            error: None,
        };
    }

    // 路径 2：纯过滤枚举 + 有确定键排序（非 Relevance）下的有界 O(limit) 堆扫描
    if is_pure_filter_enumeration(&plan) && effective_sort != QuerySort::Relevance {
        let (rows, has_more) = collect_pure_filter_top_k(
            shards,
            &plan,
            effective_sort,
            decoded_cursor.as_ref(),
            req.limit,
        );
        let next_cursor = if has_more {
            rows.last()
                .map(|last| KeysetCursor::from_entry(&last.entry, last.score, effective_sort, query_hash).encode())
        } else {
            None
        };
        let (results, offline_indices, display_names) = pack_enumerated_rows(rows);
        return PageOutcome {
            results,
            offline_indices,
            display_names,
            is_case_sensitive: plan.is_case_sensitive,
            effective_mode: plan.effective_mode,
            effective_sort,
            has_more,
            truncated: has_more,
            next_cursor,
            error: None,
        };
    }

    // 路径 3：复杂查询分页（`cursor` 或 `PathAsc`），调用既有检索并立即放锁后再切片
    let search_sort = if effective_sort == QuerySort::PathAsc {
        SearchSort::Relevance
    } else {
        plan.effective_sort
    };
    let scan_cap = COMPLEX_SCAN_CAP.max(req.limit.saturating_add(1));
    let outcome = run_existing_search_shards(
        shards,
        req,
        &effective_q,
        scope,
        search_sort,
        scan_cap,
    );
    if let Some(err) = outcome.error {
        return PageOutcome::error(
            err,
            outcome.effective_mode,
            effective_sort,
            outcome.is_case_sensitive,
        );
    }

    let hit_scan_cap = outcome.results.len() >= scan_cap;
    let mut rows: Vec<EnumeratedRow> = outcome
        .results
        .into_iter()
        .map(|r| EnumeratedRow {
            entry: r.result.entry,
            score: r.result.score,
            is_offline: r.is_offline,
            display_name: r.result.display_name,
        })
        .collect();

    if effective_sort == QuerySort::PathAsc {
        rows.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
    }

    if let Some(ref cursor) = decoded_cursor {
        rows.retain(|row| cursor.is_strictly_after(&row.entry, row.score));
    }

    let has_more = rows.len() > req.limit;
    let truncated = has_more || hit_scan_cap;
    if rows.len() > req.limit {
        rows.truncate(req.limit);
    }
    let next_cursor = if has_more {
        rows.last()
            .map(|last| KeysetCursor::from_entry(&last.entry, last.score, effective_sort, query_hash).encode())
    } else {
        None
    };
    let (results, offline_indices, display_names) = pack_enumerated_rows(rows);
    PageOutcome {
        results,
        offline_indices,
        display_names,
        is_case_sensitive: outcome.is_case_sensitive,
        effective_mode: outcome.effective_mode,
        effective_sort,
        has_more,
        truncated,
        next_cursor,
        error: None,
    }
}

/// 零物化命中总数统计入口（`--count`）。
pub fn execute_count(shards: &[ShardHandle], req: &EnumerateRequest) -> CountOutcome {
    let scope = normalized_scope(req.scope.as_deref());
    let effective_q = normalize_effective_query(&req.q, scope.as_deref());
    let requested_query_sort = req.sort.unwrap_or_default();
    let (plan, effective_sort) =
        build_plan_for_shards(shards, &effective_q, req, requested_query_sort, scope.clone());

    if let Some(Err(err)) = &plan.compiled_regex {
        return CountOutcome {
            total_count: 0,
            truncated: false,
            is_case_sensitive: plan.is_case_sensitive,
            effective_mode: plan.effective_mode,
            effective_sort,
            error: Some(err.clone()),
        };
    }

    if is_pure_filter_enumeration(&plan) {
        let mut total_count = 0usize;
        for shard in shards {
            let read = shard.store.read();
            let filter = compile_pure_filter_for_shard(&read, &plan, shard);
            for_each_matching_zone_ordinal(&read, &filter, |_| total_count += 1);
        }
        return CountOutcome {
            total_count,
            truncated: false,
            is_case_sensitive: plan.is_case_sensitive,
            effective_mode: plan.effective_mode,
            effective_sort,
            error: None,
        };
    }

    // 复杂文本/正则/模糊/并集计数复用既有检索引擎并受保护上限约束
    let outcome = run_existing_search_shards(
        shards,
        req,
        &effective_q,
        scope,
        plan.effective_sort,
        COMPLEX_SCAN_CAP,
    );
    if let Some(err) = outcome.error {
        return CountOutcome {
            total_count: 0,
            truncated: false,
            is_case_sensitive: outcome.is_case_sensitive,
            effective_mode: outcome.effective_mode,
            effective_sort,
            error: Some(err),
        };
    }
    let count = outcome.results.len();
    CountOutcome {
        total_count: count,
        truncated: count >= COMPLEX_SCAN_CAP,
        is_case_sensitive: outcome.is_case_sensitive,
        effective_mode: outcome.effective_mode,
        effective_sort,
        error: None,
    }
}

/// 短读锁分块流式枚举（`--all`）：每次释放读锁后再经 `emit_batch` 回写。
pub fn execute_stream(
    shards: &[ShardHandle],
    req: &EnumerateRequest,
    mut emit_batch: impl FnMut(StreamBatch) -> io::Result<()>,
) -> io::Result<StreamSummary> {
    let scope = normalized_scope(req.scope.as_deref());
    let effective_q = normalize_effective_query(&req.q, scope.as_deref());
    let requested_sort = req.sort;
    let requested_query_sort = requested_sort.unwrap_or_default();
    let (plan, resolved_sort) =
        build_plan_for_shards(shards, &effective_q, req, requested_query_sort, scope.clone());

    if let Some(Err(err)) = &plan.compiled_regex {
        return Ok(StreamSummary {
            emitted: 0,
            truncated: false,
            has_more: false,
            is_case_sensitive: plan.is_case_sensitive,
            effective_mode: plan.effective_mode,
            effective_sort: requested_sort.map(|_| resolved_sort),
            error: Some(err.clone()),
        });
    }

    let cap: Option<usize> = match req.max_results {
        Some(0) => None,
        Some(n) => Some(n),
        None => Some(DEFAULT_STREAM_MAX_RESULTS),
    };

    // 路径 2 无序流式：短读锁分块扫描（8192 槽位 / 512 命中即放锁写 socket）
    if is_pure_filter_enumeration(&plan) && requested_sort.is_none() {
        let mut total_emitted = 0usize;
        let mut truncated = false;
        let mut has_more = false;

        'shard_loop: for shard in shards {
            let mut next_ordinal = 0usize;
            let mut last_epoch = shard.store.mutation_epoch();
            let mut seen_paths: Option<HashSet<String>> = None;

            loop {
                let mut batch_rows: Vec<EnumeratedRow> = Vec::with_capacity(STREAM_BATCH_SIZE);
                let mut shard_finished = false;
                let mut overflow_hit = false;

                {
                    let read = shard.store.read();
                    let current_epoch = shard.store.mutation_epoch();
                    if current_epoch != last_epoch {
                        last_epoch = current_epoch;
                        if seen_paths.is_none() {
                            seen_paths = Some(HashSet::new());
                        }
                        let cur_len = read.record_store().len();
                        if next_ordinal > cur_len {
                            next_ordinal = cur_len;
                        }
                    }

                    let filter = compile_pure_filter_for_shard(&read, &plan, shard);
                    let store = read.record_store();
                    let total = store.len();
                    let passthrough = filter.is_passthrough();
                    let mut scanned = 0usize;

                    while next_ordinal < total && scanned < CHUNK_SCAN_ORDINALS {
                        let ordinal = next_ordinal;
                        next_ordinal += 1;
                        scanned += 1;

                        let Some(hot) = store.get_hot(ordinal) else {
                            continue;
                        };
                        if !passthrough && !filter.matches_hot_in(&read, store, ordinal, hot, None) {
                            continue;
                        }

                        if let Some(limit) = cap {
                            if total_emitted + batch_rows.len() >= limit {
                                overflow_hit = true;
                                break;
                            }
                        }

                        let Some(row) = materialize_with_alias(&read, ordinal, shard) else {
                            continue;
                        };
                        if let Some(ref mut seen) = seen_paths {
                            if !seen.insert(row.entry.path.clone()) {
                                continue;
                            }
                        }
                        batch_rows.push(row);
                        if batch_rows.len() >= STREAM_BATCH_SIZE {
                            break;
                        }
                    }

                    if next_ordinal >= total {
                        shard_finished = true;
                    }
                }
                // `read` 锁已释放，此时写 socket 绝不阻塞 FSEvents 与 GUI 检索。

                if !batch_rows.is_empty() {
                    let count = batch_rows.len();
                    let (results, offline_indices, display_names) = pack_enumerated_rows(batch_rows);
                    emit_batch(StreamBatch {
                        results,
                        offline_indices,
                        display_names,
                    })?;
                    total_emitted += count;
                }

                if overflow_hit {
                    truncated = true;
                    has_more = true;
                    break 'shard_loop;
                }
                if shard_finished {
                    break;
                }
            }
        }

        return Ok(StreamSummary {
            emitted: total_emitted,
            truncated,
            has_more,
            is_case_sensitive: plan.is_case_sensitive,
            effective_mode: plan.effective_mode,
            effective_sort: None,
            error: None,
        });
    }

    // 路径 2 显式排序流式，或路径 3 复杂查询流式：搜集并放锁后再分批写出
    let effective_sort = requested_sort.map(|s| {
        if s == QuerySort::PathAsc {
            QuerySort::PathAsc
        } else {
            QuerySort::from_search_sort(plan.effective_sort)
        }
    });

    if is_pure_filter_enumeration(&plan) && effective_sort != Some(QuerySort::Relevance) {
        let sort = effective_sort.unwrap_or_default();
        let (rows, truncated) = if let Some(limit) = cap {
            collect_pure_filter_top_k(shards, &plan, sort, None, limit)
        } else {
            let mut all_rows = Vec::new();
            scan_pure_filter_rows(shards, &plan, None, |row| all_rows.push(row));
            all_rows.sort_by(|a, b| {
                cmp_key_parts(
                    sort,
                    normalize_score_f64(a.score).to_bits(),
                    sort.sort_key_for_entry(&a.entry),
                    &a.entry.name,
                    &a.entry.path,
                    normalize_score_f64(b.score).to_bits(),
                    sort.sort_key_for_entry(&b.entry),
                    &b.entry.name,
                    &b.entry.path,
                )
            });
            (all_rows, false)
        };

        let total_emitted = emit_rows_in_batches(rows, &mut emit_batch)?;
        return Ok(StreamSummary {
            emitted: total_emitted,
            truncated,
            has_more: truncated,
            is_case_sensitive: plan.is_case_sensitive,
            effective_mode: plan.effective_mode,
            effective_sort,
            error: None,
        });
    }

    let probe_cap = cap
        .map(|c| c.saturating_add(1))
        .unwrap_or(usize::MAX);
    let search_sort = effective_sort
        .and_then(QuerySort::to_search_sort)
        .unwrap_or(plan.effective_sort);
    let outcome = run_existing_search_shards(
        shards,
        req,
        &effective_q,
        scope,
        search_sort,
        probe_cap,
    );
    if let Some(err) = outcome.error {
        return Ok(StreamSummary {
            emitted: 0,
            truncated: false,
            has_more: false,
            is_case_sensitive: outcome.is_case_sensitive,
            effective_mode: outcome.effective_mode,
            effective_sort,
            error: Some(err),
        });
    }

    let mut rows: Vec<EnumeratedRow> = outcome
        .results
        .into_iter()
        .map(|r| EnumeratedRow {
            entry: r.result.entry,
            score: r.result.score,
            is_offline: r.is_offline,
            display_name: r.result.display_name,
        })
        .collect();

    if effective_sort == Some(QuerySort::PathAsc) {
        rows.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
    }

    let (truncated, has_more) = if let Some(limit) = cap {
        if rows.len() > limit {
            rows.truncate(limit);
            (true, true)
        } else {
            (false, false)
        }
    } else {
        (false, false)
    };

    let total_emitted = emit_rows_in_batches(rows, &mut emit_batch)?;
    Ok(StreamSummary {
        emitted: total_emitted,
        truncated,
        has_more,
        is_case_sensitive: outcome.is_case_sensitive,
        effective_mode: outcome.effective_mode,
        effective_sort,
        error: None,
    })
}

fn emit_rows_in_batches(
    rows: Vec<EnumeratedRow>,
    emit_batch: &mut impl FnMut(StreamBatch) -> io::Result<()>,
) -> io::Result<usize> {
    let mut emitted = 0usize;
    let mut iter = rows.into_iter();
    loop {
        let chunk: Vec<EnumeratedRow> = iter.by_ref().take(STREAM_BATCH_SIZE).collect();
        if chunk.is_empty() {
            break;
        }
        let count = chunk.len();
        let (results, offline_indices, display_names) = pack_enumerated_rows(chunk);
        emit_batch(StreamBatch {
            results,
            offline_indices,
            display_names,
        })?;
        emitted += count;
    }
    Ok(emitted)
}

const B64_URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16)
            | ((input[i + 1] as u32) << 8)
            | (input[i + 2] as u32);
        out.push(B64_URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_URL_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_URL_ALPHABET[(n & 0x3F) as usize] as char);
        i += 3;
    }
    match input.len() - i {
        1 => {
            let n = (input[i] as u32) << 16;
            out.push(B64_URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        }
        2 => {
            let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
            out.push(B64_URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
            out.push(B64_URL_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        }
        _ => {}
    }
    out
}

fn decode_b64_char(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'-' => Ok(62),
        b'_' => Ok(63),
        _ => Err(format!("unexpected character '{}'", char::from(b))),
    }
}

fn base64url_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 == 1 {
        return Err("malformed base64url length".to_string());
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let a = u32::from(decode_b64_char(bytes[i])?);
        let b = u32::from(decode_b64_char(bytes[i + 1])?);
        let c = u32::from(decode_b64_char(bytes[i + 2])?);
        let d = u32::from(decode_b64_char(bytes[i + 3])?);
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
        i += 4;
    }
    match bytes.len() - i {
        2 => {
            let a = u32::from(decode_b64_char(bytes[i])?);
            let b = u32::from(decode_b64_char(bytes[i + 1])?);
            if b & 0x0F != 0 {
                return Err("non-zero trailing base64url bits".to_string());
            }
            out.push(((a << 2) | (b >> 4)) as u8);
        }
        3 => {
            let a = u32::from(decode_b64_char(bytes[i])?);
            let b = u32::from(decode_b64_char(bytes[i + 1])?);
            let c = u32::from(decode_b64_char(bytes[i + 2])?);
            if c & 0x03 != 0 {
                return Err("non-zero trailing base64url bits".to_string());
            }
            let n = (a << 12) | (b << 6) | c;
            out.push(((n >> 10) & 0xFF) as u8);
            out.push(((n >> 2) & 0xFF) as u8);
        }
        _ => {}
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache;
    use crate::compact_index::CompactIndex;
    use crate::config::AppConfig;
    use crate::volumes::{MountedFsInfo, VolumeIdentity, VolumeKind, VolumeManifest, VolumeRecord};
    use std::sync::Arc;

    fn make_entry(name: &str, path: &str, size: u64, modified: u64, is_dir: bool) -> FileEntry {
        let extension = if is_dir {
            String::new()
        } else {
            std::path::Path::new(name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir,
            size,
            modified,
            created_at: modified.saturating_sub(100),
            extension,
        }
    }

    #[test]
    fn keyset_cursor_roundtrips_and_rejects_corruption_version_and_hash_mismatch() {
        let sample = make_entry("report.rs", "/Users/me/src/report.rs", 512, 1_700_000_000, false);
        let hash = compute_query_hash(
            "ext:rs",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            true,
            QuerySort::PathAsc,
            false,
            Some("/Users/me/src"),
        );
        let cursor = KeysetCursor::from_entry(&sample, 0.0, QuerySort::PathAsc, hash);
        let encoded = cursor.encode();
        assert!(!encoded.contains('='));
        assert_eq!(KeysetCursor::decode(&encoded).unwrap(), cursor);

        // 版本号不匹配必须拒绝
        let mut wrong_ver = cursor.clone();
        wrong_ver.v = 2;
        assert!(KeysetCursor::decode(&wrong_ver.encode()).is_err());

        // 损坏与非法字符必须拒绝
        assert!(KeysetCursor::decode("a").is_err());
        assert!(KeysetCursor::decode("@@@").is_err());

        // query_hash 不匹配必须拒绝
        let other_hash = compute_query_hash(
            "ext:md",
            SearchMode::Auto,
            CaseSensitivity::Auto,
            true,
            QuerySort::PathAsc,
            false,
            Some("/Users/me/src"),
        );
        assert_ne!(hash, other_hash);
        let shards = vec![ShardHandle::primary(IndexStore::new())];
        let page = execute_page(
            &shards,
            &EnumerateRequest {
                q: "ext:md".to_string(),
                mode: SearchMode::Auto,
                limit: 10,
                case_sensitivity: CaseSensitivity::Auto,
                include_offline: true,
                sort: Some(QuerySort::PathAsc),
                match_path: false,
                scope: Some("/Users/me/src".to_string()),
                cursor: Some(encoded),
                max_results: None,
            },
        );
        assert!(page.error.is_some());
    }

    #[test]
    fn all_eight_sorts_have_strict_total_order_and_cursor_pagination_covers_every_item() {
        let store = IndexStore::new();
        // 故意制造同大小、同时间戳、同文件名但不同路径的数据以验证全序决胜稳定性
        let mut entries = Vec::new();
        for i in 0..37usize {
            let group = i % 5;
            let name = format!("item_{:02}.rs", i % 7);
            let path = format!("/repo/dir_{:02}/{name}", i);
            entries.push(make_entry(
                &name,
                &path,
                ((group + 1) * 100) as u64,
                1_700_000_000 + (group as u64) * 10,
                false,
            ));
        }
        store.replace(entries.clone());
        let shards = vec![ShardHandle::primary(store)];

        let sorts = [
            QuerySort::Relevance,
            QuerySort::PathAsc,
            QuerySort::SizeDesc,
            QuerySort::SizeAsc,
            QuerySort::ModifiedDesc,
            QuerySort::ModifiedAsc,
            QuerySort::CreatedDesc,
            QuerySort::CreatedAsc,
        ];

        for sort in sorts {
            let mut collected = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let page = execute_page(
                    &shards,
                    &EnumerateRequest {
                        q: "item".to_string(),
                        mode: SearchMode::Substring,
                        limit: 7,
                        case_sensitivity: CaseSensitivity::Auto,
                        include_offline: true,
                        sort: Some(sort),
                        match_path: false,
                        scope: None,
                        cursor: cursor.clone(),
                        max_results: None,
                    },
                );
                assert_eq!(page.error, None, "sort={sort:?}");
                collected.extend(page.results.into_iter().map(|e| e.path));
                if !page.has_more {
                    assert!(page.next_cursor.is_none());
                    break;
                }
                cursor = page.next_cursor;
                assert!(cursor.is_some());
            }
            assert_eq!(collected.len(), entries.len(), "missing/extra on {sort:?}");
            let unique: HashSet<_> = collected.iter().collect();
            assert_eq!(unique.len(), entries.len(), "duplicates on {sort:?}");
            if sort == QuerySort::PathAsc {
                let mut sorted_expected: Vec<_> = entries.iter().map(|e| e.path.clone()).collect();
                sorted_expected.sort();
                assert_eq!(collected, sorted_expected);
            }
        }
    }

    #[test]
    fn pure_filter_fast_path_matches_search_shards_on_heap_mmap_v7_and_offline_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("cache");
        let volumes_dir = cache_dir.join("volumes");

        let mut primary_entries = Vec::new();
        for i in 0..40 {
            primary_entries.push(make_entry(
                &format!("f{i:02}.rs"),
                &format!("/repo/src/f{i:02}.rs"),
                (i as u64 + 1) * 100,
                1_700_000_000 + i as u64,
                false,
            ));
        }
        primary_entries.push(make_entry("notes.md", "/repo/docs/notes.md", 1200, 1_700_001_000, false));
        primary_entries.push(make_entry("sub", "/repo/src/sub", 0, 1_700_000_500, true));

        let heap_primary = IndexStore::new();
        heap_primary.replace(primary_entries.clone());

        let v7_path = dir.path().join("index.v7");
        cache::save_compact(&CompactIndex::from_entries(primary_entries).unwrap(), None, &v7_path)
            .unwrap();
        let (v7_compact, _) = cache::load_compact(&v7_path).unwrap();
        assert!(v7_compact.is_mmap_v7());
        let mmap_primary = IndexStore::new();
        mmap_primary.replace_compact(v7_compact);
        // 触发 delta 增量插入，验证 base + delta 混排枚举等价性
        mmap_primary.add_entries(vec![make_entry(
            "delta.rs",
            "/repo/src/delta.rs",
            9999,
            1_700_002_000,
            false,
        )]);
        heap_primary.add_entries(vec![make_entry(
            "delta.rs",
            "/repo/src/delta.rs",
            9999,
            1_700_002_000,
            false,
        )]);

        let identity = VolumeIdentity::Network {
            fstype: "smbfs".to_string(),
            normalized_source: "//nas.local/share".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: "/Volumes/Share".to_string(),
            active_configured_path: "/Volumes/Share".to_string(),
            active_mount_root: Some("/Volumes/Share".to_string()),
            subpath: String::new(),
            display_name: "Share".to_string(),
            kind: VolumeKind::Network,
            fstype: "smbfs".to_string(),
            identity,
            last_sync_at: Some(1_700_000_000),
            last_event_id: None,
            journal_uuid: None,
            entry_count: 1,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
            mount_url: None,
        };
        let vol_compact = CompactIndex::from_entries(vec![make_entry(
            "remote.rs",
            "/Volumes/Share/remote.rs",
            4096,
            1_700_000_300,
            false,
        )])
        .unwrap();
        cache::save_compact(
            &vol_compact,
            None,
            &volumes_dir.join(format!("{}.cache", record.volume_id)),
        )
        .unwrap();
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec!["/repo".to_string(), "/Volumes/Share".to_string()];
        let coord = Arc::new(VolumeCoordinator::with_mount_lister(
            cache_dir,
            Arc::new(|| {
                vec![MountedFsInfo {
                    mount_point: "/".to_string(),
                    fstype: "apfs".to_string(),
                    from_name: "/dev/disk3s1s1".to_string(),
                    is_local: true,
                    uuid: Some("SYS".to_string()),
                    total_bytes: 1_000_000,
                    volume_name: "Macintosh HD".to_string(),
                }]
            }),
        ));
        coord.initialize(&cfg, Arc::new(|| {}));

        for (label, primary) in [("heap", heap_primary), ("mmap_v7", mmap_primary)] {
            for include_offline in [true, false] {
                let shards = collect_shards(&primary, Some(&coord), include_offline);
                for (q, scope) in [
                    ("ext:rs !f01.rs", Some("/repo/src")),
                    ("*", Some("/repo")),
                    ("ext:rs", None),
                ] {
                    let count_req = EnumerateRequest {
                        q: q.to_string(),
                        mode: SearchMode::Auto,
                        limit: 500,
                        case_sensitivity: CaseSensitivity::Auto,
                        include_offline,
                        sort: Some(QuerySort::SizeDesc),
                        match_path: false,
                        scope: scope.map(str::to_string),
                        cursor: None,
                        max_results: None,
                    };
                    let count = execute_count(&shards, &count_req);
                    let page = execute_page(&shards, &count_req);
                    let ref_outcome = run_existing_search_shards(
                        &shards,
                        &count_req,
                        q,
                        scope.map(str::to_string),
                        SearchSort::SizeDesc,
                        500,
                    );
                    let expected_paths: HashSet<String> = ref_outcome
                        .results
                        .into_iter()
                        .map(|r| r.result.entry.path)
                        .collect();
                    let page_paths: HashSet<String> =
                        page.results.into_iter().map(|e| e.path).collect();
                    assert_eq!(
                        count.total_count,
                        expected_paths.len(),
                        "count mismatch ({label}, include_offline={include_offline}, q={q})"
                    );
                    assert_eq!(page_paths, expected_paths, "page mismatch ({label}, q={q})");

                    let mut streamed_paths = HashSet::new();
                    let summary = execute_stream(&shards, &count_req, |batch| {
                        for item in batch.results {
                            streamed_paths.insert(item.path);
                        }
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(summary.emitted, expected_paths.len());
                    assert_eq!(streamed_paths, expected_paths);
                }
            }
        }
    }

    #[test]
    fn pagination_stays_stable_under_concurrent_insertions_and_deletions() {
        let store = IndexStore::new();
        let initial: Vec<_> = (0..30)
            .map(|i| make_entry(&format!("f{i:02}.rs"), &format!("/repo/f{i:02}.rs"), 100, 1000, false))
            .collect();
        store.replace(initial);
        let shards = vec![ShardHandle::primary(store.clone())];

        let page1 = execute_page(
            &shards,
            &EnumerateRequest {
                q: "ext:rs".to_string(),
                mode: SearchMode::Auto,
                limit: 10,
                case_sensitivity: CaseSensitivity::Auto,
                include_offline: true,
                sort: Some(QuerySort::PathAsc),
                match_path: false,
                scope: None,
                cursor: None,
                max_results: None,
            },
        );
        assert_eq!(page1.results.len(), 10);
        assert!(page1.has_more);
        let p1_set: HashSet<_> = page1.results.iter().map(|e| e.path.clone()).collect();

        // 翻页间隙并发删除前页一项并插入一条更早项与一条更晚项
        let mut remove_set = HashSet::new();
        remove_set.insert("/repo/f12.rs".to_string());
        store.remove_paths(&remove_set);
        store.add_entries(vec![
            make_entry("f00_new.rs", "/repo/f00_new.rs", 100, 1000, false),
            make_entry("f99_new.rs", "/repo/f99_new.rs", 100, 1000, false),
        ]);

        let mut remaining = Vec::new();
        let mut cursor = page1.next_cursor;
        while let Some(tok) = cursor {
            let page = execute_page(
                &shards,
                &EnumerateRequest {
                    q: "ext:rs".to_string(),
                    mode: SearchMode::Auto,
                    limit: 10,
                    case_sensitivity: CaseSensitivity::Auto,
                    include_offline: true,
                    sort: Some(QuerySort::PathAsc),
                    match_path: false,
                    scope: None,
                    cursor: Some(tok),
                    max_results: None,
                },
            );
            remaining.extend(page.results.into_iter().map(|e| e.path));
            cursor = page.next_cursor;
        }

        // 不得重复输出 Page 1 已出现的路径，不得包含已删除条目，且必须包含新插入的更晚条目
        assert!(remaining.iter().all(|p| !p1_set.contains(p)));
        assert!(!remaining.contains(&"/repo/f12.rs".to_string()));
        assert!(!remaining.contains(&"/repo/f00_new.rs".to_string()));
        assert!(remaining.contains(&"/repo/f99_new.rs".to_string()));
    }

    #[test]
    fn chunked_stream_chunks_across_read_locks_and_stops_immediately_on_broken_pipe() {
        let store = IndexStore::new();
        let total = CHUNK_SCAN_ORDINALS + 700;
        let entries: Vec<_> = (0..total)
            .map(|i| make_entry(&format!("n{i:05}.txt"), &format!("/vault/n{i:05}.txt"), 10, 100, false))
            .collect();
        store.replace(entries);
        let shards = vec![ShardHandle::primary(store.clone())];

        let mut batch_sizes = Vec::new();
        let mut saw_unlocked_during_emit = true;
        let summary = execute_stream(
            &shards,
            &EnumerateRequest {
                q: "*".to_string(),
                mode: SearchMode::Auto,
                limit: 500,
                case_sensitivity: CaseSensitivity::Auto,
                include_offline: true,
                sort: None,
                match_path: false,
                scope: Some("/vault".to_string()),
                cursor: None,
                max_results: Some(0),
            },
            |batch| {
                // 验证在写回回调期间索引写锁并未被占用（无死锁、不卡顿）
                if store.try_write().is_none() {
                    saw_unlocked_during_emit = false;
                }
                batch_sizes.push(batch.results.len());
                Ok(())
            },
        )
        .unwrap();

        assert!(saw_unlocked_during_emit, "emit_batch must run after releasing index read lock");
        assert!(batch_sizes.len() > 2);
        assert!(batch_sizes.iter().all(|&sz| sz <= STREAM_BATCH_SIZE));
        assert_eq!(summary.emitted, total);
        assert!(!summary.truncated);

        // 下游 BrokenPipe 时必须立刻停止，不再读取后续分块
        let mut callbacks = 0usize;
        let err = execute_stream(
            &shards,
            &EnumerateRequest {
                q: "*".to_string(),
                mode: SearchMode::Auto,
                limit: 500,
                case_sensitivity: CaseSensitivity::Auto,
                include_offline: true,
                sort: None,
                match_path: false,
                scope: None,
                cursor: None,
                max_results: Some(0),
            },
            |_batch| {
                callbacks += 1;
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(callbacks, 1);

        // 达到 max_results 保护上限时必须准确标注 truncated / has_more
        let mut capped_count = 0usize;
        let capped_summary = execute_stream(
            &shards,
            &EnumerateRequest {
                q: "*".to_string(),
                mode: SearchMode::Auto,
                limit: 500,
                case_sensitivity: CaseSensitivity::Auto,
                include_offline: true,
                sort: None,
                match_path: false,
                scope: None,
                cursor: None,
                max_results: Some(600),
            },
            |batch| {
                capped_count += batch.results.len();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(capped_count, 600);
        assert_eq!(capped_summary.emitted, 600);
        assert!(capped_summary.truncated);
        assert!(capped_summary.has_more);
    }

    #[test]
    fn capped_sorted_pure_filter_stream_returns_exact_top_n() {
        let store = IndexStore::new();
        let entries: Vec<_> = (0..50)
            .map(|i| {
                make_entry(
                    &format!("s{i:02}.bin"),
                    &format!("/vault/s{i:02}.bin"),
                    (i as u64 + 1) * 100,
                    1_700_000_000 + i as u64,
                    false,
                )
            })
            .collect();
        store.replace(entries);
        let shards = vec![ShardHandle::primary(store)];

        let mut streamed_sizes = Vec::new();
        let summary = execute_stream(
            &shards,
            &EnumerateRequest {
                q: "*".to_string(),
                mode: SearchMode::Auto,
                limit: 500,
                case_sensitivity: CaseSensitivity::Auto,
                include_offline: true,
                sort: Some(QuerySort::SizeDesc),
                match_path: false,
                scope: Some("/vault".to_string()),
                cursor: None,
                max_results: Some(5),
            },
            |batch| {
                for item in batch.results {
                    streamed_sizes.push(item.size);
                }
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(streamed_sizes, vec![5000, 4900, 4800, 4700, 4600]);
        assert_eq!(summary.emitted, 5);
        assert!(summary.truncated);
        assert!(summary.has_more);
        assert_eq!(summary.effective_sort, Some(QuerySort::SizeDesc));
    }

    #[test]
    fn pure_negation_and_empty_query_return_zero_across_page_count_and_stream() {
        let store = IndexStore::new();
        store.replace(vec![
            make_entry("f01.rs", "/repo/f01.rs", 10, 100, false),
            make_entry("f02.rs", "/repo/f02.rs", 20, 200, false),
        ]);
        let shards = vec![ShardHandle::primary(store)];

        for q in ["!f01.rs", ""] {
            for sort in [None, Some(QuerySort::PathAsc)] {
                let req = EnumerateRequest {
                    q: q.to_string(),
                    mode: SearchMode::Auto,
                    limit: 50,
                    case_sensitivity: CaseSensitivity::Auto,
                    include_offline: true,
                    sort,
                    match_path: false,
                    scope: None,
                    cursor: None,
                    max_results: None,
                };
                let page = execute_page(&shards, &req);
                assert_eq!(page.error, None);
                assert!(page.results.is_empty(), "expected 0 page results for q={q:?}, sort={sort:?}");
                assert!(!page.has_more);

                let count = execute_count(&shards, &req);
                assert_eq!(count.error, None);
                assert_eq!(count.total_count, 0, "expected 0 count for q={q:?}");

                let mut streamed = 0usize;
                let summary = execute_stream(&shards, &req, |batch| {
                    streamed += batch.results.len();
                    Ok(())
                })
                .unwrap();
                assert_eq!(summary.error, None);
                assert_eq!(summary.emitted, 0);
                assert_eq!(streamed, 0, "expected 0 streamed items for q={q:?}");
            }
        }

        // 正向约束（`in:/repo !f01.rs`）应仍命中其余条目
        let scoped_count = execute_count(
            &shards,
            &EnumerateRequest {
                q: "in:/repo !f01.rs".to_string(),
                mode: SearchMode::Auto,
                limit: 50,
                case_sensitivity: CaseSensitivity::Auto,
                include_offline: true,
                sort: None,
                match_path: false,
                scope: None,
                cursor: None,
                max_results: None,
            },
        );
        assert_eq!(scoped_count.total_count, 1);
    }
}
