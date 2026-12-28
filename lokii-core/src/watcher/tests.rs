use super::*;
use parking_lot::RwLock;
use std::fs;
use std::sync::atomic::AtomicU64;
use tempfile::TempDir;

fn indexed(store: &IndexStore, path: &Path) -> bool {
    let path = path.to_string_lossy();
    store
        .read()
        .iter()
        .any(|(_, view)| view.materialize().path == path)
}

fn ino(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(fs::metadata(path).unwrap().ino())
}

fn renamed(inode: Option<u64>) -> Change {
    Change {
        flags: crate::fsevents::ITEM_RENAMED,
        inode,
    }
}

#[test]
fn directory_renames_pair_by_inode() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (a, b, c) = (root.join("a"), root.join("b"), root.join("c"));
    fs::create_dir(&a).unwrap();
    let inode = ino(&a);
    fs::rename(&a, &b).unwrap();
    let changes = HashMap::from([(a.clone(), renamed(inode)), (b.clone(), renamed(inode))]);
    assert_eq!(pair_dir_renames(&changes), vec![(a.clone(), b.clone())]);

    // The old path was recreated: still the old side, it is another inode now.
    fs::create_dir(&a).unwrap();
    assert_eq!(pair_dir_renames(&changes), vec![(a.clone(), b.clone())]);

    // Moved in from outside the watched roots: nothing to pair with.
    fs::create_dir(&c).unwrap();
    let changes = HashMap::from([(c.clone(), renamed(ino(&c)))]);
    assert!(pair_dir_renames(&changes).is_empty());
}

#[test]
fn paired_rename_rewrites_children_without_rescanning() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("a")).unwrap();
    let inode = ino(&root.join("a"));
    let config = scoped_config(&root);
    let filter = CompiledFilter::from_config(&config);
    let store = IndexStore::new();
    // ghost.txt exists only in the index: a rescan would drop it, a rewrite moves it.
    store.replace(vec![
        make_entry("a", &root.join("a").to_string_lossy(), true),
        make_entry("ghost.txt", &root.join("a/ghost.txt").to_string_lossy(), false),
    ]);
    fs::rename(root.join("a"), root.join("b")).unwrap();

    let changes = HashMap::from([
        (root.join("a"), renamed(inode)),
        (root.join("b"), renamed(inode)),
    ]);
    let (batch, renames) = resolve_changes(changes, &store);
    apply_batch(batch, renames, &store, &filter, true).unwrap();

    assert!(indexed(&store, &root.join("b/ghost.txt")));
    assert!(!indexed(&store, &root.join("a/ghost.txt")));
    assert!(!indexed(&store, &root.join("a")));
}

fn scoped_config(root: &Path) -> AppConfig {
    let mut config = AppConfig::default();
    config.index.index_paths = vec![root.to_string_lossy().into_owned()];
    config.index.exclude = vec![];
    config.index.exclude_paths = vec![];
    // TempDir names start with ".tmp".
    config.index.include_hidden = true;
    config
}

#[test]
fn rescanned_directory_drops_children_that_moved_away() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("a")).unwrap();
    fs::write(root.join("a/child.txt"), "x").unwrap();
    let mut config = AppConfig::default();
    config.index.index_paths = vec![root.to_string_lossy().into_owned()];
    config.index.exclude = vec![];
    config.index.exclude_paths = vec![];
    let filter = CompiledFilter::from_config(&config);
    let store = IndexStore::new();
    store.replace(scanner::scan_directories(
        std::slice::from_ref(&root),
        Arc::new(filter.clone()),
        true,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    ));

    // a -> b, then a fresh empty a: no event mentions a/child.txt.
    fs::rename(root.join("a"), root.join("b")).unwrap();
    fs::create_dir(root.join("a")).unwrap();
    let renamed_in = crate::fsevents::ITEM_CREATED | crate::fsevents::ITEM_RENAMED;
    let changed = HashMap::from([(root.join("a"), renamed_in), (root.join("b"), renamed_in)]);
    apply_batch(replay_batch(changed), Vec::new(), &store, &filter, true).unwrap();

    assert!(indexed(&store, &root.join("b/child.txt")));
    assert!(indexed(&store, &root.join("a")));
    assert!(!indexed(&store, &root.join("a/child.txt")), "stale child kept");
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn scan(root: &Path) -> Vec<FileEntry> {
    let filter = CompiledFilter::from_config(&scoped_config(root));
    scanner::scan_directories(
        &[root.to_path_buf()],
        Arc::new(filter),
        true,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    )
}

/// 启动服务，返回句柄与"已落盘的检查点"接收端。
fn serve(
    store: &IndexStore,
    root: &Path,
    resume: Resume,
) -> (WatcherHandle, mpsc::Receiver<u64>) {
    let (persisted, rx) = mpsc::channel();
    let handle = start_watcher(
        store.clone(),
        ConfigStore::new(scoped_config(root)),
        Arc::new(WatcherMetrics::default()),
        resume,
        Arc::new(std::sync::Mutex::new(())),
        |_| {},
        move |_, checkpoint: crate::cache::Checkpoint, _| {
            let _ = persisted.send(checkpoint.event_id);
        },
    );
    (handle, rx)
}

#[test]
fn service_catches_up_from_checkpoint_then_follows_live_changes() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kept.txt"), "a").unwrap();
    fs::write(root.join("deleted.txt"), "b").unwrap();
    fs::create_dir(root.join("old_dir")).unwrap();
    fs::write(root.join("old_dir/child.txt"), "c").unwrap();
    // 给系统 fseventsd 留出提交时间，确保初态文件的创建事件已落库，不会漏入 since 之后
    std::thread::sleep(Duration::from_millis(150));
    let mut entries = scan(&root);
    // Only in the index and never mentioned by an event: replay keeps it, a rescan would not.
    let ghost = root.join("ghost.txt");
    entries.push(make_entry("ghost.txt", &ghost.to_string_lossy(), false));
    let store = IndexStore::new();
    store.replace(entries);
    let since = crate::fsevents::current_event_id();

    fs::remove_file(root.join("deleted.txt")).unwrap();
    fs::write(root.join("added.txt"), "d").unwrap();
    fs::rename(root.join("old_dir"), root.join("new_dir")).unwrap();
    fs::create_dir_all(root.join("made/deep")).unwrap();
    fs::write(root.join("made/deep/file.txt"), "e").unwrap();
    // 给系统 fseventsd 留出提交时间，确保离线变更完整进入日志，避免虚拟化 CI (Rosetta 2) 下合并目录事件
    std::thread::sleep(Duration::from_millis(400));

    let (handle, persisted) = serve(&store, &root, Resume::from_id(since));
    let checkpoint = persisted.recv_timeout(Duration::from_secs(10)).expect("caught up");
    assert!(checkpoint > since);
    for (path, present) in [
        ("added.txt", true),
        ("kept.txt", true),
        ("made/deep/file.txt", true),
        ("new_dir/child.txt", true),
        ("ghost.txt", true),
        ("deleted.txt", false),
        ("old_dir", false),
        ("old_dir/child.txt", false),
    ] {
        assert_eq!(indexed(&store, &root.join(path)), present, "{path}");
    }

    let live = root.join("live.txt");
    fs::write(&live, "f").unwrap();
    wait_until("live change", || indexed(&store, &live));
    assert!(handle.state.applied() > checkpoint);
}

#[test]
fn service_without_checkpoint_rescans_everything() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("real.txt"), "a").unwrap();
    let ghost = root.join("ghost.txt");
    let store = IndexStore::new();
    store.replace(vec![make_entry("ghost.txt", &ghost.to_string_lossy(), false)]);

    let (_handle, persisted) = serve(&store, &root, Resume::Verify);
    persisted.recv_timeout(Duration::from_secs(10)).expect("verified");
    assert!(indexed(&store, &root.join("real.txt")));
    assert!(!indexed(&store, &ghost));
}

#[allow(clippy::type_complexity)]
fn idle_service(
    store: &IndexStore,
    root: &Path,
) -> Service<impl Fn(usize), impl Fn(&[u8], crate::cache::Checkpoint, &PrimaryScopeSnapshot)> {
    idle_service_persisting(store, root, |_: &[u8], _, _| {})
}

fn idle_service_persisting<P: Fn(&[u8], crate::cache::Checkpoint, &PrimaryScopeSnapshot)>(
    store: &IndexStore,
    root: &Path,
    persist: P,
) -> Service<impl Fn(usize), P> {
    let config = scoped_config(root);
    let (_, control) = mpsc::channel();
    let scope = Scope::new(&config);
    let snap = scope.snapshot.clone();
    Service {
        store: store.clone(),
        config_store: ConfigStore::new(config.clone()),
        metrics: Arc::new(WatcherMetrics::default()),
        scan_lock: Arc::new(std::sync::Mutex::new(())),
        on_batch: |_| {},
        persist,
        scope,
        scope_checked: Instant::now(),
        scope_refreshed: Instant::now(),
        fda_checked: Instant::now(),
        stream: None,
        events: mpsc::channel().1,
        wake_tx: Arc::new(std::sync::Mutex::new(None)),
        control,
        state: Arc::new(PrimaryCheckpointState::new(5, snap)),
        pending_snapshot: None,
        pending_prune: false,
        pending_scope_seq: None,
        missing_root_since: Vec::new(),
        batch: EventBatcher::default(),
        seen: 5,
        rescans: Vec::new(),
        scope_rescans: Vec::new(),
        root_changed_restart: false,
        full_reconcile: false,
        reconcile_after: 0,
        reconcile_retry: None,
        gap: GapReplay::new(GAP_QUIET),
        catching_up: false,
        persist_after_catchup: false,
        history_done: false,
        history_paths: 0,
        dirty: false,
        last_persist: Instant::now(),
        last_mutation_at: Instant::now(),
        unpersisted_events: 0,
        primary_volumes_dir: None,
        persist_v7_path: None,
        last_index_config: config.index,
        on_config_updated: None,
        on_reconcile_progress: None,
        on_reconcile_ready: None,
        on_reconcile_error: None,
        on_scope_applied: None,
    }
}

#[test]
fn granting_full_disk_access_rescans_newly_readable_protected_dirs() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("Desktop")).unwrap();
    let scope = Scope::new(&scoped_config(&root));
    let protected = vec![
        root.join("Desktop"),
        root.join("Missing"),
        PathBuf::from("/elsewhere/Desktop"),
    ];
    assert_eq!(newly_readable(&protected, &scope), vec![root.join("Desktop")]);
}

#[test]
fn changes_are_persisted_periodically_with_the_applied_checkpoint() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("a.txt");
    fs::write(&file, "x").unwrap();
    let store = IndexStore::new();
    let saved = std::cell::RefCell::new(Vec::new());
    let mut service = idle_service_persisting(
        &store,
        &root,
        |_: &[u8], checkpoint: crate::cache::Checkpoint, _| {
            saved.borrow_mut().push(checkpoint.event_id)
        },
    );

    service.last_persist = Instant::now() - PERSIST_EVERY;
    service.persist_if_due();
    assert!(saved.borrow().is_empty(), "nothing changed, nothing to save");

    service.intake(vec![event(file, crate::fsevents::ITEM_CREATED, 60)]);
    assert_eq!(service.unpersisted_events, 1);
    service.flush();
    service.last_persist = Instant::now() - Duration::from_secs(11 * 3600);
    service.persist_if_due();
    assert!(saved.borrow().is_empty(), "fallback interval has not elapsed");

    service.last_persist = Instant::now() - Duration::from_secs(12 * 3600);
    service.persist_if_due();
    assert_eq!(*saved.borrow(), [60]);
    assert_eq!(service.unpersisted_events, 0);
    service.persist_if_due();
    assert_eq!(*saved.borrow(), [60], "saved once per interval");
}

