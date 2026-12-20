use super::*;

pub(in crate::volume_manager) enum WorkerTask {
    Scan(ScanJob),
    AttachStream(AttachStreamJob),
    Prune(PruneJob),
}

impl WorkerTask {
    pub(in crate::volume_manager) fn volume_id(&self) -> &str {
        match self {
            WorkerTask::Scan(job) => &job.volume_id,
            WorkerTask::AttachStream(job) => &job.volume_id,
            WorkerTask::Prune(job) => &job.volume_id,
        }
    }

    pub(in crate::volume_manager) fn generation(&self) -> u64 {
        match self {
            WorkerTask::Scan(job) => job.generation,
            WorkerTask::AttachStream(job) => job.generation,
            WorkerTask::Prune(job) => job.generation,
        }
    }

    pub(in crate::volume_manager) fn is_cancelled(&self) -> bool {
        match self {
            WorkerTask::Scan(job) => job.cancel.load(Ordering::SeqCst),
            WorkerTask::AttachStream(job) => job.cancel.load(Ordering::SeqCst),
            WorkerTask::Prune(job) => job.cancel.load(Ordering::SeqCst),
        }
    }
}

pub(in crate::volume_manager) struct WorkerQueueState {
    pub(in crate::volume_manager) shutdown: bool,
    pub(in crate::volume_manager) queue: VecDeque<WorkerTask>,
    /// 正在执行的卷：同一卷的扫描/挂流串行，不同卷之间并行。
    pub(in crate::volume_manager) running: HashSet<String>,
}

pub(in crate::volume_manager) struct WorkerQueue {
    pub(in crate::volume_manager) state: Mutex<WorkerQueueState>,
    pub(in crate::volume_manager) cvar: Condvar,
}

impl WorkerQueue {
    pub(in crate::volume_manager) fn new() -> Self {
        Self {
            state: Mutex::new(WorkerQueueState {
                shutdown: false,
                queue: VecDeque::new(),
                running: HashSet::new(),
            }),
            cvar: Condvar::new(),
        }
    }

    pub(in crate::volume_manager) fn enqueue(&self, mut task: WorkerTask) {
        if task.is_cancelled() {
            return;
        }
        let mut evicted: Vec<WorkerTask> = Vec::new();
        {
            let mut guard = self.state.lock();
            if guard.shutdown {
                drop(guard);
                return;
            }
            let vid = task.volume_id().to_string();
            let incoming_gen = task.generation();
            let incoming_is_attach = matches!(task, WorkerTask::AttachStream(_));
            if guard.queue.iter().any(|existing| {
                existing.volume_id() == vid
                    && !existing.is_cancelled()
                    && (existing.generation() > incoming_gen
                        // 挂接事件流不得顶掉同代际的扫描或裁剪：被顶掉的裁剪不会再被排入（在途快照仍在），
                        // 而扫描与裁剪完成后都会按需重新挂接事件流
                        || (incoming_is_attach
                            && existing.generation() == incoming_gen
                            && !matches!(existing, WorkerTask::AttachStream(_))))
            }) {
                drop(guard);
                return;
            }
            // 同代际且同路径的 `AttachStream` 若未带捕获窗口，保留队列中已有扫描捕获状态，防止覆盖丢失脏目录。
            if let WorkerTask::AttachStream(ref mut new_job) = task {
                if new_job.network_capture.is_none() {
                    for existing in &mut guard.queue {
                        if let WorkerTask::AttachStream(ref mut old_job) = existing {
                            if old_job.volume_id == vid
                                && old_job.generation == incoming_gen
                                && !old_job.cancel.load(Ordering::SeqCst)
                                && paths_equal_ci(&old_job.active_path, &new_job.active_path)
                                && old_job.network_capture.is_some()
                            {
                                new_job.network_capture = old_job.network_capture.take();
                                break;
                            }
                        }
                    }
                }
            }
            let mut i = 0usize;
            while i < guard.queue.len() {
                if guard.queue[i].volume_id() == vid {
                    if let Some(old) = guard.queue.remove(i) {
                        evicted.push(old);
                    }
                } else {
                    i += 1;
                }
            }
            guard.queue.push_back(task);
            self.cvar.notify_all();
        }
        // 在锁外释放被顶替任务（可能含 `NetworkScanCapture` 中的 `fsevents::Stream`），避免与回调线程互等
        drop(evicted);
    }

    pub(in crate::volume_manager) fn remove_volume(&self, volume_id: &str) {
        let mut removed: Vec<WorkerTask> = Vec::new();
        {
            let mut guard = self.state.lock();
            let mut i = 0usize;
            while i < guard.queue.len() {
                if guard.queue[i].volume_id() == volume_id {
                    if let Some(old) = guard.queue.remove(i) {
                        removed.push(old);
                    }
                } else {
                    i += 1;
                }
            }
        }
        drop(removed);
    }

