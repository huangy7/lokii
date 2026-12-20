use super::*;

pub(in crate::volume_manager) fn open_volume_stream(
    mount_root: &Path,
    subpath: &str,
    active_path: &Path,
    since: u64,
    tx: mpsc::Sender<Vec<fsevents::Event>>,
) -> Option<fsevents::Stream> {
    match fsevents::watch_device(mount_root, subpath, since, tx.clone()) {
        Some(stream) => Some(stream),
        None => fsevents::watch(&[active_path.to_path_buf()], since, tx),
    }
}

pub(in crate::volume_manager) enum StreamStartPlan {
    Start {
        since: u64,
        new_journal_uuid: Option<String>,
        persist_manifest: bool,
    },
    KeepWithoutStream {
        new_journal_uuid: Option<String>,
        persist_manifest: bool,
    },
    InvalidateJournal,
}

pub(in crate::volume_manager) fn plan_stream_start(
    persistent: bool,
    require_journal_verify: bool,
    stored_journal_uuid: Option<&str>,
    live_uuid: Option<&str>,
    since_event_id: Option<u64>,
    now_id: u64,
) -> StreamStartPlan {
    if !require_journal_verify {
        let since = since_event_id
            .filter(|&id| id > 0 && id <= now_id)
            .unwrap_or(fsevents::SINCE_NOW);
        if live_uuid.is_some() || !persistent {
            return StreamStartPlan::Start {
                since,
                new_journal_uuid: live_uuid.map(str::to_owned),
                persist_manifest: false,
            };
        }
        return StreamStartPlan::KeepWithoutStream {
            new_journal_uuid: None,
            persist_manifest: false,
        };
    }

    // require_journal_verify == true（冷/热重启、拔插重挂、在线裁剪续接、FilterWidened 实时流）：
    // 同挂载会话内（UUID 匹配且检查点有效）：APFS/HFS+ 与 ExFAT 均从 last_event_id 回放历史并续接实时流
    if live_uuid.is_some() && stored_journal_uuid == live_uuid {
        if let Some(id) = since_event_id.filter(|&id| id > 0 && id <= now_id) {
            return StreamStartPlan::Start {
                since: id,
                new_journal_uuid: live_uuid.map(str::to_owned),
                persist_manifest: false,
            };
        }
        if persistent {
            return StreamStartPlan::InvalidateJournal;
        }
        return StreamStartPlan::Start {
            since: fsevents::SINCE_NOW,
            new_journal_uuid: live_uuid.map(str::to_owned),
            persist_manifest: false,
        };
    }

    // 上次与本次都读不到日志 UUID：卷从未有过事件日志（如以不浏览方式挂载的磁盘映像），
    // 不存在「日志被重置」，提示重扫只会每次挂载都误报。保持在线、不挂流，改由按卷定时重扫保持最新。
    if stored_journal_uuid.is_none() && live_uuid.is_none() {
        return StreamStartPlan::KeepWithoutStream {
            new_journal_uuid: None,
            persist_manifest: false,
        };
    }

    // 跨重启/拔插导致 UUID 轮换或缺失：
    // APFS/HFS+ 持久日志卷明确失效 -> NeedsConfirmation(JournalInvalidated)；
    // ExFAT/FAT32/NTFS 等非持久日志卷静默更新 UUID、复用旧缓存并从 SINCE_NOW 接实时流。
    if persistent {
        StreamStartPlan::InvalidateJournal
    } else {
        StreamStartPlan::Start {
            since: fsevents::SINCE_NOW,
            new_journal_uuid: live_uuid.map(str::to_owned),
            persist_manifest: stored_journal_uuid != live_uuid,
        }
    }
}

