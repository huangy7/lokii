use super::*;


pub(super) fn enumerate_dir_fallback(
    dir: &Path,
    is_root: bool,
    abort_on_disconnect: bool,
    cancel: &std::sync::atomic::AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    on_entry: impl FnMut(&std::ffi::OsStr, &str, bool, u64, u64, u64, bool) -> Result<(), VolumeScanError>,
) -> Result<(), VolumeScanError> {
    enumerate_dir_fallback_inner(
        dir,
        is_root,
        abort_on_disconnect,
        false,
        cancel,
        is_mounted,
        on_entry,
    )
    .map(|_| ())
}

fn enumerate_dir_fallback_strict(
    dir: &Path,
    is_root: bool,
    abort_on_disconnect: bool,
    cancel: &std::sync::atomic::AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    on_entry: impl FnMut(&std::ffi::OsStr, &str, bool, u64, u64, u64, bool) -> Result<(), VolumeScanError>,
) -> Result<bool, VolumeScanError> {
    enumerate_dir_fallback_inner(
        dir,
        is_root,
        abort_on_disconnect,
        true,
        cancel,
        is_mounted,
        on_entry,
    )
}

fn enumerate_dir_fallback_inner(
    dir: &Path,
    is_root: bool,
    abort_on_disconnect: bool,
    strict_complete: bool,
    cancel: &std::sync::atomic::AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    mut on_entry: impl FnMut(&std::ffi::OsStr, &str, bool, u64, u64, u64, bool) -> Result<(), VolumeScanError>,
) -> Result<bool, VolumeScanError> {
    let read_dir = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            if abort_on_disconnect && is_disconnect_error(&err, is_mounted) {
                return Err(VolumeScanError::Disconnected(err.to_string()));
            }
            if is_root {
                return Err(VolumeScanError::RootUnavailable(err.to_string()));
            }
            return Ok(!strict_complete);
        }
    };

    for entry_res in read_dir {
        if cancel.load(Ordering::Relaxed) {
            return Err(VolumeScanError::Cancelled);
        }
        let entry = match entry_res {
            Ok(e) => e,
            Err(err) => {
                if abort_on_disconnect && is_disconnect_error(&err, is_mounted) {
                    return Err(VolumeScanError::Disconnected(err.to_string()));
                }
                if strict_complete {
                    return Ok(false);
                }
                continue;
            }
        };
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(err) => {
                if abort_on_disconnect && is_disconnect_error(&err, is_mounted) {
                    return Err(VolumeScanError::Disconnected(err.to_string()));
                }
                if strict_complete {
                    if err.kind() == std::io::ErrorKind::NotFound && is_mounted() {
                        continue;
                    }
                    return Ok(false);
                }
                continue;
            }
        };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let is_dir = meta.is_dir();
        let size = if is_dir { 0 } else { meta.len() };
        let modified = system_time_to_unix_secs(meta.modified());
        let created_at = system_time_to_unix_secs(meta.created());
        let is_dataless = is_dataless_path_lstat(&entry.path());
        on_entry(&name, &name_str, is_dir, size, modified, created_at, is_dataless)?;
    }
    Ok(true)
}

