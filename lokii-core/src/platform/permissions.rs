use std::fs::File;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(any(target_os = "macos", test))]
use std::sync::Mutex;
#[cfg(any(target_os = "macos", test))]
use std::time::{Duration, Instant};

/// 记录用户主动触发授权且内核已实际放行（如存在 `com.apple.macl` 授权标记但 `TCCAccessPreflight` 仍返回未决定）的目录位掩码。
/// 严禁在被动探测路径中置位；一旦系统预检明确返回已授权或已拒绝，立即清除对应位以系统裁决为准。
#[cfg(any(target_os = "macos", test))]
static SESSION_VERIFIED_FOLDERS: AtomicU8 = AtomicU8::new(0);

#[cfg(any(target_os = "macos", test))]
type RawFolderTriple = (FolderAccessStatus, FolderAccessStatus, FolderAccessStatus);

#[cfg(target_os = "macos")]
const PROBE_ENABLED_ENV: &str = "LOKII_SUPPORTS_TCC_PROBE";
#[cfg(target_os = "macos")]
const PROBE_CHILD_ENV: &str = "LOKII_TCC_PROBE_CHILD";
#[cfg(target_os = "macos")]
const PROBE_CACHE_TTL: Duration = Duration::from_millis(300);
#[cfg(target_os = "macos")]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// 缓存短生命子进程预检结果，避免同一刷新批次内多次派生子进程；显式刷新与授权后立即失效。
#[cfg(any(target_os = "macos", test))]
static SUBPROCESS_PROBE_CACHE: Mutex<Option<(Instant, RawFolderTriple)>> = Mutex::new(None);

/// 清空短期目录权限预检缓存，确保下一次检查立即获取最新系统授权状态。
pub(crate) fn invalidate_disk_access_cache() {
    #[cfg(any(target_os = "macos", test))]
    {
        if let Ok(mut guard) = SUBPROCESS_PROBE_CACHE.lock() {
            *guard = None;
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_preflight_probe_output(raw: &str) -> Option<RawFolderTriple> {
    let mut parts = raw.trim().split(',');
    let parse_one = |s: &str| match s {
        "0" => Some(FolderAccessStatus::Granted),
        "1" => Some(FolderAccessStatus::Denied),
        "2" => Some(FolderAccessStatus::NotDetermined),
        _ => None,
    };
    let desktop = parse_one(parts.next()?)?;
    let documents = parse_one(parts.next()?)?;
    let downloads = parse_one(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((desktop, documents, downloads))
}

/// 支持在未授予完全磁盘访问权限时按目录独立授权的 macOS 用户目录。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtectedFolderKind {
    Desktop,
    Documents,
    Downloads,
}

impl ProtectedFolderKind {
    pub const ALL: [Self; 3] = [Self::Desktop, Self::Documents, Self::Downloads];

    pub fn path_for_home(&self, home: &Path) -> PathBuf {
        let name = match self {
            Self::Desktop => "Desktop",
            Self::Documents => "Documents",
            Self::Downloads => "Downloads",
        };
        home.join(name)
    }

    pub fn path(&self) -> Option<PathBuf> {
        dirs::home_dir().map(|home| self.path_for_home(&home))
    }

    #[cfg(any(target_os = "macos", test))]
    fn session_bit(self) -> u8 {
        match self {
            Self::Desktop => 1 << 0,
            Self::Documents => 1 << 1,
            Self::Downloads => 1 << 2,
        }
    }

    #[cfg(target_os = "macos")]
    fn tcc_symbol_and_name(self) -> (&'static std::ffi::CStr, &'static str) {
        match self {
            Self::Desktop => (
                c"kTCCServiceSystemPolicyDesktopFolder",
                "kTCCServiceSystemPolicyDesktopFolder",
            ),
            Self::Documents => (
                c"kTCCServiceSystemPolicyDocumentsFolder",
                "kTCCServiceSystemPolicyDocumentsFolder",
            ),
            Self::Downloads => (
                c"kTCCServiceSystemPolicyDownloadsFolder",
                "kTCCServiceSystemPolicyDownloadsFolder",
            ),
        }
    }
}

/// 单个受保护目录的授权状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderAccessStatus {
    Granted,
    Denied,
    NotDetermined,
}

/// 单个受保护目录的展示条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderAccessEntry {
    pub kind: ProtectedFolderKind,
    pub path: String,
    pub status: FolderAccessStatus,
}

/// 当前进程的细粒度磁盘访问权限快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskAccessState {
    pub has_fda: bool,
    pub desktop: FolderAccessStatus,
    pub documents: FolderAccessStatus,
    pub downloads: FolderAccessStatus,
}

