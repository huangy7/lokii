use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

use super::collect::CandidateEntry;
use super::{
    DuplicateGroup, DuplicateItem, DuplicateScanPhase, DuplicateScanProgress, DuplicateScanStats,
    ProgressReporter,
};

/// 小文件阈值：不大于 192 KiB 时 3 个 64 KiB 采样窗口之和已覆盖全文件，Stage 2 直接全量哈希并跳过 Stage 3。
const SMALL_DIRECT_READ_LIMIT: u64 = 192 * 1024;
/// Stage 2 大文件首/中/尾三段采样窗口大小。
const SAMPLE_WINDOW_BYTES: usize = 64 * 1024;
/// 流式全量哈希复用读取缓冲区大小。
const STREAM_CHUNK_BYTES: usize = 256 * 1024;

#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LstatProbeResult {
    Regular {
        dev: u64,
        ino: u64,
        size: u64,
        is_dataless: bool,
    },
    Symlink,
    MissingOrNotRegular,
    PermissionDenied,
}

/// 文件元数据探测抽象：在不跟随符号链接、不触发云端占位文件水合的前提下获取底层设备、inode 与标志位。
pub(crate) trait LstatProbe: Sync {
    fn probe(&self, path: &Path) -> LstatProbeResult;
}

/// 生产环境默认探测实现，直接通过 `lstat` 读取目录项元数据避免触发文件打开或符号链接解析。
pub(crate) struct SystemLstatProbe;

impl LstatProbe for SystemLstatProbe {
    #[cfg(unix)]
    fn probe(&self, path: &Path) -> LstatProbeResult {
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return LstatProbeResult::MissingOrNotRegular;
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::lstat(c_path.as_ptr(), &mut st) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::EACCES) | Some(libc::EPERM) => LstatProbeResult::PermissionDenied,
                _ => LstatProbeResult::MissingOrNotRegular,
            };
        }

        let file_type = st.st_mode & libc::S_IFMT;
        if file_type == libc::S_IFLNK {
            return LstatProbeResult::Symlink;
        }
        if file_type != libc::S_IFREG {
            return LstatProbeResult::MissingOrNotRegular;
        }

        #[cfg(target_os = "macos")]
        let is_dataless = (st.st_flags & SF_DATALESS) != 0;
        #[cfg(not(target_os = "macos"))]
        let is_dataless = false;

        LstatProbeResult::Regular {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            size: st.st_size.max(0) as u64,
            is_dataless,
        }
    }

    #[cfg(not(unix))]
    fn probe(&self, path: &Path) -> LstatProbeResult {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    LstatProbeResult::Symlink
                } else if meta.file_type().is_file() {
                    LstatProbeResult::Regular {
                        dev: 0,
                        ino: 0,
                        size: meta.len(),
                        is_dataless: false,
                    }
                } else {
                    LstatProbeResult::MissingOrNotRegular
                }
            }
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                LstatProbeResult::PermissionDenied
            }
            Err(_) => LstatProbeResult::MissingOrNotRegular,
        }
    }
}

enum ReadHashOutcome {
    Hashed(blake3::Hash),
    PermissionDenied,
    MissingOrChanged,
    Cancelled,
}

pub(crate) enum VerifyOutcome {
    Completed(Vec<DuplicateGroup>),
    Cancelled,
}

struct Stage2Output {
    confirmed_groups: Vec<DuplicateGroup>,
    stage3_candidates: Vec<(u64, CandidateEntry)>,
}

enum Stage2Outcome {
    Completed(Stage2Output),
    Cancelled,
}

struct WorkerResult {
    hashed: Vec<(u64, blake3::Hash, CandidateEntry)>,
    unreadable: u64,
    missing_or_changed: u64,
    cancelled: bool,
}

struct Stage3Progress<'a, F: FnMut(DuplicateScanProgress)> {
    processed_bytes: AtomicU64,
    processed_items: AtomicU64,
    total_items: u64,
    total_bytes: u64,
    reporter: Mutex<&'a mut ProgressReporter<F>>,
}