#[test]
fn changes_are_persisted_when_the_event_threshold_is_reached() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("a.txt");
    fs::write(&file, "x").unwrap();
    let store = IndexStore::new();
    let saved = std::cell::RefCell::new(Vec::new());
    let mut service = idle_service_persisting(
        &store,
        &root,
        |_: &[u8], checkpoint: crate::cache::Checkpoint, _| {
            saved.borrow_mut().push(checkpoint.event_id)
        },
    );

    service.intake(vec![event(file, crate::fsevents::ITEM_CREATED, 60)]);
    service.flush();
    service.unpersisted_events = PERSIST_EVENTS - 1;
    service.persist_if_due();
    assert!(saved.borrow().is_empty(), "neither persistence trigger is due");

    service.unpersisted_events = PERSIST_EVENTS;
    service.persist_if_due();
    assert_eq!(*saved.borrow(), [60]);
    assert_eq!(service.unpersisted_events, 0);
    assert!(!service.dirty);
    service.persist_if_due();
    assert_eq!(*saved.borrow(), [60], "saved once per threshold crossing");
}

#[test]
fn rebuilt_index_is_swapped_in_by_the_service() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = IndexStore::new();
    store.replace(vec![make_entry("old.txt", &root.join("old.txt").to_string_lossy(), false)]);
    let (handle, _) = serve(&store, &root, Resume::now());
    let fresh = crate::compact_index::CompactIndex::from_entries(vec![make_entry(
        "new.txt",
        &root.join("new.txt").to_string_lossy(),
        false,
    )])
    .unwrap();
    let from = crate::fsevents::current_event_id();
    let scope = Scope::new(&scoped_config(&root));
    let checkpoint = crate::cache::Checkpoint {
        event_id: from,
        fingerprint: scope.fingerprint,
    };

    assert!(handle.replace(fresh, checkpoint, scope.snapshot).is_ok());
    assert!(indexed(&store, &root.join("new.txt")));
    assert!(!indexed(&store, &root.join("old.txt")));
    assert_eq!(handle.state.applied(), from);
}

#[test]
fn primary_event_policy_table() {
    use crate::fsevents::{
        IDS_WRAPPED, ITEM_CREATED, ITEM_REMOVED, KERNEL_DROPPED, MUST_SCAN_SUBDIRS, ROOT_CHANGED,
        USER_DROPPED,
    };
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let scope = Scope::new(&scoped_config(&root));
    let inside = root.join("a.txt");
    let outside = PathBuf::from("/definitely/not/indexed/x");
    let classify = |path: &PathBuf, flags: u32, present: bool| {
        classify_primary_event(&event(path.clone(), flags, 1), &scope, |_| present)
    };
    let cases = [
        (inside.clone(), IDS_WRAPPED, true, PrimaryEventAction::ReconcileAll),
        (inside.clone(), MUST_SCAN_SUBDIRS | USER_DROPPED, true, PrimaryEventAction::UserDropped),
        (inside.clone(), MUST_SCAN_SUBDIRS | KERNEL_DROPPED, true, PrimaryEventAction::RescanSubtree),
        (inside.clone(), MUST_SCAN_SUBDIRS | USER_DROPPED | KERNEL_DROPPED, true, PrimaryEventAction::RescanSubtree),
        (root.clone(), ITEM_CREATED, true, PrimaryEventAction::Ignore),
        (root.clone(), ITEM_REMOVED, false, PrimaryEventAction::RootRemoved),
        (root.clone(), ROOT_CHANGED, true, PrimaryEventAction::RootReplaced),
        (root.clone(), ITEM_REMOVED, true, PrimaryEventAction::Ignore),
        (inside.clone(), ITEM_CREATED, true, PrimaryEventAction::Enqueue),
        (outside, ITEM_CREATED, true, PrimaryEventAction::Excluded),
    ];
    for (path, flags, present, expected) in cases {
        assert_eq!(classify(&path, flags, present), expected, "path={path:?} flags={flags:#x}");
    }
}

fn event(path: PathBuf, flags: u32, id: u64) -> crate::fsevents::Event {
    crate::fsevents::Event {
        path,
        flags,
        id,
        inode: None,
    }
}

#[test]
fn applied_id_advances_only_after_the_batch_is_written() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("a.txt");
    fs::write(&file, "x").unwrap();
    let store = IndexStore::new();
    let mut service = idle_service(&store, &root);

    service.intake(vec![event(file.clone(), crate::fsevents::ITEM_CREATED, 30)]);
    assert_eq!(service.state.applied(), 5);
    service.flush();
    assert_eq!(service.state.applied(), 30);
    assert!(indexed(&store, &file));
}

#[test]
fn must_scan_subdirs_reconciles_that_subtree() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let sub = root.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("real.txt"), "x").unwrap();
    let ghost = sub.join("ghost.txt");
    let store = IndexStore::new();
    store.replace(vec![make_entry("ghost.txt", &ghost.to_string_lossy(), false)]);
    let mut service = idle_service(&store, &root);

    service.intake(vec![event(sub.clone(), crate::fsevents::MUST_SCAN_SUBDIRS, 40)]);
    service.flush();
    assert!(indexed(&store, &sub.join("real.txt")));
    assert!(!indexed(&store, &ghost));
    assert_eq!(service.state.applied(), 40);
}

#[test]
fn user_dropped_events_freeze_checkpoint_then_replay() {
    use crate::fsevents::{MUST_SCAN_SUBDIRS, USER_DROPPED};
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = IndexStore::new();
    let mut service = idle_service(&store, &root);

    service.intake(vec![event(root.clone(), MUST_SCAN_SUBDIRS | USER_DROPPED, 50)]);
    service.flush();
    assert_eq!(service.state.applied(), 5, "gap must hold the checkpoint");
    assert!(!service.full_reconcile);

    service.gap.backdate(GAP_QUIET);
    service.poll_gap();
    assert_eq!(service.gap.replays(), 1);
    assert!(service.stream.is_some(), "replays from the checkpoint");
    assert_eq!(service.seen, 5);
}

#[test]
fn resolve_follows_disk_state() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (kept, gone, made) = (root.join("kept.txt"), root.join("gone.txt"), root.join("made"));
    fs::write(&kept, "x").unwrap();
    fs::create_dir(&made).unwrap();
    fs::write(made.join("child.txt"), "x").unwrap();
    let compound = crate::fsevents::ITEM_CREATED | fs_removed();
    let changes = HashMap::from([
        // Saved atomically (removed + created): still on disk, so upsert.
        (kept.clone(), Change { flags: compound, inode: None }),
        // Created then trashed within the window: gone.
        (gone.clone(), Change { flags: compound, inode: None }),
        (made.clone(), Change { flags: crate::fsevents::ITEM_CREATED, inode: None }),
        (made.join("child.txt"), Change { flags: crate::fsevents::ITEM_CREATED, inode: None }),
    ]);
    let (batch, renames) = resolve_changes(changes, &IndexStore::new());
    assert!(renames.is_empty());
    assert_eq!(batch.creates.len(), 2, "{batch:?}");
    assert!(batch.creates.contains(&kept) && batch.creates.contains(&made));
    assert_eq!(batch.dir_creates, vec![made.clone()]);
    assert_eq!(batch.removes, vec![gone]);

    let store = IndexStore::new();
    let filter = CompiledFilter::from_config(&scoped_config(&root));
    apply_batch(batch, Vec::new(), &store, &filter, true).unwrap();
    assert!(indexed(&store, &made.join("child.txt")), "new directory scanned");
}

fn fs_removed() -> u32 {
    fsevent_sys::kFSEventStreamEventFlagItemRemoved
}

#[test]
fn directory_moved_away_drops_its_children() {
    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("proj", "/tmp/lokii-missing/proj", true),
        make_entry("main.rs", "/tmp/lokii-missing/proj/main.rs", false),
    ]);
    let changes = HashMap::from([(
        PathBuf::from("/tmp/lokii-missing/proj"),
        Change { flags: crate::fsevents::ITEM_RENAMED, inode: Some(1) },
    )]);
    let (batch, renames) = resolve_changes(changes, &store);
    assert!(renames.is_empty());
    let (_added, removed) = apply_batch(batch, renames, &store, &dummy_filter(), true).unwrap();
    assert_eq!(removed, 2);
    assert_eq!(store.len(), 0);
}

// ── 评审回归 ──

#[test]
fn rename_from_an_unindexed_directory_rescans_the_new_one() {
    // mkdir .tmpX && fill && mv .tmpX pkg: the hidden source never entered the index.
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join(".tmpx")).unwrap();
    fs::write(root.join(".tmpx/lib.rs"), "x").unwrap();
    let inode = ino(&root.join(".tmpx"));
    fs::rename(root.join(".tmpx"), root.join("pkg")).unwrap();
    let store = IndexStore::new();
    let changes = HashMap::from([
        (root.join(".tmpx"), renamed(inode)),
        (root.join("pkg"), renamed(inode)),
    ]);
    let (batch, renames) = resolve_changes(changes, &store);
    assert!(renames.is_empty());
    let filter = CompiledFilter::from_config(&scoped_config(&root));
    apply_batch(batch, renames, &store, &filter, true).unwrap();
    assert!(indexed(&store, &root.join("pkg/lib.rs")));
}

#[test]
fn rename_after_changes_inside_the_old_directory_rescans_the_new_one() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("a")).unwrap();
    fs::write(root.join("a/old.txt"), "x").unwrap();
    let store = IndexStore::new();
    store.replace(scan(&root));
    let inode = ino(&root.join("a"));
    fs::write(root.join("a/new.txt"), "y").unwrap();
    fs::rename(root.join("a"), root.join("b")).unwrap();
    let created = Change {
        flags: crate::fsevents::ITEM_CREATED,
        inode: None,
    };
    let changes = HashMap::from([
        (root.join("a/new.txt"), created),
        (root.join("a"), renamed(inode)),
        (root.join("b"), renamed(inode)),
    ]);
    let (batch, renames) = resolve_changes(changes, &store);
    assert!(renames.is_empty());
    let filter = CompiledFilter::from_config(&scoped_config(&root));
    apply_batch(batch, renames, &store, &filter, true).unwrap();
    assert!(indexed(&store, &root.join("b/new.txt")));
    assert!(indexed(&store, &root.join("b/old.txt")));
    assert!(!indexed(&store, &root.join("a/old.txt")));
}

#[test]
fn renaming_into_a_hidden_name_drops_the_subtree_when_hidden_is_off() {
    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("a", "/srv/lokii-h/a", true),
        make_entry("f.txt", "/srv/lokii-h/a/f.txt", false),
    ]);
    let renames = vec![("/srv/lokii-h/a".to_string(), "/srv/lokii-h/.a".to_string())];
    apply_batch(EventBatch::default(), renames, &store, &dummy_filter(), false).unwrap();
    assert_eq!(store.len(), 0);
}

fn rescope(
    service: &mut Service<
        impl Fn(usize),
        impl Fn(&[u8], crate::cache::Checkpoint, &PrimaryScopeSnapshot),
    >,
    edit: impl FnOnce(&mut AppConfig),
) {
    let mut config = service.config_store.read().clone();
    edit(&mut config);
    service.config_store.update(config);
    service.scope_checked = Instant::now() - Duration::from_secs(1);
    service.poll_scope(false);
}