/// macOS 挂载卷时，`NSWorkspace.didMountNotification` 常比 `fseventsd` 加载 `.fseventsd/fseventsd-uuid`
/// 早数十至数百毫秒（大容量机械盘唤醒时可达 1~2 秒）；仅在首次返回 `None` 时按短退避重试，
/// 一旦拿到 UUID 或取消标记置位立即返回，彻底消除插盘瞬间的 `JournalInvalidated` 误判。
pub(in crate::volume_manager) fn poll_live_journal_uuid(
    provider: &JournalUuidProvider,
    path: &Path,
    cancel: &AtomicBool,
    max_wait: Duration,
) -> Option<String> {
    if let Some(uuid) = (provider)(path) {
        return Some(uuid);
    }
    if max_wait.is_zero() {
        return None;
    }
    let deadline = Instant::now() + max_wait;
    let mut step = Duration::from_millis(100);
    while Instant::now() < deadline {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(step.min(remaining));
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(uuid) = (provider)(path) {
            return Some(uuid);
        }
        step = (step * 2).min(Duration::from_millis(500));
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(in crate::volume_manager) fn attach_stream_for_job(
    inner: &Arc<RwLock<CoordinatorInner>>,
    manifest_save_lock: &Arc<Mutex<()>>,
    queue: &Arc<WorkerQueue>,
    fast_mount_lister: &Arc<dyn Fn() -> Vec<MountedFsInfo> + Send + Sync>,
    journal_uuid_provider: &JournalUuidProvider,
    journal_ready_wait: Duration,
    volumes_dir: &Path,
    job: AttachStreamJob,
) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }

    if job.kind == VolumeKind::Network {
        attach_network_stream_for_job(
            inner,
            manifest_save_lock,
            queue,
            fast_mount_lister,
            volumes_dir,
            job,
        );
        return;
    }

    let persistent = fstype_supports_persistent_fsevents_journal(&job.fstype);
    let wait = if persistent || job.stored_journal_uuid.is_some() {
        journal_ready_wait
    } else {
        Duration::ZERO
    };
    let live_uuid = poll_live_journal_uuid(journal_uuid_provider, &job.active_path, &job.cancel, wait);
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }
    let now_id = fsevents::current_event_id();

    let unavailable = |journal_uuid, persist_manifest| WorkerEvent::StreamUnavailable {
        volume_id: job.volume_id.clone(),
        generation: job.generation,
        journal_uuid,
        persist_manifest,
    };
    let invalidated = || WorkerEvent::JournalInvalidated {
        volume_id: job.volume_id.clone(),
        generation: job.generation,
    };
    let (since, new_journal_uuid, persist_manifest) = match plan_stream_start(
        persistent,
        job.require_journal_verify,
        job.stored_journal_uuid.as_deref(),
        live_uuid.as_deref(),
        job.since_event_id,
        now_id,
    ) {
        StreamStartPlan::Start {
            since,
            new_journal_uuid,
            persist_manifest,
        } => (since, new_journal_uuid, persist_manifest),
        StreamStartPlan::KeepWithoutStream {
            new_journal_uuid,
            persist_manifest,
        } => {
            complete(inner, manifest_save_lock, volumes_dir, queue, unavailable(new_journal_uuid, persist_manifest));
            return;
        }
        StreamStartPlan::InvalidateJournal => {
            complete(inner, manifest_save_lock, volumes_dir, queue, invalidated());
            return;
        }
    };

    let (tx, rx) = mpsc::channel();
    let stream_opt = open_volume_stream(&job.mount_root, &job.subpath, &job.active_path, since, tx);
    let Some(stream) = stream_opt else {
        let event = if persistent && job.require_journal_verify {
            invalidated()
        } else {
            unavailable(new_journal_uuid, persist_manifest)
        };
        complete(inner, manifest_save_lock, volumes_dir, queue, event);
        return;
    };

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let stream_slot = Arc::new(Mutex::new(Some(stream)));
    let stream_slot_loop = Arc::clone(&stream_slot);
    let weak_inner = Arc::downgrade(inner);
    let weak_queue = Arc::downgrade(queue);
    let manifest_lock_loop = Arc::clone(manifest_save_lock);
    let volumes_dir_loop = volumes_dir.to_path_buf();
    let volume_id = job.volume_id.clone();
    let generation = job.generation;
    let active_root = job.active_path.clone();
    let reopen_mount_root = job.mount_root.clone();
    let reopen_subpath = job.subpath.clone();
    let reopen_active_path = job.active_path.clone();
    let filter = CompiledFilter::for_volume_snapshot(&job.target_snapshot, &job.active_path);
    let include_hidden = job.target_snapshot.include_hidden;
    let store = job.store.clone();
    let initial_seen = if since == fsevents::SINCE_NOW {
        now_id
    } else {
        since
    };

    let loop_mount_root = reopen_mount_root.clone();
    let thread = std::thread::Builder::new()
        .name(format!("vol-fs-{}", &volume_id[..volume_id.len().min(8)]))
        .spawn(move || {
            run_volume_stream_loop(
                rx,
                stream_slot_loop,
                stop_flag,
                VolumeStreamTask {
                    target: VolumeStreamTarget {
                        inner: weak_inner,
                        queue: weak_queue,
                        manifest_save_lock: manifest_lock_loop,
                        volumes_dir: volumes_dir_loop,
                        volume_id,
                        generation,
                    },
                    scope: VolumeStreamScope {
                        mount_root: loop_mount_root,
                        active_root,
                        filter,
                        include_hidden,
                    },
                    store,
                    initial_seen,
                    gap_quiet: VOLUME_GAP_QUIET,
                },
                move |replay_since| {
                    let (new_tx, new_rx) = mpsc::channel();
                    let new_stream = open_volume_stream(
                        &reopen_mount_root,
                        &reopen_subpath,
                        &reopen_active_path,
                        replay_since,
                        new_tx,
                    )?;
                    Some((new_stream, new_rx))
                },
            );
        })
        .ok();

    let handle = VolumeStreamHandle {
        stream: stream_slot,
        stop,
        thread,
    };
    let attached = StreamAttached {
        volume_id: job.volume_id,
        generation: job.generation,
        journal_uuid: new_journal_uuid,
        persist_manifest,
        target_snapshot: job.target_snapshot,
        handle,
    };
    complete(inner, manifest_save_lock, volumes_dir, queue, WorkerEvent::StreamAttached(Box::new(attached)));
}