impl<'a, F: FnMut(DuplicateScanProgress)> Stage3Progress<'a, F> {
    fn new(total_items: u64, total_bytes: u64, reporter: &'a mut ProgressReporter<F>) -> Self {
        Self {
            processed_bytes: AtomicU64::new(0),
            processed_items: AtomicU64::new(0),
            total_items,
            total_bytes,
            reporter: Mutex::new(reporter),
        }
    }

    fn emit_throttled(&self, processed_items: u64, processed_bytes: u64) {
        if let Ok(mut rep) = self.reporter.try_lock() {
            rep.report(DuplicateScanProgress {
                phase: DuplicateScanPhase::Hashing,
                processed_items,
                total_items: self.total_items,
                processed_bytes,
                total_bytes: self.total_bytes,
            });
        }
    }

    fn record_bytes(&self, bytes: u64) {
        let done_bytes = self.processed_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
        let items = self.processed_items.load(Ordering::Relaxed);
        self.emit_throttled(items, done_bytes);
    }

    fn finish_item(&self) {
        let done_items = self.processed_items.fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = self.processed_bytes.load(Ordering::Relaxed);
        self.emit_throttled(done_items, bytes);
    }
}

fn into_duplicate_item(entry: CandidateEntry) -> DuplicateItem {
    DuplicateItem {
        path: entry.path,
        name: entry.name,
        parent: entry.parent,
        size: entry.size,
        modified: entry.modified,
        created_at: entry.created_at,
        volume_id: entry.volume_id,
        volume_name: entry.volume_name,
    }
}

fn build_group(file_size: u64, hash: blake3::Hash, entries: Vec<CandidateEntry>) -> DuplicateGroup {
    let mut items: Vec<DuplicateItem> = entries.into_iter().map(into_duplicate_item).collect();
    items.sort_by(|a, b| a.path.cmp(&b.path));
    let reclaimable_bytes = file_size.saturating_mul(items.len().saturating_sub(1) as u64);
    DuplicateGroup {
        content_hash: hash.to_hex().to_string(),
        file_size,
        reclaimable_bytes,
        items,
    }
}

fn classify_open_or_read_error(err: &std::io::Error) -> ReadHashOutcome {
    if err.kind() == ErrorKind::PermissionDenied {
        ReadHashOutcome::PermissionDenied
    } else {
        ReadHashOutcome::MissingOrChanged
    }
}

fn report_sampling<F: FnMut(DuplicateScanProgress)>(
    reporter: &mut ProgressReporter<F>,
    processed_items: u64,
    total_items: u64,
) {
    reporter.report(DuplicateScanProgress {
        phase: DuplicateScanPhase::Sampling,
        processed_items,
        total_items,
        processed_bytes: 0,
        total_bytes: 0,
    });
}

fn hash_small_file(
    path: &Path,
    expected_size: u64,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> ReadHashOutcome {
    if cancel.load(Ordering::Relaxed) {
        return ReadHashOutcome::Cancelled;
    }
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => return classify_open_or_read_error(&err),
    };
    let mut hasher = blake3::Hasher::new();
    let mut total_read = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return ReadHashOutcome::Cancelled;
        }
        match file.read(buf) {
            Ok(0) => break,
            Ok(n) => {
                total_read += n as u64;
                if total_read > expected_size {
                    return ReadHashOutcome::MissingOrChanged;
                }
                hasher.update(&buf[..n]);
            }
            Err(err) => return classify_open_or_read_error(&err),
        }
    }
    if total_read != expected_size {
        return ReadHashOutcome::MissingOrChanged;
    }
    ReadHashOutcome::Hashed(hasher.finalize())
}