#[test]
fn added_exclusion_prunes_in_place_and_keeps_the_checkpoint_valid() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = IndexStore::new();
    store.replace(vec![
        make_entry("x.txt", &root.join("sub/x.txt").to_string_lossy(), false),
        make_entry("y.txt", &root.join("y.txt").to_string_lossy(), false),
    ]);
    let mut service = idle_service(&store, &root);
    let excluded = root.join("sub").to_string_lossy().into_owned();
    rescope(&mut service, |config| config.index.exclude_paths = vec![excluded]);

    assert!(!indexed(&store, &root.join("sub/x.txt")));
    assert!(indexed(&store, &root.join("y.txt")));
    assert!(!service.reconcile_pending());
    assert_eq!(service.state.fingerprint(), service.scope.fingerprint);
}

#[test]
fn added_root_uses_incremental_rescan_and_widened_filter_triggers_reconcile() {
    let dir = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let extra_root = other.path().canonicalize().unwrap();
    fs::write(extra_root.join("extra.txt"), "hi").unwrap();
    let store = IndexStore::new();
    let mut service = idle_service(&store, &root);
    let before = service.state.fingerprint();
    let extra = extra_root.to_string_lossy().into_owned();

    // 新增本地根：走 IncrementalUpdate（rescans + pending_snapshot），不触发全量重建；
    // flush 前保留旧指纹并暂停落盘，flush 后自动补齐并推进指纹。
    rescope(&mut service, |config| config.index.index_paths.push(extra));
    assert!(!service.reconcile_pending());
    assert!(service.pending_snapshot.is_some());
    assert!(!service.can_persist(), "must skip persist while pending_snapshot is active");
    assert_eq!(
        service.state.fingerprint(),
        before,
        "pending incremental update must not advance fingerprint prematurely"
    );
    service.flush();
    assert!(indexed(&store, &extra_root.join("extra.txt")));
    assert!(service.pending_snapshot.is_none());
    assert!(service.can_persist());
    assert_eq!(
        service.state.fingerprint(),
        service.scope.fingerprint
    );

    // 真正过滤宽化（先关闭隐藏文件、再重新开启）：走 FullRebuild，对账前保留旧指纹
    rescope(&mut service, |config| config.index.include_hidden = false);
    let narrowed_fp = service.state.fingerprint();
    rescope(&mut service, |config| config.index.include_hidden = true);
    assert!(service.reconcile_pending());
    assert_eq!(
        service.state.fingerprint(),
        narrowed_fp,
        "saves must not claim the widened scope before reconcile"
    );
}

#[test]
fn blocked_reconciliation_backs_off_instead_of_spinning() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = IndexStore::new();
    let mut service = idle_service(&store, &root);
    let scan_lock = Arc::clone(&service.scan_lock);
    let _rebuilding = scan_lock.lock().unwrap();
    service.demand_reconcile(0);
    service.batch.backdate_window(crate::event_session::MAX_DEBOUNCE);

    service.flush();
    assert!(!service.batch.has_window(), "no zero-timeout spin");
    let retry = service.reconcile_retry.expect("retry scheduled");
    service.flush();
    assert_eq!(service.reconcile_retry, Some(retry), "not retried before it is due");

    let file = root.join("a.txt");
    fs::write(&file, "x").unwrap();
    service.intake(vec![event(file, crate::fsevents::ITEM_CREATED, 70)]);
    assert!(service.batch.is_empty(), "events wait for the reconciliation");
}

#[test]
fn swap_in_only_clears_reconcile_demands_its_scan_covers() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = IndexStore::new();
    let mut service = idle_service(&store, &root);
    let fingerprint = service.scope.fingerprint;
    let snapshot = service.scope.snapshot.clone();
    let index = || crate::compact_index::CompactIndex::from_entries(Vec::new()).unwrap();
    service.demand_reconcile(100);

    service.swap_in(
        index(),
        crate::cache::Checkpoint {
            event_id: 50,
            fingerprint,
        },
        snapshot.clone(),
    );
    assert!(service.full_reconcile, "drop at 100 happened after the scan started at 50");
    service.swap_in(
        index(),
        crate::cache::Checkpoint {
            event_id: 150,
            fingerprint,
        },
        snapshot,
    );
    assert!(!service.full_reconcile);
}

#[test]
fn swap_in_pairs_the_persisted_index_and_checkpoint_even_without_scope_changes() {
    use crate::cache::{load_compact_with_snapshot, Checkpoint};
    use crate::compact_index::CompactIndex;

    let dir = TempDir::new().unwrap();
    for change_scope in [false, true] {
        let store = IndexStore::new();
        store.replace(vec![make_entry("old.txt", "/old.txt", false)]);
        let mut service = idle_service(&store, dir.path());
        let old_snapshot = service.state.current_applied_snapshot();
        let old_checkpoint = Checkpoint {
            event_id: 5,
            fingerprint: old_snapshot.fingerprint_fnv1a(),
        };
        let mut snapshot = old_snapshot.clone();
        snapshot.include_hidden ^= change_scope;
        let checkpoint = Checkpoint {
            event_id: 42,
            fingerprint: snapshot.fingerprint_fnv1a(),
        };
        let expected_snapshot = snapshot.clone();
        let index =
            CompactIndex::from_entries(vec![make_entry("new.txt", "/new.txt", false)]).unwrap();
        let handle = WatcherHandle {
            control: mpsc::channel().0,
            wake_tx: service.wake_tx.clone(),
            state: service.state.clone(),
        };
        let path = dir.path().join("shutdown.cache");
        handle.persist_v7(&store, &path);
        let (saved_index, saved_checkpoint, saved_snapshot) =
            load_compact_with_snapshot(&path).unwrap();
        assert_eq!(saved_index.iter().next().unwrap().1.name, "old.txt");
        assert_eq!(saved_checkpoint, Some(old_checkpoint));
        assert_eq!(saved_snapshot, Some(old_snapshot));

        if change_scope {
            service.pending_prune = true;
            service.set_pending_snapshot(Some(snapshot.clone()), Some(9));
        }
        std::thread::scope(|threads| {
            let (swapped, swapped_rx) = mpsc::channel();
            let (commit, commit_rx) = mpsc::channel();
            let writer = threads.spawn(move || {
                BEFORE_SWAP_COMMIT.with(|slot| {
                    slot.set(Some(Box::new(move || {
                        swapped.send(()).unwrap();
                        commit_rx.recv().unwrap();
                    })))
                });
                service.swap_in(index, checkpoint, snapshot);
                assert!(!service.pending_prune);
                assert!(service.pending_snapshot.is_none());
                assert!(service.pending_scope_seq.is_none());
            });
            swapped_rx.recv().unwrap();
            let read_is_blocked = store.try_read().is_none();
            let (persist_started, persist_started_rx) = mpsc::channel();
            let store_ref = &store;
            let path_ref = &path;
            let reader = threads.spawn(move || {
                persist_started.send(()).unwrap();
                handle.persist_v7(store_ref, path_ref);
            });
            persist_started_rx.recv().unwrap();
            commit.send(()).unwrap();
            writer.join().unwrap();
            reader.join().unwrap();
            assert!(
                read_is_blocked,
                "persist must not see the swap before checkpoint commit"
            );
        });
        let (saved_index, saved_checkpoint, saved_snapshot) =
            load_compact_with_snapshot(&path).unwrap();
        assert_eq!(saved_index.iter().next().unwrap().1.name, "new.txt");
        assert_eq!(saved_checkpoint, Some(checkpoint));
        assert_eq!(saved_snapshot, Some(expected_snapshot));
    }
}

#[test]
fn files_under_hidden_directories_are_not_admitted_when_hidden_is_off() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut config = scoped_config(&root);
    config.index.include_hidden = false;
    let scope = Scope::new(&config);
    assert!(!scope.admits(&root.join(".cache/x.txt")));
    assert!(!scope.admits(&root.join(".secret")));
    assert!(!scope.admits(&root.join(".DS_Store")));
    assert!(scope.admits(&root.join("src/x.txt")));

    config.index.include_hidden = true;
    config.index.exclude = crate::config::IndexConfig::default().exclude;
    let scope_hidden_on = Scope::new(&config);
    assert!(!scope_hidden_on.admits(&root.join(".DS_Store")));
    assert!(scope_hidden_on.admits(&root.join("._note.txt")));
    assert!(scope_hidden_on.admits(&root.join(".zshrc")));
    assert!(!scope_hidden_on.admits(&root.join("node_modules")));
    assert!(!scope_hidden_on.admits(&root.join("node_modules/pkg/a.js")));
}

#[test]
fn checkpoint_is_absent_until_something_is_known_or_while_pending_or_dirty() {
    let (control, _) = mpsc::channel();
    let snap = PrimaryScopeSnapshot::from_inputs(&AppConfig::default(), &[], &[], true);
    let handle = WatcherHandle {
        control,
        wake_tx: Arc::new(std::sync::Mutex::new(None)),
        state: Arc::new(PrimaryCheckpointState::new(0, snap)),
    };
    assert!(handle.checkpoint().is_none());
    handle.state.set_applied(42);
    let expected_fp = handle.state.fingerprint();
    assert_eq!(
        handle.checkpoint(),
        Some(crate::cache::Checkpoint {
            event_id: 42,
            fingerprint: expected_fp
        })
    );
    // 半途补扫期间禁止退出存盘
    handle.state.set_pending_snapshot_active(true);
    assert!(handle.checkpoint().is_none());
    handle.state.set_pending_snapshot_active(false);
    assert!(handle.checkpoint().is_some());
    // 并发配置预裁尚未对账期间同样禁止退出存盘
    let seq = handle.mark_scope_dirty();
    assert!(handle.checkpoint().is_none());
    handle.state.advance_applied_scope_seq(seq);
    assert!(handle.checkpoint().is_some());
}

#[test]
fn watcher_follows_index_root_changes_at_runtime() {
    let old_dir = TempDir::new().unwrap();
    let new_dir = TempDir::new().unwrap();
    // FSEvents reports resolved paths (/private/var/...), so index those.
    let old_root = old_dir.path().canonicalize().unwrap();
    let new_root = new_dir.path().canonicalize().unwrap();
    let mut config = AppConfig::default();
    config.index.index_paths = vec![old_root.to_string_lossy().into_owned()];
    config.index.exclude = vec![];
    config.index.exclude_paths = vec![];
    let config_store = crate::config::ConfigStore::new(config.clone());
    let store = IndexStore::new();
    let _handle = start_watcher(
        store.clone(),
        config_store.clone(),
        Arc::new(WatcherMetrics::default()),
        Resume::now(),
        Arc::new(std::sync::Mutex::new(())),
        |_| {},
        |_, _, _| {},
    );

    config.index.index_paths = vec![new_root.to_string_lossy().into_owned()];
    config_store.update(config);
    // 等待服务线程在轮询窗口内感知配置变化并重启流
    std::thread::sleep(Duration::from_millis(2000));
    let fresh = new_root.join("fresh.txt");
    let stale = old_root.join("stale.txt");
    fs::write(&fresh, "new").unwrap();
    fs::write(&stale, "old").unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !indexed(&store, &fresh) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(indexed(&store, &fresh), "new root is not watched");
    assert!(!indexed(&store, &stale), "removed root is still watched");
}

