pub(super) use super::*;
pub(super) use crate::search::{CaseSensitivity, SearchMode};
pub(super) use crate::cache;
pub(super) use crate::compact_index::CompactIndex;
pub(super) use crate::indexer::FileEntry;
pub(super) use crate::volumes::{MountedFsInfo, VolumeIdentity, VolumeManifest, VolumeRecord};
pub(super) use parking_lot::Mutex;
pub(super) use std::time::{Duration, Instant};
pub(super) use tempfile::TempDir;

mod lifecycle;
mod scope_and_prune;
mod stream_and_journal;
mod transitions;


pub(super) fn make_entry(name: &str, path: &str, is_dir: bool) -> FileEntry {
    let extension = if is_dir {
        String::new()
    } else {
        Path::new(name)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        is_dir,
        size: 64,
        modified: 1_700_000_000,
        created_at: 1_700_000_000,
        extension,
    }
}

pub(super) fn seed_volume_cache(
    volumes_dir: &Path,
    record: &VolumeRecord,
    entries: Vec<FileEntry>,
) {
    let compact = CompactIndex::from_entries(entries).unwrap();
    let cache_file = volumes_dir.join(format!("{}.cache", record.volume_id));
    let cp = record.last_event_id.map(|id| cache::Checkpoint {
        event_id: id,
        fingerprint: 0,
    });
    cache::save_compact(&compact, cp, &cache_file).unwrap();
}

pub(super) fn base_mounts() -> Vec<MountedFsInfo> {
    vec![MountedFsInfo {
        mount_point: "/".to_string(),
        fstype: "apfs".to_string(),
        from_name: "/dev/disk3s1s1".to_string(),
        is_local: true,
        uuid: Some("SYS-ROOT-UUID".to_string()),
        total_bytes: 1_000_000,
        volume_name: "Macintosh HD".to_string(),
    }]
}

#[allow(clippy::too_many_arguments)]
pub(super) fn make_network_record(
    configured_path: &str,
    active_configured_path: &str,
    active_mount_root: Option<&str>,
    subpath: &str,
    display_name: &str,
    share_source: &str,
    entry_count: u64,
    dirty_filter: bool,
) -> VolumeRecord {
    let identity = VolumeIdentity::Network {
        fstype: "smbfs".to_string(),
        normalized_source: share_source.to_string(),
        subpath: subpath.to_string(),
    };
    VolumeRecord {
        volume_id: identity.volume_id(),
        configured_path: configured_path.to_string(),
        active_configured_path: active_configured_path.to_string(),
        active_mount_root: active_mount_root.map(str::to_string),
        subpath: subpath.to_string(),
        display_name: display_name.to_string(),
        kind: VolumeKind::Network,
        fstype: "smbfs".to_string(),
        identity,
        last_sync_at: Some(1_700_000_000),
        last_event_id: None,
        journal_uuid: None,
        entry_count,
        scope_snapshot: None,
        dirty_upper_bound: false,
        pending_confirm_reason: None,
        dirty_filter,
        filter_fingerprint: None,
        mount_url: None,
    }
}

/// 扫描结果缓存写盘结束的完成事件
pub(super) fn scan_commit_finished(volume_id: &str, generation: u64, cache_path: PathBuf, store: &IndexStore) -> WorkerEvent {
    let root = PathBuf::from("/Volumes/Commit");
    WorkerEvent::CacheSaveFinished(Box::new(CacheSaveFinished {
        volume_id: volume_id.to_string(),
        generation,
        applied_events: 0,
        cache_path,
        outcome: SaveOutcome::Saved { cache_seq: 1 },
        then: AfterSave::CommitScan(Box::new(ScanCommit {
            kind: VolumeKind::Network,
            mount_root: root.clone(),
            subpath: String::new(),
            fstype: "smbfs".to_string(),
            active_path: root.clone(),
            target_snapshot: VolumeScopeSnapshot::from_config(&AppConfig::default(), &root, &root),
            journal_uuid: None,
            checkpoint: None,
            store: store.clone(),
            network_capture: None,
        })),
    }))
}

pub(super) fn attach_task(volume_id: &str, generation: u64) -> WorkerTask {
    WorkerTask::AttachStream(AttachStreamJob {
        volume_id: volume_id.to_string(),
        generation,
        kind: VolumeKind::LocalExternal,
        mount_root: PathBuf::from("/tmp"),
        subpath: String::new(),
        fstype: "apfs".to_string(),
        active_path: PathBuf::from("/tmp"),
        since_event_id: None,
        stored_journal_uuid: None,
        require_journal_verify: false,
        target_snapshot: VolumeScopeSnapshot::from_config(
            &AppConfig::default(),
            Path::new("/tmp"),
            Path::new("/tmp"),
        ),
        cancel: Arc::new(AtomicBool::new(false)),
        store: IndexStore::new(),
        network_capture: None,
    })
}
