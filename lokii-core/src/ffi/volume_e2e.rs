//! 外置卷端到端回归：以真实 APFS 磁盘映像充当外置盘，驱动生产用的 `LokiiCore`、
//! 真实挂载表、FSEvents 事件流、卷监控线程与本地查询服务，并通过 `lokii` 命令行验证检索结果。
//!
//! 依赖 `hdiutil` 挂载映像且会改写进程级 `HOME`，默认不随常规测试运行：
//!
//! ```text
//! cargo build --bin lokii
//! cargo test --lib volume_e2e -- --ignored --nocapture --test-threads=1
//! ```
//!
//! 网络卷用例需要本地 WebDAV 服务端（无需密码与管理员权限）：
//!
//! ```text
//! python3 -m venv /tmp/lokii-dav-venv && /tmp/lokii-dav-venv/bin/pip install wsgidav cheroot
//! LOKII_E2E_WSGIDAV=/tmp/lokii-dav-venv/bin/wsgidav cargo test --lib volume_e2e -- --ignored --nocapture --test-threads=1
//! ```
//!
//! 所有数据都位于临时目录与临时映像中，结束时自动卸载并删除。

use super::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct NoopHandler;

impl EventHandler for NoopHandler {
    fn on_index_progress(&self, _phase: String, _scanned_files: u64) {}
    fn on_index_ready(&self, _total: u64) {}
    fn on_index_updated(&self, _new_total: u64) {}
    fn on_watcher_error(&self, msg: String) {
        eprintln!("[e2e] watcher error: {msg}");
    }
    fn on_config_reloaded(&self) {}
    fn on_volume_statuses_changed(&self) {}
}

/// 临时 APFS 磁盘映像：挂载于 `/Volumes/<卷名>`，析构时强制卸载并删除映像文件
struct DiskImage {
    image: PathBuf,
    volume_name: String,
    mount_point: Option<PathBuf>,
    /// 以不浏览方式挂载：fseventsd 不为该卷记录事件日志，用来模拟挂不上实时事件流的本地卷
    nobrowse: bool,
}

impl DiskImage {
    fn create(dir: &Path, volume_name: &str) -> Self {
        Self::create_with(dir, volume_name, false)
    }

    fn create_with(dir: &Path, volume_name: &str, nobrowse: bool) -> Self {
        let image = dir.join(format!("{volume_name}.dmg"));
        run(
            "hdiutil",
            &["create", "-quiet", "-size", "96m", "-fs", "APFS", "-volname", volume_name],
            Some(&image),
        );
        let mut disk = Self {
            image,
            volume_name: volume_name.to_string(),
            mount_point: None,
            nobrowse,
        };
        disk.attach();
        disk
    }

    fn attach(&mut self) -> PathBuf {
        // 常规用例不能用 -nobrowse：该挂载方式下 fseventsd 不为卷记录事件日志，与真实外置盘行为不符
        let mut cmd = Command::new("hdiutil");
        cmd.arg("attach");
        if self.nobrowse {
            cmd.arg("-nobrowse");
        }
        let out = cmd
            .arg(&self.image)
            .output()
            .expect("hdiutil attach");
        assert!(out.status.success(), "hdiutil attach failed: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mount = stdout
            .lines()
            .find_map(|line| line.find("/Volumes/").map(|i| PathBuf::from(line[i..].trim())))
            .unwrap_or_else(|| panic!("no mount point in hdiutil output: {stdout}"));
        assert!(mount.ends_with(&self.volume_name), "unexpected mount point {mount:?}");
        self.mount_point = Some(mount.clone());
        mount
    }

    /// 普通推出可能因 Spotlight 等系统进程正在读取新卷而暂时被占用，按真实用户行为短暂重试；
    /// 失败时保留挂载点记录，确保析构时仍能强制卸载，不在系统中残留测试卷
    fn detach(&mut self, force: bool) {
        let Some(mount) = self.mount_point.clone() else {
            return;
        };
        let mut args = vec!["detach", "-quiet"];
        if force {
            args.push("-force");
        }
        for attempt in 0..10 {
            let status = Command::new("hdiutil").args(&args).arg(&mount).status().expect("hdiutil detach");
            if status.success() {
                self.mount_point = None;
                return;
            }
            std::thread::sleep(Duration::from_millis(500 * (attempt + 1)));
        }
        panic!("hdiutil detach failed for {mount:?}");
    }

    fn mount(&self) -> &Path {
        self.mount_point.as_deref().expect("disk image not attached")
    }
}

impl Drop for DiskImage {
    fn drop(&mut self) {
        self.detach(true);
        let _ = std::fs::remove_file(&self.image);
    }
}

fn run(program: &str, args: &[&str], trailing: Option<&Path>) {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(path) = trailing {
        cmd.arg(path);
    }
    let out = cmd.output().unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(out.status.success(), "{program} {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
}

fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out after {timeout:?} waiting for: {what}");
}

fn step(name: &str) {
    eprintln!("[e2e] ✓ {name}");
}

fn cli_binary() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/debug/lokii");
    assert!(path.exists(), "build the CLI first: cargo build --bin lokii");
    path
}