fn sample_large_file(
    path: &Path,
    size: u64,
    window_buf: &mut [u8],
    cancel: &AtomicBool,
) -> ReadHashOutcome {
    if cancel.load(Ordering::Relaxed) {
        return ReadHashOutcome::Cancelled;
    }
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => return classify_open_or_read_error(&err),
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(&size.to_le_bytes());

    let mid_start = (size / 2).saturating_sub((SAMPLE_WINDOW_BYTES / 2) as u64);
    let tail_start = size.saturating_sub(SAMPLE_WINDOW_BYTES as u64);
    for offset in [0u64, mid_start, tail_start] {
        if cancel.load(Ordering::Relaxed) {
            return ReadHashOutcome::Cancelled;
        }
        if offset != 0 {
            if let Err(err) = file.seek(SeekFrom::Start(offset)) {
                return classify_open_or_read_error(&err);
            }
        }
        if let Err(err) = file.read_exact(window_buf) {
            return classify_open_or_read_error(&err);
        }
        hasher.update(window_buf);
    }

    ReadHashOutcome::Hashed(hasher.finalize())
}

fn hash_stage3_item_inner<F: FnMut(DuplicateScanProgress) + Send>(
    entry: &CandidateEntry,
    buf: &mut [u8],
    cancel: &AtomicBool,
    progress: &Stage3Progress<'_, F>,
) -> ReadHashOutcome {
    if cancel.load(Ordering::Relaxed) {
        return ReadHashOutcome::Cancelled;
    }

    let mut file = match File::open(&entry.path) {
        Ok(f) => f,
        Err(err) => return classify_open_or_read_error(&err),
    };

    let mut hasher = blake3::Hasher::new();
    let mut total_read = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return ReadHashOutcome::Cancelled;
        }
        match file.read(buf) {
            Ok(0) => break,
            Ok(n) => {
                total_read += n as u64;
                if total_read > entry.size {
                    return ReadHashOutcome::MissingOrChanged;
                }
                hasher.update(&buf[..n]);
                progress.record_bytes(n as u64);
            }
            Err(err) => return classify_open_or_read_error(&err),
        }
    }

    if total_read != entry.size {
        return ReadHashOutcome::MissingOrChanged;
    }

    ReadHashOutcome::Hashed(hasher.finalize())
}

fn hash_stage3_item<F: FnMut(DuplicateScanProgress) + Send>(
    entry: &CandidateEntry,
    buf: &mut [u8],
    cancel: &AtomicBool,
    progress: &Stage3Progress<'_, F>,
) -> ReadHashOutcome {
    let outcome = hash_stage3_item_inner(entry, buf, cancel, progress);
    if !matches!(outcome, ReadHashOutcome::Cancelled) {
        progress.finish_item();
    }
    outcome
}

fn run_stage3_worker<F: FnMut(DuplicateScanProgress) + Send>(
    external_queue: &Mutex<Vec<Vec<CandidateEntry>>>,
    internal_queue: &Mutex<Vec<CandidateEntry>>,
    cancel: &AtomicBool,
    progress: &Stage3Progress<'_, F>,
) -> WorkerResult {
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut result = WorkerResult {
        hashed: Vec::new(),
        unreadable: 0,
        missing_or_changed: 0,
        cancelled: false,
    };

    let mut process_entry = |entry: CandidateEntry| -> bool {
        match hash_stage3_item(&entry, &mut buf, cancel, progress) {
            ReadHashOutcome::Hashed(hash) => {
                result.hashed.push((entry.size, hash, entry));
                true
            }
            ReadHashOutcome::PermissionDenied => {
                result.unreadable += 1;
                true
            }
            ReadHashOutcome::MissingOrChanged => {
                result.missing_or_changed += 1;
                true
            }
            ReadHashOutcome::Cancelled => {
                result.cancelled = true;
                false
            }
        }
    };

    loop {
        if cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            break;
        }

        // 外置/网络卷按设备分组整批出队，保证同一外置设备的顺序读取而不与并行线程互相抢道。
        let ext_batch = {
            let mut guard = external_queue.lock().unwrap();
            guard.pop()
        };
        if let Some(batch) = ext_batch {
            for entry in batch {
                if !process_entry(entry) {
                    return result;
                }
            }
            continue;
        }

        let int_item = {
            let mut guard = internal_queue.lock().unwrap();
            guard.pop()
        };
        let Some(entry) = int_item else {
            break;
        };
        if !process_entry(entry) {
            return result;
        }
    }

    result
}