// --- is_hidden tests ---

#[test]
fn test_is_hidden_true() {
    assert!(is_hidden(Path::new("/Users/test/.hidden")));
}

#[test]
fn test_is_hidden_false() {
    assert!(!is_hidden(Path::new("/Users/test/visible")));
}

#[test]
fn test_is_hidden_dot_dir() {
    assert!(is_hidden(Path::new("/Users/test/.config")));
}

// --- file_entry_from_path tests ---

#[test]
fn test_file_entry_from_path_existing_file() {
    let tmp = TempDir::new().unwrap();
    let file_path = tmp.path().join("test.txt");
    fs::write(&file_path, "hello world").unwrap();

    let entry = file_entry_from_path(&file_path);
    assert!(entry.is_some());
    let entry = entry.unwrap();
    assert_eq!(entry.name, "test.txt");
    assert!(!entry.is_dir);
    assert_eq!(entry.size, 11); // "hello world" is 11 bytes
    assert!(entry.modified > 0);
    assert!(entry.path.ends_with("test.txt"));
}

#[test]
fn test_file_entry_from_path_nonexistent() {
    let entry = file_entry_from_path(Path::new("/nonexistent/path/abc.txt"));
    assert!(entry.is_none());
}

#[test]
fn test_file_entry_from_path_directory() {
    let tmp = TempDir::new().unwrap();
    let dir_path = tmp.path().join("subdir");
    fs::create_dir(&dir_path).unwrap();

    let entry = file_entry_from_path(&dir_path);
    assert!(entry.is_some());
    let entry = entry.unwrap();
    assert_eq!(entry.name, "subdir");
    assert!(entry.is_dir);
}

#[test]
fn test_process_event_batch_upsert_no_duplicates() {
    // When a file already exists in the index and a create event arrives,
    // upsert semantics should update (not duplicate) the entry.
    let tmp = TempDir::new().unwrap();
    let file_path = tmp.path().join("existing.txt");
    fs::write(&file_path, "original").unwrap();

    let store = IndexStore::new();
    store.add_entries(vec![FileEntry {
        name: "existing.txt".to_string(),
        path: file_path.to_string_lossy().into_owned(),
        is_dir: false,
        size: 8,
        modified: 1700000000,
        created_at: 0,
        extension: "txt".to_string(),
    }]);
    assert_eq!(store.len(), 1);

    // Simulate a modify event that triggers upsert
    let batch = EventBatch {
        creates: vec![file_path],
        removes: vec![],
        dir_creates: vec![],
    };
    let (added, removed) = process_event_batch(batch, &store, &dummy_filter(), true);
    assert_eq!(added, 1);
    assert_eq!(removed, 1); // old entry removed via upsert
    assert_eq!(store.len(), 1); // no duplicate
}

// --- process_event_batch tests ---

#[test]
fn test_process_event_batch_creates() {
    let tmp = TempDir::new().unwrap();
    let file_path = tmp.path().join("new_file.txt");
    fs::write(&file_path, "data").unwrap();

    let store = IndexStore::new();
    let batch = EventBatch {
        creates: vec![file_path],
        removes: vec![],
        dir_creates: vec![],
    };

    let (added, removed) = process_event_batch(batch, &store, &dummy_filter(), true);
    assert_eq!(added, 1);
    assert_eq!(removed, 0);
    assert_eq!(store.len(), 1);
}

#[test]
fn test_process_event_batch_removes() {
    let store = IndexStore::new();
    store.add_entries(vec![FileEntry {
        name: "old.txt".to_string(),
        path: "/tmp/old.txt".to_string(),
        is_dir: false,
        size: 100,
        modified: 1700000000,
        created_at: 0,
        extension: "txt".to_string(),
    }]);
    assert_eq!(store.len(), 1);

    let batch = EventBatch {
        creates: vec![],
        removes: vec![PathBuf::from("/tmp/old.txt")],
        dir_creates: vec![],
    };

    let (added, removed) = process_event_batch(batch, &store, &dummy_filter(), true);
    assert_eq!(added, 0);
    assert_eq!(removed, 1);
    assert_eq!(store.len(), 0);
}

#[test]
fn test_process_event_batch_filters_excluded() {
    let tmp = TempDir::new().unwrap();
    let nm_dir = tmp.path().join("node_modules");
    fs::create_dir(&nm_dir).unwrap();
    let file_path = nm_dir.join("pkg.js");
    fs::write(&file_path, "module.exports = {}").unwrap();

    let store = IndexStore::new();
    let batch = EventBatch {
        creates: vec![file_path],
        removes: vec![],
        dir_creates: vec![],
    };

    let (added, _removed) = process_event_batch(batch, &store, &dummy_filter(), true);
    assert_eq!(added, 0);
    assert_eq!(store.len(), 0);
}

#[test]
fn test_process_event_batch_filters_hidden() {
    let tmp = TempDir::new().unwrap();
    let file_path = tmp.path().join(".hidden_file");
    fs::write(&file_path, "secret").unwrap();

    let store = IndexStore::new();
    let batch = EventBatch {
        creates: vec![file_path],
        removes: vec![],
        dir_creates: vec![],
    };

    // include_hidden = false should filter out hidden files
    let (added, _removed) = process_event_batch(batch, &store, &dummy_filter(), false);
    assert_eq!(added, 0);
    assert_eq!(store.len(), 0);
}

#[test]
fn test_process_event_batch_includes_hidden_when_configured() {
    let tmp = TempDir::new().unwrap();
    let file_path = tmp.path().join(".hidden_file");
    fs::write(&file_path, "secret").unwrap();

    let store = IndexStore::new();
    let batch = EventBatch {
        creates: vec![file_path],
        removes: vec![],
        dir_creates: vec![],
    };

    // include_hidden = true should keep hidden files
    let (added, _removed) = process_event_batch(batch, &store, &dummy_filter(), true);
    assert_eq!(added, 1);
    assert_eq!(store.len(), 1);
}

// --- directory rename tests ---

/// Helper to create a FileEntry for tests (mirrors indexer::tests::make_entry pattern)
fn dummy_filter() -> crate::filter::CompiledFilter {
    let mut cfg = crate::config::AppConfig::default();
    cfg.index.index_paths = vec![];
    crate::filter::CompiledFilter::from_config(&cfg)
}

fn make_entry(name: &str, path: &str, is_dir: bool) -> FileEntry {
    let extension = if is_dir {
        String::new()
    } else {
        std::path::Path::new(name)
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size: 1024,
        modified: 1700000000,
        created_at: 0,
        extension,
    }
}

#[test]
fn test_dir_rename_updates_child_paths() {
    // Use TempDir as parent so old and new dirs share the same parent (like real renames)
    let tmp = TempDir::new().unwrap();
    let old_dir = tmp.path().join("mydir");
    let new_dir = tmp.path().join("newdir");
    // Create new dir on disk (file_entry_from_path needs it); old dir doesn't need to exist
    fs::create_dir(&new_dir).unwrap();

    let old_prefix = old_dir.to_string_lossy().to_string();
    let new_prefix = new_dir.to_string_lossy().to_string();

    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("mydir", &old_prefix, true),
        make_entry("a.txt", &format!("{}/a.txt", old_prefix), false),
        make_entry("b.txt", &format!("{}/sub/b.txt", old_prefix), false),
    ]);

    let renames = vec![(old_prefix.clone(), new_dir.to_string_lossy().into_owned())];
    apply_batch(EventBatch::default(), renames, &store, &dummy_filter(), true).unwrap();

    let entries = store.entries();
    assert!(
        entries.iter().any(|e| e.path == new_prefix),
        "Directory entry should have new path"
    );
    assert!(
        entries
            .iter()
            .any(|e| e.path == format!("{}/a.txt", new_prefix)),
        "Child a.txt should have new prefix"
    );
    assert!(
        entries
            .iter()
            .any(|e| e.path == format!("{}/sub/b.txt", new_prefix)),
        "Child b.txt should have new prefix"
    );
    assert!(
        !entries.iter().any(|e| e.path.contains("mydir")),
        "No entries should contain old 'mydir' prefix"
    );
}

#[test]
fn test_dir_rename_no_stale_entries() {
    let tmp = TempDir::new().unwrap();
    let old_dir = tmp.path().join("mydir");
    let new_dir = tmp.path().join("newdir");
    fs::create_dir(&new_dir).unwrap();

    let old_prefix = old_dir.to_string_lossy().to_string();

    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("mydir", &old_prefix, true),
        make_entry("a.txt", &format!("{}/a.txt", old_prefix), false),
        make_entry("b.txt", &format!("{}/sub/b.txt", old_prefix), false),
    ]);

    let renames = vec![(old_prefix.clone(), new_dir.to_string_lossy().into_owned())];
    apply_batch(EventBatch::default(), renames, &store, &dummy_filter(), true).unwrap();

    // 3 entries in, 3 entries out (rewritten in-place, not removed+re-added)
    assert_eq!(store.len(), 3, "Entry count should remain 3 after rename");

    let entries = store.entries();
    assert!(
        !entries.iter().any(|e| e.path.contains("mydir")),
        "No stale entries with old prefix"
    );
}

#[test]
fn test_dir_rename_nested() {
    // Deep nesting: parent/a/b/c/file.txt — rename parent/a to parent/z
    let tmp = TempDir::new().unwrap();
    let old_dir = tmp.path().join("a");
    let new_dir = tmp.path().join("z");
    fs::create_dir(&new_dir).unwrap();

    let old_prefix = old_dir.to_string_lossy().to_string();
    let new_prefix = new_dir.to_string_lossy().to_string();

    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("a", &old_prefix, true),
        make_entry("b", &format!("{}/b", old_prefix), true),
        make_entry("c", &format!("{}/b/c", old_prefix), true),
        make_entry("file.txt", &format!("{}/b/c/file.txt", old_prefix), false),
    ]);

    let renames = vec![(old_prefix.clone(), new_dir.to_string_lossy().into_owned())];
    apply_batch(EventBatch::default(), renames, &store, &dummy_filter(), true).unwrap();

    let entries = store.entries();
    assert!(
        entries
            .iter()
            .any(|e| e.path == format!("{}/b/c/file.txt", new_prefix)),
        "Deeply nested file should have updated path"
    );
    assert!(
        !entries.iter().any(|e| e.path.contains("/a/")),
        "No entries should contain old /a/ prefix"
    );
}

#[test]
fn test_dir_rename_to_excluded_removes_children() {
    // Rename dir to "node_modules" (excluded name) — old entries are removed and the new path is not indexed
    let tmp = TempDir::new().unwrap();
    let old_dir = tmp.path().join("mydir");
    let new_dir = tmp.path().join("node_modules");
    fs::create_dir(&new_dir).unwrap();

    let old_prefix = old_dir.to_string_lossy().to_string();
    let new_prefix = new_dir.to_string_lossy().to_string();

    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("mydir", &old_prefix, true),
        make_entry("a.txt", &format!("{}/a.txt", old_prefix), false),
        make_entry("b.txt", &format!("{}/b.txt", old_prefix), false),
    ]);

    let renames = vec![(old_prefix.clone(), new_prefix.clone())];
    apply_batch(EventBatch::default(), renames, &store, &dummy_filter(), true).unwrap();

    assert!(store.entries().is_empty());
}

