use super::{is_disconnect_error, VolumeScanError};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const ATTR_CMN_NAME: u32 = 0x0000_0001;
const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
const ATTR_CMN_CRTIME: u32 = 0x0000_0200;
const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;

/// macOS `enum vtype`: `VNON = 0, VREG = 1, VDIR = 2`.
const VDIR: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct AttrSet {
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AttrReference {
    attr_dataoffset: i32,
    attr_length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawTimespec {
    tv_sec: i64,
    tv_nsec: i64,
}

extern "C" {
    fn getattrlistbulk(
        dirfd: libc::c_int,
        alist: *mut libc::attrlist,
        attribute_buffer: *mut libc::c_void,
        buffer_size: libc::size_t,
        options: u64,
    ) -> libc::c_int;
}

/// 持有目录文件描述符并在退出作用域时立即关闭，保证取消或断开后不遗留占用句柄（避免 EBUSY）。
struct OwnedDirFd(libc::c_int);

impl Drop for OwnedDirFd {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.0);
        }
    }
}

pub(super) enum BulkOutcome {
    Done,
    Unsupported,
}

pub(super) enum StrictBulkOutcome {
    Done,
    Unsupported,
    Incomplete,
}

/// 通过 macOS `getattrlistbulk(2)` 批量拉取目录下条目的名称与核心元数据，
/// 对 SMB/网络卷可将原本的 `readdir + N 次 lstat` 合并为少量批量系统调用，显著降低网络往返与 CPU 占用。
pub(super) fn enumerate_dir_bulk(
    dir: &Path,
    is_root: bool,
    abort_on_disconnect: bool,
    buf: &mut [u64],
    cancel: &AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    on_entry: impl FnMut(&std::ffi::OsStr, &str, bool, u64, u64, u64, bool) -> Result<(), VolumeScanError>,
) -> Result<BulkOutcome, VolumeScanError> {
    match enumerate_dir_bulk_inner(
        dir,
        is_root,
        abort_on_disconnect,
        false,
        buf,
        cancel,
        is_mounted,
        on_entry,
    )? {
        StrictBulkOutcome::Unsupported => Ok(BulkOutcome::Unsupported),
        StrictBulkOutcome::Done | StrictBulkOutcome::Incomplete => Ok(BulkOutcome::Done),
    }
}

/// 严格完整性版本的批量目录枚举：任何非瞬时消失条目（`ENOENT`）的批量/条目级读取错误
/// 都会返回 `Incomplete`，供网络卷浅层对账触发零删除保护。
pub(super) fn enumerate_dir_bulk_strict(
    dir: &Path,
    is_root: bool,
    abort_on_disconnect: bool,
    buf: &mut [u64],
    cancel: &AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    on_entry: impl FnMut(&std::ffi::OsStr, &str, bool, u64, u64, u64, bool) -> Result<(), VolumeScanError>,
) -> Result<StrictBulkOutcome, VolumeScanError> {
    enumerate_dir_bulk_inner(
        dir,
        is_root,
        abort_on_disconnect,
        true,
        buf,
        cancel,
        is_mounted,
        on_entry,
    )
}

