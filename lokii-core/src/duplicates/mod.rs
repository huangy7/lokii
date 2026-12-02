use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::indexer::IndexStore;
use crate::volume_manager::{DuplicateShardSnapshot, VolumeCoordinator};

pub(crate) mod collect;
pub(crate) mod verify;

#[cfg(test)]
mod tests;

/// 查重扫描请求参数：支持整卷多选或指定目录范围，并按最小体积与文件类别过滤。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateScanRequest {
    pub include_primary: bool,
    pub volume_ids: Vec<String>,
    /// 指定目录范围；非空时优先生效，覆盖 `include_primary` 与 `volume_ids` 卷范围选择。
    pub scope_path: Option<String>,
    pub min_size_bytes: u64,
    pub category: Option<String>,
    pub max_groups: u32,
}

/// 查重扫描管线的执行阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DuplicateScanPhase {
    Collecting,
    Sampling,
    Hashing,
}

/// 查重扫描进度快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateScanProgress {
    pub phase: DuplicateScanPhase,
    pub processed_items: u64,
    pub total_items: u64,
    pub processed_bytes: u64,
    pub total_bytes: u64,
}

/// 重复组内的单个文件条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateItem {
    pub path: String,
    pub name: String,
    pub parent: String,
    pub size: u64,
    pub modified: u64,
    pub created_at: u64,
    pub volume_id: Option<String>,
    pub volume_name: Option<String>,
}

/// 按内容哈希确认的一组完全相同文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub content_hash: String,
    pub file_size: u64,
    pub reclaimable_bytes: u64,
    pub items: Vec<DuplicateItem>,
}

/// 查重扫描汇总与跳过原因统计，供前端状态条透明解释扫描覆盖范围。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuplicateScanStats {
    pub bucketed_candidates: u64,
    pub sampling_eliminated: u64,
    pub verified_groups: u64,
    pub total_reclaimable_bytes: u64,
    pub truncated_group_count: u64,
    pub skipped_offline_volumes: u64,
    pub skipped_dataless_files: u64,
    pub skipped_hardlink_aliases: u64,
    pub skipped_symlinks: u64,
    pub skipped_unreadable_files: u64,
    pub skipped_missing_or_changed: u64,
    pub duration_ms: u64,
}

/// 查重扫描完成后的完整结果集与统计信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateScanReport {
    pub groups: Vec<DuplicateGroup>,
    pub stats: DuplicateScanStats,
}

/// 查重任务执行终态（区分正常完成与用户主动取消）。
#[derive(Debug, PartialEq, Eq)]
pub enum DuplicateScanOutcome {
    Completed(DuplicateScanReport),
    Cancelled,
}

/// 节流进度回报器：阶段切换时立即推送，同阶段内按 >= 80ms 间隔合并回调以降低 FFI 跨边界开销。
pub(crate) struct ProgressReporter<F> {
    emit: F,
    last_phase: Option<DuplicateScanPhase>,
    last_emitted_at: Option<Instant>,
}

impl<F: FnMut(DuplicateScanProgress)> ProgressReporter<F> {
    pub(crate) fn new(emit: F) -> Self {
        Self {
            emit,
            last_phase: None,
            last_emitted_at: None,
        }
    }

    pub(crate) fn report(&mut self, progress: DuplicateScanProgress) {
        let now = Instant::now();
        let phase_changed = self.last_phase != Some(progress.phase);
        let interval_elapsed = self
            .last_emitted_at
            .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(80));
        if phase_changed || interval_elapsed {
            self.last_phase = Some(progress.phase);
            self.last_emitted_at = Some(now);
            (self.emit)(progress);
        }
    }
}

/// 在线执行全量重复文件扫描管线（阶段一分桶、阶段二 lstat 过滤与抽样、阶段三设备并发全量 blake3）。
pub fn scan_duplicates(
    primary: &IndexStore,
    volumes: &VolumeCoordinator,
    request: &DuplicateScanRequest,
    cancel: &AtomicBool,
    on_progress: impl FnMut(DuplicateScanProgress) + Send,
) -> Result<DuplicateScanOutcome, String> {
    let shards = volumes.duplicate_shard_snapshots();
    scan_duplicates_with_inputs(
        primary,
        &shards,
        request,
        cancel,
        &verify::SystemLstatProbe,
        on_progress,
    )
}

pub(crate) fn scan_duplicates_with_inputs(
    primary: &IndexStore,
    shards: &[DuplicateShardSnapshot],
    request: &DuplicateScanRequest,
    cancel: &AtomicBool,
    probe: &dyn verify::LstatProbe,
    on_progress: impl FnMut(DuplicateScanProgress) + Send,
) -> Result<DuplicateScanOutcome, String> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(DuplicateScanOutcome::Cancelled);
    }

    let started = Instant::now();
    let mut reporter = ProgressReporter::new(on_progress);
    reporter.report(DuplicateScanProgress {
        phase: DuplicateScanPhase::Collecting,
        processed_items: 0,
        total_items: 0,
        processed_bytes: 0,
        total_bytes: 0,
    });

    let collected = collect::collect_size_buckets(primary, shards, request)
        .map_err(|err| err.to_string())?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(DuplicateScanOutcome::Cancelled);
    }

    let mut stats = DuplicateScanStats {
        bucketed_candidates: collected.total_candidates,
        skipped_offline_volumes: collected.skipped_offline_volumes,
        ..DuplicateScanStats::default()
    };

    let mut groups = match verify::verify_buckets(
        collected.buckets,
        collected.total_candidates,
        probe,
        cancel,
        &mut stats,
        &mut reporter,
    ) {
        verify::VerifyOutcome::Completed(groups) => groups,
        verify::VerifyOutcome::Cancelled => return Ok(DuplicateScanOutcome::Cancelled),
    };

    groups.sort_by(|a, b| {
        b.reclaimable_bytes
            .cmp(&a.reclaimable_bytes)
            .then_with(|| b.file_size.cmp(&a.file_size))
            .then_with(|| a.content_hash.cmp(&b.content_hash))
    });

    stats.verified_groups = groups.len() as u64;
    stats.total_reclaimable_bytes = groups
        .iter()
        .fold(0u64, |acc, g| acc.saturating_add(g.reclaimable_bytes));

    if request.max_groups > 0 && groups.len() > request.max_groups as usize {
        stats.truncated_group_count = (groups.len() - request.max_groups as usize) as u64;
        groups.truncate(request.max_groups as usize);
    }

    stats.duration_ms = started.elapsed().as_millis() as u64;

    Ok(DuplicateScanOutcome::Completed(DuplicateScanReport {
        groups,
        stats,
    }))
}