fn run_stage2_sampling<F: FnMut(DuplicateScanProgress) + Send>(
    buckets: HashMap<u64, Vec<CandidateEntry>>,
    total_candidates: u64,
    probe: &dyn LstatProbe,
    cancel: &AtomicBool,
    stats: &mut DuplicateScanStats,
    reporter: &mut ProgressReporter<F>,
) -> Stage2Outcome {
    report_sampling(reporter, 0, total_candidates);

    let mut stage2_buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut processed_sampling = 0u64;
    let mut confirmed_groups = Vec::new();
    let mut stage3_candidates: Vec<(u64, CandidateEntry)> = Vec::new();

    for (size, entries) in buckets {
        if cancel.load(Ordering::Relaxed) {
            return Stage2Outcome::Cancelled;
        }

        let mut surviving: Vec<(u64, CandidateEntry)> = Vec::with_capacity(entries.len());
        let mut seen_inodes: HashSet<(u64, u64)> = HashSet::with_capacity(entries.len());

        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                return Stage2Outcome::Cancelled;
            }
            match probe.probe(Path::new(&entry.path)) {
                LstatProbeResult::Symlink => {
                    stats.skipped_symlinks += 1;
                    processed_sampling += 1;
                }
                LstatProbeResult::PermissionDenied => {
                    stats.skipped_unreadable_files += 1;
                    processed_sampling += 1;
                }
                LstatProbeResult::MissingOrNotRegular => {
                    stats.skipped_missing_or_changed += 1;
                    processed_sampling += 1;
                }
                LstatProbeResult::Regular {
                    dev,
                    ino,
                    size: disk_size,
                    is_dataless,
                } => {
                    if is_dataless {
                        stats.skipped_dataless_files += 1;
                        processed_sampling += 1;
                    } else if disk_size != entry.size {
                        stats.skipped_missing_or_changed += 1;
                        processed_sampling += 1;
                    } else if !seen_inodes.insert((dev, ino)) {
                        stats.skipped_hardlink_aliases += 1;
                        processed_sampling += 1;
                    } else {
                        surviving.push((dev, entry));
                        continue;
                    }
                }
            }

            report_sampling(reporter, processed_sampling, total_candidates);
        }

        if surviving.len() < 2 {
            if !surviving.is_empty() {
                processed_sampling += surviving.len() as u64;
                report_sampling(reporter, processed_sampling, total_candidates);
            }
            continue;
        }

        let is_small = size <= SMALL_DIRECT_READ_LIMIT;
        let mut sub_buckets: HashMap<blake3::Hash, Vec<(u64, CandidateEntry)>> = HashMap::new();

        for (dev, entry) in surviving {
            if cancel.load(Ordering::Relaxed) {
                return Stage2Outcome::Cancelled;
            }

            let read_outcome = if is_small {
                hash_small_file(Path::new(&entry.path), size, &mut stage2_buf, cancel)
            } else {
                sample_large_file(
                    Path::new(&entry.path),
                    size,
                    &mut stage2_buf[..SAMPLE_WINDOW_BYTES],
                    cancel,
                )
            };

            match read_outcome {
                ReadHashOutcome::Hashed(hash) => {
                    sub_buckets.entry(hash).or_default().push((dev, entry));
                }
                ReadHashOutcome::PermissionDenied => {
                    stats.skipped_unreadable_files += 1;
                }
                ReadHashOutcome::MissingOrChanged => {
                    stats.skipped_missing_or_changed += 1;
                }
                ReadHashOutcome::Cancelled => {
                    return Stage2Outcome::Cancelled;
                }
            }

            processed_sampling += 1;
            report_sampling(reporter, processed_sampling, total_candidates);
        }

        for (hash, items) in sub_buckets {
            if items.len() < 2 {
                stats.sampling_eliminated += items.len() as u64;
            } else if is_small {
                let entries = items.into_iter().map(|(_, e)| e).collect();
                confirmed_groups.push(build_group(size, hash, entries));
            } else {
                stage3_candidates.extend(items);
            }
        }
    }

    Stage2Outcome::Completed(Stage2Output {
        confirmed_groups,
        stage3_candidates,
    })
}