impl DiskAccessState {
    pub fn from_fda_only(has_fda: bool) -> Self {
        let status = if has_fda {
            FolderAccessStatus::Granted
        } else {
            FolderAccessStatus::NotDetermined
        };
        Self {
            has_fda,
            desktop: status,
            documents: status,
            downloads: status,
        }
    }

    pub fn folder_status(&self, kind: ProtectedFolderKind) -> FolderAccessStatus {
        match kind {
            ProtectedFolderKind::Desktop => self.desktop,
            ProtectedFolderKind::Documents => self.documents,
            ProtectedFolderKind::Downloads => self.downloads,
        }
    }

    /// 返回在无完全磁盘访问权限下已单独授权的规范化受保护目录路径。
    /// 已获 FDA 时返回空列表，避免与 `PrimaryScopeSnapshot` 指纹归一化语义分叉。
    pub fn granted_protected_dirs(&self) -> Vec<String> {
        if self.has_fda {
            return Vec::new();
        }
        let Some(home) = dirs::home_dir() else {
            return Vec::new();
        };
        self.granted_protected_dirs_with_home(&home)
    }

    pub fn granted_protected_dirs_with_home(&self, home: &Path) -> Vec<String> {
        if self.has_fda {
            return Vec::new();
        }
        let mut dirs = Vec::new();
        for kind in ProtectedFolderKind::ALL {
            if self.folder_status(kind) == FolderAccessStatus::Granted {
                dirs.push(crate::scope_diff::normalize_lexical_pathbuf(
                    &kind.path_for_home(home),
                ));
            }
        }
        dirs
    }

    pub fn entries(&self) -> Vec<FolderAccessEntry> {
        let Some(home) = dirs::home_dir() else {
            return Vec::new();
        };
        self.entries_with_home(&home)
    }

    pub fn entries_with_home(&self, home: &Path) -> Vec<FolderAccessEntry> {
        ProtectedFolderKind::ALL
            .iter()
            .copied()
            .map(|kind| FolderAccessEntry {
                kind,
                path: crate::scope_diff::normalize_lexical_pathbuf(&kind.path_for_home(home)),
                status: if self.has_fda {
                    FolderAccessStatus::Granted
                } else {
                    self.folder_status(kind)
                },
            })
            .collect()
    }

    pub fn all_user_folders_granted(&self) -> bool {
        self.has_fda
            || ProtectedFolderKind::ALL
                .iter()
                .all(|&kind| self.folder_status(kind) == FolderAccessStatus::Granted)
    }

    pub(crate) fn active_protected_paths(&self) -> Vec<PathBuf> {
        active_protected_paths(self.has_fda, &self.granted_protected_dirs())
    }

    #[allow(dead_code)]
    pub(crate) fn active_protected_paths_with_home(&self, home: Option<&Path>) -> Vec<PathBuf> {
        let granted = match home {
            Some(home) => self.granted_protected_dirs_with_home(home),
            None => Vec::new(),
        };
        active_protected_paths_with_home(self.has_fda, &granted, home)
    }
}

