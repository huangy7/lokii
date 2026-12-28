use super::*;

pub(super) struct PrimaryScannedItem {
    pub(super) name_start: u32,
    pub(super) name_len: u32,
    pub(super) is_dir: bool,
    pub(super) size: u64,
    pub(super) modified: u64,
    pub(super) created_at: u64,
}

/// 单目录扫描批次：整个目录共享一份 `parent` 前缀与连续 `names` 缓冲，
/// 消除工作线程上按文件分配 `String` 的开销，并让接收侧 `InternHints.parent` 100% 命中。
pub(super) struct PrimaryDirBatch {
    pub(super) parent: String,
    pub(super) names: String,
    pub(super) items: Vec<PrimaryScannedItem>,
}

pub(super) struct PrimaryQueueState {
    pub(super) dirs: std::collections::VecDeque<PathBuf>,
    pub(super) active_workers: usize,
    pub(super) aborted: bool,
}

pub(super) struct PrimaryWorkQueue {
    pub(super) state: parking_lot::Mutex<PrimaryQueueState>,
    pub(super) cvar: parking_lot::Condvar,
}

impl PrimaryWorkQueue {
    pub(super) fn new(initial: Vec<PathBuf>) -> Self {
        Self {
            state: parking_lot::Mutex::new(PrimaryQueueState {
                dirs: initial.into_iter().collect(),
                active_workers: 0,
                aborted: false,
            }),
            cvar: parking_lot::Condvar::new(),
        }
    }

    pub(super) fn pop_blocking(&self) -> Option<PathBuf> {
        let mut guard = self.state.lock();
        loop {
            if guard.aborted {
                return None;
            }
            // 采用 LIFO 深度优先出队：显著压缩峰值目录队列内存占用，并提升内核 VFS dcache 局部性
            if let Some(dir) = guard.dirs.pop_back() {
                guard.active_workers += 1;
                return Some(dir);
            }
            if guard.active_workers == 0 {
                return None;
            }
            self.cvar.wait(&mut guard);
        }
    }

    pub(super) fn finish_dir(&self, new_subdirs: &mut Vec<PathBuf>) {
        let mut guard = self.state.lock();
        guard.active_workers = guard.active_workers.saturating_sub(1);
        let added = if !guard.aborted && !new_subdirs.is_empty() {
            let count = new_subdirs.len();
            guard.dirs.extend(new_subdirs.drain(..));
            count
        } else {
            new_subdirs.clear();
            0
        };
        if guard.dirs.is_empty() && guard.active_workers == 0 {
            self.cvar.notify_all();
        } else if added == 1 {
            // 单子目录入队时仅唤醒一个等待线程，规避多核条件变量惊群
            self.cvar.notify_one();
        } else if added > 1 {
            self.cvar.notify_all();
        }
    }

    pub(super) fn abort(&self) {
        let mut guard = self.state.lock();
        guard.aborted = true;
        guard.dirs.clear();
        self.cvar.notify_all();
    }
}

/// 确保工作线程即使提前退出或 panic 也会递减 `active_workers`，防止其他线程在条件变量上永久阻塞。
pub(super) struct ActiveDirGuard<'a> {
    pub(super) queue: &'a PrimaryWorkQueue,
    pub(super) subdirs: Vec<PathBuf>,
    pub(super) finished: bool,
}

impl<'a> ActiveDirGuard<'a> {
    pub(super) fn new(queue: &'a PrimaryWorkQueue) -> Self {
        Self {
            queue,
            subdirs: Vec::new(),
            finished: false,
        }
    }

    pub(super) fn finish(mut self) {
        self.finished = true;
        self.queue.finish_dir(&mut self.subdirs);
    }
}