    /// 取出首个所属卷当前不在执行的任务，并把它标记为执行中。
    /// 返回的 guard 在 drop 时释放标记，调用方无法忘记释放。
    pub(in crate::volume_manager) fn pop_blocking(&self) -> Option<(WorkerTask, RunningTaskGuard<'_>)> {
        let mut guard = self.state.lock();
        loop {
            if let Some(idx) = guard
                .queue
                .iter()
                .position(|task| !guard.running.contains(task.volume_id()))
            {
                let task = guard.queue.remove(idx)?;
                let volume_id = task.volume_id().to_string();
                guard.running.insert(volume_id.clone());
                return Some((
                    task,
                    RunningTaskGuard {
                        queue: self,
                        volume_id,
                    },
                ));
            }
            if guard.shutdown {
                return None;
            }
            self.cvar.wait(&mut guard);
        }
    }

    pub(in crate::volume_manager) fn finish(&self, volume_id: &str) {
        let mut guard = self.state.lock();
        guard.running.remove(volume_id);
        self.cvar.notify_all();
    }

    pub(in crate::volume_manager) fn shutdown(&self) {
        let drained: VecDeque<WorkerTask> = {
            let mut guard = self.state.lock();
            guard.shutdown = true;
            let tasks = std::mem::take(&mut guard.queue);
            self.cvar.notify_all();
            tasks
        };
        drop(drained);
    }

    #[cfg(test)]
    pub(in crate::volume_manager) fn wait_for_idle(&self, timeout: Duration) -> bool {
        let mut guard = self.state.lock();
        let deadline = Instant::now() + timeout;
        while !guard.shutdown && (!guard.queue.is_empty() || !guard.running.is_empty()) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || self.cvar.wait_for(&mut guard, remaining).timed_out() {
                return guard.shutdown || (guard.queue.is_empty() && guard.running.is_empty());
            }
        }
        true
    }
}


/// 在后台 `worker_queue` 执行已缓存卷分片的内存裁剪（允许作用于 Online / NeedsConfirmation / Offline / Missing，
/// 仅跳过 Syncing）。提交与落盘顺序由完成事件决定：`.cache` 写盘之后才推进 `scope_snapshot` 与 manifest。
pub(in crate::volume_manager) fn execute_prune_job(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Mutex<()>,
    queue: &WorkerQueue,
    volumes_dir: &Path,
    job: PruneJob,
) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }
    if !prune_still_wanted(&inner.read(), &job) {
        let event = WorkerEvent::PruneAbandoned {
            volume_id: job.volume_id.clone(),
            generation: job.generation,
            target_snapshot: job.target_snapshot,
        };
        complete(inner, manifest_save_lock, volumes_dir, queue, event);
        return;
    }

    let active_root = Path::new(&job.active_configured_path);
    let filter = CompiledFilter::for_volume_snapshot(&job.target_snapshot, active_root);
    let include_hidden = job.target_snapshot.include_hidden;
    let removed = job.store.retain_paths(|path, is_dir| {
        // If the store was concurrently rebased onto a drifted mount root while off-lock,
        // leave entries untouched rather than letting a stale prefix HardDrop the whole shard.
        if !path_starts_with_ci(Path::new(path), active_root) {
            return true;
        }
        filter.evaluate_with_hidden(Path::new(path), is_dir, include_hidden)
            != crate::filter::ScopeDecision::HardDrop
    });
    complete(
        inner,
        manifest_save_lock,
        volumes_dir,
        queue,
        WorkerEvent::PruneApplied(Box::new(PruneApplied { job, removed })),
    );
}

/// 后台 worker：取出所属卷当前不在执行的任务，只做 I/O，结果作为完成事件交回协调器
#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn run_worker_loop(
    inner: Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: Arc<Mutex<()>>,
    queue: Arc<WorkerQueue>,
    mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    fast_mount_lister: Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    journal_uuid_provider: JournalUuidProvider,
    journal_ready_wait: Duration,
    volumes_dir: PathBuf,
) {
    while let Some((task, _running)) = queue.pop_blocking() {
        match task {
            WorkerTask::Scan(job) => {
                execute_scan_job(
                    &inner,
                    &manifest_save_lock,
                    &queue,
                    &mount_lister,
                    &journal_uuid_provider,
                    journal_ready_wait,
                    &volumes_dir,
                    job,
                );
            }
            WorkerTask::AttachStream(job) => {
                attach_stream_for_job(
                    &inner,
                    &manifest_save_lock,
                    &queue,
                    &fast_mount_lister,
                    &journal_uuid_provider,
                    journal_ready_wait,
                    &volumes_dir,
                    job,
                );
            }
            WorkerTask::Prune(job) => {
                execute_prune_job(&inner, &manifest_save_lock, &queue, &volumes_dir, job);
            }
        }
    }
}