#[test]
fn test_apply_batch_excluded_dir_create_is_ignored() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let nm = root.join("node_modules");
    let nm_child = nm.join("pkg");
    fs::create_dir_all(&nm_child).unwrap();
    fs::write(nm_child.join("index.js"), "export {}").unwrap();
    let noise = root.join(".DS_Store");
    fs::write(&noise, "junk").unwrap();

    let store = IndexStore::new();

    let mut cfg = scoped_config(&root);
    cfg.index.include_hidden = true;
    cfg.index.exclude = crate::config::IndexConfig::default().exclude;
    let filter = CompiledFilter::from_config(&cfg);

    let batch = EventBatch {
        creates: vec![noise],
        removes: vec![],
        dir_creates: vec![nm.clone()],
    };
    apply_batch(batch, Vec::new(), &store, &filter, true).unwrap();

    assert!(store.entries().is_empty());
}

#[test]
fn scope_keeps_unblocked_roots_unsplit_and_skips_blocked_roots() {
    let home = dirs::home_dir().expect("home dir");
    let downloads_work = home.join("Downloads").join("Work");
    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        home.to_string_lossy().into_owned(),
        downloads_work.to_string_lossy().into_owned(),
    ];
    let roots = vec![home.clone(), downloads_work.clone()];

    let blocked = Scope::new_primary_with_access(&cfg, roots.clone(), Vec::new(), false, &[]);
    assert_eq!(blocked.watch_paths, vec![home.clone()]);

    let mut called = false;
    let ev = crate::fsevents::Event {
        id: 42,
        path: downloads_work.clone(),
        flags: crate::fsevents::ITEM_RENAMED,
        inode: None,
    };
    assert_eq!(
        classify_primary_event(&ev, &blocked, |_| {
            called = true;
            true
        }),
        PrimaryEventAction::Excluded
    );
    assert!(!called, "must never call root_present on blocked protected root");

    let granted_dirs = vec![home.join("Downloads").to_string_lossy().into_owned()];
    let granted =
        Scope::new_primary_with_access(&cfg, roots, Vec::new(), false, &granted_dirs);
    assert!(granted.watch_paths.contains(&home));
    assert!(granted.watch_paths.contains(&downloads_work));
}

#[test]
fn request_rescan_ignores_blocked_paths_and_matches_roots_ci() {
    let home = dirs::home_dir().expect("home dir");
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let store = IndexStore::new();
    let mut service = idle_service(&store, &root);

    let blocked_dir = home.join("Downloads");
    service.scope.has_fda = false;
    service.scope.protected = vec![blocked_dir.clone()];
    service.request_rescan(blocked_dir, 99);
    assert!(!service.full_reconcile);
    assert!(service.rescans.is_empty());

    let upper_parent = PathBuf::from(root.parent().unwrap().to_string_lossy().to_uppercase());
    service.request_rescan(upper_parent, 100);
    assert!(service.full_reconcile);
}

#[test]
fn apply_batch_with_skip_paths_skips_blocked_dir_and_scans_granted_dir() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let blocked = root.join("Blocked");
    let allowed = root.join("Allowed");
    fs::create_dir_all(&blocked).unwrap();
    fs::create_dir_all(&allowed).unwrap();
    fs::write(blocked.join("secret.txt"), "x").unwrap();
    fs::write(allowed.join("ok.txt"), "y").unwrap();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![root.to_string_lossy().into_owned()];
    cfg.index.exclude_paths = Vec::new();
    let filter = CompiledFilter::from_config(&cfg);
    let store = IndexStore::new();
    let batch = EventBatch {
        dir_creates: vec![blocked.clone(), allowed.clone()],
        ..EventBatch::default()
    };
    apply_batch_with_skip_paths(
        batch,
        Vec::new(),
        &store,
        &filter,
        true,
        std::slice::from_ref(&blocked),
    )
    .unwrap();
    let paths: Vec<String> = store.entries().into_iter().map(|e| e.path).collect();
    assert!(paths.iter().any(|p| p.ends_with("/Allowed/ok.txt")));
    assert!(!paths.iter().any(|p| p.contains("/Blocked/")));
}

#[test]
fn test_prefix_boundary_no_false_match() {
    // parent/bar + child, AND parent/barista/y.txt — rename parent/bar to parent/baz
    // barista entry must NOT be affected
    let tmp = TempDir::new().unwrap();
    let old_dir = tmp.path().join("bar");
    let new_dir = tmp.path().join("baz");
    fs::create_dir(&new_dir).unwrap();

    let old_prefix = old_dir.to_string_lossy().to_string();
    let new_prefix = new_dir.to_string_lossy().to_string();
    let barista_path = format!("{}/y.txt", tmp.path().join("barista").to_string_lossy());

    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("bar", &old_prefix, true),
        make_entry("x.txt", &format!("{}/x.txt", old_prefix), false),
        make_entry("y.txt", &barista_path, false),
    ]);

    let renames = vec![(old_prefix.clone(), new_dir.to_string_lossy().into_owned())];
    apply_batch(EventBatch::default(), renames, &store, &dummy_filter(), true).unwrap();

    let entries = store.entries();

    // bar entries updated
    assert!(
        entries.iter().any(|e| e.path == new_prefix),
        "bar dir should be renamed to baz"
    );
    assert!(
        entries
            .iter()
            .any(|e| e.path == format!("{}/x.txt", new_prefix)),
        "bar/x.txt should be renamed"
    );

    // barista entry unchanged
    assert!(
        entries.iter().any(|e| e.path == barista_path),
        "barista/y.txt should be unaffected"
    );
}

#[test]
fn test_file_rename_still_works() {
    // Simple file rename — existing behavior must be preserved
    let tmp = TempDir::new().unwrap();
    let new_file = tmp.path().join("new.txt");
    fs::write(&new_file, "content").unwrap();

    let store = IndexStore::new();
    store.add_entries(vec![make_entry("old.txt", "/tmp/old.txt", false)]);

    let batch = EventBatch {
        removes: vec![PathBuf::from("/tmp/old.txt")],
        creates: vec![new_file.clone()],
        dir_creates: vec![],
    };

    process_event_batch(batch, &store, &dummy_filter(), true);

    let entries = store.entries();
    let new_path = new_file.to_string_lossy().to_string();
    assert!(
        entries.iter().any(|e| e.path == new_path),
        "New file should be in index"
    );
    assert!(
        !entries.iter().any(|e| e.path == "/tmp/old.txt"),
        "Old file should be removed from index"
    );
}

// --- New tests for FSEvents rename fix ---

#[test]
fn test_cascade_remove_directory_children() {
    // When a directory is removed, all children in the index should also be removed.
    // This handles the case where detect_dir_renames() pairing fails.
    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("mydir", "/tmp/mydir", true),
        make_entry("a.txt", "/tmp/mydir/a.txt", false),
        make_entry("sub", "/tmp/mydir/sub", true),
        make_entry("b.txt", "/tmp/mydir/sub/b.txt", false),
        make_entry("other.txt", "/tmp/other.txt", false),
    ]);
    assert_eq!(store.len(), 5);

    let batch = EventBatch {
        creates: vec![],
        removes: vec![PathBuf::from("/tmp/mydir")],
        dir_creates: vec![],
    };

    let (_added, removed) = process_event_batch(batch, &store, &dummy_filter(), true);
    // Should remove mydir + 3 children = 4 total
    assert_eq!(removed, 4);
    assert_eq!(store.len(), 1);
    let entries = store.entries();
    assert_eq!(entries[0].path, "/tmp/other.txt");
}

#[test]
fn test_cascade_remove_respects_prefix_boundary() {
    // /tmp/bar removal should NOT cascade to /tmp/barista/file.txt
    let store = IndexStore::new();
    store.add_entries(vec![
        make_entry("bar", "/tmp/bar", true),
        make_entry("x.txt", "/tmp/bar/x.txt", false),
        make_entry("y.txt", "/tmp/barista/y.txt", false),
    ]);

    let batch = EventBatch {
        creates: vec![],
        removes: vec![PathBuf::from("/tmp/bar")],
        dir_creates: vec![],
    };

    process_event_batch(batch, &store, &dummy_filter(), true);
    assert_eq!(store.len(), 1);
    let entries = store.entries();
    assert_eq!(entries[0].path, "/tmp/barista/y.txt");
}

#[test]
fn primary_watcher_isolates_volumes_and_forwards_config_updates() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let primary_dir = root.join("local");
    std::fs::create_dir_all(&primary_dir).unwrap();
    let cache_dir = root.join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        primary_dir.to_string_lossy().to_string(),
        "/Volumes/ExternalUSB".to_string(),
    ];
    cfg.index.include_hidden = true;
    let config_store = ConfigStore::new(cfg.clone());
    let store = IndexStore::new();
    let metrics = Arc::new(WatcherMetrics::default());
    let scan_lock = Arc::new(std::sync::Mutex::new(()));
    let callback_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let callback_count_clone = Arc::clone(&callback_count);

    let _handle = start_primary_watcher(
        store.clone(),
        config_store.clone(),
        metrics,
        Resume::from_id(crate::fsevents::current_event_id()),
        scan_lock,
        WatcherOptions {
            cache_dir,
            persist_v7_path: None,
            on_config_updated: Some(Arc::new(move |_| {
                callback_count_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })),
            on_reconcile_progress: None,
            on_reconcile_ready: None,
            on_reconcile_error: None,
        on_scope_applied: None,
        },
        |_| {},
        |_, _, _| {},
    );

    let local_file = primary_dir.join("hello.txt");
    std::thread::sleep(Duration::from_millis(200));
    std::fs::write(&local_file, "hi").unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if store
            .entries()
            .iter()
            .any(|e| e.path == local_file.to_string_lossy())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        store
            .entries()
            .iter()
            .any(|e| e.path == local_file.to_string_lossy()),
        "primary watcher should index local primary dir"
    );

    // Mutate config and wait for poll_scope to forward the update
    let mut next = cfg.clone();
    next.index.exclude_globs.push("*.tmp".to_string());
    config_store.update(next);

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline
        && callback_count.load(std::sync::atomic::Ordering::SeqCst) == 0
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        callback_count.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "primary watcher should forward config updates via callback"
    );
}

#[test]
fn persist_now_releases_store_read_lock_before_invoking_persist_callback() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("hello.txt");
    fs::write(&file, "data").unwrap();
    let store = IndexStore::new();
    let store_for_cb = store.clone();
    let write_lock_acquired = std::cell::Cell::new(false);
    let saved_bytes_len = std::cell::Cell::new(0usize);

    let mut service = idle_service_persisting(
        &store,
        &root,
        |encoded: &[u8], checkpoint: crate::cache::Checkpoint, _| {
            // 若 persist_now 仍持有 store.read()，此处 try_write 必返回 None
            assert!(
                store_for_cb.try_write().is_some(),
                "store read lock must be released before disk persistence callback runs"
            );
            assert_eq!(checkpoint.event_id, 88);
            assert!(!encoded.is_empty());
            write_lock_acquired.set(true);
            saved_bytes_len.set(encoded.len());
        },
    );

    service.intake(vec![event(file, crate::fsevents::ITEM_CREATED, 88)]);
    service.flush();
    service.persist_now();

    assert!(write_lock_acquired.get());
    assert!(saved_bytes_len.get() > 0);
}