/// 原子扫描独立挂载卷并直接流式写入 `CompactIndex`。
///
/// 性能与安全设计：
/// 1. 在 macOS 上优先使用 `getattrlistbulk(2)` 单线程批量读取目录与元数据，规避多线程并发打 SMB 导致的内核锁竞争
///    与 Rayon 线程忙等，同时把原本每文件一次的 `lstat` 合并为批量系统调用；不支持的文件系统自动回退 `read_dir`；
/// 2. 直接借用复用缓冲区并配合 `InternHints` 流式写入 `CompactIndex`，省去中间 `Vec<FileEntry>` 峰值内存与海量堆分配；
/// 3. 每个批次与目录切换均检查 `cancel` 和卷断开错误，RAII 立即关闭目录句柄，确保卸载和取消零残留。
pub fn scan_volume_compact_atomic(
    root: &Path,
    filter: &crate::filter::CompiledFilter,
    cancel: &Arc<std::sync::atomic::AtomicBool>,
    is_mounted: &dyn Fn() -> bool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<crate::compact_index::CompactIndex, VolumeScanError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(VolumeScanError::Cancelled);
    }

    if !is_mounted() {
        return Err(VolumeScanError::Disconnected(format!(
            "volume at {:?} is not mounted",
            root
        )));
    }

    let root_meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(err) => {
            if is_disconnect_error(&err, is_mounted) {
                return Err(VolumeScanError::Disconnected(err.to_string()));
            } else {
                return Err(VolumeScanError::RootUnavailable(err.to_string()));
            }
        }
    };

    if !root_meta.is_dir() {
        return Err(VolumeScanError::RootUnavailable(format!(
            "{:?} is not a directory",
            root
        )));
    }

    let mut index = crate::compact_index::CompactIndex::new();
    let mut hints = crate::compact_index::InternHints::default();
    let mut path_buf = String::with_capacity(512);
    let mut ext_buf = String::with_capacity(32);
    #[cfg(target_os = "macos")]
    let mut bulk_buf = vec![0u64; 8192]; // 64 KiB 8 字节对齐批量属性缓冲区

    let root_str = root.to_string_lossy();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| root_str.clone());
    let root_modified = system_time_to_unix_secs(root_meta.modified());
    let root_created = system_time_to_unix_secs(root_meta.created());
    index
        .push_borrowed_with_hints(
            &root_name,
            &root_str,
            true,
            0,
            root_modified,
            root_created,
            "",
            &mut hints,
        )
        .map_err(|e| VolumeScanError::IndexLimit(e.to_string()))?;

    let mut progress_count = 1u64;
    on_progress(progress_count);

    if is_dataless_path_stat(root) {
        return Ok(index);
    }

    let mut dirs = std::collections::VecDeque::new();
    dirs.push_back(root.to_path_buf());
    let mut is_first_dir = true;
    let include_hidden = filter.include_hidden();

    while let Some(dir) = dirs.pop_back() {
        if cancel.load(Ordering::Relaxed) {
            return Err(VolumeScanError::Cancelled);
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
        let is_root = is_first_dir;
        is_first_dir = false;
        let dir_ctx = filter.dir_child_context(&dir, include_hidden);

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
            let decision = filter.evaluate_child(&dir_ctx, Path::new(&path_buf), name, is_dir);
            match decision {
                crate::filter::ScopeDecision::HardDrop => return Ok(()),
                crate::filter::ScopeDecision::IndexShallowContainer => {}
                crate::filter::ScopeDecision::IndexNormally => {
                    if is_dir && !is_dataless {
                        dirs.push_back(dir.join(raw_name));
                    }
                }
            }

            write_extension_lowercase(name, is_dir, &mut ext_buf);
            index
                .push_borrowed_with_hints(
                    name,
                    &path_buf,
                    is_dir,
                    size,
                    modified,
                    created_at,
                    &ext_buf,
                    &mut hints,
                )
                .map_err(|e| VolumeScanError::IndexLimit(e.to_string()))?;

            progress_count += 1;
            on_progress(progress_count);
            Ok(())
        };

        #[cfg(target_os = "macos")]
        {
            match macos_bulk::enumerate_dir_bulk(
                &dir,
                is_root,
                true,
                &mut bulk_buf,
                cancel,
                is_mounted,
                &mut handle_entry,
            )? {
                macos_bulk::BulkOutcome::Done => {}
                macos_bulk::BulkOutcome::Unsupported => {
                    enumerate_dir_fallback(&dir, is_root, true, cancel, is_mounted, &mut handle_entry)?;
                }
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            enumerate_dir_fallback(&dir, is_root, true, cancel, is_mounted, &mut handle_entry)?;
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(VolumeScanError::Cancelled);
    }

    Ok(index)
}

/// `list_dir_shallow` 返回的单个直接子项磁盘快照。
#[derive(Debug, Clone)]
pub(crate) struct ShallowDirEntry {
    pub raw_name: std::ffi::OsString,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
    pub created_at: u64,
    pub is_dataless: bool,
    pub is_shallow_container: bool,
}

/// 网络卷浅层目录枚举结果：严格区分「确认不存在」与「网络抖动/权限/取消等瞬态错误」，
/// 避免暂时断连或权限波动被误判为目录已删除而误删索引。
#[derive(Debug)]
pub(crate) enum ShallowDirResult {
    Entries(Vec<ShallowDirEntry>),
    NotFound,
    NotADir,
    TransientError,
}

/// 仅枚举 `dir` 下一层直接子项并应用目录级过滤，不递归进入任何子目录。
pub(crate) fn list_dir_shallow(
    dir: &Path,
    filter: &crate::filter::CompiledFilter,
    cancel: &std::sync::atomic::AtomicBool,
    is_mounted: &dyn Fn() -> bool,
) -> ShallowDirResult {
    if cancel.load(Ordering::Relaxed) || !is_mounted() {
        return ShallowDirResult::TransientError;
    }

    let meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) => {
            if is_disconnect_error(&err, is_mounted) {
                return ShallowDirResult::TransientError;
            }
            if err.kind() == std::io::ErrorKind::NotFound && is_mounted() {
                return ShallowDirResult::NotFound;
            }
            return ShallowDirResult::TransientError;
        }
    };

    if !meta.is_dir() {
        return ShallowDirResult::NotADir;
    }

    if is_dataless_path_lstat(dir) {
        return ShallowDirResult::Entries(Vec::new());
    }

    let dir_str = dir.to_string_lossy();
    let mut path_buf = String::with_capacity(dir_str.len() + 64);
    if dir_str == "/" {
        path_buf.push('/');
    } else {
        path_buf.push_str(dir_str.trim_end_matches('/'));
        path_buf.push('/');
    }
    let prefix_len = path_buf.len();
    let dir_ctx = filter.dir_child_context(dir, filter.include_hidden());
    let mut entries = Vec::new();
    #[cfg(target_os = "macos")]
    let mut bulk_buf = vec![0u64; 8192];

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
        match filter.evaluate_child(&dir_ctx, Path::new(&path_buf), name, is_dir) {
            crate::filter::ScopeDecision::HardDrop => {}
            crate::filter::ScopeDecision::IndexShallowContainer => {
                entries.push(ShallowDirEntry {
                    raw_name: raw_name.to_os_string(),
                    name: name.to_owned(),
                    is_dir,
                    size,
                    modified,
                    created_at,
                    is_dataless,
                    is_shallow_container: true,
                });
            }
            crate::filter::ScopeDecision::IndexNormally => {
                entries.push(ShallowDirEntry {
                    raw_name: raw_name.to_os_string(),
                    name: name.to_owned(),
                    is_dir,
                    size,
                    modified,
                    created_at,
                    is_dataless,
                    is_shallow_container: false,
                });
            }
        }
        Ok(())
    };

    #[cfg(target_os = "macos")]
    let enum_res: Result<bool, VolumeScanError> = match macos_bulk::enumerate_dir_bulk_strict(
        dir,
        true,
        true,
        &mut bulk_buf,
        cancel,
        is_mounted,
        &mut handle_entry,
    ) {
        Ok(macos_bulk::StrictBulkOutcome::Done) => Ok(true),
        Ok(macos_bulk::StrictBulkOutcome::Incomplete) => Ok(false),
        Ok(macos_bulk::StrictBulkOutcome::Unsupported) => {
            enumerate_dir_fallback_strict(dir, true, true, cancel, is_mounted, &mut handle_entry)
        }
        Err(err) => Err(err),
    };

    #[cfg(not(target_os = "macos"))]
    let enum_res: Result<bool, VolumeScanError> =
        enumerate_dir_fallback_strict(dir, true, true, cancel, is_mounted, &mut handle_entry);

    match enum_res {
        Ok(false) => ShallowDirResult::TransientError,
        Ok(true) => {
            if cancel.load(Ordering::Relaxed) || !is_mounted() {
                ShallowDirResult::TransientError
            } else {
                ShallowDirResult::Entries(entries)
            }
        }
        Err(
            VolumeScanError::Disconnected(_)
            | VolumeScanError::Cancelled
            | VolumeScanError::IndexLimit(_),
        ) => ShallowDirResult::TransientError,
        Err(VolumeScanError::RootUnavailable(_)) => match std::fs::symlink_metadata(dir) {
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    && !is_disconnect_error(&err, is_mounted)
                    && is_mounted() =>
            {
                ShallowDirResult::NotFound
            }
            Ok(m) if !m.is_dir() => ShallowDirResult::NotADir,
            _ => ShallowDirResult::TransientError,
        },
    }
}