/// 外置卷事件流的监听范围：事件是否进入索引只取决于这里的根路径与过滤规则。
pub(in crate::volume_manager) struct VolumeStreamScope {
    /// 整卷挂载点
    pub(in crate::volume_manager) mount_root: PathBuf,
    /// 实际监听的根（整卷或卷内子路径）
    pub(in crate::volume_manager) active_root: PathBuf,
    pub(in crate::volume_manager) filter: CompiledFilter,
    pub(in crate::volume_manager) include_hidden: bool,
}

impl VolumeStreamScope {
    pub(in crate::volume_manager) fn admits(&self, path: &Path) -> bool {
        path_starts_with_ci(path, &self.active_root)
            && !self.filter.is_excluded(path)
            && (self.include_hidden || !is_under_hidden_dir(&self.active_root, path))
    }

    pub(in crate::volume_manager) fn is_subpath_root(&self) -> bool {
        !paths_equal_ci(&self.active_root, &self.mount_root)
    }
}

/// 卷内子路径根在收到删移类事件时的磁盘状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::volume_manager) enum SubpathRootState {
    /// 整卷已卸载：交由挂载生命周期处理，事件流不动索引
    MountGone,
    /// 卷仍挂载而子路径根已不存在
    RootMissing,
    RootPresent,
}