/// 没有完全磁盘访问权限时，macOS 会弹窗询问或需要保护的基准目录列表（不含 Data 卷别名）。
pub(crate) fn protected_base_paths_with_home(home: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = home else {
        return vec![];
    };
    let lib = home.join("Library");
    vec![
        // ~/Library 下的受保护目录
        lib.join("Application Support"),
        lib.join("Caches"),
        lib.join("Containers"),
        lib.join("Group Containers"),
        lib.join("HTTPStorages"),
        lib.join("Application Scripts"),
        lib.join("Metadata"),
        lib.join("Cookies"),
        lib.join("IdentityServices"),
        lib.join("Sharing"),
        lib.join("Mail"),
        lib.join("Messages"),
        lib.join("Safari"),
        lib.join("Calendars"),
        lib.join("Reminders"),
        lib.join("HomeKit"),
        lib.join("Photos"),
        lib.join("Music"),
        lib.join("Media"),
        lib.join("MediaLibrary"),
        lib.join("PersonalizationPortrait"),
        lib.join("Suggestions"),
        // 用户主目录下的受保护目录
        home.join("Desktop"),
        home.join("Downloads"),
        home.join("Documents"),
        home.join("Pictures"),
        home.join("Movies"),
        home.join("Music"),
        home.join("iTunes"),
        // 系统目录（有些可能触发弹窗，有些是为防止误扫）
        PathBuf::from("/System/Library/Assets"),
        PathBuf::from("/Library/Application Support/com.apple.TCC"),
    ]
}

/// 剔除已单独授权目录后的有效受保护基准目录（不含 Data 卷别名）。
pub(crate) fn active_protected_base_paths_with_home(
    has_fda: bool,
    granted_protected_dirs: &[String],
    home: Option<&Path>,
) -> Vec<PathBuf> {
    if has_fda {
        return Vec::new();
    }
    protected_base_paths_with_home(home)
        .into_iter()
        .filter(|base| {
            !granted_protected_dirs
                .iter()
                .any(|granted| crate::path_utils::paths_equal_ci(base, Path::new(granted)))
        })
        .collect()
}

/// 在剔除已授权目录后再展开 macOS Data 卷别名（`/System/Volumes/Data/...`），
/// 确保 `/Users/...` 与底层卷真实路径成对放行或拦截。
pub(crate) fn active_protected_paths_with_home(
    has_fda: bool,
    granted_protected_dirs: &[String],
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let base_paths = active_protected_base_paths_with_home(has_fda, granted_protected_dirs, home);
    if base_paths.is_empty() {
        return base_paths;
    }
    with_macos_data_volume_aliases(base_paths)
}

/// 计算当前主目录对应的有效受保护路径列表（含 Data 卷别名）。
pub(crate) fn active_protected_paths(
    has_fda: bool,
    granted_protected_dirs: &[String],
) -> Vec<PathBuf> {
    let home = dirs::home_dir();
    active_protected_paths_with_home(has_fda, granted_protected_dirs, home.as_deref())
}

pub(crate) fn macos_data_volume_alias(path: &Path) -> Option<PathBuf> {
    if path.starts_with("/Users") || path.starts_with("/Library") {
        return Some(Path::new("/System/Volumes/Data").join(path.strip_prefix("/").ok()?));
    }
    None
}

fn with_macos_data_volume_aliases(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(paths.len() * 2);
    for path in paths {
        if let Some(alias) = macos_data_volume_alias(&path) {
            out.push(alias);
        }
        out.push(path);
    }

    out.sort();
    out.dedup();
    out
}

pub(crate) fn is_protected_or_descendant(path: &Path, protected: &[PathBuf]) -> bool {
    protected.iter().any(|p| {
        crate::path_utils::paths_equal_ci(path, p) || crate::path_utils::path_starts_with_ci(path, p)
    })
}

pub(crate) fn all_protected_paths() -> &'static [PathBuf] {
    static ALL_PROTECTED: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    ALL_PROTECTED.get_or_init(|| active_protected_paths(false, &[]))
}

/// Check if the app has Full Disk Access on macOS.
/// Uses probe-file heuristic: tries to open the TCC database.
/// Returns true if FDA is granted, false if permission denied.
pub fn has_full_disk_access() -> bool {
    match File::open("/Library/Application Support/com.apple.TCC/TCC.db") {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::PermissionDenied,
    }
}