#[test]
fn incremental_oracle_matches_fresh_scan_across_mutations_and_guards_halfway_persist() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root_a = base.join("root_a");
    let root_b = base.join("root_b");
    let lib_keep = root_a.join("Library/WeWork");
    let lib_drop = root_a.join("Library/Caches");
    let build_out = root_a.join("proj/build/out");
    let app_pkg = root_a.join("Tool.app/Wrapper");
    let hidden_dir = root_a.join(".hidden_dir");

    fs::create_dir_all(&lib_keep).unwrap();
    fs::create_dir_all(&lib_drop).unwrap();
    fs::create_dir_all(&build_out).unwrap();
    fs::create_dir_all(&app_pkg).unwrap();
    fs::create_dir_all(&hidden_dir).unwrap();
    fs::create_dir_all(&root_b).unwrap();

    fs::write(root_a.join("keep.txt"), "a").unwrap();
    fs::write(root_a.join("café.txt"), "nfd").unwrap();
    fs::write(lib_keep.join("chat.db"), "keep").unwrap();
    fs::write(lib_drop.join("tmp.bin"), "drop").unwrap();
    fs::write(build_out.join("artifact.o"), "out").unwrap();
    fs::write(app_pkg.join("inner.bin"), "app").unwrap();
    fs::write(hidden_dir.join("dot.txt"), "dot").unwrap();
    fs::write(root_b.join("b_file.txt"), "b").unwrap();

    let paths_of = |store: &IndexStore| -> std::collections::BTreeSet<String> {
        store
            .read()
            .iter()
            .map(|(_, view)| view.materialize().path)
            .collect()
    };
    let oracle_scan = |cfg: &AppConfig| -> std::collections::BTreeSet<String> {
        let roots = cfg.resolve_paths();
        let filter = Arc::new(CompiledFilter::from_config(cfg));
        let compact = scanner::scan_compact(
            &roots,
            filter,
            cfg.index.include_hidden,
            Arc::new(AtomicUsize::new(0)),
        )
        .unwrap();
        compact
            .iter()
            .map(|(_, view)| view.materialize().path)
            .collect()
    };

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        root_a.to_string_lossy().into_owned(),
        lib_keep.to_string_lossy().into_owned(),
    ];
    cfg.index.exclude_paths = vec![root_a.join("Library").to_string_lossy().into_owned()];
    cfg.index.exclude = vec!["build".into()];
    cfg.index.include_hidden = true;
    cfg.index.index_apps = false;

    let store = IndexStore::new();
    let initial_compact = scanner::scan_compact(
        &cfg.resolve_paths(),
        Arc::new(CompiledFilter::from_config(&cfg)),
        cfg.index.include_hidden,
        Arc::new(AtomicUsize::new(0)),
    )
    .unwrap();
    store.replace_compact(initial_compact);

    let persist_calls = std::cell::Cell::new(0usize);
    let (_, control) = mpsc::channel();
    let scope = Scope::new(&cfg);
    let snap = scope.snapshot.clone();
    let mut service = Service {
        store: store.clone(),
        config_store: ConfigStore::new(cfg.clone()),
        metrics: Arc::new(WatcherMetrics::default()),
        scan_lock: Arc::new(std::sync::Mutex::new(())),
        on_batch: |_: usize| {},
        persist: |_: &[u8], _: crate::cache::Checkpoint, _: &PrimaryScopeSnapshot| {
            persist_calls.set(persist_calls.get() + 1);
        },
        scope,
        scope_checked: Instant::now(),
        scope_refreshed: Instant::now(),
        fda_checked: Instant::now(),
        stream: None,
        events: mpsc::channel().1,
        wake_tx: Arc::new(std::sync::Mutex::new(None)),
        control,
        state: Arc::new(PrimaryCheckpointState::new(10, snap)),
        pending_snapshot: None,
        pending_prune: false,
        pending_scope_seq: None,
        missing_root_since: Vec::new(),
        batch: EventBatcher::default(),
        seen: 10,
        rescans: Vec::new(),
        scope_rescans: Vec::new(),
        root_changed_restart: false,
        full_reconcile: false,
        reconcile_after: 0,
        reconcile_retry: None,
        gap: GapReplay::new(GAP_QUIET),
        catching_up: false,
        persist_after_catchup: false,
        history_done: false,
        history_paths: 0,
        dirty: false,
        last_persist: Instant::now(),
        last_mutation_at: Instant::now(),
        unpersisted_events: 0,
        primary_volumes_dir: None,
        persist_v7_path: None,
        last_index_config: cfg.index.clone(),
        on_config_updated: None,
        on_reconcile_progress: None,
        on_reconcile_ready: None,
        on_reconcile_error: None,
        on_scope_applied: None,
    };

    // 1. 新增穿透 build 黑名单的显式子根
    cfg.index.index_paths.push(build_out.to_string_lossy().into_owned());
    rescope(&mut service, |c| *c = cfg.clone());
    assert!(!service.reconcile_pending());
    service.flush();
    assert_eq!(paths_of(&store), oracle_scan(&cfg));

    // 2. 新增排除路径（大小写混写）不误杀穿透子根 lib_keep
    cfg.index.exclude_paths.push(root_a.join("LIBRARY").to_string_lossy().into_owned());
    cfg.index.exclude_paths.push(root_a.join("café.txt").to_string_lossy().into_owned());
    rescope(&mut service, |c| *c = cfg.clone());
    assert!(!service.reconcile_pending());
    assert_eq!(paths_of(&store), oracle_scan(&cfg));

    // 3. 关闭隐藏文件（PruneOnly，零全扫）
    cfg.index.include_hidden = false;
    rescope(&mut service, |c| *c = cfg.clone());
    assert!(!service.reconcile_pending());
    assert_eq!(paths_of(&store), oracle_scan(&cfg));

    // 4. 同时删根（删 build_out）+ 增根（加 root_b）：验证半途存盘被跳过，flush 后 100% 等价
    cfg.index.index_paths.retain(|p| p != &build_out.to_string_lossy());
    cfg.index.index_paths.push(root_b.to_string_lossy().into_owned());
    let persists_before = persist_calls.get();
    rescope(&mut service, |c| *c = cfg.clone());
    assert!(!service.reconcile_pending());
    assert!(service.pending_snapshot.is_some());
    service.dirty = true;
    service.persist_now();
    assert_eq!(
        persist_calls.get(),
        persists_before,
        "persist_now must skip during prune_first pending_snapshot window"
    );
    service.flush();
    assert_eq!(paths_of(&store), oracle_scan(&cfg));
    assert!(persist_calls.get() > persists_before);

    // 5. 监听根收到普通 ITEM_CREATED 与 MOUNT_CHANGED 绝不入 pending 或触发全扫
    service.intake(vec![
        event(root_a.clone(), crate::fsevents::ITEM_CREATED, 11),
        event(root_a.clone(), crate::fsevents::MOUNT_CHANGED, 12),
    ]);
    assert!(service.batch.is_empty());
    assert!(!service.full_reconcile);
}

#[test]
fn poll_scope_aba_revert_and_redirect_before_flush_preserves_pruned_root() {
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root_a = base.join("A");
    let root_b = base.join("B");
    let root_c = base.join("C");
    let root_d = base.join("D");
    for r in [&root_a, &root_b, &root_c, &root_d] {
        fs::create_dir_all(r).unwrap();
    }
    let file_a = root_a.join("a.txt");
    let file_b = root_b.join("b.txt");
    let file_c = root_c.join("c.txt");
    let file_d = root_d.join("d.txt");
    fs::write(&file_a, "a").unwrap();
    fs::write(&file_b, "b").unwrap();
    fs::write(&file_c, "c").unwrap();
    fs::write(&file_d, "d").unwrap();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        root_a.to_string_lossy().into_owned(),
        root_b.to_string_lossy().into_owned(),
    ];
    cfg.index.exclude_paths = vec![];
    cfg.index.exclude = vec![];
    cfg.index.include_hidden = true;
    cfg.index.index_apps = false;

    let store = IndexStore::new();
    let initial = scanner::scan_compact(
        &cfg.resolve_paths(),
        Arc::new(CompiledFilter::from_config(&cfg)),
        cfg.index.include_hidden,
        Arc::new(AtomicUsize::new(0)),
    )
    .unwrap();
    store.replace_compact(initial);

    let (_, control) = mpsc::channel();
    let scope = Scope::new(&cfg);
    let snap = scope.snapshot.clone();
    let mut service = Service {
        store: store.clone(),
        config_store: ConfigStore::new(cfg.clone()),
        metrics: Arc::new(WatcherMetrics::default()),
        scan_lock: Arc::new(std::sync::Mutex::new(())),
        on_batch: |_: usize| {},
        persist: |_: &[u8], _: crate::cache::Checkpoint, _: &PrimaryScopeSnapshot| {},
        scope,
        scope_checked: Instant::now(),
        scope_refreshed: Instant::now(),
        fda_checked: Instant::now(),
        stream: None,
        events: mpsc::channel().1,
        wake_tx: Arc::new(std::sync::Mutex::new(None)),
        control,
        state: Arc::new(PrimaryCheckpointState::new(10, snap)),
        pending_snapshot: None,
        pending_prune: false,
        pending_scope_seq: None,
        missing_root_since: Vec::new(),
        batch: EventBatcher::default(),
        seen: 10,
        rescans: Vec::new(),
        scope_rescans: Vec::new(),
        root_changed_restart: false,
        full_reconcile: false,
        reconcile_after: 0,
        reconcile_retry: None,
        gap: GapReplay::new(GAP_QUIET),
        catching_up: false,
        persist_after_catchup: false,
        history_done: false,
        history_paths: 0,
        dirty: false,
        last_persist: Instant::now(),
        last_mutation_at: Instant::now(),
        unpersisted_events: 0,
        primary_volumes_dir: None,
        persist_v7_path: None,
        last_index_config: cfg.index.clone(),
        on_config_updated: None,
        on_reconcile_progress: None,
        on_reconcile_ready: None,
        on_reconcile_error: None,
        on_scope_applied: None,
    };

    // 1. [A, B] -> [A, C] (IncrementalUpdate { prune_first: true }): 未 flush 前 B 尚未从 store 误删
    let mut cfg_ac = cfg.clone();
    cfg_ac.index.index_paths = vec![
        root_a.to_string_lossy().into_owned(),
        root_c.to_string_lossy().into_owned(),
    ];
    rescope(&mut service, |c| *c = cfg_ac.clone());
    assert!(service.pending_snapshot.is_some());
    assert!(service.pending_prune);
    assert!(indexed(&store, &file_b));

    // 2. flush 之前立刻改回 [A, B] -> 走 NoOp，B 完整保留且无须重扫
    rescope(&mut service, |c| *c = cfg.clone());
    assert!(service.pending_snapshot.is_none());
    assert!(!service.pending_prune);
    assert!(indexed(&store, &file_a));
    assert!(indexed(&store, &file_b));
    assert!(!indexed(&store, &file_c));

    // 3. [A, B] -> [A, C] 未 flush 时直接切向 [A, B, D]（不走 NoOp 分支）-> flush 后 A、B、D 均完整存在
    rescope(&mut service, |c| *c = cfg_ac.clone());
    assert!(service.pending_prune);
    let mut cfg_abd = cfg.clone();
    cfg_abd.index.index_paths = vec![
        root_a.to_string_lossy().into_owned(),
        root_b.to_string_lossy().into_owned(),
        root_d.to_string_lossy().into_owned(),
    ];
    rescope(&mut service, |c| *c = cfg_abd.clone());
    assert!(!service.pending_prune);
    service.flush();
    assert!(indexed(&store, &file_a));
    assert!(indexed(&store, &file_b), "B must survive un-flushed [A,B]->[A,C]->[A,B,D]");
    assert!(!indexed(&store, &file_c));
    assert!(indexed(&store, &file_d));
}