pub(in crate::volume_manager) fn probe_subpath_root(scope: &VolumeStreamScope) -> SubpathRootState {
    if !scope.mount_root.exists() {
        SubpathRootState::MountGone
    } else if std::fs::symlink_metadata(&scope.active_root).is_err() {
        SubpathRootState::RootMissing
    } else {
        SubpathRootState::RootPresent
    }
}

/// 外置卷事件流对单个事件的处置。
///
/// 与主索引的处置不同：外置卷无法像主索引那样随时全量对账（可能是休眠的机械硬盘或慢速网络卷），
/// 因此一切「本会话改动已确定丢失」的信号都升级为日志失效，保留旧缓存只读可搜并等待用户确认重扫。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::volume_manager) enum VolumeEventAction {
    /// 历史事件已全部送达
    HistoryDone,
    /// 用户态丢事件：冻结已应用位置，静默后重放
    UserDropped,
    /// 事件日志不可恢复：停止实时流，升级为待确认
    InvalidateJournal,
    /// 合并进待刷入批次
    Enqueue { flags: u32, inode: Option<u64> },
    Ignore,
}

/// 事件流级信号：无论是否处于丢事件冻结期都必须立即处理
pub(in crate::volume_manager) fn volume_stream_signal(flags: u32) -> Option<VolumeEventAction> {
    if flags & fsevents::HISTORY_DONE != 0 {
        Some(VolumeEventAction::HistoryDone)
    } else if flags & (fsevents::IDS_WRAPPED | fsevents::KERNEL_DROPPED) != 0 {
        Some(VolumeEventAction::InvalidateJournal)
    } else if flags & fsevents::USER_DROPPED != 0 {
        Some(VolumeEventAction::UserDropped)
    } else {
        None
    }
}

/// 内容级事件处置；`probe` 仅在子路径根收到删移类事件时才会被调用，避免对卷做多余的 stat。
pub(in crate::volume_manager) fn classify_volume_change(
    ev: &fsevents::Event,
    scope: &VolumeStreamScope,
    probe: impl FnOnce() -> SubpathRootState,
) -> VolumeEventAction {
    // 仅检查 MUST_SCAN_SUBDIRS；不再监听 MOUNT_CHANGED（挂载生命周期由 NSWorkspace 与协调器管理）
    if ev.flags & fsevents::MUST_SCAN_SUBDIRS != 0 {
        if path_starts_with_ci(&scope.active_root, &ev.path) {
            // 根级或根祖先 MUST_SCAN_SUBDIRS 表示本会话改动已明确丢失 -> 受控确认
            return VolumeEventAction::InvalidateJournal;
        }
        if scope.admits(&ev.path) {
            // 监听根内部局部子目录：按常规子树回扫处理
            return VolumeEventAction::Enqueue {
                flags: fsevents::ITEM_CREATED,
                inode: None,
            };
        }
        return VolumeEventAction::Ignore;
    }
    if ev.flags & fsevents::MOUNT_CHANGED != 0 {
        return VolumeEventAction::Ignore;
    }
    // 根路径普通事件纵深防御：
    // 1. 整卷挂载点根（active_root == mount_root）始终跳过：既防挂载幽灵事件触发同步全扫，也防卸载时误清离线缓存；
    // 2. 卷内子路径根（active_root != mount_root）若在卷仍挂载时被删移，则仅清理该子树；
    //    若被原位替换（ROOT_CHANGED）则标为日志失效交由用户确认。
    if paths_equal_ci(&ev.path, &scope.active_root) {
        let removal = fsevents::ITEM_REMOVED | fsevents::ITEM_RENAMED | fsevents::ROOT_CHANGED;
        if !scope.is_subpath_root() || ev.flags & removal == 0 {
            return VolumeEventAction::Ignore;
        }
        return match probe() {
            SubpathRootState::MountGone => VolumeEventAction::Ignore,
            SubpathRootState::RootMissing => VolumeEventAction::Enqueue {
                flags: fsevents::ITEM_REMOVED,
                inode: None,
            },
            SubpathRootState::RootPresent if ev.flags & fsevents::ROOT_CHANGED != 0 => {
                VolumeEventAction::InvalidateJournal
            }
            SubpathRootState::RootPresent => VolumeEventAction::Ignore,
        };
    }
    if !scope.admits(&ev.path) {
        return VolumeEventAction::Ignore;
    }
    VolumeEventAction::Enqueue {
        flags: ev.flags,
        inode: ev.inode,
    }
}