struct CliOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn cli(home: &Path, args: &[&str]) -> CliOutput {
    let out = Command::new(cli_binary())
        .env("HOME", home)
        .arg("search")
        .args(args)
        .output()
        .expect("run lokii");
    CliOutput {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn cli_finds(home: &Path, query: &str, path: &Path) -> bool {
    cli(home, &["--", query]).stdout.lines().any(|line| Path::new(line) == path)
}

fn core_finds(core: &LokiiCore, query: &str, path: &Path) -> bool {
    core.search(query.to_string(), FfiSearchMode::Substring, FfiCaseSensitivity::Auto)
        .results
        .iter()
        .any(|r| Path::new(&r.path) == path)
}

fn volume_status(core: &LokiiCore, mount: &Path) -> Option<FfiVolumeStatus> {
    core.get_volume_statuses()
        .into_iter()
        .find(|s| Path::new(&s.configured_path) == mount)
}

fn wait_state(core: &LokiiCore, mount: &Path, state: FfiVolumeState, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut last = None;
    while Instant::now() < deadline {
        last = volume_status(core, mount).map(|s| s.state);
        if last == Some(state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out after {timeout:?} waiting for {} -> {state:?}, last seen {last:?}", mount.display());
}

fn set_index(core: &LokiiCore, paths: &[&Path], exclude: &[&str]) {
    let mut cfg = core.get_config();
    cfg.index.index_paths = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    cfg.index.exclude = exclude.iter().map(|s| s.to_string()).collect();
    assert!(core.update_config(cfg), "update_config failed");
}

fn write(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn start_core(event_handler: &Arc<dyn EventHandler>, with_query_server: bool) -> Arc<LokiiCore> {
    let core = LokiiCore::new();
    if with_query_server {
        core.start_query_server();
    }
    assert!(!matches!(core.initialize(Arc::clone(event_handler)), FfiStartupMode::Failed { .. }));
    core.start_watcher(Arc::clone(event_handler));
    core
}

#[test]
#[ignore = "mounts a real APFS disk image via hdiutil and rewrites HOME; run explicitly"]
fn volume_e2e_disk_image_lifecycle_through_core_and_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let local_root = home.join("docs");
    write(&local_root.join("node_modules/pkg/e2e_hidden_dep.js"), "x");
    write(&local_root.join("e2e_local_note.txt"), "x");
    // SAFETY: 仅在 --test-threads=1 下显式运行；核心以 HOME 定位配置、缓存与查询套接字，借此与本机真实数据隔离
    unsafe { std::env::set_var("HOME", &home) };

    let volume_name = format!("LokiiE2E{}", std::process::id());
    let mut disk = DiskImage::create(tmp.path(), &volume_name);
    let mount = disk.mount().to_path_buf();
    let alpha = mount.join("docs/e2e_alpha.txt");
    let skipped = mount.join("skipme/e2e_rule_target.txt");
    write(&alpha, "alpha");
    write(&skipped, "skip");
    let bulk = mount.join("bulk");
    std::fs::create_dir_all(&bulk).unwrap();
    for i in 0..20_000 {
        std::fs::write(bulk.join(format!("e2e_bulk_{i:05}.txt")), "").unwrap();
    }
    step("准备：APFS 映像已挂载并写入 2 万个文件");

    let handler: Arc<dyn EventHandler> = Arc::new(NoopHandler);
    let core = start_core(&handler, true);
    set_index(&core, &[&local_root], &["node_modules"]);
    wait_until("本地索引就绪", Duration::from_secs(20), || {
        core_finds(&core, "e2e_local_note", &local_root.join("e2e_local_note.txt"))
    });

    // B1：设置中新增已挂载的外置盘路径 -> 直接扫描 -> 在线，可经命令行检索到
    set_index(&core, &[&local_root, &mount], &["node_modules"]);
    wait_state(&core, &mount, FfiVolumeState::Online, Duration::from_secs(60));
    wait_until("命令行检索到外置盘文件", Duration::from_secs(10), || cli_finds(&home, "e2e_alpha", &alpha));
    step("B1 新增外置盘路径后直接扫描并在线，命令行可检索");
    std::thread::sleep(Duration::from_secs(2));


    // B2：实时事件流 —— 新建、重命名、删除
    let created = mount.join("docs/e2e_live_created.txt");
    write(&created, "new");
    wait_until("新建文件出现", Duration::from_secs(15), || cli_finds(&home, "e2e_live_created", &created));
    let renamed = mount.join("docs/e2e_live_renamed.txt");
    std::fs::rename(&created, &renamed).unwrap();
    wait_until("重命名生效", Duration::from_secs(15), || {
        cli_finds(&home, "e2e_live_renamed", &renamed) && !cli_finds(&home, "e2e_live_created", &created)
    });
    std::fs::remove_file(&renamed).unwrap();
    wait_until("删除生效", Duration::from_secs(15), || !cli_finds(&home, "e2e_live_renamed", &renamed));
    step("B2 外置盘新建 / 重命名 / 删除实时反映到检索结果");

    // E4：零命中且路径位于排除目录 -> 命令行在标准错误给出命中的排除规则，标准输出保持干净
    let hinted = cli(&home, &["--json", "--", &format!("{}/node_modules/pkg", local_root.display())]);
    assert_eq!(hinted.code, Some(0));
    assert_eq!(hinted.stdout.trim(), "[]", "JSON 输出不得混入提示");
    assert!(hinted.stderr.contains("node_modules"), "stderr: {}", hinted.stderr);
    step("E4 命令行零命中时在标准错误提示命中的排除规则");

    // D1：新增排除规则 -> 原地裁剪，不重扫
    set_index(&core, &[&local_root, &mount], &["node_modules", "skipme"]);
    wait_until("排除目录内文件消失", Duration::from_secs(20), || !cli_finds(&home, "e2e_rule_target", &skipped));
    assert_eq!(volume_status(&core, &mount).unwrap().state, FfiVolumeState::Online);
    step("D1 新增排除规则后原地裁剪，外置盘保持在线");

    // D3：放宽后立即回退 -> 回到在线且无待确认原因
    set_index(&core, &[&local_root, &mount], &["node_modules"]);
    set_index(&core, &[&local_root, &mount], &["node_modules", "skipme"]);
    wait_until("ABA 回退后保持在线", Duration::from_secs(20), || {
        volume_status(&core, &mount).is_some_and(|s| s.state == FfiVolumeState::Online && s.confirm_reason.is_none())
    });
    step("D3 放宽后立即回退，外置盘回到在线且无待确认");

    // D2：放宽排除规则 -> 待确认（实时流继续），确认后补回
    set_index(&core, &[&local_root, &mount], &["node_modules"]);
    wait_state(&core, &mount, FfiVolumeState::NeedsConfirmation, Duration::from_secs(20));
    assert!(core.confirm_volume_scan(mount.to_string_lossy().into_owned()).unwrap());
    wait_state(&core, &mount, FfiVolumeState::Online, Duration::from_secs(60));
    wait_until("放宽后补回文件", Duration::from_secs(10), || cli_finds(&home, "e2e_rule_target", &skipped));
    step("D2 放宽排除规则进入待确认，确认重扫后补回文件");

    // B3：正常推出（系统先后发出即将卸载与已卸载通知）-> 离线，离线缓存仍可检索并带离线标记
    core.notify_volume_will_unmount(mount.to_string_lossy().into_owned());
    disk.detach(false);
    core.notify_volume_did_unmount(mount.to_string_lossy().into_owned());
    wait_state(&core, &mount, FfiVolumeState::Offline, Duration::from_secs(20));
    let alfred = cli(&home, &["--alfred", "--", "e2e_alpha"]);
    assert!(alfred.stdout.contains("[Offline]"), "alfred: {}", alfred.stdout);
    let online_only = cli(&home, &["--online-only", "--", "e2e_alpha"]);
    assert!(!online_only.stdout.contains("e2e_alpha"), "online-only: {}", online_only.stdout);
    step("B3 推出后离线，离线缓存可检索且带离线标记，--online-only 排除离线结果");

    // B4：重新插上 -> 在线，实时事件流恢复
    disk.attach();
    core.notify_volume_mounted(mount.to_string_lossy().into_owned());
    wait_state(&core, &mount, FfiVolumeState::Online, Duration::from_secs(60));
    let after_replug = mount.join("docs/e2e_after_replug.txt");
    write(&after_replug, "x");
    wait_until("重挂后实时更新恢复", Duration::from_secs(15), || cli_finds(&home, "e2e_after_replug", &after_replug));
    step("B4 重新插上后恢复在线，实时事件流恢复");

    // B7：不经推出直接强制卸载（无系统通知）-> 卷监控轮询判定离线；插回后经监控轮询恢复在线
    disk.detach(true);
    wait_state(&core, &mount, FfiVolumeState::Offline, Duration::from_secs(20));
    disk.attach();
    wait_state(&core, &mount, FfiVolumeState::Online, Duration::from_secs(60));
    step("B7 无通知强制卸载由卷监控判定离线，插回后自动恢复在线");

    // B5 / B6：扫描进行中强制卸载 -> 中断为离线不卡死；插回后最终在线
    assert!(core.rescan_volume(mount.to_string_lossy().into_owned()).unwrap());
    wait_state(&core, &mount, FfiVolumeState::Syncing, Duration::from_secs(5));
    disk.detach(true);
    core.notify_volume_did_unmount(mount.to_string_lossy().into_owned());
    wait_until("扫描中卸载后离线", Duration::from_secs(30), || {
        volume_status(&core, &mount).is_some_and(|s| s.state == FfiVolumeState::Offline)
    });
    disk.attach();
    core.notify_volume_mounted(mount.to_string_lossy().into_owned());
    wait_until("扫描中卸载后插回最终可用", Duration::from_secs(90), || {
        match volume_status(&core, &mount).map(|s| s.state) {
            Some(FfiVolumeState::Online) => true,
            Some(FfiVolumeState::NeedsConfirmation) => {
                let _ = core.confirm_volume_scan(mount.to_string_lossy().into_owned());
                false
            }
            _ => false,
        }
    });
    assert!(core_finds(&core, "e2e_bulk_19999", &bulk.join("e2e_bulk_19999.txt")));
    step("B5/B6 扫描中强制卸载中断为离线，插回后完成同步并在线");

    // B8：在线状态下重启 -> 热启动直接在线，不重新扫描
    core.persist_index();
    let cache_file = home.join(".config/lokii/volumes");
    let cache_mtimes = |dir: &Path| -> Vec<(PathBuf, std::time::SystemTime)> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "cache"))
            .map(|e| (e.path(), e.metadata().unwrap().modified().unwrap()))
            .collect()
    };
    let before = cache_mtimes(&cache_file);
    assert!(!before.is_empty(), "卷分片缓存应已落盘");
    drop(core);
    std::thread::sleep(Duration::from_millis(500));
    let core = start_core(&handler, false);
    let mut saw_syncing = false;
    wait_until("热启动在线", Duration::from_secs(30), || {
        let state = volume_status(&core, &mount).map(|s| s.state);
        saw_syncing |= state == Some(FfiVolumeState::Syncing);
        state == Some(FfiVolumeState::Online)
    });
    assert!(!saw_syncing, "热启动不应重新扫描");
    assert!(core_finds(&core, "e2e_alpha", &alpha));
    assert_eq!(cache_mtimes(&cache_file), before, "热启动不应改写卷分片缓存");
    step("B8 在线重启后热启动直接在线，未重新扫描");

    // B9：离线状态下重启 -> 启动即离线，插盘后恢复在线
    core.persist_index();
    disk.detach(true);
    drop(core);
    std::thread::sleep(Duration::from_millis(500));
    let core = start_core(&handler, false);
    wait_state(&core, &mount, FfiVolumeState::Offline, Duration::from_secs(20));
    assert!(core_finds(&core, "e2e_alpha", &alpha), "离线缓存在重启后仍可检索");
    disk.attach();
    core.notify_volume_mounted(mount.to_string_lossy().into_owned());
    wait_state(&core, &mount, FfiVolumeState::Online, Duration::from_secs(60));
    step("B9 离线重启后启动即离线且缓存可检索，插盘后恢复在线");

    // 无事件日志的本地卷：判定为「不自动更新」；按卷开启定时重扫后改动随重扫进入索引
    let quiet_name = format!("LokiiE2EQuiet{}", std::process::id());
    let mut quiet_disk = DiskImage::create_with(tmp.path(), &quiet_name, true);
    let quiet = quiet_disk.mount().to_path_buf();
    write(&quiet.join("e2e_quiet_alpha.txt"), "x");
    set_index(&core, &[&local_root, &mount, &quiet], &["node_modules", "skipme"]);
    wait_state(&core, &quiet, FfiVolumeState::Online, Duration::from_secs(60));
    wait_until("无事件日志卷判定为不自动更新", Duration::from_secs(20), || {
        update_mode(&core, &quiet)
            == FfiVolumeUpdateMode::Manual { reason: FfiManualUpdateReason::NoEventJournal, explicit: false }
    });
    assert_eq!(update_mode(&core, &mount), FfiVolumeUpdateMode::Live, "有事件日志的卷仍为实时");
    let quiet_new = quiet.join("e2e_quiet_new.txt");
    write(&quiet_new, "x");
    std::thread::sleep(Duration::from_secs(8));
    assert!(!core_finds(&core, "e2e_quiet_new", &quiet_new), "无事件日志卷的改动不会实时进入索引");
    assert!(core.set_volume_rescan(quiet.to_string_lossy().into_owned(), FfiVolumeRescanSetting::Every { minutes: 1 }));
    assert_eq!(update_mode(&core, &quiet), FfiVolumeUpdateMode::Periodic { minutes: 1, explicit: true });
    wait_until("按卷定时重扫补入改动", Duration::from_secs(100), || core_finds(&core, "e2e_quiet_new", &quiet_new));
    // 扫描结果先换入内存分片（此时已可检索），分片缓存落盘后才标记在线；机器繁忙时两者之间仍是扫描中，只要求不被打回待确认
    assert_ne!(volume_status(&core, &quiet).unwrap().state, FfiVolumeState::NeedsConfirmation, "配置变更不应把无日志卷打回待确认");
    step("无事件日志的本地卷判定为不自动更新，按卷开启定时重扫后改动随重扫进入索引");

    // 无事件日志的卷重新挂载：没有日志可言，不能误报「日志已重置」进入待确认，否则定时重扫会被挡住
    core.notify_volume_will_unmount(quiet.to_string_lossy().into_owned());
    quiet_disk.detach(false);
    core.notify_volume_did_unmount(quiet.to_string_lossy().into_owned());
    wait_state(&core, &quiet, FfiVolumeState::Offline, Duration::from_secs(20));
    quiet_disk.attach();
    core.notify_volume_mounted(quiet.to_string_lossy().into_owned());
    wait_state(&core, &quiet, FfiVolumeState::Online, Duration::from_secs(60));
    // 挂载后要在后台等待事件日志就绪（最长数秒）才能断定卷没有日志，期间按实时更新展示
    wait_until("重新挂载后判定为定时重扫", Duration::from_secs(30), || {
        update_mode(&core, &quiet) == FfiVolumeUpdateMode::Periodic { minutes: 1, explicit: true }
    });
    assert_eq!(volume_status(&core, &quiet).unwrap().state, FfiVolumeState::Online, "重新挂载后保持在线而非待确认");
    step("无事件日志的卷重新挂载后保持在线，按卷定时重扫继续生效");
    drop(quiet_disk);

    // D4：移除外置盘路径 -> 槽位消失，检索不到该盘文件
    set_index(&core, &[&local_root], &["node_modules", "skipme"]);
    wait_until("移除外置盘路径", Duration::from_secs(20), || {
        volume_status(&core, &mount).is_none() && !core_finds(&core, "e2e_alpha", &alpha)
    });
    step("D4 移除外置盘路径后槽位与结果一并消失");
}

/// 本地 WebDAV 服务 + `mount_webdav` 挂载：系统将其识别为网络卷（fstype `webdav`），
/// 无需密码与管理员权限。直接写入共享目录即模拟「其他机器在服务器上的改动」——
/// 本机挂载上的事件流收不到这类改动，与真实网络卷一致。
struct WebDavVolume {
    server: std::process::Child,
    url: String,
    mount_point: PathBuf,
    mounted: bool,
}

impl WebDavVolume {
    fn start(share: &Path, mount_point: &Path) -> Option<Self> {
        let wsgidav = std::env::var_os("LOKII_E2E_WSGIDAV").map(PathBuf::from)?;
        let port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let server = Command::new(wsgidav)
            .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--auth", "anonymous", "--root"])
            .arg(share)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start wsgidav");
        let url = format!("http://127.0.0.1:{port}/");
        wait_until("WebDAV 服务就绪", Duration::from_secs(15), || {
            std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        std::fs::create_dir_all(mount_point).unwrap();
        let mut volume = Self {
            server,
            url,
            mount_point: mount_point.to_path_buf(),
            mounted: false,
        };
        volume.mount();
        Some(volume)
    }

    fn mount(&mut self) {
        run("mount_webdav", &["-S", &self.url], Some(&self.mount_point));
        self.mounted = true;
    }

    fn unmount(&mut self) {
        if self.mounted {
            run("umount", &["-f"], Some(&self.mount_point));
            self.mounted = false;
        }
    }
}

impl Drop for WebDavVolume {
    fn drop(&mut self) {
        if self.mounted {
            let _ = Command::new("umount").arg("-f").arg(&self.mount_point).status();
        }
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn update_mode(core: &LokiiCore, mount: &Path) -> FfiVolumeUpdateMode {
    volume_status(core, mount).expect("volume status").update_mode
}

fn set_network_rescan(core: &LokiiCore, enabled: bool, minutes: u64) {
    let mut cfg = core.get_config();
    cfg.index.network_rescan_enabled = enabled;
    cfg.index.network_rescan_minutes = minutes;
    assert!(core.update_config(cfg), "update_config failed");
}

#[test]
#[ignore = "starts a local WebDAV server and mounts it via mount_webdav; set LOKII_E2E_WSGIDAV and run explicitly"]
fn volume_e2e_network_share_lifecycle_through_core_and_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let local_root = home.join("docs");
    write(&local_root.join("e2e_local_note.txt"), "x");
    let share = tmp.path().join("share");
    write(&share.join("e2e_net_alpha.txt"), "alpha");
    // 挂载点放在 HOME 之外，避免主索引默认根把网络卷当作本地目录扫描；
    // 临时目录位于 /var 符号链接之下，挂载表记录的是解析后的 /private/var 路径，需用规范路径配置
    let mount = tmp.path().canonicalize().unwrap().join("netmount");
    // SAFETY: 仅在 --test-threads=1 下显式运行
    unsafe { std::env::set_var("HOME", &home) };

    let Some(mut net) = WebDavVolume::start(&share, &mount) else {
        eprintln!("[e2e] 跳过：未设置 LOKII_E2E_WSGIDAV（指向 wsgidav 可执行文件）");
        return;
    };
    step("准备：本地 WebDAV 服务已挂载为网络卷");

    let handler: Arc<dyn EventHandler> = Arc::new(NoopHandler);
    let core = start_core(&handler, true);
    set_network_rescan(&core, false, 1440);
    set_index(&core, &[&local_root], &[]);
    wait_until("本地索引就绪", Duration::from_secs(20), || {
        core_finds(&core, "e2e_local_note", &local_root.join("e2e_local_note.txt"))
    });

    // C1：新增网络卷路径 -> 扫描 -> 在线，命令行可检索
    set_index(&core, &[&local_root, &mount], &[]);
    wait_state(&core, &mount, FfiVolumeState::Online, Duration::from_secs(60));
    let status = volume_status(&core, &mount).unwrap();
    assert_eq!(status.kind, "network", "WebDAV 挂载应识别为网络卷: {status:?}");
    let alpha = mount.join("e2e_net_alpha.txt");
    wait_until("命令行检索到网络卷文件", Duration::from_secs(10), || cli_finds(&home, "e2e_net_alpha", &alpha));
    step("C1 新增网络卷路径后扫描并在线，命令行可检索");

    // 默认（全局定时重扫关闭）：判定为不自动更新，服务器端改动不会进入索引
    assert_eq!(
        update_mode(&core, &mount),
        FfiVolumeUpdateMode::Manual { reason: FfiManualUpdateReason::NetworkShare, explicit: false }
    );
    write(&share.join("e2e_net_remote.txt"), "remote");
    let remote = mount.join("e2e_net_remote.txt");
    std::thread::sleep(Duration::from_secs(8));
    assert!(!cli_finds(&home, "e2e_net_remote", &remote), "未开启定时重扫时不应自动出现");
    step("默认不自动更新：状态如实标注，服务器端新增文件不会进入索引");

    // 全局默认开启：未单独设置的卷跟随默认
    set_network_rescan(&core, true, 720);
    assert_eq!(update_mode(&core, &mount), FfiVolumeUpdateMode::Periodic { minutes: 720, explicit: false });
    set_network_rescan(&core, false, 1440);
    step("未单独设置的卷跟随全局默认的重扫间隔");

    // C4：按卷设置 1 分钟间隔 -> 到期自动重扫补入；冷却期内不重复扫描
    let mount_str = mount.to_string_lossy().into_owned();
    assert!(core.set_volume_rescan(mount_str.clone(), FfiVolumeRescanSetting::Every { minutes: 1 }));
    assert_eq!(update_mode(&core, &mount), FfiVolumeUpdateMode::Periodic { minutes: 1, explicit: true });
    wait_until("按卷定时重扫补入服务器端新增文件", Duration::from_secs(100), || {
        cli_finds(&home, "e2e_net_remote", &remote)
    });
    let synced_at = volume_status(&core, &mount).unwrap().last_sync_at;
    std::thread::sleep(Duration::from_secs(20));
    assert_eq!(volume_status(&core, &mount).unwrap().last_sync_at, synced_at, "冷却期内不应再次重扫");
    step("C4 按卷设置间隔后到期自动补入，冷却期内不重复扫描");

    // 按卷关闭：即使全局默认开启，该卷也不再定时重扫
    set_network_rescan(&core, true, 1);
    assert!(core.set_volume_rescan(mount_str.clone(), FfiVolumeRescanSetting::Off));
    assert_eq!(
        update_mode(&core, &mount),
        FfiVolumeUpdateMode::Manual { reason: FfiManualUpdateReason::NetworkShare, explicit: true }
    );
    let silenced_at = volume_status(&core, &mount).unwrap().last_sync_at;
    std::thread::sleep(Duration::from_secs(75));
    assert_eq!(volume_status(&core, &mount).unwrap().last_sync_at, silenced_at, "按卷关闭后不应重扫");
    assert!(core.set_volume_rescan(mount_str.clone(), FfiVolumeRescanSetting::Inherit));
    set_network_rescan(&core, false, 1440);
    step("按卷关闭后即使全局开启也不重扫；恢复跟随默认后移除覆盖");

    // C2：断开（卸载）-> 卷监控判定离线，离线缓存可检索并带离线标记
    net.unmount();
    wait_state(&core, &mount, FfiVolumeState::Offline, Duration::from_secs(30));
    let alfred = cli(&home, &["--alfred", "--", "e2e_net_alpha"]);
    assert!(alfred.stdout.contains("[Offline]"), "alfred: {}", alfred.stdout);
    let online_only = cli(&home, &["--online-only", "--", "e2e_net_alpha"]);
    assert!(!online_only.stdout.contains("e2e_net_alpha"), "online-only: {}", online_only.stdout);
    step("C2 断开后离线，离线缓存可检索且带离线标记");

    // C3：重新挂载 -> 卷监控自动恢复在线
    net.mount();
    wait_state(&core, &mount, FfiVolumeState::Online, Duration::from_secs(60));
    assert!(cli_finds(&home, "e2e_net_alpha", &alpha));
    step("C3 重新挂载后自动恢复在线");

    set_index(&core, &[&local_root], &[]);
    wait_until("移除网络卷路径", Duration::from_secs(20), || volume_status(&core, &mount).is_none());
    step("移除网络卷路径后槽位消失");
}
