//! 外部查询通道：本地 Unix socket，一行 JSON 请求 → 一行 JSON 响应。
//! `lokii` CLI 及 Alfred / Raycast / 快捷指令等第三方脚本都经由此处查询 App 内存中的实时索引。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{AppConfig, ConfigStore};
use crate::indexer::{FileEntry, IndexStore};
use crate::search::{self, SearchMode};
use crate::volume_manager::VolumeCoordinator;

const STREAM_WRITE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Request {
    pub q: String,
    pub mode: Option<SearchMode>,
    pub limit: Option<usize>,
    pub case_sensitivity: Option<search::CaseSensitivity>,
    #[serde(default)]
    pub include_offline: Option<bool>,
    #[serde(default)]
    pub sort: Option<search::QuerySort>,
    #[serde(default)]
    pub match_path: Option<bool>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub count_only: bool,
    #[serde(default)]
    pub max_results: Option<usize>,
}

impl Request {
    fn to_enumerate_request(
        &self,
        limit: usize,
        cursor: Option<String>,
        max_results: Option<usize>,
    ) -> search::EnumerateRequest {
        search::EnumerateRequest {
            q: self.q.clone(),
            mode: self.mode.unwrap_or(SearchMode::Auto),
            limit,
            case_sensitivity: self.case_sensitivity.unwrap_or_default(),
            include_offline: self.include_offline.unwrap_or(true),
            sort: self.sort,
            match_path: self.match_path.unwrap_or(false),
            scope: self.scope.clone(),
            cursor,
            max_results,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Response {
    pub results: Vec<FileEntry>,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_case_sensitive: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline_indices: Vec<usize>,
    /// 零命中且查询路径命中排除规则时的规则片段，与界面空态提示同源
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// 按结果下标映射的本地化展示名称，供 CLI / Alfred 展示而不破坏既有 `results` 结构
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub display_names: HashMap<usize, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_mode: Option<SearchMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_sort: Option<search::QuerySort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_more: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_count: Option<usize>,
}

impl Response {
    fn error_only(message: impl Into<String>) -> Self {
        Self {
            results: Vec::new(),
            error: Some(message.into()),
            is_case_sensitive: None,
            offline_indices: Vec::new(),
            hint: None,
            display_names: HashMap::new(),
            effective_mode: None,
            effective_sort: None,
            has_more: None,
            truncated: None,
            next_cursor: None,
            total_count: None,
        }
    }
}

/// NDJSON 流式全量响应帧：先输出 0..N 个 `Batch`，末帧恒为单个 `Done`。
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamFrame {
    Batch {
        results: Vec<FileEntry>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        offline_indices: Vec<usize>,
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        display_names: HashMap<usize, String>,
    },
    Done {
        emitted: usize,
        truncated: bool,
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_cursor: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_case_sensitive: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effective_mode: Option<SearchMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effective_sort: Option<search::QuerySort>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

impl StreamFrame {
    fn done_error(message: impl Into<String>) -> Self {
        Self::Done {
            emitted: 0,
            truncated: false,
            has_more: false,
            next_cursor: None,
            is_case_sensitive: None,
            effective_mode: None,
            effective_sort: None,
            hint: None,
            error: Some(message.into()),
        }
    }
}

pub fn socket_path() -> PathBuf {
    AppConfig::config_dir().join("query.sock")
}

/// 绑定 `~/.config/lokii/query.sock`（仅本用户可读写）并在后台线程提供查询服务。
pub fn start(store: IndexStore, config_store: ConfigStore) -> std::io::Result<()> {
    start_with_coordinator(store, None, config_store)
}

/// Binds `path` as a 0600 Unix domain socket without hijacking an active instance.
pub(crate) fn bind_socket(path: &Path) -> std::io::Result<UnixListener> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    // On macOS/BSD, `bind(2)` follows a dangling symlink and creates the socket at the
    // link target; reject symlinks upfront so we never bind or chmod through a symlink.
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!("refusing to bind query socket through symlink {}", path.display()),
        ));
    }
    let listener = match UnixListener::bind(path) {
        Ok(listener) => listener,
        Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
            match UnixStream::connect(path) {
                Ok(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AddrInUse,
                        format!(
                            "another Lokii instance is already listening on {}",
                            path.display()
                        ),
                    ));
                }
                Err(connect_err)
                    if matches!(
                        connect_err.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                    ) => {}
                Err(connect_err) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AddrInUse,
                        format!(
                            "socket {} is already in use and could not be verified stale: {}",
                            path.display(),
                            connect_err
                        ),
                    ));
                }
            }
            match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_socket() => {
                    // Previous process exited without unlinking the socket; remove stale socket only.
                    let _ = std::fs::remove_file(path);
                    UnixListener::bind(path)?
                }
                Err(meta_err) if meta_err.kind() == std::io::ErrorKind::NotFound => {
                    // The stale socket vanished between `bind` and `connect`; retry binding directly.
                    UnixListener::bind(path)?
                }
                _ => return Err(err),
            }
        }
        Err(err) => return Err(err),
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// 绑定 `~/.config/lokii/query.sock` 并在后台线程同时服务主本地索引与挂载卷协调器。
pub fn start_with_coordinator(
    store: IndexStore,
    coordinator: Option<Arc<VolumeCoordinator>>,
    config_store: ConfigStore,
) -> std::io::Result<()> {
    let path = socket_path();
    let listener = bind_socket(&path)?;
    std::thread::spawn(move || {
        serve_with_coordinator(listener, store, coordinator, config_store, MAX_CONNECTIONS)
    });
    Ok(())
}