#[test]
fn root_move_and_in_place_replace_events_clean_or_rescan_root() {
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root_a = base.join("A");
    let root_b = base.join("B");
    let root_b_moved = base.join("B_moved");
    fs::create_dir_all(&root_a).unwrap();
    fs::create_dir_all(&root_b).unwrap();
    let file_a = root_a.join("a.txt");
    let file_b = root_b.join("b.txt");
    fs::write(&file_a, "a").unwrap();
    fs::write(&file_b, "b").unwrap();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![
        root_a.to_string_lossy().into_owned(),
        root_b.to_string_lossy().into_owned(),
    ];
    cfg.index.exclude_paths = vec![];
    cfg.index.exclude = vec![];
    cfg.index.include_hidden = true;
    cfg.index.index_apps = false;

    let store = IndexStore::new();
    let initial = scanner::scan_compact(
        &cfg.resolve_paths(),
        Arc::new(CompiledFilter::from_config(&cfg)),
        cfg.index.include_hidden,
        Arc::new(AtomicUsize::new(0)),
    )
    .unwrap();
    store.replace_compact(initial);

    let (_, control) = mpsc::channel();
    let scope = Scope::new(&cfg);
    let snap = scope.snapshot.clone();
    let mut service = Service {
        store: store.clone(),
        config_store: ConfigStore::new(cfg.clone()),
        metrics: Arc::new(WatcherMetrics::default()),
        scan_lock: Arc::new(std::sync::Mutex::new(())),
        on_batch: |_: usize| {},
        persist: |_: &[u8], _: crate::cache::Checkpoint, _: &PrimaryScopeSnapshot| {},
        scope,
        scope_checked: Instant::now(),
        scope_refreshed: Instant::now(),
        fda_checked: Instant::now(),
        stream: None,
        events: mpsc::channel().1,
        wake_tx: Arc::new(std::sync::Mutex::new(None)),
        control,
        state: Arc::new(PrimaryCheckpointState::new(10, snap)),
        pending_snapshot: None,
        pending_prune: false,
        pending_scope_seq: None,
        missing_root_since: Vec::new(),
        batch: EventBatcher::default(),
        seen: 10,
        rescans: Vec::new(),
        scope_rescans: Vec::new(),
        root_changed_restart: false,
        full_reconcile: false,
        reconcile_after: 0,
        reconcile_retry: None,
        gap: GapReplay::new(GAP_QUIET),
        catching_up: false,
        persist_after_catchup: false,
        history_done: false,
        history_paths: 0,
        dirty: false,
        last_persist: Instant::now(),
        last_mutation_at: Instant::now(),
        unpersisted_events: 0,
        primary_volumes_dir: None,
        persist_v7_path: None,
        last_index_config: cfg.index.clone(),
        on_config_updated: None,
        on_reconcile_progress: None,
        on_reconcile_ready: None,
        on_reconcile_error: None,
        on_scope_applied: None,
    };

    // 1. 移走根目录 B，FSEvents 仅上报根路径一条 ITEM_RENAMED
    fs::rename(&root_b, &root_b_moved).unwrap();
    service.intake(vec![event(root_b.clone(), crate::fsevents::ITEM_RENAMED, 11)]);
    service.flush();
    assert!(!service.full_reconcile);
    assert!(indexed(&store, &file_a), "sibling root A must remain untouched");
    assert!(!indexed(&store, &file_b), "moved root B subtree must be evicted");

    // 2. 原位重建新目录 B 并上报 ROOT_CHANGED -> 局部回扫 B 收录新文件，不触发全量重建
    fs::create_dir_all(&root_b).unwrap();
    let replaced = root_b.join("replaced.txt");
    fs::write(&replaced, "new").unwrap();
    service.intake(vec![event(root_b.clone(), crate::fsevents::ROOT_CHANGED, 12)]);
    service.flush();
    assert!(!service.full_reconcile);
    assert!(indexed(&store, &replaced));

    // 3. 根仍在磁盘上时的普通 ITEM_CREATED / ITEM_RENAMED 绝不触发同步全扫
    service.intake(vec![
        event(root_a.clone(), crate::fsevents::ITEM_CREATED, 13),
        event(root_a.clone(), crate::fsevents::ITEM_RENAMED, 14),
    ]);
    assert!(service.batch.is_empty());
    assert!(service.rescans.is_empty());
    assert!(!service.full_reconcile);
}

#[test]
fn apply_missing_root_grace_expires_after_grace_and_resets_on_recovery() {
    let a = PathBuf::from("/tmp/root_a");
    let b = PathBuf::from("/tmp/root_b");
    let prev = vec![a.clone(), b.clone()];
    let mut missing_since = Vec::new();
    let t0 = Instant::now();
    let grace = Duration::from_secs(60);

    // 首次缺失：在宽限期内保留 B
    let mut cur = vec![a.clone()];
    apply_missing_root_grace(&prev, &mut cur, &[], &mut missing_since, t0, grace);
    assert_eq!(cur, vec![a.clone(), b.clone()]);
    assert_eq!(missing_since.len(), 1);

    // 45s 仍未超时：继续保留 B
    let mut cur = vec![a.clone()];
    apply_missing_root_grace(
        &prev,
        &mut cur,
        &[],
        &mut missing_since,
        t0 + Duration::from_secs(45),
        grace,
    );
    assert_eq!(cur, vec![a.clone(), b.clone()]);

    // 60s 到期：不再补回 B，且移除计时项允许退出 scope
    let mut cur = vec![a.clone()];
    apply_missing_root_grace(
        &prev,
        &mut cur,
        &[],
        &mut missing_since,
        t0 + Duration::from_secs(60),
        grace,
    );
    assert_eq!(cur, vec![a.clone()]);
    assert!(missing_since.is_empty());

    // 若在宽限期内重新出现则清零计时；若转入 excluded_mount_roots 则立即放行不补回
    let mut cur = vec![a.clone()];
    apply_missing_root_grace(&prev, &mut cur, &[], &mut missing_since, t0, grace);
    assert_eq!(missing_since.len(), 1);
    let mut cur_back = vec![a.clone(), b.clone()];
    apply_missing_root_grace(
        &prev,
        &mut cur_back,
        &[],
        &mut missing_since,
        t0 + Duration::from_secs(20),
        grace,
    );
    assert!(missing_since.is_empty());

    let mut cur_excl = vec![a.clone()];
    apply_missing_root_grace(&prev, &mut cur_excl, std::slice::from_ref(&b), &mut missing_since, t0, grace);
    assert_eq!(cur_excl, vec![a.clone()]);
    assert!(missing_since.is_empty());
}

#[test]
fn poll_scope_preserves_upgrade_and_event_rescans_across_noop_prune_and_incremental() {
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root_a = base.join("A");
    let root_b = base.join("B");
    let app_dir = root_a.join("MyTool.app");
    let wrapper_dir = app_dir.join("Wrapper");
    fs::create_dir_all(&wrapper_dir).unwrap();
    fs::create_dir_all(&root_b).unwrap();
    let wrapper_file = wrapper_dir.join("payload.bin");
    let file_a = root_a.join("a.txt");
    let file_b = root_b.join("b.txt");
    fs::write(&wrapper_file, "bin").unwrap();
    fs::write(&file_a, "a").unwrap();
    fs::write(&file_b, "b").unwrap();

    let mut cfg = AppConfig::default();
    cfg.index.index_paths = vec![root_a.to_string_lossy().into_owned()];
    cfg.index.exclude_paths = vec![];
    cfg.index.exclude = vec![];
    cfg.index.include_hidden = true;
    cfg.index.index_apps = false;

    // 模拟 v5 升级认领后的初始索引：仅有 a.txt 与 MyTool.app 自身，缺失 Wrapper/payload.bin，
    // 且已把 MyTool.app 排入 self.rescans 等待首次 flush 补扫。
    let store = IndexStore::new();
    let seed = crate::compact_index::CompactIndex::from_entries(vec![
        file_entry_from_path(&root_a).unwrap(),
        file_entry_from_path(&file_a).unwrap(),
        file_entry_from_path(&app_dir).unwrap(),
    ])
    .unwrap();
    store.replace_compact(seed);

    let (_, control) = mpsc::channel();
    let scope = Scope::new(&cfg);
    let snap = scope.snapshot.clone();
    let mut service = Service {
        store: store.clone(),
        config_store: ConfigStore::new(cfg.clone()),
        metrics: Arc::new(WatcherMetrics::default()),
        scan_lock: Arc::new(std::sync::Mutex::new(())),
        on_batch: |_: usize| {},
        persist: |_: &[u8], _: crate::cache::Checkpoint, _: &PrimaryScopeSnapshot| {},
        scope,
        scope_checked: Instant::now(),
        scope_refreshed: Instant::now(),
        fda_checked: Instant::now(),
        stream: None,
        events: mpsc::channel().1,
        wake_tx: Arc::new(std::sync::Mutex::new(None)),
        control,
        state: Arc::new(PrimaryCheckpointState::with_pending_snapshot(10, snap.clone(), true)),
        pending_snapshot: Some(snap),
        pending_prune: false,
        pending_scope_seq: None,
        missing_root_since: Vec::new(),
        batch: {
            let mut batch = EventBatcher::default();
            batch.restart_window();
            batch
        },
        seen: 10,
        rescans: vec![app_dir.clone()],
        scope_rescans: Vec::new(),
        root_changed_restart: false,
        full_reconcile: false,
        reconcile_after: 0,
        reconcile_retry: None,
        gap: GapReplay::new(GAP_QUIET),
        catching_up: false,
        persist_after_catchup: false,
        history_done: false,
        history_paths: 0,
        dirty: false,
        last_persist: Instant::now(),
        last_mutation_at: Instant::now(),
        unpersisted_events: 0,
        primary_volumes_dir: None,
        persist_v7_path: None,
        last_index_config: cfg.index.clone(),
        on_config_updated: None,
        on_reconcile_progress: None,
        on_reconcile_ready: None,
        on_reconcile_error: None,
        on_scope_applied: None,
    };

    // 1. 首次 flush 前发生 IncrementalUpdate（新增 B）：不得覆盖 self.rescans 中的 MyTool.app
    let mut cfg_ab = cfg.clone();
    cfg_ab.index.index_paths.push(root_b.to_string_lossy().into_owned());
    rescope(&mut service, |c| *c = cfg_ab.clone());
    assert_eq!(service.rescans, vec![app_dir.clone()]);
    assert_eq!(service.scope_rescans, vec![root_b.clone()]);
    assert!(service.state.is_pending_snapshot_active());

    // 2. 尚未 flush 前又改回仅 A（命中 NoOp）：不得清空 self.rescans，且保持 pending_snapshot_active = true
    rescope(&mut service, |c| *c = cfg.clone());
    assert_eq!(service.rescans, vec![app_dir.clone()]);
    assert!(service.scope_rescans.is_empty());
    assert!(service.state.is_pending_snapshot_active());

    // 3. 尚未 flush 前又收窄排除一个无关目录（命中 PruneOnly）：仍保留 self.rescans 与 pending_snapshot_active = true
    let mut cfg_prune = cfg.clone();
    cfg_prune.index.exclude.push("unused_dir".into());
    rescope(&mut service, |c| *c = cfg_prune);
    assert_eq!(service.rescans, vec![app_dir.clone()]);
    assert!(service.state.is_pending_snapshot_active());

    // 4. flush 执行后，MyTool.app/Wrapper/payload.bin 被成功补扫且复位 pending_snapshot_active
    service.flush();
    assert!(indexed(&store, &wrapper_file));
    assert!(!service.state.is_pending_snapshot_active());
}

