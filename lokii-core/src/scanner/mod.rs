#[cfg(target_os = "macos")]
mod macos_bulk;
mod primary;
mod volume;
#[cfg(test)]
mod tests;

pub use volume::{scan_volume_compact_atomic, scan_volume_compact_atomic_parallel};
pub(crate) use volume::{
    list_dir_shallow, scan_subtree_serial, ShallowDirEntry, ShallowDirResult,
};
use primary::{
    scan_borrowed_with_sink, ActiveDirGuard, PrimaryDirBatch, PrimaryScannedItem, PrimaryWorkQueue,
};
use volume::enumerate_dir_fallback;

use crate::indexer::FileEntry;
use crate::path_utils::{path_starts_with_ci, paths_equal_ci};
use crate::permissions::{active_protected_paths, is_protected_or_descendant};

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PathResolution {
    Resolved(PathBuf),
    Protected,
    Inaccessible,
    Missing,
    SymlinkLoop,
}

impl PathResolution {
    fn from_access_error(error: std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::PermissionDenied => Self::Inaccessible,
            _ => Self::Missing,
        }
    }
}

pub(crate) fn resolve_path_for_access(path: &Path, protected: &[PathBuf]) -> PathResolution {
    resolve_path_for_access_with(path, protected, |_, _, _, _| {})
}

// 只回传输入路径的组件，避免把链接目标内部的组件当成索引路径的一部分。
pub(crate) fn resolve_path_for_access_with(
    path: &Path,
    protected: &[PathBuf],
    mut on_component: impl FnMut(Component<'_>, &Path, &std::fs::Metadata, bool),
) -> PathResolution {
    const MAX_SYMLINKS: usize = 40;
    let absolute;
    let path = if path.is_absolute() {
        path
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return PathResolution::Missing;
        };
        absolute = cwd.join(path);
        &absolute
    };
    let mut components = path.components().peekable();
    let mut target_components = VecDeque::new();
    let mut resolved = PathBuf::new();
    let mut symlinks = 0;
    while let Some(component) = components.next() {
        let mut part = component.as_os_str().to_owned();
        let mut followed_link = false;
        loop {
            match Path::new(&part).components().next() {
                Some(Component::ParentDir) => {
                    resolved.pop();
                }
                Some(Component::CurDir) | None => {}
                _ => resolved.push(part),
            }
            if is_protected_or_descendant(&resolved, protected) {
                return PathResolution::Protected;
            }
            let metadata = match std::fs::symlink_metadata(&resolved) {
                Ok(metadata) => metadata,
                Err(error) => return PathResolution::from_access_error(error),
            };
            if metadata.file_type().is_symlink() {
                if symlinks == MAX_SYMLINKS {
                    return PathResolution::SymlinkLoop;
                }
                symlinks += 1;
                followed_link = true;
                let target = match std::fs::read_link(&resolved) {
                    Ok(target) => target,
                    Err(error) => return PathResolution::from_access_error(error),
                };
                if target.is_absolute() {
                    resolved.clear();
                } else {
                    resolved.pop();
                }
                for part in target.components().rev() {
                    target_components.push_front(part.as_os_str().to_owned());
                }
            } else if (!target_components.is_empty() || components.peek().is_some())
                && !metadata.is_dir()
            {
                return PathResolution::Missing;
            }
            let Some(next) = target_components.pop_front() else {
                on_component(component, &resolved, &metadata, followed_link);
                break;
            };
            part = next;
        }
    }
    PathResolution::Resolved(resolved)
}

#[cfg(test)]
fn dummy_filter() -> std::sync::Arc<crate::filter::CompiledFilter> {
    let mut cfg = crate::config::AppConfig::default();
    cfg.index.index_paths = vec![];
    std::sync::Arc::new(crate::filter::CompiledFilter::from_config(&cfg))
}

/// 在 macOS 上禁止当前扫描线程触发云端占位文件的隐式物化下载（内核级兜底）。
#[inline]
pub(super) fn disable_dataless_materialization_on_thread() {
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn setiopolicy_np(
                iotype: libc::c_int,
                scope: libc::c_int,
                policy: libc::c_int,
            ) -> libc::c_int;
        }
        // IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES(3), IOPOL_SCOPE_THREAD(1), OFF(1)
        let _ = setiopolicy_np(3, 1, 1);
    }
}