const MAX_CONNECTIONS: usize = 32;

/// 连接线程退出（含 panic）时归还并发名额
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// 每连接一线程，避免一个慢客户端拖住其他查询；IndexStore/ConfigStore 都是 Arc 包装，clone 很便宜。
// 超过并发上限的连接直接丢弃；accept/spawn 失败只记日志，不能让服务线程退出。
pub fn serve(
    listener: UnixListener,
    store: IndexStore,
    config_store: ConfigStore,
    max_connections: usize,
) {
    serve_with_coordinator(listener, store, None, config_store, max_connections);
}

pub fn serve_with_coordinator(
    listener: UnixListener,
    primary: IndexStore,
    coordinator: Option<Arc<VolumeCoordinator>>,
    config_store: ConfigStore,
    max_connections: usize,
) {
    serve_loop(
        listener,
        primary,
        coordinator,
        config_store,
        max_connections,
        Arc::new(AtomicUsize::new(0)),
    );
}

fn serve_loop(
    listener: UnixListener,
    primary: IndexStore,
    coordinator: Option<Arc<VolumeCoordinator>>,
    config_store: ConfigStore,
    max_connections: usize,
    active: Arc<AtomicUsize>,
) {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                eprintln!("[Lokii] query accept failed: {e}");
                // fd 耗尽时 accept 会立即反复失败，歇一下避免空转
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if active.fetch_add(1, Ordering::SeqCst) >= max_connections {
            active.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let slot = Slot(Arc::clone(&active));
        let store = primary.clone();
        let coordinator = coordinator.clone();
        let config_store = config_store.clone();
        let spawned = std::thread::Builder::new().spawn(move || {
            let _slot = slot;
            if let Err(e) =
                handle_connection(stream, &store, coordinator.as_deref(), &config_store)
            {
                eprintln!("[Lokii] query connection failed: {e}");
            }
        });
        if let Err(e) = spawned {
            eprintln!("[Lokii] query thread spawn failed: {e}");
        }
    }
}

fn write_json_line(stream: &UnixStream, payload: &impl Serialize) -> std::io::Result<()> {
    let mut out = serde_json::to_vec(payload)?;
    out.push(b'\n');
    (&*stream).write_all(&out)
}

fn compute_empty_hint(
    result_count: usize,
    query: &str,
    scope: Option<&str>,
    config: &AppConfig,
) -> Option<String> {
    crate::filter::empty_results_hint_with_scope(result_count, query, scope, config)
}