#[test]
fn persist_if_due_auto_remmaps_heap_back_to_mmap_v7_after_quiet() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let v7_path = root.join("auto_remmap.cache");

    let store = IndexStore::new();
    let items: Vec<FileEntry> = (0..32)
        .map(|i| {
            make_entry(
                &format!("item_{i:02}.rs"),
                &root.join(format!("item_{i:02}.rs")).to_string_lossy(),
                false,
            )
        })
        .collect();
    store.replace(items);
    assert!(!store.read().is_mmap_v7());

    let mut service = idle_service_persisting(&store, &root, |_, _, _| {});
    service.persist_v7_path = Some(v7_path.clone());
    service.dirty = false;

    // 1. 尚在静默/冷却窗口内：不触发自动重落盘
    service.last_mutation_at = Instant::now();
    service.last_persist = Instant::now();
    service.persist_if_due_with_min(16);
    assert!(!store.read().is_mmap_v7());
    assert!(!v7_path.exists());

    // 2. 静默窗口与冷却均已满足：自动流式写盘并原地切回 MmapV7，无需等待 12 小时 PERSIST_EVERY
    service.last_mutation_at = Instant::now() - HEAP_REMMAP_QUIET - Duration::from_secs(1);
    service.last_persist = Instant::now() - HEAP_REMMAP_COOLDOWN - Duration::from_secs(1);
    service.persist_if_due_with_min(16);
    assert!(v7_path.exists());
    assert!(
        store.read().is_mmap_v7(),
        "large heap index must automatically remmap back to MmapV7 after quiet window"
    );
    assert_eq!(store.len(), 32);
}

#[test]
fn history_done_skips_persist_for_small_mmap_v7_delta() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let v7_path = root.join("skip_persist.cache");
    let store = IndexStore::new();
    let items: Vec<FileEntry> = (0..32)
        .map(|i| {
            make_entry(
                &format!("s_{i:02}.rs"),
                &root.join(format!("s_{i:02}.rs")).to_string_lossy(),
                false,
            )
        })
        .collect();
    store.replace(items);
    crate::store_persist::persist_with_guard(&store, None, None, &v7_path, 10, || true)
        .unwrap();
    assert!(store.is_mmap_v7());

    let persists = Arc::new(AtomicUsize::new(0));
    let persists_cb = Arc::clone(&persists);
    let mut service = idle_service_persisting(&store, &root, move |_, _, _| {
        persists_cb.fetch_add(1, Ordering::Relaxed);
    });
    service.catching_up = true;
    service.persist_after_catchup = false;
    service.history_paths = 5;
    service.dirty = true;

    service.intake(vec![event(root.clone(), crate::fsevents::HISTORY_DONE, 9)]);
    service.flush();

    assert!(!service.catching_up);
    assert_eq!(service.history_paths, 0);
    assert_eq!(persists.load(Ordering::Relaxed), 0);
}

#[test]
fn history_done_persists_when_persist_after_catchup_or_large_replay() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let v7_path = root.join("force_persist.cache");
    let store = IndexStore::new();
    let items: Vec<FileEntry> = (0..32)
        .map(|i| {
            make_entry(
                &format!("p_{i:02}.rs"),
                &root.join(format!("p_{i:02}.rs")).to_string_lossy(),
                false,
            )
        })
        .collect();
    store.replace(items);
    crate::store_persist::persist_with_guard(&store, None, None, &v7_path, 10, || true)
        .unwrap();
    assert!(store.is_mmap_v7());

    let persists = Arc::new(AtomicUsize::new(0));
    let persists_cb = Arc::clone(&persists);
    let mut service = idle_service_persisting(&store, &root, move |_, _, _| {
        persists_cb.fetch_add(1, Ordering::Relaxed);
    });

    // Case 1: 强制落盘标记（升级或启动裁剪）必须立即写出
    service.catching_up = true;
    service.persist_after_catchup = true;
    service.history_paths = 1;
    service.intake(vec![event(root.clone(), crate::fsevents::HISTORY_DONE, 10)]);
    service.flush();
    assert_eq!(persists.load(Ordering::Relaxed), 1);
    assert!(!service.persist_after_catchup);

    // Case 2: 启动回放路径数达到阈值必须立即写出
    service.catching_up = true;
    service.persist_after_catchup = false;
    service.history_paths = HISTORY_PERSIST_PATHS;
    service.intake(vec![event(root.clone(), crate::fsevents::HISTORY_DONE, 11)]);
    service.flush();
    assert_eq!(persists.load(Ordering::Relaxed), 2);
}

#[test]
fn watcher_handle_persist_v7_tolerates_forward_applied_and_aborts_on_reset_or_fingerprint_change() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let v7_path = root.join("shutdown_v7.cache");
    let store = IndexStore::new();
    let items: Vec<FileEntry> = (0..24)
        .map(|i| {
            make_entry(
                &format!("w_{i:02}.rs"),
                &root.join(format!("w_{i:02}.rs")).to_string_lossy(),
                false,
            )
        })
        .collect();
    store.replace(items);

    let cfg = scoped_config(&root);
    let snap = PrimaryScopeSnapshot::from_inputs(&cfg, std::slice::from_ref(&root), &[], true);
    let fp = snap.fingerprint_fnv1a();
    let applied = Arc::new(AtomicU64::new(100));
    let fingerprint = Arc::new(AtomicU64::new(fp));
    let applied_snapshot = Arc::new(RwLock::new(snap.clone()));

    // 1. sync_data 期间 applied 前向推进仍应成功落盘，且保持原样不强制重映射
    let applied_cb = Arc::clone(&applied);
    let committed = crate::store_persist::persist_locked_snapshot(
        &store,
        &v7_path,
        usize::MAX,
        || {
            Some((
                crate::cache::Checkpoint {
                    event_id: applied_cb.load(Ordering::Acquire),
                    fingerprint: fp,
                },
                applied_snapshot.read().clone(),
            ))
        },
        |cp| {
            if applied_cb.load(Ordering::Acquire) == cp.event_id {
                applied_cb.store(cp.event_id + 5, Ordering::Release);
            }
            applied_cb.load(Ordering::Acquire) >= cp.event_id
                && fingerprint.load(Ordering::Acquire) == cp.fingerprint
        },
    )
    .unwrap();
    assert!(committed);
    assert!(v7_path.exists());
    assert!(!store.is_mmap_v7(), "shutdown save should skip remmap");

    // 2. applied 被复位为 0（触发全量对账）必须放弃提交
    let v7_reset = root.join("shutdown_reset.cache");
    applied.store(100, Ordering::Release);
    let applied_reset = Arc::clone(&applied);
    let committed_reset = crate::store_persist::persist_locked_snapshot(
        &store,
        &v7_reset,
        usize::MAX,
        || {
            Some((
                crate::cache::Checkpoint {
                    event_id: 100,
                    fingerprint: fp,
                },
                snap.clone(),
            ))
        },
        |cp| {
            applied_reset.store(0, Ordering::Release);
            applied_reset.load(Ordering::Acquire) >= cp.event_id
                && fingerprint.load(Ordering::Acquire) == cp.fingerprint
        },
    )
    .unwrap();
    assert!(!committed_reset);
    assert!(!v7_reset.exists());

    // 3. fingerprint 变化必须放弃提交
    let v7_fp = root.join("shutdown_fp.cache");
    applied.store(100, Ordering::Release);
    let fp_cell = Arc::clone(&fingerprint);
    let committed_fp = crate::store_persist::persist_locked_snapshot(
        &store,
        &v7_fp,
        usize::MAX,
        || {
            Some((
                crate::cache::Checkpoint {
                    event_id: 100,
                    fingerprint: fp,
                },
                snap.clone(),
            ))
        },
        |cp| {
            fp_cell.store(fp ^ 1, Ordering::Release);
            applied.load(Ordering::Acquire) >= cp.event_id
                && fp_cell.load(Ordering::Acquire) == cp.fingerprint
        },
    )
    .unwrap();
    assert!(!committed_fp);
    assert!(!v7_fp.exists());
}

#[test]
fn watcher_resume_handles_v025_filter_rules_upgrade_via_tombstone_prune_only() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let lib_dir = root.join("Library.musiclibrary");
    fs::create_dir_all(&lib_dir).unwrap();
    fs::write(lib_dir.join("child.txt"), "data").unwrap();
    std::thread::sleep(Duration::from_millis(120));

    let cfg = scoped_config(&root);
    let current_snap = PrimaryScopeSnapshot::from_inputs(&cfg, std::slice::from_ref(&root), &[], true);
    let legacy_snap = PrimaryScopeSnapshot {
        filter_rules_version: 0,
        ..current_snap.clone()
    };

    let entries = vec![
        make_entry("Library.musiclibrary", &lib_dir.to_string_lossy(), true),
        make_entry("child.txt", &lib_dir.join("child.txt").to_string_lossy(), false),
    ];
    let heap = crate::compact_index::CompactIndex::from_entries(entries).unwrap();
    let cache_dir = TempDir::new().unwrap();
    let cache_path = cache_dir.path().join("index.cache");
    let since = crate::fsevents::current_event_id();
    crate::cache::save_compact_with_snapshot(
        &heap,
        crate::cache::Checkpoint {
            event_id: since,
            fingerprint: legacy_snap.fingerprint_fnv1a(),
        },
        &legacy_snap,
        &cache_path,
    )
    .unwrap();

    let (loaded, cp, saved) = crate::cache::load_compact_with_snapshot(&cache_path).unwrap();
    assert!(loaded.is_mmap_v7());
    let store = IndexStore::new();
    store.replace_compact(loaded);

    let (handle, persisted) = serve(
        &store,
        &root,
        Resume::with_snapshot(cp.unwrap().event_id, saved, Vec::new(), false),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if handle.current_applied_snapshot().filter_rules_version
            == crate::scope_diff::FILTER_RULES_VERSION
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(
        handle.current_applied_snapshot().filter_rules_version,
        crate::scope_diff::FILTER_RULES_VERSION
    );
    assert!(store.is_mmap_v7());
    let paths: Vec<String> = store
        .read()
        .iter()
        .map(|(_, entry)| entry.materialize().path)
        .collect();
    assert_eq!(paths, vec![lib_dir.to_string_lossy().into_owned()]);
    assert!(
        persisted.recv_timeout(Duration::from_secs(5)).is_ok(),
        "persist_after_catchup must fire promptly once HISTORY_DONE arrives"
    );
}

#[test]
fn persist_now_retains_dirty_and_unpersisted_events_when_v7_save_fails() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let unwritable_path = root.join("target_is_directory");
    std::fs::create_dir(&unwritable_path).unwrap();

    let store = IndexStore::new();
    let mut service = idle_service_persisting(&store, &root, |_, _, _| {});
    service.persist_v7_path = Some(unwritable_path);
    service.dirty = true;
    service.unpersisted_events = 42;

    service.persist_now_with_min(16);

    assert!(service.dirty, "failed v7 save must keep dirty=true");
    assert_eq!(
        service.unpersisted_events, 42,
        "failed v7 save must preserve unpersisted_events"
    );
}
