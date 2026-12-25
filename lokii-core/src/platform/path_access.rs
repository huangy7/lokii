//! 路径可达性守卫：在打开、显示于访达等动作前判定目标是否位于离线或未挂载的卷上。
//!
//! 全程只做词法推导与本地符号链接解析，到达任何卷边界（已配置的卷槽位、内核挂载点、
//! `/Volumes/<entry>`）即停止，绝不对挂起的网络卷或休眠的外置硬盘调用 `stat`，
//! 避免一次点击把访达或主线程卡住。卷状态由调用方以快照传入，便于用假挂载列表测试。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use crate::path_utils::{normalize_lexical, path_starts_with_ci};
use crate::volume_manager::{VolumeState, VolumeStatusInfo};
use crate::volumes;

const MAX_LOCAL_SYMLINK_HOPS: usize = 40;
const MAX_VOLUME_GUARD_HOPS: usize = 8;

#[derive(Clone, Debug)]
enum LexComp {
    Root,
    Parent,
    Normal(OsString),
}

fn push_path_components_front(queue: &mut VecDeque<LexComp>, path: &Path) {
    let mut comps = Vec::new();
    for c in path.components() {
        match c {
            Component::RootDir => comps.push(LexComp::Root),
            Component::ParentDir => comps.push(LexComp::Parent),
            Component::Normal(s) => comps.push(LexComp::Normal(s.to_os_string())),
            Component::CurDir | Component::Prefix(_) => {}
        }
    }
    for c in comps.into_iter().rev() {
        queue.push_front(c);
    }
}

fn assemble_normalized(prefix: &Path, remaining: &VecDeque<LexComp>) -> PathBuf {
    let mut combined = prefix.to_path_buf();
    for comp in remaining {
        match comp {
            LexComp::Root => combined = PathBuf::from("/"),
            LexComp::Parent => {
                combined.push("..");
            }
            LexComp::Normal(s) => combined.push(s),
        }
    }
    normalize_lexical(&combined)
}

/// Extract `(<first_component>, <remaining_subpath>)` if `path` lies inside `/Volumes/<entry>`.
fn volumes_first_component(path: &Path) -> Option<(&std::ffi::OsStr, PathBuf)> {
    let mut comps = path.components();
    if !matches!(comps.next(), Some(Component::RootDir)) {
        return None;
    }
    let Some(Component::Normal(volumes_dir)) = comps.next() else {
        return None;
    };
    if !volumes_dir.to_string_lossy().eq_ignore_ascii_case("Volumes") {
        return None;
    }
    let Some(Component::Normal(first_entry)) = comps.next() else {
        return None;
    };
    let mut rest = PathBuf::new();
    for comp in comps {
        rest.push(comp.as_os_str());
    }
    Some((first_entry, rest))
}

fn find_matching_slot<'a>(
    candidate: &Path,
    statuses: &'a [VolumeStatusInfo],
) -> Option<&'a VolumeStatusInfo> {
    let mut best_match: Option<(usize, &VolumeStatusInfo)> = None;
    for status in statuses {
        for slot_path in [
            Some(status.configured_path.as_str()),
            status.active_path.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if path_starts_with_ci(candidate, Path::new(slot_path)) {
                let depth = slot_path.len();
                if best_match.is_none_or(|(best_len, _)| depth > best_len) {
                    best_match = Some((depth, status));
                }
            }
        }
    }
    best_match.map(|(_, status)| status)
}

fn matches_live_non_system_mount(
    candidate: &Path,
    live_mounts: &[volumes::MountedFsInfo],
) -> bool {
    live_mounts.iter().any(|m| {
        !volumes::is_system_mount_point(&m.mount_point)
            && path_starts_with_ci(candidate, Path::new(&m.mount_point))
    })
}

fn has_volume_or_slot_boundary(
    candidate: &Path,
    statuses: &[VolumeStatusInfo],
    live_mounts: &[volumes::MountedFsInfo],
) -> bool {
    find_matching_slot(candidate, statuses).is_some()
        || matches_live_non_system_mount(candidate, live_mounts)
        || volumes_first_component(candidate).is_some()
}

/// Inspect a top-level `/Volumes/<entry>` entry only when neither configured slots nor kernel
/// mounts match it, so macOS boot volume symlinks (e.g. `/Volumes/Macintosh HD -> /`) can be
/// resolved without ever calling `lstat`/`stat` on mounted or hung network mountpoints.
pub(crate) fn read_volumes_boot_symlink(
    top_entry: &Path,
    live_mounts: &[volumes::MountedFsInfo],
) -> Option<PathBuf> {
    if matches_live_non_system_mount(top_entry, live_mounts) {
        return None;
    }
    let meta = std::fs::symlink_metadata(top_entry).ok()?;
    if !meta.file_type().is_symlink() {
        return None;
    }
    std::fs::read_link(top_entry).ok()
}

pub(crate) enum VolumeGuard {
    Allow,
    Deny(String),
    FollowBootSymlink(PathBuf),
    LocalPath,
}