/// macOS `<sys/stat.h>` `SF_DATALESS`：云端未物化占位条目，避免 `open()` 触发云端下载或阻塞。
#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;

/// 通过 `stat(2)` 检测目录自身是否带有 `SF_DATALESS` 标记（用于显式索引根与实时回扫根入口）。
#[cfg(target_os = "macos")]
pub(super) fn is_dataless_path_stat(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::stat(c_path.as_ptr(), &mut st) };
    ret == 0 && (st.st_flags & SF_DATALESS) != 0
}

#[cfg(not(target_os = "macos"))]
pub(super) fn is_dataless_path_stat(_path: &Path) -> bool {
    false
}

/// 通过 `lstat(2)` 检测条目自身是否带有 `SF_DATALESS` 标记（用于目录遍历降级路径）。
#[cfg(target_os = "macos")]
pub(super) fn is_dataless_path_lstat(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::lstat(c_path.as_ptr(), &mut st) };
    ret == 0 && (st.st_flags & SF_DATALESS) != 0
}

#[cfg(not(target_os = "macos"))]
pub(super) fn is_dataless_path_lstat(_path: &Path) -> bool {
    false
}

/// 并行扫描目录并在遍历期实时应用排除过滤器，避免进入已排除子树。
///
/// 在 macOS 上采用多线程目录队列 + `getattrlistbulk(2)` 批量拉取属性，将原本逐文件的 `lstat`
/// 合并为批量系统调用，并在 `scan_compact` 路径下通过借用缓冲与 `InternHints` 直写 `CompactIndex`。
pub fn scan_directories(
    paths: &[PathBuf],
    filter: Arc<crate::filter::CompiledFilter>,
    include_hidden: bool,
    progress: Arc<AtomicUsize>,
) -> Vec<FileEntry> {
    let access = crate::permissions::check_disk_access();
    let skip_paths = active_protected_paths(access.has_fda, &access.granted_protected_dirs());
    scan_directories_with_skip_paths(paths, filter, include_hidden, &skip_paths, progress)
}

pub(crate) fn scan_directories_with_skip_paths(
    paths: &[PathBuf],
    filter: Arc<crate::filter::CompiledFilter>,
    include_hidden: bool,
    skip_paths: &[PathBuf],
    progress: Arc<AtomicUsize>,
) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    scan_borrowed_with_sink(
        paths,
        filter,
        include_hidden,
        skip_paths,
        progress,
        |name, path, is_dir, size, modified, created_at, extension| {
            entries.push(FileEntry {
                name: name.to_owned(),
                path: path.to_owned(),
                is_dir,
                size,
                modified,
                created_at,
                extension: extension.to_owned(),
            });
            Ok(())
        },
    )
    .expect("infallible vector sink");
    entries
}

pub fn scan_compact(
    paths: &[PathBuf],
    filter: Arc<crate::filter::CompiledFilter>,
    include_hidden: bool,
    progress: Arc<AtomicUsize>,
) -> Result<crate::compact_index::CompactIndex, crate::compact_index::IndexError> {
    let access = crate::permissions::check_disk_access();
    let skip_paths = active_protected_paths(access.has_fda, &access.granted_protected_dirs());
    scan_compact_with_skip_paths(paths, filter, include_hidden, &skip_paths, progress)
}

pub(crate) fn scan_compact_with_skip_paths(
    paths: &[PathBuf],
    filter: Arc<crate::filter::CompiledFilter>,
    include_hidden: bool,
    skip_paths: &[PathBuf],
    progress: Arc<AtomicUsize>,
) -> Result<crate::compact_index::CompactIndex, crate::compact_index::IndexError> {
    let mut index = crate::compact_index::CompactIndex::new();
    let mut hints = crate::compact_index::InternHints::default();
    scan_borrowed_with_sink(
        paths,
        filter,
        include_hidden,
        skip_paths,
        progress,
        |name, path, is_dir, size, modified, created_at, extension| {
            index.push_borrowed_with_hints(
                name,
                path,
                is_dir,
                size,
                modified,
                created_at,
                extension,
                &mut hints,
            )
        },
    )?;
    Ok(index)
}