fn handle_connection(
    stream: UnixStream,
    store: &IndexStore,
    coordinator: Option<&VolumeCoordinator>,
    config_store: &ConfigStore,
) -> std::io::Result<()> {
    // 防止客户端只连不发把服务线程卡死；写超时防止慢客户端卡住回写；读取上限防止无换行长流撑爆内存
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut line = String::new();
    BufReader::new(&stream).take(64 * 1024).read_line(&mut line)?;
    if line.trim().is_empty() {
        return Ok(());
    }

    let request = match serde_json::from_str::<Request>(&line) {
        Ok(req) => req,
        Err(e) => {
            return write_json_line(&stream, &Response::error_only(format!("invalid request: {e}")));
        }
    };

    if request.stream {
        stream.set_write_timeout(Some(STREAM_WRITE_TIMEOUT))?;
        if request.count_only {
            return write_json_line(
                &stream,
                &StreamFrame::done_error("stream and count_only cannot be combined"),
            );
        }
        if request.cursor.is_some() {
            return write_json_line(
                &stream,
                &StreamFrame::done_error("stream and cursor cannot be combined"),
            );
        }

        let enum_req =
            request.to_enumerate_request(search::CLI_MAX_PAGE_LIMIT, None, request.max_results);
        let shards = search::collect_shards(store, coordinator, enum_req.include_offline);
        let summary = match search::execute_stream(&shards, &enum_req, |batch| {
            write_json_line(
                &stream,
                &StreamFrame::Batch {
                    results: batch.results,
                    offline_indices: batch.offline_indices,
                    display_names: batch.display_names,
                },
            )
        }) {
            Ok(summary) => summary,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                return Ok(());
            }
            Err(err) => return Err(err),
        };

        let hint = if summary.error.is_none() {
            compute_empty_hint(
                summary.emitted,
                &request.q,
                request.scope.as_deref(),
                &config_store.read(),
            )
        } else {
            None
        };
        return match write_json_line(
            &stream,
            &StreamFrame::Done {
                emitted: summary.emitted,
                truncated: summary.truncated,
                has_more: summary.has_more,
                next_cursor: None,
                is_case_sensitive: Some(summary.is_case_sensitive),
                effective_mode: Some(summary.effective_mode),
                effective_sort: summary.effective_sort,
                hint,
                error: summary.error,
            },
        ) {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                Ok(())
            }
            Err(err) => Err(err),
        };
    }

    if request.count_only {
        if request.cursor.is_some() {
            return write_json_line(
                &stream,
                &Response::error_only("count_only and cursor cannot be combined"),
            );
        }
        let enum_req =
            request.to_enumerate_request(search::CLI_MAX_PAGE_LIMIT, None, request.max_results);
        let shards = search::collect_shards(store, coordinator, enum_req.include_offline);
        let count_outcome = search::execute_count(&shards, &enum_req);
        let hint = if count_outcome.error.is_none() {
            compute_empty_hint(
                count_outcome.total_count,
                &request.q,
                request.scope.as_deref(),
                &config_store.read(),
            )
        } else {
            None
        };
        let response = Response {
            results: Vec::new(),
            error: count_outcome.error,
            is_case_sensitive: Some(count_outcome.is_case_sensitive),
            offline_indices: Vec::new(),
            hint,
            display_names: HashMap::new(),
            effective_mode: Some(count_outcome.effective_mode),
            effective_sort: Some(count_outcome.effective_sort),
            has_more: None,
            truncated: count_outcome.truncated.then_some(true),
            next_cursor: None,
            total_count: Some(count_outcome.total_count),
        };
        return write_json_line(&stream, &response);
    }

    let response = if request.limit == Some(0) {
        Response::error_only("limit must be >= 1")
    } else {
        // 未指定 limit 时沿用既有配置默认值，显式指定时使用独立于 GUI 的 CLI 上限。
        let config_max_results = config_store.read().index.max_results;
        let limit = match request.limit {
            Some(n) => n.min(search::CLI_MAX_PAGE_LIMIT),
            None => config_max_results,
        };
        let enum_req = request.to_enumerate_request(limit, request.cursor.clone(), None);
        let shards = search::collect_shards(store, coordinator, enum_req.include_offline);
        let page = search::execute_page(&shards, &enum_req);
        if let Some(error) = page.error {
            Response {
                results: Vec::new(),
                error: Some(error),
                is_case_sensitive: Some(page.is_case_sensitive),
                offline_indices: Vec::new(),
                hint: None,
                display_names: HashMap::new(),
                effective_mode: Some(page.effective_mode),
                effective_sort: Some(page.effective_sort),
                has_more: None,
                truncated: None,
                next_cursor: None,
                total_count: None,
            }
        } else {
            let hint = compute_empty_hint(
                page.results.len(),
                &request.q,
                request.scope.as_deref(),
                &config_store.read(),
            );
            Response {
                results: page.results,
                error: None,
                is_case_sensitive: Some(page.is_case_sensitive),
                offline_indices: page.offline_indices,
                hint,
                display_names: page.display_names,
                effective_mode: Some(page.effective_mode),
                effective_sort: Some(page.effective_sort),
                has_more: Some(page.has_more),
                truncated: Some(page.truncated),
                next_cursor: page.next_cursor,
                total_count: None,
            }
        }
    };
    write_json_line(&stream, &response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, path: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir: false,
            size: 1,
            modified: 1700000000,
            created_at: 0,
            extension: "rs".to_string(),
        }
    }

    fn query(path: &std::path::Path, request: &str) -> Response {
        let mut stream = UnixStream::connect(path).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn serves_search_results_and_rejects_malformed_requests() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("query.sock");
        let store = IndexStore::new();
        store.replace(vec![
            entry("main.rs", "/src/main.rs"),
            entry("lib.rs", "/src/lib.rs"),
        ]);
        let listener = UnixListener::bind(&path).unwrap();
        let config_store = ConfigStore::new(AppConfig::default());
        std::thread::spawn(move || serve(listener, store, config_store, MAX_CONNECTIONS));

        let found = query(&path, r#"{"q":"main","mode":"substring"}"#);
        assert_eq!(found.error, None);
        assert_eq!(found.is_case_sensitive, Some(false));
        let paths: Vec<_> = found.results.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["/src/main.rs"]);

        // Auto + uppercase -> smart case sensitive
        let auto_upper = query(&path, r#"{"q":"MAIN","mode":"substring"}"#);
        assert_eq!(auto_upper.error, None);
        assert_eq!(auto_upper.is_case_sensitive, Some(true));
        assert!(auto_upper.results.is_empty());

        // Explicit insensitive
        let forced_insensitive = query(&path, r#"{"q":"MAIN","mode":"substring","case_sensitivity":"insensitive"}"#);
        assert_eq!(forced_insensitive.error, None);
        assert_eq!(forced_insensitive.is_case_sensitive, Some(false));
        assert_eq!(forced_insensitive.results.len(), 1);

        // Explicit sensitive
        let forced_sensitive = query(&path, r#"{"q":"main","mode":"substring","case_sensitivity":"sensitive"}"#);
        assert_eq!(forced_sensitive.error, None);
        assert_eq!(forced_sensitive.is_case_sensitive, Some(true));
        assert_eq!(forced_sensitive.results.len(), 1);

        let limited = query(&path, r#"{"q":".rs","limit":1}"#);
        assert_eq!(limited.results.len(), 1);

        let bad = query(&path, "not json");
        assert!(bad.results.is_empty());
        assert!(bad.error.unwrap().starts_with("invalid request"));

        // 空连接/断开探测应直接返回而不在控制台报错
        let mut probe = UnixStream::connect(&path).unwrap();
        probe.write_all(b"\n").unwrap();
        let mut empty_reply = String::new();
        assert_eq!(BufReader::new(&probe).read_line(&mut empty_reply).unwrap(), 0);
        assert!(empty_reply.is_empty());
    }

    #[test]
    fn drops_connections_beyond_the_limit_and_recovers() {
        fn wait_until(desc: &str, pred: impl Fn() -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if pred() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("timed out waiting for: {desc}");
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("query.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let config_store = ConfigStore::new(AppConfig::default());
        let active = Arc::new(AtomicUsize::new(0));
        let active_srv = Arc::clone(&active);
        std::thread::spawn(move || {
            serve_loop(listener, IndexStore::new(), None, config_store, 1, active_srv);
        });

        // 占住唯一名额：只连不发，等待服务线程真正接管该连接后再测超限拒绝
        let holder = UnixStream::connect(&path).unwrap();
        wait_until("holder occupies connection slot", || {
            active.load(Ordering::SeqCst) == 1
        });

        let is_disconnect = |e: &std::io::Error| {
            matches!(
                e.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::NotConnected
            )
        };
        let mut rejected = UnixStream::connect(&path).unwrap();
        let mut reply = String::new();
        let write_ok = match rejected.write_all(b"{\"q\":\"x\"}\n") {
            Ok(()) => true,
            Err(ref e) if is_disconnect(e) => false,
            Err(e) => panic!("unexpected write error on rejected socket: {e}"),
        };
        if write_ok {
            match BufReader::new(&rejected).read_line(&mut reply) {
                Ok(n) => assert_eq!(n, 0, "rejected connection must not receive a response: {reply}"),
                Err(ref e) if is_disconnect(e) => {}
                Err(e) => panic!("unexpected read error on rejected socket: {e}"),
            }
        }

        drop(holder);
        wait_until("holder releases connection slot", || {
            active.load(Ordering::SeqCst) == 0
        });

        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(b"{\"q\":\"x\"}\n").unwrap();
        let mut line = String::new();
        assert!(
            BufReader::new(&stream).read_line(&mut line).unwrap() > 0,
            "slot should accept queries immediately after the holder disconnects"
        );
    }

    #[test]
    fn serves_coordinator_offline_indices_and_online_only_filter() {
        use crate::cache;
        use crate::compact_index::CompactIndex;
        use crate::volumes::{MountedFsInfo, VolumeIdentity, VolumeKind, VolumeManifest, VolumeRecord};

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("query.sock");
        let cache_dir = dir.path().join("cache");
        let volumes_dir = cache_dir.join("volumes");

        let identity = VolumeIdentity::Network {
            fstype: "smbfs".to_string(),
            normalized_source: "//nas.local/docs".to_string(),
            subpath: String::new(),
        };
        let record = VolumeRecord {
            volume_id: identity.volume_id(),
            configured_path: "/Volumes/Docs".to_string(),
            active_configured_path: "/Volumes/Docs".to_string(),
            active_mount_root: Some("/Volumes/Docs".to_string()),
            subpath: String::new(),
            display_name: "Docs".to_string(),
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
        let compact = CompactIndex::from_entries(vec![entry("report.rs", "/Volumes/Docs/report.rs")]).unwrap();
        cache::save_compact(&compact, None, &volumes_dir.join(format!("{}.cache", record.volume_id))).unwrap();
        let mut manifest = VolumeManifest::default();
        manifest.upsert(record);
        manifest.save_atomic(&volumes_dir).unwrap();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec!["/Users/me/src".to_string(), "/Volumes/Docs".to_string()];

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

        let primary = IndexStore::new();
        primary.replace(vec![entry("report_local.rs", "/Users/me/src/report_local.rs")]);

        let listener = UnixListener::bind(&sock_path).unwrap();
        let config_store = ConfigStore::new(cfg);
        let coord_clone = Arc::clone(&coord);
        std::thread::spawn(move || {
            serve_with_coordinator(
                listener,
                primary,
                Some(coord_clone),
                config_store,
                MAX_CONNECTIONS,
            )
        });

        let all = query(&sock_path, r#"{"q":"report","mode":"substring"}"#);
        assert_eq!(all.error, None);
        assert_eq!(all.results.len(), 2);
        let offline_pos = all
            .results
            .iter()
            .position(|e| e.path == "/Volumes/Docs/report.rs")
            .unwrap();
        assert_eq!(all.offline_indices, vec![offline_pos]);

        let online_only = query(
            &sock_path,
            r#"{"q":"report","mode":"substring","include_offline":false}"#,
        );
        assert_eq!(online_only.error, None);
        assert_eq!(online_only.results.len(), 1);
        assert_eq!(online_only.results[0].path, "/Users/me/src/report_local.rs");
        assert!(online_only.offline_indices.is_empty());
    }

    #[test]
    fn bind_socket_rejects_live_listener_and_cleans_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("query.sock");

        let listener = bind_socket(&sock_path).unwrap();
        let store = IndexStore::new();
        store.replace(vec![entry("live.rs", "/src/live.rs")]);
        let config_store = ConfigStore::new(AppConfig::default());
        std::thread::spawn(move || serve(listener, store, config_store, MAX_CONNECTIONS));

        // Second bind attempt while server is live must fail without unlinking query.sock.
        let second = bind_socket(&sock_path);
        assert!(second.is_err());
        assert_eq!(second.unwrap_err().kind(), std::io::ErrorKind::AddrInUse);

        let reply = query(&sock_path, r#"{"q":"live","mode":"substring"}"#);
        assert_eq!(reply.results.len(), 1);

        // Unreachable socket left behind by an exited process must be cleaned and rebound.
        let stale_path = dir.path().join("stale.sock");
        let stale_listener = UnixListener::bind(&stale_path).unwrap();
        drop(stale_listener);
        assert!(stale_path.exists());
        let rebound = bind_socket(&stale_path);
        assert!(rebound.is_ok());

        // Socket returning non-ConnectionRefused (e.g. PermissionDenied) must NOT be unlinked.
        let restricted_path = dir.path().join("restricted.sock");
        let _restricted_listener = UnixListener::bind(&restricted_path).unwrap();
        std::fs::set_permissions(&restricted_path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let restricted_err = bind_socket(&restricted_path);
        assert!(restricted_err.is_err());
        assert_eq!(
            restricted_err.unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        assert!(
            restricted_path.exists(),
            "socket whose liveness could not be proven stale must not be unlinked"
        );
        let _ = std::fs::set_permissions(&restricted_path, std::fs::Permissions::from_mode(0o600));

        // Dangling symlink must NOT be followed, unlinked, or overwritten.
        let dangling_target = dir.path().join("nonexistent.sock");
        let dangling_path = dir.path().join("dangling.sock");
        std::os::unix::fs::symlink(&dangling_target, &dangling_path).unwrap();
        let dangling_err = bind_socket(&dangling_path);
        assert!(dangling_err.is_err());
        assert_eq!(
            dangling_err.unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        assert!(
            std::fs::symlink_metadata(&dangling_path)
                .unwrap()
                .file_type()
                .is_symlink(),
            "dangling symlink must never be unlinked by bind_socket"
        );
        assert!(
            !dangling_target.exists(),
            "bind_socket must not follow a dangling symlink to create target"
        );

        // Regular file at socket path must NOT be unlinked.
        let regular_path = dir.path().join("regular.sock");
        std::fs::write(&regular_path, b"keep").unwrap();
        let regular_err = bind_socket(&regular_path);
        assert!(regular_err.is_err());
        assert_eq!(
            regular_err.unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        assert_eq!(std::fs::read(&regular_path).unwrap(), b"keep");
    }

    #[test]
    fn test_request_sort_deserialization_backward_compatible() {
        let legacy: Request = serde_json::from_str(r#"{"q":"movie"}"#).unwrap();
        assert_eq!(legacy.q, "movie");
        assert_eq!(legacy.sort, None);

        let size_desc: Request = serde_json::from_str(r#"{"q":"movie","sort":"size_desc"}"#).unwrap();
        assert_eq!(size_desc.sort, Some(search::QuerySort::SizeDesc));

        let modified_asc: Request =
            serde_json::from_str(r#"{"q":"movie","sort":"modified_asc"}"#).unwrap();
        assert_eq!(modified_asc.sort, Some(search::QuerySort::ModifiedAsc));

        let created_desc: Request =
            serde_json::from_str(r#"{"q":"movie","sort":"created_desc"}"#).unwrap();
        assert_eq!(created_desc.sort, Some(search::QuerySort::CreatedDesc));

        let path_asc: Request = serde_json::from_str(r#"{"q":"movie","sort":"path_asc"}"#).unwrap();
        assert_eq!(path_asc.sort, Some(search::QuerySort::PathAsc));
    }

    #[test]
    fn supports_decoupled_cli_limit_cursor_count_only_and_ndjson_streaming() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("query.sock");
        let store = IndexStore::new();
        let entries: Vec<_> = (0..1_200usize)
            .map(|i| entry(&format!("f{i:04}.rs"), &format!("/repo/sub/f{i:04}.rs")))
            .collect();
        store.replace(entries);

        let mut cfg = AppConfig::default();
        cfg.index.max_results = 50; // 故意把 GUI 配置上限设得很低，验证显式 CLI limit 与之解耦
        cfg.index.exclude.push("secret_excluded".to_string());
        let config_store = ConfigStore::new(cfg);

        let listener = UnixListener::bind(&sock_path).unwrap();
        std::thread::spawn(move || serve(listener, store, config_store, MAX_CONNECTIONS));

        // 1. 未传 limit 时沿用 config.index.max_results = 50，且给出 has_more/next_cursor
        let default_page = query(&sock_path, r#"{"q":"ext:rs","sort":"path_asc"}"#);
        assert_eq!(default_page.error, None);
        assert_eq!(default_page.results.len(), 50);
        assert_eq!(default_page.has_more, Some(true));
        assert_eq!(default_page.truncated, Some(true));
        assert!(default_page.next_cursor.is_some());

        // 2. 显式传入 limit = 700 > 50（config.max_results），验证解耦生效并通过游标翻到尾页
        let page1 = query(&sock_path, r#"{"q":"ext:rs","limit":700,"sort":"path_asc"}"#);
        assert_eq!(page1.error, None);
        assert_eq!(page1.results.len(), 700);
        assert_eq!(page1.has_more, Some(true));
        let cursor = page1.next_cursor.unwrap();

        let page2_req = serde_json::json!({
            "q": "ext:rs",
            "limit": 700,
            "sort": "path_asc",
            "cursor": cursor,
        });
        let page2 = query(&sock_path, &page2_req.to_string());
        assert_eq!(page2.error, None);
        assert_eq!(page2.results.len(), 500);
        assert_eq!(page2.has_more, Some(false));
        assert_eq!(page2.truncated, Some(false));
        assert!(page2.next_cursor.is_none());

        // 3. limit = 0 与冲突参数必须返回明确 error
        let zero_limit = query(&sock_path, r#"{"q":"ext:rs","limit":0}"#);
        assert!(zero_limit.error.as_deref().unwrap_or("").contains("limit"));
        let bad_combo = query(&sock_path, r#"{"q":"ext:rs","count_only":true,"cursor":"abc"}"#);
        assert!(bad_combo.error.is_some());

        // 4. count_only 准确统计与 scope 排除规则 hint
        let count_resp = query(&sock_path, r#"{"q":"*","scope":"/repo/sub","count_only":true}"#);
        assert_eq!(count_resp.error, None);
        assert_eq!(count_resp.total_count, Some(1_200));
        assert!(count_resp.results.is_empty());

        let excluded_resp = query(
            &sock_path,
            r#"{"q":"*","scope":"/repo/secret_excluded","count_only":true}"#,
        );
        assert_eq!(excluded_resp.total_count, Some(0));
        assert_eq!(excluded_resp.hint.as_deref(), Some("secret_excluded"));

        // 5. NDJSON 流式分批接收全量结果（每批 <= STREAM_BATCH_SIZE）
        let mut stream = UnixStream::connect(&sock_path).unwrap();
        stream
            .write_all(br#"{"q":"*","scope":"/repo/sub","stream":true}"#)
            .unwrap();
        stream.write_all(b"\n").unwrap();
        let reader = BufReader::new(&stream);
        let mut batch_sizes = Vec::new();
        let mut streamed_total = 0usize;
        let mut saw_done = false;
        for line in reader.lines() {
            let frame: StreamFrame = serde_json::from_str(&line.unwrap()).unwrap();
            match frame {
                StreamFrame::Batch { results, .. } => {
                    assert!(results.len() <= search::STREAM_BATCH_SIZE);
                    batch_sizes.push(results.len());
                    streamed_total += results.len();
                }
                StreamFrame::Done {
                    emitted,
                    truncated,
                    has_more,
                    error,
                    ..
                } => {
                    assert_eq!(error, None);
                    assert_eq!(emitted, 1_200);
                    assert!(!truncated);
                    assert!(!has_more);
                    saw_done = true;
                    break;
                }
            }
        }
        assert!(saw_done);
        assert_eq!(streamed_total, 1_200);
        assert!(batch_sizes.len() >= 3);
    }

    #[test]
    fn populates_display_names_for_localized_apps() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("WeChat.app");
        let lproj = app_dir.join("Contents/Resources/zh-Hans.lproj");
        std::fs::create_dir_all(&lproj).unwrap();
        std::fs::write(
            lproj.join("InfoPlist.strings"),
            "\"CFBundleDisplayName\" = \"微信\";\n",
        )
        .unwrap();

        let sock_path = dir.path().join("query.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let store = IndexStore::new();
        store.replace(vec![FileEntry {
            name: "WeChat.app".to_string(),
            path: app_dir.to_string_lossy().into_owned(),
            is_dir: true,
            size: 0,
            modified: 1700000000,
            created_at: 1700000000,
            extension: "app".to_string(),
        }]);
        let config_store = ConfigStore::new(AppConfig::default());
        std::thread::spawn(move || serve(listener, store, config_store, MAX_CONNECTIONS));

        let resp = query(&sock_path, r#"{"q":"微信"}"#);
        assert_eq!(resp.results.len(), 1);
        assert_eq!(resp.results[0].name, "WeChat.app");
        assert_eq!(resp.display_names.get(&0).map(String::as_str), Some("微信"));
    }

    #[test]
    fn wire_contract_fixture_matches_rust_serialization() {
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../extensions/raycast/tests/fixtures/query-wire-contract.json");
        let raw = std::fs::read_to_string(&fixture_path)
            .expect("wire contract fixture should exist");
        let contract: serde_json::Value =
            serde_json::from_str(&raw).expect("wire contract fixture should be valid JSON");

        let requests = contract["requests"]
            .as_array()
            .expect("requests should be an array");
        assert!(!requests.is_empty());
        for req_val in requests {
            let parsed: Request =
                serde_json::from_value(req_val.clone()).expect("request fixture valid");
            let reserialized = serde_json::to_value(&parsed).unwrap();
            assert_eq!(reserialized["q"], req_val["q"]);
            assert_eq!(reserialized["limit"], req_val["limit"]);
            assert_eq!(reserialized["sort"], req_val["sort"]);
            assert_eq!(reserialized["include_offline"], req_val["include_offline"]);
        }

        let responses = contract["responses"]
            .as_object()
            .expect("responses should be an object");

        let paginated_val = &responses["paginated_with_offline_and_display_name"];
        let paginated: Response = serde_json::from_value(paginated_val.clone())
            .expect("paginated response fixture valid");
        assert_eq!(paginated.results.len(), 3);
        assert!(paginated.results[0].is_dir);
        assert_eq!(paginated.results[0].created_at, 1798850000);
        assert_eq!(paginated.offline_indices, vec![1]);
        assert_eq!(paginated.display_names.get(&0).map(String::as_str), Some("微信"));
        assert_eq!(paginated.effective_sort, Some(search::QuerySort::SizeDesc));
        assert_eq!(paginated.has_more, Some(true));
        assert_eq!(paginated.next_cursor.as_deref(), Some("cursor-token-2"));

        let reserialized_paginated = serde_json::to_value(&paginated).unwrap();
        assert_eq!(reserialized_paginated["results"][0]["isDir"], true);
        assert_eq!(
            reserialized_paginated["results"][0]["createdAt"],
            1798850000
        );
        assert_eq!(reserialized_paginated["offline_indices"], serde_json::json!([1]));
        assert_eq!(reserialized_paginated["display_names"]["0"], "微信");
        assert_eq!(reserialized_paginated["effective_sort"], "size_desc");

        let excluded: Response = serde_json::from_value(responses["excluded_hint"].clone())
            .expect("excluded hint fixture valid");
        assert!(excluded.results.is_empty());
        assert_eq!(excluded.hint.as_deref(), Some("/System"));

        let err_resp: Response = serde_json::from_value(responses["protocol_error"].clone())
            .expect("protocol error fixture valid");
        assert_eq!(err_resp.error.as_deref(), Some("invalid regex syntax"));

        let supported = contract["deep_link_sorts"]["supported"]
            .as_array()
            .expect("deep_link_sorts.supported array");
        for sort_val in supported {
            let sort: search::QuerySort = serde_json::from_value(sort_val.clone()).unwrap();
            let search_sort = sort.to_search_sort().expect("deep link sort maps to SearchSort");
            assert_ne!(search_sort, search::SearchSort::Relevance);
        }

        let path_asc: search::QuerySort =
            serde_json::from_value(serde_json::json!("path_asc")).unwrap();
        assert_eq!(path_asc.to_search_sort(), None);
    }
}