impl Drop for ActiveDirGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.subdirs.clear();
            self.queue.finish_dir(&mut self.subdirs);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_borrowed_with_sink(
    paths: &[PathBuf],
    filter: Arc<crate::filter::CompiledFilter>,
    include_hidden: bool,
    skip_paths: &[PathBuf],
    progress: Arc<AtomicUsize>,
    mut sink: impl FnMut(&str, &str, bool, u64, u64, u64, &str) -> Result<(), crate::compact_index::IndexError>,
) -> Result<(), crate::compact_index::IndexError> {
    let scan_roots = deduplicate_scan_roots(paths, &filter, include_hidden);
    let mut initial_dirs = Vec::new();
    let mut ext_buf = String::with_capacity(32);

    for root in &scan_roots {
        if is_protected_or_descendant(root, skip_paths) {
            continue;
        }
        let Ok(root_meta) = std::fs::metadata(root) else {
            continue;
        };
        let root_is_dir = root_meta.is_dir();

        // 显式索引根（depth == None）在未配置全局 include_roots 的测试桩中仍需放行，仅检查系统噪声与显式排除前缀
        let should_descend = if filter.has_empty_include_roots() {
            if crate::filter::is_system_noise_path(root) || filter.matches_excluded_prefix(root) {
                continue;
            }
            root_is_dir
        } else {
            match filter.evaluate_with_hidden(root, root_is_dir, include_hidden) {
                crate::filter::ScopeDecision::HardDrop => continue,
                crate::filter::ScopeDecision::IndexShallowContainer => false,
                crate::filter::ScopeDecision::IndexNormally => root_is_dir,
            }
        };

        let root_str = root.to_string_lossy();
        let root_name = root
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_else(|| root_str.clone());
        let root_size = if root_is_dir { 0 } else { root_meta.len() };
        let root_modified = system_time_to_unix_secs(root_meta.modified());
        let root_created = system_time_to_unix_secs(root_meta.created());
        write_extension_lowercase(&root_name, root_is_dir, &mut ext_buf);
        sink(
            &root_name,
            &root_str,
            root_is_dir,
            root_size,
            root_modified,
            root_created,
            &ext_buf,
        )?;
        progress.fetch_add(1, Ordering::Relaxed);

        if should_descend && !is_dataless_path_stat(root) {
            initial_dirs.push(root.clone());
        }
    }

    if initial_dirs.is_empty() {
        return Ok(());
    }

    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let queue = PrimaryWorkQueue::new(initial_dirs);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (tx, rx) = std::sync::mpsc::sync_channel::<PrimaryDirBatch>(64);

    let filter_ref = &filter;
    let skip_paths_ref = skip_paths;
    let queue_ref = &queue;
    let cancel_ref = &cancel;

    /// 确保接收侧即使在 sink 中发生 panic，也会立即置位 cancel 与 abort 唤醒并终止所有后台扫描 worker。
    struct ScopeAbortGuard<'a> {
        cancel: &'a std::sync::atomic::AtomicBool,
        queue: &'a PrimaryWorkQueue,
    }
    impl Drop for ScopeAbortGuard<'_> {
        fn drop(&mut self) {
            self.cancel.store(true, Ordering::Relaxed);
            self.queue.abort();
        }
    }

    std::thread::scope(|scope| {
        let _abort_on_exit = ScopeAbortGuard {
            cancel: cancel_ref,
            queue: queue_ref,
        };
        for _ in 0..worker_count {
            let worker_tx = tx.clone();
            scope.spawn(move || {
                super::disable_dataless_materialization_on_thread();
                #[cfg(target_os = "macos")]
                let mut bulk_buf = vec![0u64; 8192];
                let mut path_buf = String::with_capacity(512);
                let mut direct_protected: Vec<&PathBuf> = Vec::new();
                let always_mounted = || true;

                while let Some(dir) = queue_ref.pop_blocking() {
                    let mut dir_guard = ActiveDirGuard::new(queue_ref);
                    if cancel_ref.load(Ordering::Relaxed) {
                        dir_guard.finish();
                        break;
                    }

                    let dir_str = dir.to_string_lossy();
                    path_buf.clear();
                    if dir_str == "/" {
                        path_buf.push('/');
                    } else {
                        path_buf.push_str(dir_str.trim_end_matches('/'));
                        path_buf.push('/');
                    }
                    let prefix_len = path_buf.len();

                    // 目录级预判：仅提取直接挂在当前目录之下的受保护子路径与子项过滤上下文，
                    // 避免在枚举海量文件时重复扫描 70+ 条 TCC 规则与 25+ 条排除前缀。
                    direct_protected.clear();
                    if !skip_paths_ref.is_empty() {
                        let child_depth = dir.components().count() + 1;
                        for protected in skip_paths_ref {
                            if protected.components().count() == child_depth
                                && path_starts_with_ci(protected, &dir)
                            {
                                direct_protected.push(protected);
                            }
                        }
                    }
                    let dir_ctx = filter_ref.dir_child_context(&dir, include_hidden);

                    let mut names = String::new();
                    let mut items = Vec::new();
                    let subdirs = &mut dir_guard.subdirs;

                    let mut handle_entry = |raw_name: &std::ffi::OsStr,
                                            name: &str,
                                            is_dir: bool,
                                            size: u64,
                                            modified: u64,
                                            created_at: u64,
                                            is_dataless: bool|
                     -> Result<(), VolumeScanError> {
                        path_buf.truncate(prefix_len);
                        path_buf.push_str(name);
                        let full_path = Path::new(&path_buf);

                        // 没有 FDA 时仅在当前目录存在直接受保护子项时才比对 TCC 列表，避免触发系统权限弹窗
                        if !direct_protected.is_empty()
                            && direct_protected
                                .iter()
                                .any(|protected| paths_equal_ci(full_path, protected))
                        {
                            return Ok(());
                        }

                        match filter_ref.evaluate_child(&dir_ctx, full_path, name, is_dir) {
                            crate::filter::ScopeDecision::HardDrop => return Ok(()),
                            crate::filter::ScopeDecision::IndexShallowContainer => {}
                            crate::filter::ScopeDecision::IndexNormally => {
                                // 未物化的云端目录仅收录目录自身，防止后台扫描触发云端下载
                                if is_dir && !is_dataless {
                                    // 用原始 OsStr 拼接子目录路径，避免非 UTF-8 目录名经 lossy 解码后 open 返回 ENOENT 丢子树
                                    subdirs.push(dir.join(raw_name));
                                }
                            }
                        }

                        let name_start = names.len() as u32;
                        names.push_str(name);
                        items.push(PrimaryScannedItem {
                            name_start,
                            name_len: name.len() as u32,
                            is_dir,
                            size,
                            modified,
                            created_at,
                        });
                        Ok(())
                    };

                    #[cfg(target_os = "macos")]
                    {
                        if let Ok(macos_bulk::BulkOutcome::Unsupported) =
                            macos_bulk::enumerate_dir_bulk(
                                &dir,
                                false,
                                false,
                                &mut bulk_buf,
                                cancel_ref,
                                &always_mounted,
                                &mut handle_entry,
                            )
                        {
                            let _ = enumerate_dir_fallback(
                                &dir,
                                false,
                                false,
                                cancel_ref,
                                &always_mounted,
                                &mut handle_entry,
                            );
                        }
                    }

                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = enumerate_dir_fallback(
                            &dir,
                            false,
                            false,
                            cancel_ref,
                            &always_mounted,
                            &mut handle_entry,
                        );
                    }

                    // 先把新发现的子目录放回工作队列，再发送当前目录条目批次，避免通道背压时饿死空闲 worker
                    dir_guard.finish();

                    if !items.is_empty() {
                        let parent = path_buf[..prefix_len].to_owned();
                        if worker_tx
                            .send(PrimaryDirBatch {
                                parent,
                                names,
                                items,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            });
        }
        // 关闭主线程持有的发送端，确保所有 worker 结束后 rx 正常结束迭代
        drop(tx);

        let mut sink_path_buf = String::with_capacity(512);
        let mut sink_result: Result<(), crate::compact_index::IndexError> = Ok(());

        for batch in rx {
            sink_path_buf.clear();
            sink_path_buf.push_str(&batch.parent);
            let prefix_len = sink_path_buf.len();
            let mut batch_count = 0usize;

            for item in &batch.items {
                let start = item.name_start as usize;
                let end = start + item.name_len as usize;
                let name = &batch.names[start..end];
                sink_path_buf.truncate(prefix_len);
                sink_path_buf.push_str(name);
                write_extension_lowercase(name, item.is_dir, &mut ext_buf);
                if let Err(err) = sink(
                    name,
                    &sink_path_buf,
                    item.is_dir,
                    item.size,
                    item.modified,
                    item.created_at,
                    &ext_buf,
                ) {
                    sink_result = Err(err);
                    cancel_ref.store(true, Ordering::Relaxed);
                    queue_ref.abort();
                    break;
                }
                batch_count += 1;
            }
            if batch_count > 0 {
                progress.fetch_add(batch_count, Ordering::Relaxed);
            }
            if sink_result.is_err() {
                break;
            }
        }

        sink_result
    })
}