/// 任务结束（含 panic 展开）时释放该卷的执行标记，避免 worker 永久卡在一个卷上。
pub(in crate::volume_manager) struct RunningTaskGuard<'a> {
    pub(in crate::volume_manager) queue: &'a WorkerQueue,
    pub(in crate::volume_manager) volume_id: String,
}

impl Drop for RunningTaskGuard<'_> {
    fn drop(&mut self) {
        self.queue.finish(&self.volume_id);
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn execute_scan_job(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Arc<Mutex<()>>,
    queue: &Arc<WorkerQueue>,
    mount_lister: &Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    journal_uuid_provider: &JournalUuidProvider,
    journal_ready_wait: Duration,
    volumes_dir: &Path,
    job: ScanJob,
) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }

    let event_id = if job.kind == VolumeKind::LocalExternal {
        fsevents::current_event_id()
    } else {
        0
    };
    let journal_uuid = if job.kind == VolumeKind::LocalExternal {
        let wait = if fstype_supports_persistent_fsevents_journal(&job.fstype) {
            journal_ready_wait
        } else {
            journal_ready_wait.min(Duration::from_millis(500))
        };
        poll_live_journal_uuid(journal_uuid_provider, &job.root, &job.cancel, wait)
    } else {
        None
    };

    let filter = CompiledFilter::for_volume_snapshot(&job.target_snapshot, &job.root);
    let mount_root_check = job.root.clone();
    let lister = Arc::clone(mount_lister);
    let is_mounted = move || {
        let mounts = (lister)();
        mounts.iter().any(|m| {
            !crate::volumes::is_system_mount_point(&m.mount_point)
                && path_starts_with_ci(&mount_root_check, Path::new(&m.mount_point))
        })
    };

    let scan_started = Instant::now();
    // 网络卷扫描前预开路径事件流，避免扫描窗口内新增/改名文件因无历史检查点而漏捕。
    let (capture_stream, capture_rx) =
        if job.kind == VolumeKind::Network && job.network_live_watch {
            let (tx, rx) = mpsc::channel();
            match fsevents::watch_network(&job.root, !job.subpath.is_empty(), tx) {
                Some(stream) => (Some(stream), Some(rx)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
    let mut capture_dirty_dirs: Vec<PathBuf> = Vec::new();
    let mut capture_dirty_set: HashSet<PathBuf> = HashSet::new();
    let mut capture_overflowed = false;

    let notify_cb = inner.read().on_status_change.clone();
    let scanned_counter = Arc::clone(&job.scanned_count);
    let mut last_notify = Instant::now()
        .checked_sub(SCAN_PROGRESS_NOTIFY_INTERVAL)
        .unwrap_or_else(Instant::now);

    let scan_result = {
        let mut progress = |count: u64| {
            scanned_counter.store(count, Ordering::Relaxed);
            if last_notify.elapsed() >= SCAN_PROGRESS_NOTIFY_INTERVAL {
                last_notify = Instant::now();
                if let Some(ref rx) = capture_rx {
                    drain_network_capture_events(
                        rx,
                        &job.root,
                        &filter,
                        job.target_snapshot.include_hidden,
                        &mut capture_dirty_dirs,
                        &mut capture_dirty_set,
                        &mut capture_overflowed,
                    );
                }
                if let Some(ref cb) = notify_cb {
                    cb();
                }
            }
        };

        // 非旋转本地外置卷（SSD）启用多线程并行扫描；机械硬盘（HDD）、用户指定串行卷与网络卷采用单线程批量读取
        if job.kind == VolumeKind::LocalExternal && !job.uses_serial_scan() {
            scanner::scan_volume_compact_atomic_parallel(
                &job.root,
                &filter,
                &job.cancel,
                &is_mounted,
                &mut progress,
            )
        } else {
            scanner::scan_volume_compact_atomic(
                &job.root,
                &filter,
                &job.cancel,
                &is_mounted,
                &mut progress,
            )
        }
    };

    // 强制卸载时，内核把已打开目录的读取截断成「正常读完」，扫描器拿到的是残缺结果却报告成功。
    // 结束时卷已不在挂载表中就按断连处理，绝不能用残缺结果覆盖已有缓存
    let scan_result = match scan_result {
        Ok(_) if !is_mounted() => Err(VolumeScanError::Disconnected(
            "volume left the mount table before the scan finished".to_string(),
        )),
        other => other,
    };

    let event = match scan_result {
        Ok(compact) => {
            let scan_duration = scan_started.elapsed();
            if job.cancel.load(Ordering::SeqCst) {
                drop(capture_stream);
                return;
            }
            if let Some(ref rx) = capture_rx {
                drain_network_capture_events(
                    rx,
                    &job.root,
                    &filter,
                    job.target_snapshot.include_hidden,
                    &mut capture_dirty_dirs,
                    &mut capture_dirty_set,
                    &mut capture_overflowed,
                );
            }
            let network_capture = match (capture_stream, capture_rx) {
                (Some(stream), Some(rx)) => Some(NetworkScanCapture {
                    stream,
                    rx,
                    dirty_dirs: capture_dirty_dirs,
                    overflowed: capture_overflowed,
                }),
                _ => None,
            };
            // Pre-build search query structures off-lock before touching the slot.
            compact.warm_query_index();
            if compact.len() >= 65_536 {
                crate::memory::release_allocator_memory();
            }
            WorkerEvent::ScanSucceeded(Box::new(ScanSuccess {
                job,
                compact,
                scan_duration,
                event_id,
                journal_uuid,
                network_capture,
            }))
        }
        Err(VolumeScanError::Cancelled) => {
            drop(capture_stream);
            return;
        }
        Err(VolumeScanError::Disconnected(_)) => {
            drop(capture_stream);
            WorkerEvent::ScanDisconnected {
                volume_id: job.volume_id,
                generation: job.generation,
            }
        }
        Err(VolumeScanError::RootUnavailable(_)) | Err(VolumeScanError::IndexLimit(_)) => {
            drop(capture_stream);
            WorkerEvent::ScanRootUnavailable {
                volume_id: job.volume_id,
                generation: job.generation,
            }
        }
    };
    complete(inner, manifest_save_lock, volumes_dir, queue, event);
}

fn push_capture_dir(
    dir: PathBuf,
    scan_root: &Path,
    filter: &CompiledFilter,
    include_hidden: bool,
    dirty_dirs: &mut Vec<PathBuf>,
    dirty_set: &mut HashSet<PathBuf>,
    overflowed: &mut bool,
) {
    let rebased = network_stream::rebase_to_scope_root(&dir, scan_root);
    if !paths_equal_ci(&rebased, scan_root)
        && filter.evaluate_with_hidden(&rebased, true, include_hidden)
            == crate::filter::ScopeDecision::HardDrop
    {
        return;
    }
    if dirty_set.contains(&rebased) {
        return;
    }
    if dirty_dirs.len() >= MAX_PENDING_SHALLOW_DIRS {
        *overflowed = true;
        return;
    }
    dirty_set.insert(rebased.clone());
    dirty_dirs.push(rebased);
}

fn drain_network_capture_events(
    rx: &mpsc::Receiver<Vec<fsevents::Event>>,
    scan_root: &Path,
    filter: &CompiledFilter,
    include_hidden: bool,
    dirty_dirs: &mut Vec<PathBuf>,
    dirty_set: &mut HashSet<PathBuf>,
    overflowed: &mut bool,
) {
    while let Ok(batch) = rx.try_recv() {
        for ev in batch {
            if ev.flags & (fsevents::HISTORY_DONE | fsevents::MOUNT_CHANGED) != 0 {
                continue;
            }
            if ev.flags
                & (fsevents::IDS_WRAPPED | fsevents::KERNEL_DROPPED | fsevents::USER_DROPPED)
                != 0
            {
                *overflowed = true;
                push_capture_dir(
                    scan_root.to_path_buf(),
                    scan_root,
                    filter,
                    include_hidden,
                    dirty_dirs,
                    dirty_set,
                    overflowed,
                );
                continue;
            }
            if ev.flags & fsevents::MUST_SCAN_SUBDIRS != 0 {
                if path_starts_with_ci(scan_root, &ev.path) {
                    push_capture_dir(
                        scan_root.to_path_buf(),
                        scan_root,
                        filter,
                        include_hidden,
                        dirty_dirs,
                        dirty_set,
                        overflowed,
                    );
                } else if path_starts_with_ci(&ev.path, scan_root) {
                    push_capture_dir(
                        ev.path,
                        scan_root,
                        filter,
                        include_hidden,
                        dirty_dirs,
                        dirty_set,
                        overflowed,
                    );
                }
                continue;
            }
            if path_starts_with_ci(&ev.path, scan_root) {
                if let Some(parent) = ev.path.parent() {
                    if path_starts_with_ci(parent, scan_root) {
                        push_capture_dir(
                            parent.to_path_buf(),
                            scan_root,
                            filter,
                            include_hidden,
                            dirty_dirs,
                            dirty_set,
                            overflowed,
                        );
                    }
                }
                if ev.flags & fsevents::ITEM_IS_DIR != 0 {
                    push_capture_dir(
                        ev.path,
                        scan_root,
                        filter,
                        include_hidden,
                        dirty_dirs,
                        dirty_set,
                        overflowed,
                    );
                }
            }
        }
    }
}