#[cfg(target_os = "macos")]
mod macos_tcc {
    use super::{FolderAccessStatus, ProtectedFolderKind};
    use fsevent_sys::core_foundation as cf;
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::sync::OnceLock;

    type TCCAccessPreflightFn = unsafe extern "C" fn(*const c_void, *const c_void) -> c_int;

    struct TccApi {
        preflight: TCCAccessPreflightFn,
        desktop_key: usize,
        documents_key: usize,
        downloads_key: usize,
    }

    // TCCAccessPreflight 与系统常量 CFStringRef 生命周期与进程一致，跨线程只读安全。
    unsafe impl Send for TccApi {}
    unsafe impl Sync for TccApi {}

    unsafe fn resolve_service_key(
        handle: *mut c_void,
        symbol: &std::ffi::CStr,
        fallback_name: &str,
    ) -> usize {
        let sym = libc::dlsym(handle, symbol.as_ptr());
        if !sym.is_null() {
            let cf_ref = *(sym as *const *const c_void);
            if !cf_ref.is_null() {
                return cf_ref as usize;
            }
        }
        let Ok(c_name) = CString::new(fallback_name) else {
            return 0;
        };
        let cf_str = cf::CFStringCreateWithCString(
            cf::kCFAllocatorDefault,
            c_name.as_ptr() as *const c_char,
            cf::kCFStringEncodingUTF8,
        );
        cf_str as usize
    }