/// 事件流回写的目标槽位：按卷 ID 与代际定位，代际变化后（重挂载、重扫）旧流的写入自动失效。
pub(in crate::volume_manager) struct VolumeStreamTarget {
    pub(in crate::volume_manager) inner: Weak<RwLock<CoordinatorInner>>,
    pub(in crate::volume_manager) queue: Weak<WorkerQueue>,
    pub(in crate::volume_manager) manifest_save_lock: Arc<Mutex<()>>,
    pub(in crate::volume_manager) volumes_dir: PathBuf,
    pub(in crate::volume_manager) volume_id: String,
    pub(in crate::volume_manager) generation: u64,
}

impl VolumeStreamTarget {
    /// 协调器已析构时事件流的结果直接丢弃
    pub(in crate::volume_manager) fn complete(&self, event: WorkerEvent) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        // 队列随协调器一起析构；此时只剩不入队的副作用要执行，用一个空队列承接即可
        let queue = self.queue.upgrade().unwrap_or_else(|| Arc::new(WorkerQueue::new()));
        complete(&inner, &self.manifest_save_lock, &self.volumes_dir, &queue, event);
    }

    /// 一批事件已写入卷分片：推进检查点并标记缓存待落盘
    pub(in crate::volume_manager) fn record_applied(&self, applied_id: u64, applied_events: usize, changed: bool) {
        self.complete(WorkerEvent::EventsApplied {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
            applied_id: Some(applied_id),
            applied_events,
            changed,
            mark_live_observed: false,
        });
    }

    /// 网络卷实时事件流增量写入完成：无检查点事件 ID，仅在真正改动分片时标脏缓存。
    pub(in crate::volume_manager) fn record_network_applied(
        &self,
        applied_events: usize,
        changed: bool,
        mark_live_observed: bool,
    ) {
        self.complete(WorkerEvent::EventsApplied {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
            applied_id: None,
            applied_events,
            changed,
            mark_live_observed,
        });
    }

    /// 网络卷事件流出现丢事件/重置窗口并已重开新流：按各卷兜底策略决定是否安排重扫。
    pub(in crate::volume_manager) fn network_stream_gap(&self) {
        self.complete(WorkerEvent::NetworkStreamGap {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
        });
    }

    /// 重开网络卷事件流失败时降级为无实时流。
    pub(in crate::volume_manager) fn stream_unavailable(&self) {
        self.complete(WorkerEvent::StreamUnavailable {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
            journal_uuid: None,
            persist_manifest: false,
        });
    }

    pub(in crate::volume_manager) fn invalidate_journal(&self) {
        self.complete(WorkerEvent::JournalInvalidated {
            volume_id: self.volume_id.clone(),
            generation: self.generation,
        });
    }
}

/// 一条外置卷实时事件流的全部输入
pub(in crate::volume_manager) struct VolumeStreamTask {
    pub(in crate::volume_manager) target: VolumeStreamTarget,
    pub(in crate::volume_manager) scope: VolumeStreamScope,
    pub(in crate::volume_manager) store: IndexStore,
    /// 起始的已应用事件 ID（静默重放从这里重开）
    pub(in crate::volume_manager) initial_seen: u64,
    pub(in crate::volume_manager) gap_quiet: Duration,
}