pub(crate) fn check_volume_guard_with(
    candidate: &Path,
    statuses: &[VolumeStatusInfo],
    live_mounts: &[volumes::MountedFsInfo],
    read_boot_symlink: &impl Fn(&Path) -> Option<PathBuf>,
) -> VolumeGuard {
    if let Some(status) = find_matching_slot(candidate, statuses) {
        if matches!(
            status.state,
            VolumeState::Online | VolumeState::Syncing | VolumeState::NeedsConfirmation
        ) {
            return VolumeGuard::Allow;
        }
        return VolumeGuard::Deny(format!("Volume '{}' is offline", status.display_name));
    }

    if matches_live_non_system_mount(candidate, live_mounts) {
        return VolumeGuard::Allow;
    }

    if let Some((first_entry, rest)) = volumes_first_component(candidate) {
        let top_entry = Path::new("/Volumes").join(first_entry);
        if let Some(target) = read_boot_symlink(&top_entry) {
            let base = if target.is_absolute() {
                target
            } else {
                Path::new("/Volumes").join(target)
            };
            let remapped = normalize_lexical(&base.join(rest));
            return VolumeGuard::FollowBootSymlink(remapped);
        }
        return VolumeGuard::Deny(format!(
            "Volume for path '{}' is not mounted",
            candidate.to_string_lossy()
        ));
    }

    VolumeGuard::LocalPath
}

/// Walk local path components safely to detect symlinks targeting offline or unmounted
/// volumes, stopping immediately before querying metadata on any volume boundary.
fn resolve_local_symlinks_safely(
    normalized: &Path,
    statuses: &[VolumeStatusInfo],
    live_mounts: &[volumes::MountedFsInfo],
) -> Result<PathBuf, String> {
    let mut queue = VecDeque::new();
    push_path_components_front(&mut queue, normalized);
    let mut resolved = PathBuf::new();
    let mut symlink_hops = 0usize;

    while let Some(comp) = queue.pop_front() {
        match comp {
            LexComp::Root => {
                resolved = PathBuf::from("/");
                continue;
            }
            LexComp::Parent => {
                if !matches!(
                    resolved.components().next_back(),
                    None | Some(Component::RootDir) | Some(Component::ParentDir)
                ) {
                    resolved.pop();
                } else if !resolved.has_root() {
                    resolved.push("..");
                }
                continue;
            }
            LexComp::Normal(seg) => {
                resolved.push(&seg);
            }
        }

        if has_volume_or_slot_boundary(&resolved, statuses, live_mounts) {
            return Ok(assemble_normalized(&resolved, &queue));
        }

        match std::fs::symlink_metadata(&resolved) {
            Ok(meta) if meta.file_type().is_symlink() => {
                symlink_hops += 1;
                if symlink_hops > MAX_LOCAL_SYMLINK_HOPS {
                    return Err(format!(
                        "Too many symbolic links while resolving '{}'",
                        normalized.to_string_lossy()
                    ));
                }
                if let Ok(target) = std::fs::read_link(&resolved) {
                    if target.is_absolute() {
                        resolved.clear();
                    } else {
                        resolved.pop();
                    }
                    push_path_components_front(&mut queue, &target);
                    let rewritten = assemble_normalized(&resolved, &queue);
                    if has_volume_or_slot_boundary(&rewritten, statuses, live_mounts) {
                        return Ok(rewritten);
                    }
                }
            }
            Ok(_) => {}
            Err(_) => {
                return Ok(assemble_normalized(&resolved, &queue));
            }
        }
    }

    Ok(normalize_lexical(&resolved))
}

pub(crate) fn ensure_path_accessible_with(
    path: &str,
    statuses: &[VolumeStatusInfo],
    live_mounts: &[volumes::MountedFsInfo],
    read_boot_symlink: &impl Fn(&Path) -> Option<PathBuf>,
) -> Result<(), String> {
    let mut current = normalize_lexical(Path::new(path));

    for _hop in 0..MAX_VOLUME_GUARD_HOPS {
        match check_volume_guard_with(&current, statuses, live_mounts, read_boot_symlink) {
            VolumeGuard::Allow => return Ok(()),
            VolumeGuard::Deny(message) => return Err(message),
            VolumeGuard::FollowBootSymlink(remapped) => {
                current = remapped;
            }
            VolumeGuard::LocalPath => {
                let resolved = resolve_local_symlinks_safely(&current, statuses, live_mounts)?;
                if resolved == current {
                    return Ok(());
                }
                current = resolved;
            }
        }
    }

    Err(format!("Too many symlink redirects while checking path '{path}'"))
}

/// 判断路径是否落在离线 / 缺失的卷槽位，或位于未挂载的 `/Volumes/<entry>` 下（启动卷符号链接除外）。
pub(crate) fn is_offline_volume_path(
    candidate: &Path,
    statuses: &[VolumeStatusInfo],
    live_mounts: &[volumes::MountedFsInfo],
) -> bool {
    if let Some(status) = find_matching_slot(candidate, statuses) {
        return matches!(status.state, VolumeState::Offline | VolumeState::Missing);
    }
    if let Some((first_entry, _)) = volumes_first_component(candidate) {
        if !matches_live_non_system_mount(candidate, live_mounts) {
            let top_entry = Path::new("/Volumes").join(first_entry);
            return read_volumes_boot_symlink(&top_entry, live_mounts).is_none();
        }
    }
    false
}