    fn tcc_api() -> Option<&'static TccApi> {
        static API: OnceLock<Option<TccApi>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            let handle = libc::dlopen(
                c"/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                return None;
            }
            let sym = libc::dlsym(handle, c"TCCAccessPreflight".as_ptr());
            if sym.is_null() {
                return None;
            }
            let preflight: TCCAccessPreflightFn = std::mem::transmute(sym);
            let (d_sym, d_name) = ProtectedFolderKind::Desktop.tcc_symbol_and_name();
            let (doc_sym, doc_name) = ProtectedFolderKind::Documents.tcc_symbol_and_name();
            let (dl_sym, dl_name) = ProtectedFolderKind::Downloads.tcc_symbol_and_name();
            Some(TccApi {
                preflight,
                desktop_key: resolve_service_key(handle, d_sym, d_name),
                documents_key: resolve_service_key(handle, doc_sym, doc_name),
                downloads_key: resolve_service_key(handle, dl_sym, dl_name),
            })
        })
        .as_ref()
    }

    /// 无弹窗预检目录 TCC 状态；采用 fail-closed 映射，仅明确返回 0 视为已授权。
    pub fn preflight_folder(kind: ProtectedFolderKind) -> FolderAccessStatus {
        let Some(api) = tcc_api() else {
            return FolderAccessStatus::NotDetermined;
        };
        let key = match kind {
            ProtectedFolderKind::Desktop => api.desktop_key,
            ProtectedFolderKind::Documents => api.documents_key,
            ProtectedFolderKind::Downloads => api.downloads_key,
        };
        if key == 0 {
            return FolderAccessStatus::NotDetermined;
        }
        let code = unsafe { (api.preflight)(key as *const c_void, std::ptr::null()) };
        match code {
            0 => FolderAccessStatus::Granted,
            1 => FolderAccessStatus::Denied,
            _ => FolderAccessStatus::NotDetermined,
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn effective_folder_status_with_mask(
    mask: &AtomicU8,
    kind: ProtectedFolderKind,
    preflight: FolderAccessStatus,
) -> FolderAccessStatus {
    let bit = kind.session_bit();
    match preflight {
        FolderAccessStatus::Granted => {
            mask.fetch_and(!bit, Ordering::AcqRel);
            FolderAccessStatus::Granted
        }
        FolderAccessStatus::Denied => {
            mask.fetch_and(!bit, Ordering::AcqRel);
            FolderAccessStatus::Denied
        }
        FolderAccessStatus::NotDetermined => {
            if (mask.load(Ordering::Acquire) & bit) != 0 {
                FolderAccessStatus::Granted
            } else {
                FolderAccessStatus::NotDetermined
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn effective_folder_status(
    kind: ProtectedFolderKind,
    preflight: FolderAccessStatus,
) -> FolderAccessStatus {
    effective_folder_status_with_mask(&SESSION_VERIFIED_FOLDERS, kind, preflight)
}

#[cfg(any(target_os = "macos", test))]
fn probe_directory_readable(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let read_dir = std::fs::read_dir(path)?;
    let mut first_child_dir = None;
    for entry_res in read_dir.take(32) {
        // 显式向上传递 readdir() 返回的 EPERM，避免只检查 opendir() 而吞掉读取错误。
        let entry = entry_res?;
        if first_child_dir.is_none() && entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            first_child_dir = Some(entry.path());
        }
    }
    Ok(first_child_dir)
}

/// 绕开 `TCC.framework` 进程内缓存：派生同签名的短生命子进程执行 `--check-disk-access` 无弹窗预检，
/// 确保用户在系统设置中切换开关后，运行中的主进程能即时读到最新裁决结果。
#[cfg(target_os = "macos")]
fn probe_folders_via_subprocess() -> Option<RawFolderTriple> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    if std::env::var_os(PROBE_ENABLED_ENV).is_none_or(|v| v != "1")
        || std::env::var_os(PROBE_CHILD_ENV).is_some()
    {
        return None;
    }

    if let Ok(guard) = SUBPROCESS_PROBE_CACHE.lock() {
        if let Some((captured_at, triple)) = *guard {
            if captured_at.elapsed() < PROBE_CACHE_TTL {
                return Some(triple);
            }
        }
    }

    let exe = std::env::current_exe().ok()?;
    let mut child = Command::new(exe)
        .arg("--check-disk-access")
        .env(PROBE_CHILD_ENV, "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => return None,
        }
    };
    if !status.success() {
        return None;
    }

    let mut buf = [0u8; 64];
    let mut stdout = child.stdout.take()?;
    let n = stdout.read(&mut buf).ok()?;
    let text = std::str::from_utf8(&buf[..n]).ok()?;
    let triple = parse_preflight_probe_output(text)?;
    if let Ok(mut guard) = SUBPROCESS_PROBE_CACHE.lock() {
        *guard = Some((Instant::now(), triple));
    }
    Some(triple)
}

#[cfg(target_os = "macos")]
fn preflight_all_raw() -> RawFolderTriple {
    probe_folders_via_subprocess().unwrap_or_else(|| {
        (
            macos_tcc::preflight_folder(ProtectedFolderKind::Desktop),
            macos_tcc::preflight_folder(ProtectedFolderKind::Documents),
            macos_tcc::preflight_folder(ProtectedFolderKind::Downloads),
        )
    })
}

#[cfg(target_os = "macos")]
fn preflight_one_raw(kind: ProtectedFolderKind) -> FolderAccessStatus {
    let (desktop, documents, downloads) = preflight_all_raw();
    match kind {
        ProtectedFolderKind::Desktop => desktop,
        ProtectedFolderKind::Documents => documents,
        ProtectedFolderKind::Downloads => downloads,
    }
}

/// 读取当前细粒度磁盘访问状态。已获 FDA 时直接短路返回，避免无谓的 `tccd` XPC 往返。
pub fn check_disk_access() -> DiskAccessState {
    if has_full_disk_access() {
        return DiskAccessState::from_fda_only(true);
    }
    #[cfg(target_os = "macos")]
    {
        let (desktop, documents, downloads) = preflight_all_raw();
        DiskAccessState {
            has_fda: false,
            desktop: effective_folder_status(ProtectedFolderKind::Desktop, desktop),
            documents: effective_folder_status(ProtectedFolderKind::Documents, documents),
            downloads: effective_folder_status(ProtectedFolderKind::Downloads, downloads),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        DiskAccessState::from_fda_only(false)
    }
}

/// 主动为单个受保护目录触发系统原生授权提示；已授权或已拒绝时绝不触盘。
pub fn request_folder_access(kind: ProtectedFolderKind) -> FolderAccessStatus {
    if has_full_disk_access() {
        return FolderAccessStatus::Granted;
    }
    #[cfg(target_os = "macos")]
    {
        invalidate_disk_access_cache();
        let before = effective_folder_status(kind, preflight_one_raw(kind));
        if before != FolderAccessStatus::NotDetermined {
            return before;
        }
        let Some(path) = kind.path() else {
            return FolderAccessStatus::NotDetermined;
        };
        let top_probe = probe_directory_readable(&path);
        invalidate_disk_access_cache();
        let after = preflight_one_raw(kind);
        if after != FolderAccessStatus::NotDetermined {
            return effective_folder_status(kind, after);
        }
        if let Ok(Some(child_dir)) = &top_probe {
            // 若顶层目录因历史授权标记放行但未覆盖子目录，探测首个真实子目录可触发系统持久化授权框。
            let child_probe = probe_directory_readable(child_dir);
            invalidate_disk_access_cache();
            let after_child = preflight_one_raw(kind);
            if after_child != FolderAccessStatus::NotDetermined {
                return effective_folder_status(kind, after_child);
            }
            if let Err(e) = child_probe {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    SESSION_VERIFIED_FOLDERS.fetch_and(!kind.session_bit(), Ordering::AcqRel);
                    return FolderAccessStatus::Denied;
                }
            }
        }
        match top_probe {
            Ok(_) => {
                SESSION_VERIFIED_FOLDERS.fetch_or(kind.session_bit(), Ordering::AcqRel);
                FolderAccessStatus::Granted
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                SESSION_VERIFIED_FOLDERS.fetch_and(!kind.session_bit(), Ordering::AcqRel);
                FolderAccessStatus::Denied
            }
            Err(_) => FolderAccessStatus::NotDetermined,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = kind;
        FolderAccessStatus::NotDetermined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_has_full_disk_access_returns_bool() {
        // Just verify it doesn't panic and returns a bool
        let _result: bool = has_full_disk_access();
    }

    #[test]
    fn disk_access_state_normalizes_granted_dirs_and_fda_short_circuit() {
        let home = Path::new("/Users/tester");
        let fda = DiskAccessState {
            has_fda: true,
            desktop: FolderAccessStatus::NotDetermined,
            documents: FolderAccessStatus::Granted,
            downloads: FolderAccessStatus::Denied,
        };
        assert!(fda.granted_protected_dirs_with_home(home).is_empty());
        assert!(fda.all_user_folders_granted());
        assert!(fda
            .entries_with_home(home)
            .iter()
            .all(|e| e.status == FolderAccessStatus::Granted));

        let partial = DiskAccessState {
            has_fda: false,
            desktop: FolderAccessStatus::Denied,
            documents: FolderAccessStatus::Granted,
            downloads: FolderAccessStatus::Granted,
        };
        assert_eq!(
            partial.granted_protected_dirs_with_home(home),
            vec![
                "/Users/tester/Documents".to_string(),
                "/Users/tester/Downloads".to_string(),
            ]
        );
        assert!(!partial.all_user_folders_granted());

        let all_user = DiskAccessState {
            has_fda: false,
            desktop: FolderAccessStatus::Granted,
            documents: FolderAccessStatus::Granted,
            downloads: FolderAccessStatus::Granted,
        };
        assert!(all_user.all_user_folders_granted());
    }

    #[test]
    fn check_disk_access_returns_three_entries_without_panicking() {
        let state = check_disk_access();
        let entries = state.entries();
        if dirs::home_dir().is_some() {
            assert_eq!(entries.len(), 3);
            assert_eq!(entries[0].kind, ProtectedFolderKind::Desktop);
            assert_eq!(entries[1].kind, ProtectedFolderKind::Documents);
            assert_eq!(entries[2].kind, ProtectedFolderKind::Downloads);
        }
    }

    #[test]
    fn effective_folder_status_tracks_session_verification_and_clears_on_tcc_decision() {
        let mask = AtomicU8::new(0);
        let kind = ProtectedFolderKind::Downloads;

        assert_eq!(
            effective_folder_status_with_mask(&mask, kind, FolderAccessStatus::NotDetermined),
            FolderAccessStatus::NotDetermined
        );

        mask.fetch_or(kind.session_bit(), Ordering::AcqRel);
        assert_eq!(
            effective_folder_status_with_mask(&mask, kind, FolderAccessStatus::NotDetermined),
            FolderAccessStatus::Granted
        );
        assert_eq!(
            effective_folder_status_with_mask(
                &mask,
                ProtectedFolderKind::Desktop,
                FolderAccessStatus::NotDetermined
            ),
            FolderAccessStatus::NotDetermined
        );

        // 系统明确返回拒绝时必须覆盖会话标记并清零。
        assert_eq!(
            effective_folder_status_with_mask(&mask, kind, FolderAccessStatus::Denied),
            FolderAccessStatus::Denied
        );
        assert_eq!(mask.load(Ordering::Acquire) & kind.session_bit(), 0);
        assert_eq!(
            effective_folder_status_with_mask(&mask, kind, FolderAccessStatus::NotDetermined),
            FolderAccessStatus::NotDetermined
        );

        // 系统明确返回已授权时也应清除临时会话标记。
        mask.fetch_or(kind.session_bit(), Ordering::AcqRel);
        assert_eq!(
            effective_folder_status_with_mask(&mask, kind, FolderAccessStatus::Granted),
            FolderAccessStatus::Granted
        );
        assert_eq!(mask.load(Ordering::Acquire) & kind.session_bit(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn probe_directory_readable_returns_first_real_subdir_and_propagates_permission_denied() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("plain.txt"), b"x").unwrap();
        let symlink_target = tempfile::TempDir::new().unwrap();
        symlink(symlink_target.path(), root.join("link_dir")).unwrap();
        let real_sub = root.join("real_sub");
        std::fs::create_dir(&real_sub).unwrap();

        let probed = probe_directory_readable(root).unwrap();
        assert_eq!(probed.as_deref(), Some(real_sub.as_path()));

        // 以非 root 身份验证 0o000 目录会触发 PermissionDenied 传播。
        if unsafe { libc::geteuid() } != 0 {
            let blocked = root.join("blocked");
            std::fs::create_dir(&blocked).unwrap();
            std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let res = probe_directory_readable(&blocked);
            std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(
                res.unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
    }

    #[test]
    fn parse_preflight_probe_output_validates_strict_triple_format() {
        assert_eq!(
            parse_preflight_probe_output("0,1,2\n"),
            Some((
                FolderAccessStatus::Granted,
                FolderAccessStatus::Denied,
                FolderAccessStatus::NotDetermined
            ))
        );
        assert_eq!(
            parse_preflight_probe_output("  2,0,0  \r\n"),
            Some((
                FolderAccessStatus::NotDetermined,
                FolderAccessStatus::Granted,
                FolderAccessStatus::Granted
            ))
        );
        assert_eq!(parse_preflight_probe_output(""), None);
        assert_eq!(parse_preflight_probe_output("0,1"), None);
        assert_eq!(parse_preflight_probe_output("0,1,2,0"), None);
        assert_eq!(parse_preflight_probe_output("0,3,2"), None);
        assert_eq!(parse_preflight_probe_output("a,b,c"), None);
    }

    #[test]
    fn invalidate_disk_access_cache_clears_cached_entry() {
        {
            let mut guard = SUBPROCESS_PROBE_CACHE.lock().unwrap();
            *guard = Some((
                Instant::now(),
                (
                    FolderAccessStatus::Granted,
                    FolderAccessStatus::Granted,
                    FolderAccessStatus::Denied,
                ),
            ));
        }
        invalidate_disk_access_cache();
        assert!(SUBPROCESS_PROBE_CACHE.lock().unwrap().is_none());
    }
}