/// 单线程批量扫描单个子树（网络卷发现全新子目录时使用），避免多线程并发打 SMB。
pub(crate) fn scan_subtree_serial(
    root: &Path,
    filter: &crate::filter::CompiledFilter,
    cancel: &std::sync::atomic::AtomicBool,
    is_mounted: &dyn Fn() -> bool,
) -> Result<Vec<FileEntry>, VolumeScanError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(VolumeScanError::Cancelled);
    }
    if !is_mounted() {
        return Err(VolumeScanError::Disconnected(format!(
            "volume for {root:?} is not mounted"
        )));
    }

    let root_meta = match std::fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(err) => {
            if is_disconnect_error(&err, is_mounted) {
                return Err(VolumeScanError::Disconnected(err.to_string()));
            }
            return Err(VolumeScanError::RootUnavailable(err.to_string()));
        }
    };

    let root_is_dir = root_meta.is_dir();
    let include_hidden = filter.include_hidden();
    let root_decision = filter.evaluate_with_hidden(root, root_is_dir, include_hidden);
    if root_decision == crate::filter::ScopeDecision::HardDrop {
        return Ok(Vec::new());
    }

    let root_str = root.to_string_lossy().into_owned();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root_str.clone());
    let mut ext_buf = String::with_capacity(32);
    write_extension_lowercase(&root_name, root_is_dir, &mut ext_buf);
    let mut entries = vec![FileEntry {
        name: root_name,
        path: root_str,
        is_dir: root_is_dir,
        size: if root_is_dir { 0 } else { root_meta.len() },
        modified: system_time_to_unix_secs(root_meta.modified()),
        created_at: system_time_to_unix_secs(root_meta.created()),
        extension: ext_buf.clone(),
    }];

    if root_decision == crate::filter::ScopeDecision::IndexShallowContainer
        || !root_is_dir
        || is_dataless_path_lstat(root)
    {
        return Ok(entries);
    }

    let mut dirs = std::collections::VecDeque::new();
    dirs.push_back(root.to_path_buf());
    let mut is_first_dir = true;
    let mut path_buf = String::with_capacity(512);
    #[cfg(target_os = "macos")]
    let mut bulk_buf = vec![0u64; 8192];

    while let Some(dir) = dirs.pop_back() {
        if cancel.load(Ordering::Relaxed) {
            return Err(VolumeScanError::Cancelled);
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
        let is_root = is_first_dir;
        is_first_dir = false;
        let dir_ctx = filter.dir_child_context(&dir, include_hidden);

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
            match filter.evaluate_child(&dir_ctx, Path::new(&path_buf), name, is_dir) {
                crate::filter::ScopeDecision::HardDrop => return Ok(()),
                crate::filter::ScopeDecision::IndexShallowContainer => {}
                crate::filter::ScopeDecision::IndexNormally => {
                    if is_dir && !is_dataless {
                        dirs.push_back(dir.join(raw_name));
                    }
                }
            }
            write_extension_lowercase(name, is_dir, &mut ext_buf);
            entries.push(FileEntry {
                name: name.to_owned(),
                path: path_buf.clone(),
                is_dir,
                size,
                modified,
                created_at,
                extension: ext_buf.clone(),
            });
            Ok(())
        };

        #[cfg(target_os = "macos")]
        {
            match macos_bulk::enumerate_dir_bulk(
                &dir,
                is_root,
                true,
                &mut bulk_buf,
                cancel,
                is_mounted,
                &mut handle_entry,
            )? {
                macos_bulk::BulkOutcome::Done => {}
                macos_bulk::BulkOutcome::Unsupported => {
                    enumerate_dir_fallback(&dir, is_root, true, cancel, is_mounted, &mut handle_entry)?;
                }
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            enumerate_dir_fallback(&dir, is_root, true, cancel, is_mounted, &mut handle_entry)?;
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(VolumeScanError::Cancelled);
    }
    if !is_mounted() {
        return Err(VolumeScanError::Disconnected(format!(
            "volume for {root:?} left mount table during subtree scan"
        )));
    }

    Ok(entries)
}

/// 并行原子扫描本地外置高速卷（如 Thunderbolt / USB-C 外置 SSD）并流式写入 `CompactIndex`。
///
/// 采用 DFS 工作队列（上限 8 线程）+ 目录级 O(1) 过滤 + `getattrlistbulk(2)` 批量属性读取；
/// 任何工作线程检测到取消或卷卸载断开错误时立即中止全队列并释放句柄，避免卸载残留。
pub fn scan_volume_compact_atomic_parallel(
    root: &Path,
    filter: &crate::filter::CompiledFilter,
    cancel: &Arc<std::sync::atomic::AtomicBool>,
    is_mounted: &(dyn Fn() -> bool + Sync),
    on_progress: &mut dyn FnMut(u64),
) -> Result<crate::compact_index::CompactIndex, VolumeScanError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(VolumeScanError::Cancelled);
    }

    if !is_mounted() {
        return Err(VolumeScanError::Disconnected(format!(
            "volume at {:?} is not mounted",
            root
        )));
    }

    let root_meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(err) => {
            if is_disconnect_error(&err, is_mounted) {
                return Err(VolumeScanError::Disconnected(err.to_string()));
            } else {
                return Err(VolumeScanError::RootUnavailable(err.to_string()));
            }
        }
    };

    if !root_meta.is_dir() {
        return Err(VolumeScanError::RootUnavailable(format!(
            "{:?} is not a directory",
            root
        )));
    }

    let mut index = crate::compact_index::CompactIndex::new();
    let mut hints = crate::compact_index::InternHints::default();
    let mut ext_buf = String::with_capacity(32);

    let root_str = root.to_string_lossy();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| root_str.clone());
    let root_modified = system_time_to_unix_secs(root_meta.modified());
    let root_created = system_time_to_unix_secs(root_meta.created());
    index
        .push_borrowed_with_hints(
            &root_name,
            &root_str,
            true,
            0,
            root_modified,
            root_created,
            "",
            &mut hints,
        )
        .map_err(|e| VolumeScanError::IndexLimit(e.to_string()))?;

    let mut progress_count = 1u64;
    on_progress(progress_count);

    if is_dataless_path_stat(root) {
        return Ok(index);
    }

    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let queue = PrimaryWorkQueue::new(vec![root.to_path_buf()]);
    let local_abort = std::sync::atomic::AtomicBool::new(false);
    let first_error: parking_lot::Mutex<Option<VolumeScanError>> = parking_lot::Mutex::new(None);
    let (tx, rx) = std::sync::mpsc::sync_channel::<PrimaryDirBatch>(64);
    let include_hidden = filter.include_hidden();

    let queue_ref = &queue;
    let cancel_ref = cancel.as_ref();
    let local_abort_ref = &local_abort;
    let first_error_ref = &first_error;

    struct VolumeAbortGuard<'a> {
        local_abort: &'a std::sync::atomic::AtomicBool,
        queue: &'a PrimaryWorkQueue,
    }
    impl Drop for VolumeAbortGuard<'_> {
        fn drop(&mut self) {
            self.local_abort.store(true, Ordering::Relaxed);
            self.queue.abort();
        }
    }

    let sink_result: Result<(), VolumeScanError> = std::thread::scope(|scope| {
        let _abort_on_exit = VolumeAbortGuard {
            local_abort: local_abort_ref,
            queue: queue_ref,
        };

        for _ in 0..worker_count {
            let worker_tx = tx.clone();
            scope.spawn(move || {
                super::disable_dataless_materialization_on_thread();
                #[cfg(target_os = "macos")]
                let mut bulk_buf = vec![0u64; 8192];
                let mut path_buf = String::with_capacity(512);

                while let Some(dir) = queue_ref.pop_blocking() {
                    let mut dir_guard = ActiveDirGuard::new(queue_ref);
                    if cancel_ref.load(Ordering::Relaxed) || local_abort_ref.load(Ordering::Relaxed)
                    {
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
                    let is_root = dir.as_path() == root;
                    let dir_ctx = filter.dir_child_context(&dir, include_hidden);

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
                        if local_abort_ref.load(Ordering::Relaxed) {
                            return Err(VolumeScanError::Cancelled);
                        }
                        path_buf.truncate(prefix_len);
                        path_buf.push_str(name);
                        let decision =
                            filter.evaluate_child(&dir_ctx, Path::new(&path_buf), name, is_dir);
                        match decision {
                            crate::filter::ScopeDecision::HardDrop => return Ok(()),
                            crate::filter::ScopeDecision::IndexShallowContainer => {}
                            crate::filter::ScopeDecision::IndexNormally => {
                                if is_dir && !is_dataless {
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

                    let enum_res: Result<(), VolumeScanError> = {
                        #[cfg(target_os = "macos")]
                        {
                            match macos_bulk::enumerate_dir_bulk(
                                &dir,
                                is_root,
                                true,
                                &mut bulk_buf,
                                cancel_ref,
                                is_mounted,
                                &mut handle_entry,
                            ) {
                                Ok(macos_bulk::BulkOutcome::Done) => Ok(()),
                                Ok(macos_bulk::BulkOutcome::Unsupported) => enumerate_dir_fallback(
                                    &dir,
                                    is_root,
                                    true,
                                    cancel_ref,
                                    is_mounted,
                                    &mut handle_entry,
                                ),
                                Err(err) => Err(err),
                            }
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            enumerate_dir_fallback(
                                &dir,
                                is_root,
                                true,
                                cancel_ref,
                                is_mounted,
                                &mut handle_entry,
                            )
                        }
                    };

                    if let Err(err) = enum_res {
                        let mut slot = first_error_ref.lock();
                        if slot.is_none() {
                            *slot = Some(err);
                        }
                        drop(slot);
                        local_abort_ref.store(true, Ordering::Relaxed);
                        queue_ref.abort();
                        dir_guard.subdirs.clear();
                        dir_guard.finish();
                        break;
                    }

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
        drop(tx);

        let mut sink_path_buf = String::with_capacity(512);
        let mut res: Result<(), VolumeScanError> = Ok(());
        for batch in rx {
            if cancel_ref.load(Ordering::Relaxed) {
                res = Err(VolumeScanError::Cancelled);
                local_abort_ref.store(true, Ordering::Relaxed);
                queue_ref.abort();
                break;
            }
            sink_path_buf.clear();
            sink_path_buf.push_str(&batch.parent);
            let prefix_len = sink_path_buf.len();

            for item in &batch.items {
                let start = item.name_start as usize;
                let end = start + item.name_len as usize;
                let name = &batch.names[start..end];
                sink_path_buf.truncate(prefix_len);
                sink_path_buf.push_str(name);
                write_extension_lowercase(name, item.is_dir, &mut ext_buf);
                if let Err(err) = index.push_borrowed_with_hints(
                    name,
                    &sink_path_buf,
                    item.is_dir,
                    item.size,
                    item.modified,
                    item.created_at,
                    &ext_buf,
                    &mut hints,
                ) {
                    res = Err(VolumeScanError::IndexLimit(err.to_string()));
                    local_abort_ref.store(true, Ordering::Relaxed);
                    queue_ref.abort();
                    break;
                }
                progress_count += 1;
                on_progress(progress_count);
            }
            if res.is_err() {
                break;
            }
        }
        res
    });

    if cancel.load(Ordering::Relaxed) {
        return Err(VolumeScanError::Cancelled);
    }
    if let Some(err) = first_error.into_inner() {
        return Err(err);
    }
    sink_result?;

    Ok(index)
}