/// 剔除被更上层索引根完全覆盖、且沿途无排除或隐藏剪枝阻断的冗余子扫描根。
pub(crate) fn deduplicate_scan_roots(
    paths: &[PathBuf],
    filter: &crate::filter::CompiledFilter,
    include_hidden: bool,
) -> Vec<PathBuf> {
    let mut unique_paths: Vec<&Path> = Vec::new();
    for p in paths {
        if !unique_paths.iter().any(|existing| paths_equal_ci(existing, p)) {
            unique_paths.push(p.as_path());
        }
    }

    let mut clean_roots: Vec<PathBuf> = Vec::new();
    for (i, candidate) in unique_paths.iter().enumerate() {
        // 存在更上层的根覆盖 candidate，且两者之间没有任何一处被排除或隐藏剪枝阻断时，
        // candidate 才能被视为已包含在该根的遍历中。
        let is_redundant = unique_paths.iter().enumerate().any(|(j, other)| {
            j != i
                && path_starts_with_ci(candidate, other)
                && candidate
                    .ancestors()
                    .take_while(|ancestor| !paths_equal_ci(ancestor, other))
                    .all(|ancestor| {
                        // 上层扫描器会在 HardDrop 或 IndexShallowContainer 节点剪枝阻断，无法继续深入子项
                        filter.evaluate_with_hidden(ancestor, true, include_hidden)
                            == crate::filter::ScopeDecision::IndexNormally
                    })
        });
        if !is_redundant {
            clean_roots.push(candidate.to_path_buf());
        }
    }
    clean_roots
}


/// 扫描卷时可能出现的异常中止错误。
#[derive(Debug, PartialEq, Eq)]
pub enum VolumeScanError {
    Cancelled,
    Disconnected(String),
    RootUnavailable(String),
    IndexLimit(String),
}

impl std::fmt::Display for VolumeScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "volume scan cancelled"),
            Self::Disconnected(msg) => write!(f, "volume disconnected: {msg}"),
            Self::RootUnavailable(msg) => write!(f, "volume root unavailable: {msg}"),
            Self::IndexLimit(msg) => write!(f, "volume index limit reached: {msg}"),
        }
    }
}

impl std::error::Error for VolumeScanError {}

/// 判断底层 I/O 错误是否代表无需挂载表核对即可确定的卷级传输断开或硬件离线。
#[inline]
pub(crate) fn is_deterministic_disconnect_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    if matches!(
        err.raw_os_error(),
        Some(
            libc::ENOTCONN
                | libc::ETIMEDOUT
                | libc::ESTALE
                | libc::EIO
                | libc::EHOSTDOWN
                | libc::ENETDOWN
                | libc::ENXIO
        )
    ) {
        return true;
    }
    matches!(
        err.kind(),
        std::io::ErrorKind::NotConnected | std::io::ErrorKind::TimedOut
    )
}

/// 判断底层 I/O 错误是否代表卷级连接断开或硬件离线。
///
/// 错误分级原则：
/// - `ENOTCONN`、`ETIMEDOUT`、`ESTALE`、`EIO`、`EHOSTDOWN`、`ENETDOWN`、`ENXIO` 恒为断开错误；
/// - `ENOENT` 在目标卷仍挂载时为正常瞬态缺失，若核对 `is_mounted() == false` 则代表整个挂载点已脱落；
/// - `EACCES`、`EPERM`、`ELOOP` 为单文件或局部子目录权限/循环问题，不应中断全卷扫描。
pub fn is_disconnect_error(err: &std::io::Error, is_mounted: &dyn Fn() -> bool) -> bool {
    if is_deterministic_disconnect_error(err) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        match code {
            libc::ENOENT => return !is_mounted(),
            libc::EACCES | libc::EPERM | libc::ELOOP => return false,
            _ => {}
        }
    }
    match err.kind() {
        std::io::ErrorKind::NotFound => !is_mounted(),
        _ => false,
    }
}

#[inline]
pub(super) fn write_extension_lowercase(name: &str, is_dir: bool, out: &mut String) {
    out.clear();
    if is_dir {
        return;
    }
    if let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) {
        if ext.is_ascii() {
            out.reserve(ext.len());
            for b in ext.bytes() {
                out.push(b.to_ascii_lowercase() as char);
            }
        } else {
            out.push_str(&ext.to_lowercase());
        }
    }
}

#[inline]
pub(super) fn system_time_to_unix_secs(res: std::io::Result<std::time::SystemTime>) -> u64 {
    res.ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