pub(in crate::volume_manager) fn run_volume_stream_loop<R>(
    mut rx: mpsc::Receiver<Vec<fsevents::Event>>,
    stream_slot: Arc<Mutex<Option<fsevents::Stream>>>,
    stop: Arc<AtomicBool>,
    task: VolumeStreamTask,
    mut reopen_stream: R,
) where
    R: FnMut(u64) -> Option<(fsevents::Stream, mpsc::Receiver<Vec<fsevents::Event>>)>,
{
    let VolumeStreamTask {
        target,
        scope,
        store,
        initial_seen,
        gap_quiet,
    } = task;
    let mut batch = EventBatcher::default();
    let mut applied_id = initial_seen;
    let mut seen = initial_seen;
    let mut gap = GapReplay::new(gap_quiet);
    let mut journal_invalidated = false;

    while !stop.load(Ordering::Acquire) {
        // 丢事件时已拦截达到重放上限的情况，此处到期一律从已安全应用的 applied_id 重开设备级流补齐历史事件
        if gap.take_due().is_some() {
            let Some((new_stream, new_rx)) = reopen_stream(applied_id) else {
                journal_invalidated = true;
                break;
            };
            let old_stream = {
                let mut slot_guard = stream_slot.lock();
                if stop.load(Ordering::Acquire) {
                    drop(new_stream);
                    break;
                }
                slot_guard.replace(new_stream)
            };
            drop(old_stream);
            rx = new_rx;
            batch.clear();
            seen = applied_id;
            continue;
        }

        let timeout = match gap.remaining_quiet() {
            Some(remaining) => remaining.max(Duration::from_millis(5)),
            None => batch.debounce_timeout(),
        };

        let quiet = match rx.recv_timeout(timeout) {
            Ok(events) => {
                for ev in events {
                    let action = match volume_stream_signal(ev.flags) {
                        Some(signal) => signal,
                        // 等待 USER_DROPPED 静默重放期间不推进 seen/applied_id
                        None if gap.is_frozen() => continue,
                        None => {
                            seen = seen.max(ev.id);
                            classify_volume_change(&ev, &scope, || probe_subpath_root(&scope))
                        }
                    };
                    match action {
                        VolumeEventAction::HistoryDone => gap.history_caught_up(),
                        VolumeEventAction::UserDropped if gap.next_replay_gives_up() => {
                            journal_invalidated = true;
                            break;
                        }
                        VolumeEventAction::UserDropped => {
                            // 纯 USER_DROPPED：冻结 applied_id，丢弃未刷盘暂存事件，待静默后历史重放
                            gap.freeze();
                            batch.clear();
                        }
                        VolumeEventAction::InvalidateJournal => {
                            journal_invalidated = true;
                            break;
                        }
                        VolumeEventAction::Enqueue { flags, inode } => batch.enqueue(ev.path, flags, inode),
                        VolumeEventAction::Ignore => {}
                    }
                }
                false
            }
            Err(mpsc::RecvTimeoutError::Timeout) => true,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if journal_invalidated || stop.load(Ordering::Acquire) {
            break;
        }
        if gap.is_frozen() {
            continue;
        }

        if !batch.is_empty() && batch.is_due(quiet) {
            let (drained, applied_events) = batch.take_due(quiet);
            if !drained.is_empty() {
                let (resolved, renames) = resolve_changes(drained, &store);
                match apply_batch(resolved, renames, &store, &scope.filter, scope.include_hidden) {
                    Ok((added, removed)) => {
                        if batch.is_empty() {
                            applied_id = seen;
                        }
                        target.record_applied(applied_id, applied_events, added + removed > 0);
                    }
                    Err(_) => {
                        journal_invalidated = true;
                        break;
                    }
                }
            }
        }
    }

    if journal_invalidated && !stop.load(Ordering::Acquire) {
        target.invalidate_journal();
    }
}

pub(in crate::volume_manager) fn is_under_hidden_dir(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.parent().is_some_and(|dirs| {
        dirs.components()
            .any(|part| watcher::is_hidden(Path::new(part.as_os_str())))
    })
}