#[allow(clippy::too_many_arguments)]
fn enumerate_dir_bulk_inner(
    dir: &Path,
    is_root: bool,
    abort_on_disconnect: bool,
    strict_complete: bool,
    buf: &mut [u64],
    cancel: &AtomicBool,
    is_mounted: &dyn Fn() -> bool,
    mut on_entry: impl FnMut(&std::ffi::OsStr, &str, bool, u64, u64, u64, bool) -> Result<(), VolumeScanError>,
) -> Result<StrictBulkOutcome, VolumeScanError> {
    let Ok(c_path) = CString::new(dir.as_os_str().as_bytes()) else {
        return Ok(StrictBulkOutcome::Unsupported);
    };
    // 非根目录启用 O_NOFOLLOW，防止父目录枚举与打开子目录之间发生符号链接替换（TOCTOU）
    let mut open_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    if !is_root {
        open_flags |= libc::O_NOFOLLOW;
    }
    let fd = unsafe { libc::open(c_path.as_ptr(), open_flags) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        if abort_on_disconnect && is_disconnect_error(&err, is_mounted) {
            return Err(VolumeScanError::Disconnected(err.to_string()));
        }
        if is_root {
            return Err(VolumeScanError::RootUnavailable(err.to_string()));
        }
        return Ok(if strict_complete {
            StrictBulkOutcome::Incomplete
        } else {
            StrictBulkOutcome::Done
        });
    }
    let _fd_guard = OwnedDirFd(fd);

    let mut attrlist: libc::attrlist = unsafe { std::mem::zeroed() };
    attrlist.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attrlist.commonattr = ATTR_CMN_RETURNED_ATTRS
        | ATTR_CMN_ERROR
        | ATTR_CMN_NAME
        | ATTR_CMN_OBJTYPE
        | ATTR_CMN_CRTIME
        | ATTR_CMN_MODTIME
        | ATTR_CMN_FLAGS;
    attrlist.fileattr = ATTR_FILE_DATALENGTH;

    let buf_bytes = std::mem::size_of_val(buf);
    let mut saw_any_batch = false;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(VolumeScanError::Cancelled);
        }

        let count = unsafe {
            getattrlistbulk(
                fd,
                &mut attrlist,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf_bytes,
                0,
            )
        };
        if count == 0 {
            return Ok(StrictBulkOutcome::Done);
        }
        if count < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(VolumeScanError::Cancelled);
                }
                continue;
            }
            if let Some(code) = err.raw_os_error() {
                if !saw_any_batch
                    && matches!(code, libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL)
                {
                    return Ok(StrictBulkOutcome::Unsupported);
                }
            }
            if abort_on_disconnect && is_disconnect_error(&err, is_mounted) {
                return Err(VolumeScanError::Disconnected(err.to_string()));
            }
            if is_root && !saw_any_batch {
                return Err(VolumeScanError::RootUnavailable(err.to_string()));
            }
            return Ok(if strict_complete {
                StrictBulkOutcome::Incomplete
            } else {
                StrictBulkOutcome::Done
            });
        }
        saw_any_batch = true;

        let raw = unsafe {
            std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf_bytes)
        };
        let mut pos = 0usize;
        for entry_idx in 0..(count as usize) {
            if (entry_idx & 0xff) == 0 && cancel.load(Ordering::Relaxed) {
                return Err(VolumeScanError::Cancelled);
            }
            if pos + 4 > raw.len() {
                if strict_complete {
                    return Ok(StrictBulkOutcome::Incomplete);
                }
                break;
            }
            let entry_len = unsafe {
                std::ptr::read_unaligned(raw.as_ptr().add(pos) as *const u32)
            } as usize;
            let entry_end = pos.saturating_add(entry_len);
            if entry_len < 4 + std::mem::size_of::<AttrSet>() || entry_end > raw.len() {
                if strict_complete {
                    return Ok(StrictBulkOutcome::Incomplete);
                }
                break;
            }

            let mut cursor = pos + 4;
            let returned = unsafe {
                std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const AttrSet)
            };
            cursor += std::mem::size_of::<AttrSet>();

            // 按 getattrlistbulk(2) 约定，ATTR_CMN_ERROR 紧跟在 ATTR_CMN_RETURNED_ATTRS 之后
            if (returned.commonattr & ATTR_CMN_ERROR) != 0 {
                if cursor + 4 > entry_end {
                    if strict_complete {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                    pos = entry_end;
                    continue;
                }
                let err_code = unsafe {
                    std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const u32)
                };
                cursor += 4;
                if err_code != 0 {
                    if abort_on_disconnect {
                        let io_err = std::io::Error::from_raw_os_error(err_code as i32);
                        if is_disconnect_error(&io_err, is_mounted) {
                            return Err(VolumeScanError::Disconnected(io_err.to_string()));
                        }
                    }
                    if strict_complete && err_code != libc::ENOENT as u32 {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                    pos = entry_end;
                    continue;
                }
            }

            let mut name_slice: Option<&[u8]> = None;
            if (returned.commonattr & ATTR_CMN_NAME) != 0 {
                if cursor + std::mem::size_of::<AttrReference>() > entry_end {
                    if strict_complete {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                    pos = entry_end;
                    continue;
                }
                let field_pos = cursor;
                let attr_ref = unsafe {
                    std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const AttrReference)
                };
                cursor += std::mem::size_of::<AttrReference>();
                if attr_ref.attr_dataoffset >= 0 && attr_ref.attr_length > 0 {
                    let start = field_pos.saturating_add(attr_ref.attr_dataoffset as usize);
                    let end = start.saturating_add(attr_ref.attr_length as usize);
                    if end <= entry_end {
                        let bytes = &raw[start..end];
                        let trimmed = match bytes.iter().position(|&b| b == 0) {
                            Some(nul) => &bytes[..nul],
                            None => bytes,
                        };
                        name_slice = Some(trimmed);
                    } else if strict_complete {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                } else if strict_complete {
                    return Ok(StrictBulkOutcome::Incomplete);
                }
            }

            let mut is_dir = false;
            if (returned.commonattr & ATTR_CMN_OBJTYPE) != 0 {
                if cursor + 4 > entry_end {
                    if strict_complete {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                    pos = entry_end;
                    continue;
                }
                let obj_type = unsafe {
                    std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const u32)
                };
                cursor += 4;
                is_dir = obj_type == VDIR;
            }

            let mut created_at = 0u64;
            if (returned.commonattr & ATTR_CMN_CRTIME) != 0 {
                if cursor + std::mem::size_of::<RawTimespec>() > entry_end {
                    if strict_complete {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                    pos = entry_end;
                    continue;
                }
                let ts = unsafe {
                    std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const RawTimespec)
                };
                cursor += std::mem::size_of::<RawTimespec>();
                created_at = ts.tv_sec.max(0) as u64;
            }

            let mut modified = 0u64;
            if (returned.commonattr & ATTR_CMN_MODTIME) != 0 {
                if cursor + std::mem::size_of::<RawTimespec>() > entry_end {
                    if strict_complete {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                    pos = entry_end;
                    continue;
                }
                let ts = unsafe {
                    std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const RawTimespec)
                };
                cursor += std::mem::size_of::<RawTimespec>();
                modified = ts.tv_sec.max(0) as u64;
            }

            let mut is_dataless = false;
            if (returned.commonattr & ATTR_CMN_FLAGS) != 0 {
                if cursor + 4 > entry_end {
                    if strict_complete {
                        return Ok(StrictBulkOutcome::Incomplete);
                    }
                    pos = entry_end;
                    continue;
                }
                let flags = unsafe {
                    std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const u32)
                };
                cursor += 4;
                is_dataless = (flags & super::SF_DATALESS) != 0;
            }

            let mut size = 0u64;
            if (returned.fileattr & ATTR_FILE_DATALENGTH) != 0 && cursor + 8 <= entry_end {
                let data_len = unsafe {
                    std::ptr::read_unaligned(raw.as_ptr().add(cursor) as *const i64)
                };
                if !is_dir {
                    size = data_len.max(0) as u64;
                }
            }

            if let Some(bytes) = name_slice {
                if !bytes.is_empty() && bytes != b"." && bytes != b".." {
                    let raw_os = std::ffi::OsStr::from_bytes(bytes);
                    match std::str::from_utf8(bytes) {
                        Ok(name) => {
                            on_entry(raw_os, name, is_dir, size, modified, created_at, is_dataless)?;
                        }
                        Err(_) => {
                            let owned = String::from_utf8_lossy(bytes);
                            on_entry(raw_os, &owned, is_dir, size, modified, created_at, is_dataless)?;
                        }
                    }
                }
            }

            pos = entry_end;
        }
    }
}