fn run_stage3_hashing<F: FnMut(DuplicateScanProgress) + Send>(
    stage3_candidates: Vec<(u64, CandidateEntry)>,
    cancel: &AtomicBool,
    stats: &mut DuplicateScanStats,
    reporter: &mut ProgressReporter<F>,
) -> VerifyOutcome {
    let total_items = stage3_candidates.len() as u64;
    let total_bytes: u64 = stage3_candidates
        .iter()
        .fold(0u64, |acc, (_, e)| acc.saturating_add(e.size));

    reporter.report(DuplicateScanProgress {
        phase: DuplicateScanPhase::Hashing,
        processed_items: 0,
        total_items,
        processed_bytes: 0,
        total_bytes,
    });

    let mut internal_items = Vec::new();
    let mut external_by_dev: HashMap<u64, Vec<CandidateEntry>> = HashMap::new();
    for (dev, entry) in stage3_candidates {
        if entry.is_external_or_network {
            external_by_dev.entry(dev).or_default().push(entry);
        } else {
            internal_items.push(entry);
        }
    }
    let external_batches: Vec<Vec<CandidateEntry>> = external_by_dev.into_values().collect();
    let total_work_units = external_batches.len() + internal_items.len();

    let max_workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 4);
    let worker_count = max_workers.min(total_work_units.max(1));

    let external_queue = Mutex::new(external_batches);
    let internal_queue = Mutex::new(internal_items);
    let progress = Stage3Progress::new(total_items, total_bytes, reporter);

    let worker_results: Vec<WorkerResult> = if worker_count <= 1 {
        vec![run_stage3_worker(
            &external_queue,
            &internal_queue,
            cancel,
            &progress,
        )]
    } else {
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                handles.push(scope.spawn(|| {
                    run_stage3_worker(&external_queue, &internal_queue, cancel, &progress)
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().expect("duplicate worker thread panicked"))
                .collect()
        })
    };

    let mut full_buckets: HashMap<(u64, blake3::Hash), Vec<CandidateEntry>> = HashMap::new();
    for wr in worker_results {
        if wr.cancelled {
            return VerifyOutcome::Cancelled;
        }
        stats.skipped_unreadable_files += wr.unreadable;
        stats.skipped_missing_or_changed += wr.missing_or_changed;
        for (size, hash, entry) in wr.hashed {
            full_buckets.entry((size, hash)).or_default().push(entry);
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return VerifyOutcome::Cancelled;
    }

    let groups = full_buckets
        .into_iter()
        .filter(|(_, entries)| entries.len() >= 2)
        .map(|((size, hash), entries)| build_group(size, hash, entries))
        .collect();

    VerifyOutcome::Completed(groups)
}

/// 执行 Stage 2（`lstat` 元数据过滤 + 硬链接去重 + 抽样/小文件直接全量哈希）与 Stage 3（按设备调度并发全量流式哈希）。
pub(crate) fn verify_buckets<F: FnMut(DuplicateScanProgress) + Send>(
    buckets: HashMap<u64, Vec<CandidateEntry>>,
    total_candidates: u64,
    probe: &dyn LstatProbe,
    cancel: &AtomicBool,
    stats: &mut DuplicateScanStats,
    reporter: &mut ProgressReporter<F>,
) -> VerifyOutcome {
    if buckets.is_empty() || total_candidates == 0 {
        return VerifyOutcome::Completed(Vec::new());
    }

    let Stage2Output {
        mut confirmed_groups,
        stage3_candidates,
    } = match run_stage2_sampling(buckets, total_candidates, probe, cancel, stats, reporter) {
        Stage2Outcome::Completed(out) => out,
        Stage2Outcome::Cancelled => return VerifyOutcome::Cancelled,
    };

    if stage3_candidates.is_empty() {
        return VerifyOutcome::Completed(confirmed_groups);
    }

    match run_stage3_hashing(stage3_candidates, cancel, stats, reporter) {
        VerifyOutcome::Completed(stage3_groups) => {
            confirmed_groups.extend(stage3_groups);
            VerifyOutcome::Completed(confirmed_groups)
        }
        VerifyOutcome::Cancelled => VerifyOutcome::Cancelled,
    }
}
