use crate::config::{expand_tilde, AppConfig};
use crate::path_utils::{path_starts_with_ci, paths_equal_ci};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeKind {
    LocalExternal,
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeIdentity {
    LocalUuid {
        uuid: String,
        subpath: String,
    },
    LocalFallback {
        fstype: String,
        source: String,
        total_bytes: u64,
        volume_name: String,
        subpath: String,
        /// 同一配置中存在多个同容量且剥离冲突后缀后同名的无 UUID 本地卷时置 true，
        /// 改用未剥离的精确卷名生成卷 ID 与匹配挂载点，避免双盘互相覆写槽位与缓存。
        #[serde(default)]
        exact_name_key: bool,
    },
    Network {
        fstype: String,
        normalized_source: String,
        subpath: String,
    },
    PendingPath {
        normalized_path: String,
    },
}

impl VolumeIdentity {
    pub fn volume_id(&self) -> String {
        match self {
            VolumeIdentity::LocalUuid { uuid, subpath } => {
                let key = format!("local_uuid:{}:{}", uuid.to_ascii_lowercase(), subpath.trim_matches('/'));
                fnv1a_dual(key.as_bytes())
            }
            VolumeIdentity::LocalFallback {
                fstype,
                source: _,
                total_bytes,
                volume_name,
                subpath,
                exact_name_key,
            } => {
                // 瞬态设备节点（/dev/diskXsY）与 macOS 挂载冲突序号（-1/-2）随拔插漂移；
                // 单盘使用剥离后缀后的基础卷名生成稳定 ID，并发配置同名双盘时通过 exact_name_key 保留精确卷名消歧。
                let key = if *exact_name_key {
                    format!(
                        "local_fallback_exact:{}:{}:{}:{}",
                        fstype.to_ascii_lowercase(),
                        total_bytes,
                        volume_name.to_ascii_lowercase(),
                        subpath.trim_matches('/')
                    )
                } else {
                    let base_name = strip_mount_drift_suffix(volume_name).to_ascii_lowercase();
                    format!(
                        "local_fallback:{}:{}:{}:{}",
                        fstype.to_ascii_lowercase(),
                        total_bytes,
                        base_name,
                        subpath.trim_matches('/')
                    )
                };
                fnv1a_dual(key.as_bytes())
            }
            VolumeIdentity::Network {
                fstype,
                normalized_source,
                subpath,
            } => {
                let key = format!(
                    "network:{}:{}:{}",
                    fstype.to_ascii_lowercase(),
                    normalized_source,
                    subpath.trim_matches('/')
                );
                fnv1a_dual(key.as_bytes())
            }
            VolumeIdentity::PendingPath { normalized_path } => {
                let key = format!("pending:{}", normalized_path.trim_end_matches('/'));
                fnv1a_dual(key.as_bytes())
            }
        }
    }
}

/// 剥离 macOS 挂载冲突自动追加的尾随正整数序号（例如 `USB-1` -> `USB`）。
///
/// 仅匹配 1..=99 且不含前导零的纯数字后缀，避免误伤年份卷名（如 `Photos-2025`）或版本号（如 `Disk-01`、`Disk-v2`）。
pub(crate) fn strip_mount_drift_suffix(name: &str) -> &str {
    let Some((base, suffix)) = name.rsplit_once('-') else {
        return name;
    };
    if base.is_empty()
        || suffix.is_empty()
        || suffix.len() > 2
        || suffix.starts_with('0')
        || !suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return name;
    }
    match suffix.parse::<u8>() {
        Ok(1..=99) => base,
        _ => name,
    }
}

fn fnv1a_dual(bytes: &[u8]) -> String {
    const FNV_OFFSET_1: u64 = 0xcbf29ce484222325;
    const FNV_PRIME_1: u64 = 0x100000001b3;
    const FNV_OFFSET_2: u64 = 0x84222325cbf29ce4;
    const FNV_PRIME_2: u64 = 0x10000000233;

    let mut h1 = FNV_OFFSET_1;
    let mut h2 = FNV_OFFSET_2;

    for &b in bytes {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(FNV_PRIME_1);
        h2 ^= b as u64;
        h2 = h2.wrapping_mul(FNV_PRIME_2);
    }

    format!("{:016x}{:016x}", h1, h2)
}

/// 判断文件系统是否支持跨关机重启/拔插持久化的 macOS FSEvents 历史日志。
///
/// 仅 macOS 原生日志型本地文件系统（APFS / HFS+）持久化 `.fseventsd` 历史日志；
/// ExFAT / FAT32 / NTFS 与网络卷不具备跨重启持久化日志（ExFAT 在同挂载会话内仍保留非空 UUID，
/// 不可仅靠 `journal_uuid.is_some()` 判断）。
pub fn fstype_supports_persistent_fsevents_journal(fstype: &str) -> bool {
    fstype.eq_ignore_ascii_case("apfs") || fstype.eq_ignore_ascii_case("hfs")
}

/// 通过 macOS IOKit 内核注册表零磁盘 I/O 检测块设备是否为旋转机械介质（HDD）。
///
/// 仅当 `"Device Characteristics"` -> `"Medium Type"` 明确为 `"Rotational"` 时返回 `true`；
/// 缺失、未知、网络源或非 macOS 平台一律保守返回 `false`。
#[cfg(target_os = "macos")]
pub fn is_rotational_device(from_name: &str) -> bool {
    use std::ffi::{CStr, CString};

    type IoObjectT = u32;
    type IoRegistryEntryT = IoObjectT;
    type IoServiceT = IoObjectT;
    type MachPortT = u32;
    type CfRef = fsevent_sys::core_foundation::CFRef;
    type CfTypeId = usize;

    const K_IO_MAIN_PORT_DEFAULT: MachPortT = 0;
    const K_IO_REGISTRY_ITERATE_RECURSIVELY: u32 = 0x0000_0001;
    const K_IO_REGISTRY_ITERATE_PARENTS: u32 = 0x0000_0002;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOBSDNameMatching(
            main_port: MachPortT,
            options: u32,
            bsd_name: *const std::os::raw::c_char,
        ) -> CfRef;
        fn IOServiceGetMatchingService(main_port: MachPortT, matching: CfRef) -> IoServiceT;
        fn IORegistryEntrySearchCFProperty(
            entry: IoRegistryEntryT,
            plane: *const std::os::raw::c_char,
            key: CfRef,
            allocator: CfRef,
            options: u32,
        ) -> CfRef;
        fn IOObjectRelease(object: IoObjectT) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: CfRef,
            c_str: *const std::os::raw::c_char,
            encoding: u32,
        ) -> CfRef;
        fn CFStringGetCString(
            the_string: CfRef,
            buffer: *mut std::os::raw::c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> bool;
        fn CFDictionaryGetValue(dict: CfRef, key: CfRef) -> CfRef;
        fn CFGetTypeID(cf: CfRef) -> CfTypeId;
        fn CFDictionaryGetTypeID() -> CfTypeId;
        fn CFStringGetTypeID() -> CfTypeId;
        fn CFRelease(cf: CfRef);
    }

    let trimmed = from_name.trim();
    let Some(bsd_name) = trimmed.strip_prefix("/dev/") else {
        return false;
    };
    if bsd_name.is_empty() || bsd_name.contains('/') {
        return false;
    }
    let Ok(c_bsd) = CString::new(bsd_name) else {
        return false;
    };

    unsafe {
        let matching = IOBSDNameMatching(K_IO_MAIN_PORT_DEFAULT, 0, c_bsd.as_ptr());
        if matching.is_null() {
            return false;
        }
        // IOServiceGetMatchingService consumes one reference to `matching`.
        let service = IOServiceGetMatchingService(K_IO_MAIN_PORT_DEFAULT, matching);
        if service == 0 {
            return false;
        }

        let key_chars = CFStringCreateWithCString(
            std::ptr::null_mut(),
            c"Device Characteristics".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        if key_chars.is_null() {
            IOObjectRelease(service);
            return false;
        }
        let prop = IORegistryEntrySearchCFProperty(
            service,
            c"IOService".as_ptr(),
            key_chars,
            std::ptr::null_mut(),
            K_IO_REGISTRY_ITERATE_RECURSIVELY | K_IO_REGISTRY_ITERATE_PARENTS,
        );
        CFRelease(key_chars);
        IOObjectRelease(service);

        if prop.is_null() {
            return false;
        }
        let rotational = if CFGetTypeID(prop) == CFDictionaryGetTypeID() {
            let key_medium = CFStringCreateWithCString(
                std::ptr::null_mut(),
                c"Medium Type".as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if key_medium.is_null() {
                false
            } else {
                let val = CFDictionaryGetValue(prop, key_medium);
                CFRelease(key_medium);
                if !val.is_null() && CFGetTypeID(val) == CFStringGetTypeID() {
                    let mut buf = [0u8; 64];
                    if CFStringGetCString(
                        val,
                        buf.as_mut_ptr() as *mut std::os::raw::c_char,
                        buf.len() as isize,
                        K_CF_STRING_ENCODING_UTF8,
                    ) {
                        CStr::from_bytes_until_nul(&buf)
                            .ok()
                            .and_then(|c| c.to_str().ok())
                            .is_some_and(|s| s.eq_ignore_ascii_case("Rotational"))
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        } else {
            false
        };
        CFRelease(prop);
        rotational
    }
}

#[cfg(not(target_os = "macos"))]
pub fn is_rotational_device(_from_name: &str) -> bool {
    false
}

/// 兼容旧版 `manifest.json` 升级认领的 64 位 FNV-1a 指纹（仅供升级迁移校验，不用于新运行期状态）。
pub fn legacy_volume_filter_fingerprint(config: &AppConfig, has_fda: bool) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    #[inline]
    fn feed_u64(hash: &mut u64, value: u64) {
        for &b in &value.to_le_bytes() {
            *hash ^= b as u64;
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }

    #[inline]
    fn feed_bytes(hash: &mut u64, bytes: &[u8]) {
        feed_u64(hash, bytes.len() as u64);
        for &b in bytes {
            *hash ^= b as u64;
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }

    let mut hash = FNV_OFFSET;
    let exclude_paths = config.resolve_exclude_paths();
    feed_u64(&mut hash, exclude_paths.len() as u64);
    for path in exclude_paths {
        feed_bytes(&mut hash, path.to_string_lossy().as_bytes());
    }

    feed_u64(&mut hash, config.index.exclude.len() as u64);
    for pat in &config.index.exclude {
        feed_bytes(&mut hash, pat.as_bytes());
    }

    feed_u64(&mut hash, config.index.sensitive_names.len() as u64);
    for name in &config.index.sensitive_names {
        feed_bytes(&mut hash, name.as_bytes());
    }

    let flags = (u8::from(config.index.include_hidden))
        | (u8::from(config.index.exclude_sensitive) << 1)
        | (u8::from(config.index.index_apps) << 2)
        | (u8::from(has_fda) << 3);
    hash ^= flags as u64;
    hash = hash.wrapping_mul(FNV_PRIME);
    // 0 is reserved by legacy cache checkpoints written before filter fingerprinting existed.
    if hash == 0 { 1 } else { hash }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeRecord {
    pub volume_id: String,
    pub configured_path: String,
    pub active_configured_path: String,
    pub active_mount_root: Option<String>,
    pub subpath: String,
    pub display_name: String,
    pub kind: VolumeKind,
    pub fstype: String,
    pub identity: VolumeIdentity,
    pub last_sync_at: Option<u64>,
    pub last_event_id: Option<u64>,
    pub journal_uuid: Option<String>,
    pub entry_count: u64,
    #[serde(default)]
    pub scope_snapshot: Option<crate::scope_diff::VolumeScopeSnapshot>,
    #[serde(default)]
    pub dirty_upper_bound: bool,
    #[serde(default)]
    pub pending_confirm_reason: Option<crate::scope_diff::VolumeConfirmReason>,
    /// 不含密码的脱敏挂载 URL（仅网络卷持久化，如 `smb://user@host/share`），
    /// 供离线状态下复用系统钥匙串静默重连。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_url: Option<String>,
    // 仅兼容反序列化旧 manifest.json 升级认领，不再写回：
    #[serde(default, skip_serializing)]
    pub dirty_filter: bool,
    #[serde(default, skip_serializing)]
    pub filter_fingerprint: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeManifest {
    pub records: Vec<VolumeRecord>,
}

impl VolumeManifest {
    pub fn load_from_dir(cache_dir: &Path) -> Self {
        let path = cache_dir.join("manifest.json");
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Ok(manifest) = serde_json::from_str::<VolumeManifest>(&content) {
                return manifest;
            }
        }
        Self::default()
    }

    pub fn save_atomic(&self, cache_dir: &Path) -> Result<(), std::io::Error> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Mutex;

        // Serialize manifest writes across background workers and use unique temp paths
        // so concurrent saves never overwrite or unlink each other's staging file.
        static MANIFEST_SAVE_LOCK: Mutex<()> = Mutex::new(());
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

        let _guard = MANIFEST_SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::create_dir_all(cache_dir)?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = cache_dir.join(format!("manifest.json.tmp.{}.{seq}", std::process::id()));
        let final_path = cache_dir.join("manifest.json");
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;

        let write_result = (|| -> Result<(), std::io::Error> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(&data)?;
            file.sync_all()?;
            std::fs::rename(&tmp_path, &final_path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        write_result
    }

    pub fn find_by_identity(&self, id: &VolumeIdentity) -> Option<&VolumeRecord> {
        let target_vid = id.volume_id();
        self.records
            .iter()
            .find(|r| r.identity == *id || r.volume_id == target_vid)
    }

    pub fn find_by_path(&self, path: &str) -> Option<&VolumeRecord> {
        let target_path = Path::new(path);
        self.records.iter().find(|r| {
            paths_equal_ci(Path::new(&r.configured_path), target_path)
                || paths_equal_ci(Path::new(&r.active_configured_path), target_path)
        })
    }

    pub fn upsert(&mut self, record: VolumeRecord) {
        if let Some(pos) = self.records.iter().position(|r| {
            r.volume_id == record.volume_id
                || paths_equal_ci(Path::new(&r.configured_path), Path::new(&record.configured_path))
        }) {
            self.records[pos] = record;
        } else {
            self.records.push(record);
        }
    }

    pub fn remove_by_path_or_id(&mut self, path_or_id: &str) -> Option<VolumeRecord> {
        let target_path = Path::new(path_or_id);
        if let Some(pos) = self.records.iter().position(|r| {
            r.volume_id == path_or_id
                || paths_equal_ci(Path::new(&r.configured_path), target_path)
                || paths_equal_ci(Path::new(&r.active_configured_path), target_path)
        }) {
            Some(self.records.remove(pos))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedFsInfo {
    pub mount_point: String,
    pub fstype: String,
    pub from_name: String,
    pub is_local: bool,
    pub uuid: Option<String>,
    pub total_bytes: u64,
    pub volume_name: String,
}

#[cfg(target_os = "macos")]
fn get_volume_uuid(mount_point: &str) -> Option<String> {
    #[repr(C, packed(4))]
    struct VolUuidBuf {
        length: u32,
        uuid: [u8; 16],
    }

    let c_path = std::ffi::CString::new(mount_point).ok()?;
    let mut attr_list: libc::attrlist = unsafe { std::mem::zeroed() };
    attr_list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attr_list.volattr = 0x80000000 | 0x00040000; // ATTR_VOL_INFO | ATTR_VOL_UUID

    let mut buf: VolUuidBuf = unsafe { std::mem::zeroed() };
    let ret = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            &mut attr_list as *mut _ as *mut libc::c_void,
            &mut buf as *mut _ as *mut libc::c_void,
            std::mem::size_of::<VolUuidBuf>(),
            0,
        )
    };

    if ret == 0 && buf.length >= 20 {
        let b = buf.uuid;
        // 拒绝全零 UUID（部分 FAT32/ExFAT/虚拟卷会返回全零），回退到 LocalFallback 避免不同磁盘碰撞
        if b == [0u8; 16] {
            return None;
        }
        Some(format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3],
            b[4], b[5],
            b[6], b[7],
            b[8], b[9],
            b[10], b[11], b[12], b[13], b[14], b[15]
        ))
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn list_mounted_volumes_impl(fetch_uuid: bool) -> Vec<MountedFsInfo> {
    let mut results = Vec::new();
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return results;
    }
    // 预留额外槽位，防止两次 getfsstat 之间发生并发挂载导致最新挂载点被截断
    let capacity = (count as usize).saturating_add(16);
    let mut buffer: Vec<libc::statfs> = Vec::with_capacity(capacity);
    let byte_size = capacity * std::mem::size_of::<libc::statfs>();
    let actual = unsafe {
        libc::getfsstat(
            buffer.as_mut_ptr(),
            byte_size as libc::c_int,
            libc::MNT_NOWAIT,
        )
    };
    if actual <= 0 {
        return results;
    }
    unsafe { buffer.set_len((actual as usize).min(capacity)) };

    for stat in buffer {
        let fstype = unsafe { std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .to_string();
        // Skip pseudo/virtual filesystems
        if fstype == "devfs" || fstype == "autofs" || fstype == "nullfs" {
            continue;
        }

        let mount_point = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) }
            .to_string_lossy()
            .to_string();
        let from_name = unsafe { std::ffi::CStr::from_ptr(stat.f_mntfromname.as_ptr()) }
            .to_string_lossy()
            .to_string();

        let is_local = (stat.f_flags & (libc::MNT_LOCAL as u32)) != 0;
        let total_bytes = stat.f_blocks.saturating_mul(stat.f_bsize as u64);

        let volume_name = if mount_point == "/" {
            "Macintosh HD".to_string()
        } else if let Some(name) = Path::new(&mount_point).file_name() {
            name.to_string_lossy().to_string()
        } else {
            mount_point.clone()
        };

        // 系统根卷与 /System/Volumes/* 不参与外置卷分片匹配，跳过 getattrlist 减少后台轮询开销；
        // 轻量挂载点检查模式（fetch_uuid == false）彻底跳过 getattrlist，避免打开普通本地文件时唤醒休眠外置机械硬盘。
        let uuid = if fetch_uuid && is_local && !is_system_mount_point(&mount_point) {
            get_volume_uuid(&mount_point)
        } else {
            None
        };

        results.push(MountedFsInfo {
            mount_point,
            fstype,
            from_name,
            is_local,
            uuid,
            total_bytes,
            volume_name,
        });
    }
    results
}

#[cfg(target_os = "macos")]
pub fn list_mounted_volumes() -> Vec<MountedFsInfo> {
    list_mounted_volumes_impl(true)
}

/// 轻量非阻塞挂载表快照：仅读取内核 `getfsstat(MNT_NOWAIT)` 缓存表，不调用 `getattrlist` 查询卷 UUID，
/// 确保打开或定位任意本地文件时绝不触碰外置盘或网络卷。
#[cfg(target_os = "macos")]
pub fn list_mounted_volumes_fast() -> Vec<MountedFsInfo> {
    list_mounted_volumes_impl(false)
}

#[cfg(not(target_os = "macos"))]
pub fn list_mounted_volumes() -> Vec<MountedFsInfo> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
pub fn list_mounted_volumes_fast() -> Vec<MountedFsInfo> {
    Vec::new()
}

pub fn is_system_mount_point(mount_point: &str) -> bool {
    let mp = mount_point.trim_end_matches('/');
    mp.is_empty()
        || mp == "/"
        || mp == "/System/Volumes"
        || mp.starts_with("/System/Volumes/")
        || mp.to_ascii_lowercase().starts_with("/system/volumes/")
}

pub fn is_system_local_mount(mount_point: &str, path: &str) -> bool {
    let p = path.trim_end_matches('/');

    // Any path inside /Volumes is treated as external/network, not system local
    if p == "/Volumes"
        || p.starts_with("/Volumes/")
        || p.eq_ignore_ascii_case("/volumes")
        || p.to_ascii_lowercase().starts_with("/volumes/")
    {
        return false;
    }

    is_system_mount_point(mount_point)
}

pub fn normalize_network_source(_fstype: &str, from_name: &str) -> String {
    let trimmed = from_name.trim();
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("//") {
        rest
    } else if let Some(idx) = trimmed.find("://") {
        &trimmed[idx + 3..]
    } else {
        trimmed
    };

    let without_trailing = without_scheme.trim_end_matches('/');

    let (auth_and_host, path) = match without_trailing.find('/') {
        Some(idx) => (&without_trailing[..idx], &without_trailing[idx..]),
        None => (without_trailing, ""),
    };

    let host = match auth_and_host.rfind('@') {
        Some(idx) => &auth_and_host[idx + 1..],
        None => auth_and_host,
    };

    let host_lowered = host.to_ascii_lowercase();
    format!("//{host_lowered}{path}")
}

/// 大小写不敏感剥离指定协议前缀（如 `"smb://"`）。
fn strip_scheme_ci<'a>(input: &'a str, scheme_prefix: &str) -> Option<&'a str> {
    input
        .as_bytes()
        .get(..scheme_prefix.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(scheme_prefix.as_bytes()))
        .map(|_| &input[scheme_prefix.len()..])
}

/// 判断字符串是否以形如 `<scheme>://` 的协议头开头。
fn has_explicit_scheme(input: &str) -> bool {
    let Some(idx) = input.find("://") else {
        return false;
    };
    let mut bytes = input[..idx].bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// 校验 URL 的 hostport 部分：主机非空且不含空白，IPv6 字面量须带方括号，可选端口仅含数字。
fn is_valid_hostport(hostport: &str) -> bool {
    if hostport.is_empty() || hostport.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    if let Some(after_open) = hostport.strip_prefix('[') {
        let Some((ipv6, rest)) = after_open.split_once(']') else {
            return false;
        };
        if ipv6.is_empty() {
            return false;
        }
        return match rest.strip_prefix(':') {
            None => rest.is_empty(),
            Some(port) => !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
        };
    }
    match hostport.split_once(':') {
        None => true,
        Some((host, port)) => {
            !host.is_empty()
                && !port.contains(':')
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
        }
    }
}

/// 按给定允许字节集合做 RFC 3986 百分号编码，保留合法的既有 `%XX` 序列避免双重编码。
fn percent_encode_preserving_escapes<F: Fn(u8) -> bool>(input: &str, is_safe: F) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push('%');
            out.push(bytes[i + 1] as char);
            out.push(bytes[i + 2] as char);
            i += 3;
            continue;
        }
        if is_safe(b) {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        i += 1;
    }
    out
}

fn is_rfc3986_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

fn is_safe_userinfo_byte(b: u8) -> bool {
    is_rfc3986_unreserved(b)
        || matches!(
            b,
            b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
        )
}

fn is_safe_url_suffix_byte(b: u8) -> bool {
    is_rfc3986_unreserved(b)
        || matches!(
            b,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'@'
                | b'/'
                | b'?'
                | b'#'
                | b'['
                | b']'
        )
}

/// 从内核 `getfsstat` 源字符串构造不含明文密码且符合 RFC 3986 的挂载 URL，仅支持常见网络文件系统。
///
/// 密码一律剥离（仅保留 `user@` 供系统钥匙串匹配）；本地设备节点（如 `/dev/diskXsY`）或未知协议返回 `None`。
pub fn build_sanitized_mount_url(fstype: &str, from_name: &str) -> Option<String> {
    let trimmed = from_name.trim();
    if trimmed.is_empty() {
        return None;
    }

    let fs_lower = fstype.trim().to_ascii_lowercase();
    let owned_nfs_remainder: String;
    let (scheme, remainder) = match fs_lower.as_str() {
        "smbfs" | "smb" => {
            if let Some(rest) = strip_scheme_ci(trimmed, "smb://")
                .or_else(|| strip_scheme_ci(trimmed, "cifs://"))
            {
                ("smb", rest)
            } else if let Some(rest) = trimmed.strip_prefix("//") {
                ("smb", rest)
            } else if has_explicit_scheme(trimmed) {
                return None;
            } else {
                ("smb", trimmed)
            }
        }
        "webdav" => {
            if let Some(rest) = strip_scheme_ci(trimmed, "https://")
                .or_else(|| strip_scheme_ci(trimmed, "davs://"))
            {
                ("https", rest)
            } else if let Some(rest) = strip_scheme_ci(trimmed, "http://")
                .or_else(|| strip_scheme_ci(trimmed, "dav://"))
            {
                ("http", rest)
            } else if let Some(rest) = trimmed.strip_prefix("//") {
                ("http", rest)
            } else if has_explicit_scheme(trimmed) {
                return None;
            } else {
                ("http", trimmed)
            }
        }
        "afpfs" | "afp" => {
            if let Some(rest) = strip_scheme_ci(trimmed, "afp://") {
                ("afp", rest)
            } else if let Some(rest) = trimmed.strip_prefix("//") {
                ("afp", rest)
            } else if has_explicit_scheme(trimmed) {
                return None;
            } else {
                ("afp", trimmed)
            }
        }
        "nfs" => {
            if let Some(rest) = strip_scheme_ci(trimmed, "nfs://") {
                ("nfs", rest)
            } else if let Some(rest) = trimmed.strip_prefix("//") {
                ("nfs", rest)
            } else if has_explicit_scheme(trimmed) {
                return None;
            } else if let Some((authority_part, export)) = trimmed.rsplit_once(":/") {
                let authority_part = authority_part.trim();
                let (userinfo_prefix, raw_host) = match authority_part.rfind('@') {
                    Some(idx) => (&authority_part[..=idx], &authority_part[idx + 1..]),
                    None => ("", authority_part),
                };
                if raw_host.is_empty() || raw_host.contains('/') {
                    return None;
                }
                let formatted_host = if raw_host.contains(':') && !raw_host.starts_with('[') {
                    format!("[{raw_host}]")
                } else {
                    raw_host.to_string()
                };
                owned_nfs_remainder = format!("{userinfo_prefix}{formatted_host}/{export}");
                ("nfs", owned_nfs_remainder.as_str())
            } else {
                return None;
            }
        }
        _ => return None,
    };

    let split_idx = remainder.find(['/', '?', '#']);
    let (authority, suffix) = match split_idx {
        Some(idx) => (&remainder[..idx], &remainder[idx..]),
        None => (remainder, ""),
    };
    if authority.is_empty() {
        return None;
    }

    // 仅裁剪路径末尾多余的 '/'，不改动查询参数或片段内容
    let normalized_suffix = if let Some(path_part) = suffix.strip_prefix('/') {
        let mut path_end = suffix.len();
        if let Some(rel) = path_part.find(['?', '#']) {
            path_end = 1 + rel;
        }
        let path_trimmed = suffix[..path_end].trim_end_matches('/');
        let rest = &suffix[path_end..];
        format!("{path_trimmed}{rest}")
    } else {
        suffix.to_string()
    };
    let encoded_suffix = percent_encode_preserving_escapes(&normalized_suffix, is_safe_url_suffix_byte);

    let sanitized_authority = match authority.rfind('@') {
        Some(idx) => {
            let userinfo = &authority[..idx];
            let hostport = &authority[idx + 1..];
            if !is_valid_hostport(hostport) {
                return None;
            }
            let user_only = match userinfo.split_once(':') {
                Some((u, _)) => u,
                None => userinfo,
            };
            if user_only.is_empty() {
                hostport.to_string()
            } else {
                let encoded_user = percent_encode_preserving_escapes(user_only, is_safe_userinfo_byte);
                format!("{encoded_user}@{hostport}")
            }
        }
        None => {
            if !is_valid_hostport(authority) {
                return None;
            }
            authority.to_string()
        }
    };

    Some(format!("{scheme}://{sanitized_authority}{encoded_suffix}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPartition {
    pub primary_paths: Vec<PathBuf>,
    pub mounted_targets: Vec<MountedPathTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedPathTarget {
    pub configured_path: PathBuf,
    pub mounted: Option<ResolvedMountMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMountMatch {
    pub mount_root: PathBuf,
    pub subpath: String,
    pub display_name: String,
    pub kind: VolumeKind,
    pub fstype: String,
    pub from_name: String,
    pub identity: VolumeIdentity,
}

fn deepest_mount<'a>(path: &Path, mounts: &'a [MountedFsInfo]) -> Option<&'a MountedFsInfo> {
    mounts
        .iter()
        .filter(|m| path_starts_with_ci(path, Path::new(&m.mount_point)))
        .max_by_key(|m| m.mount_point.len())
}

/// `/Volumes/<entry>` 可能只是启动卷的软链（macOS 上 `Macintosh HD -> /`），并非真实挂载点。
/// 入口不是挂载点、软链目标是绝对路径、且目标不在非系统挂载卷上时，返回改写后的路径。
/// shortcut: 只处理 `/Volumes` 这一种大小写规范的前缀，用户手输小写路径仍按卷目标处理。
fn resolve_volumes_entry_symlink(
    path: &Path,
    mounts: &[MountedFsInfo],
    volumes_root: &Path,
) -> Option<PathBuf> {
    let mut comps = path.strip_prefix(volumes_root).ok()?.components();
    let entry = match comps.next()? {
        Component::Normal(name) => name,
        _ => return None,
    };
    let entry_path = volumes_root.join(entry);
    // 真实挂载点不读软链，避免在挂起的网络卷上做元数据查询
    if mounts
        .iter()
        .any(|m| paths_equal_ci(Path::new(&m.mount_point), &entry_path))
    {
        return None;
    }
    let target = std::fs::read_link(&entry_path).ok()?;
    if !target.is_absolute() {
        return None;
    }
    let mut resolved = target;
    for comp in comps {
        resolved.push(comp.as_os_str());
    }
    // 软链指向真实挂载卷时保持原路径，仍交给卷分片
    if deepest_mount(&resolved, mounts)
        .is_some_and(|m| !is_system_mount_point(&m.mount_point))
    {
        return None;
    }
    Some(resolved)
}

pub fn partition_index_paths(
    config: &AppConfig,
    manifest: &VolumeManifest,
    mounts: &[MountedFsInfo],
) -> PathPartition {
    partition_index_paths_with_protected(config, manifest, mounts, &[])
}

pub(crate) fn partition_index_paths_with_protected(
    config: &AppConfig,
    manifest: &VolumeManifest,
    mounts: &[MountedFsInfo],
    active_protected: &[PathBuf],
) -> PathPartition {
    let mut primary_candidates: Vec<PathBuf> = Vec::new();
    let mut mounted_candidates: Vec<MountedPathTarget> = Vec::new();

    for raw_path in &config.index.index_paths {
        let configured = expand_tilde(raw_path);
        let expanded = resolve_volumes_entry_symlink(&configured, mounts, Path::new("/Volumes"))
            .unwrap_or(configured);
        let path_str = expanded.to_string_lossy().to_string();
        let best_mount = deepest_mount(&expanded, mounts);

        let is_in_volumes = (path_str.starts_with("/Volumes/") && path_str.len() > "/Volumes/".len())
            || (path_str.to_ascii_lowercase().starts_with("/volumes/")
                && path_str.len() > "/volumes/".len());
        let is_in_manifest = manifest.find_by_path(&path_str).is_some();

        // Only non-system mounts can be active online mounts for volume slots.
        let is_online_volume = best_mount
            .map(|m| !is_system_mount_point(&m.mount_point))
            .unwrap_or(false);

        if is_online_volume {
            let m = best_mount.unwrap();
            // Non-system mount match -> online mounted target
            let mount_root = PathBuf::from(&m.mount_point);
            let subpath = if let Ok(rel) = expanded.strip_prefix(&mount_root) {
                rel.to_string_lossy().trim_matches('/').to_string()
            } else {
                String::new()
            };

            let display_name = if subpath.is_empty() {
                m.volume_name.clone()
            } else if m.volume_name.is_empty() {
                subpath.clone()
            } else {
                format!("{}/{}", m.volume_name, subpath)
            };

            let kind = if m.is_local {
                VolumeKind::LocalExternal
            } else {
                VolumeKind::Network
            };

            let identity = match kind {
                VolumeKind::Network => VolumeIdentity::Network {
                    fstype: m.fstype.clone(),
                    normalized_source: normalize_network_source(&m.fstype, &m.from_name),
                    subpath: subpath.clone(),
                },
                VolumeKind::LocalExternal => {
                    if let Some(uuid) = &m.uuid {
                        VolumeIdentity::LocalUuid {
                            uuid: uuid.clone(),
                            subpath: subpath.clone(),
                        }
                    } else {
                        VolumeIdentity::LocalFallback {
                            fstype: m.fstype.clone(),
                            source: m.from_name.clone(),
                            total_bytes: m.total_bytes,
                            volume_name: m.volume_name.clone(),
                            subpath: subpath.clone(),
                            exact_name_key: false,
                        }
                    }
                }
            };

            mounted_candidates.push(MountedPathTarget {
                configured_path: expanded,
                mounted: Some(ResolvedMountMatch {
                    mount_root,
                    subpath,
                    display_name,
                    kind,
                    fstype: m.fstype.clone(),
                    from_name: m.from_name.clone(),
                    identity,
                }),
            });
        } else if is_in_volumes || is_in_manifest {
            // Volume domain path, but currently offline (no non-system mount online)
            mounted_candidates.push(MountedPathTarget {
                configured_path: expanded,
                mounted: None,
            });
        } else if let Some(m) = best_mount {
            if is_system_local_mount(&m.mount_point, &path_str) {
                // 未授权受保护路径绝不调用 exists()，避免被动触盘弹窗或因 EPERM 被静默丢弃。
                if crate::permissions::is_protected_or_descendant(&expanded, active_protected)
                    || expanded.exists()
                {
                    primary_candidates.push(expanded);
                }
            }
        }
    }

    primary_candidates.extend(config.resolve_app_roots());

    // 策略根去重：除沿途排除/隐藏剪枝保护外，禁止浅层应用祖先根（shallow_apps = true）
    // 吞掉非浅层用户子根（如 /Applications/Utilities），确保 filter.include_roots 与快照保留子根策略；
    // 扫描遍历起点去重仍由 scanner::deduplicate_scan_roots 独立负责，只扫一遍、零重复。
    let scope = crate::filter::CompiledFilter::from_config_lexical(config);
    let shallow_app_roots = config.resolve_shallow_app_roots();
    let include_hidden = config.index.include_hidden;
    let final_primary = deduplicate_primary_policy_roots(
        &primary_candidates,
        &shallow_app_roots,
        &scope,
        include_hidden,
    );

    // Deduplicate mounted_targets (handle strictly nested paths on same volume, but keep sibling subpaths!)
    let mut unique_mounted: Vec<MountedPathTarget> = Vec::new();
    for t in mounted_candidates {
        if !unique_mounted
            .iter()
            .any(|existing| paths_equal_ci(&existing.configured_path, &t.configured_path))
        {
            unique_mounted.push(t);
        }
    }
    let mounted_paths: Vec<PathBuf> =
        unique_mounted.iter().map(|t| t.configured_path.clone()).collect();
    let kept_mounted =
        crate::scanner::deduplicate_scan_roots(&mounted_paths, &scope, include_hidden);
    let mut final_mounted: Vec<MountedPathTarget> = unique_mounted
        .into_iter()
        .filter(|t| kept_mounted.contains(&t.configured_path))
        .collect();

    // 当同一配置中包含多个剥离后缀后同名的本地无 UUID 目标（如 Backup-1 与 Backup-2）时，
    // 升级为 exact_name_key 精确卷名标识，确保双盘拥有独立槽位与缓存文件且不随单盘离线翻转。
    let mut configured_base_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut fallback_vid_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for target in &final_mounted {
        if let Some(root_name) = target
            .mounted
            .as_ref()
            .and_then(|m| m.mount_root.file_name())
            .or_else(|| target.configured_path.file_name())
        {
            let base = strip_mount_drift_suffix(&root_name.to_string_lossy()).to_ascii_lowercase();
            *configured_base_counts.entry(base).or_insert(0) += 1;
        }
        if let Some(ref m) = target.mounted {
            if matches!(m.identity, VolumeIdentity::LocalFallback { .. }) {
                *fallback_vid_counts.entry(m.identity.volume_id()).or_insert(0) += 1;
            }
        }
    }
    for target in &mut final_mounted {
        let Some(ref mut m) = target.mounted else {
            continue;
        };
        if let VolumeIdentity::LocalFallback {
            total_bytes,
            ref volume_name,
            ref mut exact_name_key,
            ..
        } = m.identity
        {
            let vid = VolumeIdentity::LocalFallback {
                fstype: m.fstype.clone(),
                source: String::new(),
                total_bytes,
                volume_name: volume_name.clone(),
                subpath: m.subpath.clone(),
                exact_name_key: false,
            }
            .volume_id();
            let base = strip_mount_drift_suffix(volume_name).to_ascii_lowercase();
            if fallback_vid_counts.get(&vid).copied().unwrap_or(0) > 1
                || configured_base_counts.get(&base).copied().unwrap_or(0) > 1
            {
                *exact_name_key = true;
            }
        }
    }

    PathPartition {
        primary_paths: final_primary,
        mounted_targets: final_mounted,
    }
}

/// 主索引策略根去重：决定哪些根进入 `primary_paths`、`filter.include_roots` 与 `PrimaryScopeSnapshot`。
/// 与扫描遍历起点去重（`scanner::deduplicate_scan_roots`）职责分离：当上层根属于 `shallow_app_roots`
/// （`shallow_apps = true`）而子根为非浅层用户根（`shallow_apps = false`）时，子根绝不算冗余。
pub(crate) fn deduplicate_primary_policy_roots(
    paths: &[PathBuf],
    shallow_app_roots: &[PathBuf],
    filter: &crate::filter::CompiledFilter,
    include_hidden: bool,
) -> Vec<PathBuf> {
    let mut unique_paths: Vec<&Path> = Vec::new();
    for p in paths {
        if !unique_paths.iter().any(|existing| paths_equal_ci(existing, p)) {
            unique_paths.push(p.as_path());
        }
    }
    let is_shallow = |path: &Path| {
        shallow_app_roots
            .iter()
            .any(|shallow| paths_equal_ci(shallow, path))
    };

    let mut clean_roots: Vec<PathBuf> = Vec::new();
    for (i, candidate) in unique_paths.iter().enumerate() {
        let candidate_shallow = is_shallow(candidate);
        let is_redundant = unique_paths.iter().enumerate().any(|(j, other)| {
            if j == i || !path_starts_with_ci(candidate, other) {
                return false;
            }
            // 浅层应用祖先根不可吞掉非浅层用户子根
            if is_shallow(other) && !candidate_shallow {
                return false;
            }
            candidate
                .ancestors()
                .take_while(|ancestor| !paths_equal_ci(ancestor, other))
                .all(|ancestor| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn system_apfs_firmlink_stays_primary_while_volumes_are_partitioned() {
        assert!(is_system_local_mount("/", "/Users/dev"));
        assert!(is_system_local_mount("/System/Volumes/Data", "/Users/dev/Documents"));
        assert!(!is_system_local_mount("/Volumes/WorkDisk", "/Volumes/WorkDisk/repo"));
    }

    #[test]
    fn network_source_normalization_strips_transient_credentials() {
        assert_eq!(
            normalize_network_source("smbfs", "//alice@nas._smb._tcp.local/Share"),
            normalize_network_source("smbfs", "//bob:secret@NAS._smb._tcp.local/Share/")
        );
        assert_ne!(
            normalize_network_source("smbfs", "//nas.local/ShareA"),
            normalize_network_source("smbfs", "//nas.local/ShareB")
        );
    }

    #[test]
    fn sanitized_mount_url_strips_passwords_and_rejects_local_devices() {
        assert_eq!(
            build_sanitized_mount_url("smbfs", "//bob:secret@NAS.local/Share/"),
            Some("smb://bob@NAS.local/Share".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("smbfs", "//alice@nas.local/Share"),
            Some("smb://alice@nas.local/Share".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("smbfs", "//nas.local/Share"),
            Some("smb://nas.local/Share".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("smbfs", "//alice@corp.com:secret@nas.local/Share/"),
            Some("smb://alice%40corp.com@nas.local/Share".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("webdav", "http://127.0.0.1:53877/SynologyNAS/"),
            Some("http://127.0.0.1:53877/SynologyNAS".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("webdav", "https://user:password@nas.example.com:5006/dav/"),
            Some("https://user@nas.example.com:5006/dav".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("afpfs", "//admin:pw123@timecapsule.local/Backup/"),
            Some("afp://admin@timecapsule.local/Backup".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("nfs", "nas.local:/volume1/media/"),
            Some("nfs://nas.local/volume1/media".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("nfs", "nfs://nas.local/volume1/media/"),
            Some("nfs://nas.local/volume1/media".to_string())
        );
        // 大写/别名协议与 NFS 凭据同样必须脱敏，未知协议直接拒绝
        assert_eq!(
            build_sanitized_mount_url("webdav", "HTTPS://user:secret@nas.local/dav/"),
            Some("https://user@nas.local/dav".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("smbfs", "SMB://bob:secret@nas.local/Share/"),
            Some("smb://bob@nas.local/Share".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("smbfs", "cifs://bob:secret@nas.local/Share/"),
            Some("smb://bob@nas.local/Share".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("webdav", "davs://user:secret@nas.local/dav/"),
            Some("https://user@nas.local/dav".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("nfs", "NFS://user:secret@nas.local/export/"),
            Some("nfs://user@nas.local/export".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("nfs", "user:secret@nas.local:/export/"),
            Some("nfs://user@nas.local/export".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("nfs", "2001:db8::1:/volume1/media/"),
            Some("nfs://[2001:db8::1]/volume1/media".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("webdav", "ftp://user:secret@nas.local/share"),
            None
        );
        assert_eq!(build_sanitized_mount_url("smbfs", "//:445/share"), None);
        assert_eq!(build_sanitized_mount_url("smbfs", "//user@:445/share"), None);
        assert_eq!(build_sanitized_mount_url("smbfs", "//   /share"), None);
        assert_eq!(
            build_sanitized_mount_url("webdav", "https://nas.example.com:5006?email=a@b.com"),
            Some("https://nas.example.com:5006?email=a@b.com".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("smbfs", "//nas.local/My Share/文档"),
            Some("smb://nas.local/My%20Share/%E6%96%87%E6%A1%A3".to_string())
        );
        assert_eq!(
            build_sanitized_mount_url("smbfs", "//nas.local/My%20Share"),
            Some("smb://nas.local/My%20Share".to_string())
        );
        assert_eq!(build_sanitized_mount_url("apfs", "/dev/disk5s1"), None);
        assert_eq!(build_sanitized_mount_url("exfat", "/dev/disk4s1"), None);
    }

    #[test]
    fn offline_volumes_path_preserved_in_partition_without_stat() {
        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![
            "~".into(),
            "/Volumes/OfflineNAS/Projects".into(),
            "/Volumes/WorkDisk/repo".into(),
            "/nonexistent_local_only".into(),
        ];
        let manifest = VolumeManifest::default();
        let mounts = vec![
            MountedFsInfo {
                mount_point: "/".into(),
                fstype: "apfs".into(),
                from_name: "/dev/disk3s1s1".into(),
                is_local: true,
                uuid: Some("ROOT-UUID".into()),
                total_bytes: 1_000_000,
                volume_name: "Macintosh HD".into(),
            },
            MountedFsInfo {
                mount_point: "/System/Volumes/Data".into(),
                fstype: "apfs".into(),
                from_name: "/dev/disk3s5".into(),
                is_local: true,
                uuid: Some("SYS-UUID".into()),
                total_bytes: 1_000_000,
                volume_name: "Data".into(),
            },
            MountedFsInfo {
                mount_point: "/Volumes/WorkDisk".into(),
                fstype: "apfs".into(),
                from_name: "/dev/disk4s1".into(),
                is_local: true,
                uuid: Some("WORK-UUID".into()),
                total_bytes: 500_000,
                volume_name: "WorkDisk".into(),
            },
        ];
        let part = partition_index_paths(&cfg, &manifest, &mounts);
        // There should be 2 mounted targets: OfflineNAS (offline) and WorkDisk (online)
        assert_eq!(part.mounted_targets.len(), 2);

        let offline_target = part
            .mounted_targets
            .iter()
            .find(|t| t.configured_path == Path::new("/Volumes/OfflineNAS/Projects"))
            .expect("OfflineNAS target must be preserved");
        assert!(offline_target.mounted.is_none());

        let online_target = part
            .mounted_targets
            .iter()
            .find(|t| t.configured_path == Path::new("/Volumes/WorkDisk/repo"))
            .expect("WorkDisk target must be found");
        let mount_match = online_target
            .mounted
            .as_ref()
            .expect("WorkDisk must be resolved as online mount");
        assert_eq!(mount_match.mount_root, PathBuf::from("/Volumes/WorkDisk"));
        assert_eq!(mount_match.subpath, "repo");
        assert_eq!(mount_match.kind, VolumeKind::LocalExternal);
    }

    #[test]
    fn volume_identity_deterministic_hash_and_subpath_isolation() {
        let id_work = VolumeIdentity::Network {
            fstype: "smbfs".into(),
            normalized_source: "//nas.local/Share".into(),
            subpath: "Work".into(),
        };
        let id_media = VolumeIdentity::Network {
            fstype: "smbfs".into(),
            normalized_source: "//nas.local/Share".into(),
            subpath: "Media".into(),
        };
        let vid_work = id_work.volume_id();
        let vid_media = id_media.volume_id();
        assert_eq!(vid_work.len(), 32);
        assert_eq!(vid_media.len(), 32);
        assert_ne!(vid_work, vid_media);
        // Deterministic on same input
        assert_eq!(vid_work, id_work.volume_id());
    }

    #[test]
    fn volume_manifest_atomic_save_load_and_crud() {
        let tmp = TempDir::new().unwrap();
        let mut manifest = VolumeManifest::default();
        let record = VolumeRecord {
            volume_id: "test1234567890abcdef1234567890ab".into(),
            configured_path: "/Volumes/Share/Work".into(),
            active_configured_path: "/Volumes/Share-1/Work".into(),
            active_mount_root: Some("/Volumes/Share-1".into()),
            subpath: "Work".into(),
            display_name: "Share/Work".into(),
            kind: VolumeKind::Network,
            fstype: "smbfs".into(),
            identity: VolumeIdentity::Network {
                fstype: "smbfs".into(),
                normalized_source: "//nas.local/Share".into(),
                subpath: "Work".into(),
            },
            last_sync_at: Some(100),
            last_event_id: None,
            journal_uuid: None,
            entry_count: 42,
            scope_snapshot: None,
            dirty_upper_bound: false,
            pending_confirm_reason: None,
            dirty_filter: false,
            filter_fingerprint: None,
            mount_url: None,
        };

        manifest.upsert(record.clone());
        assert_eq!(manifest.records.len(), 1);
        assert!(manifest.find_by_path("/Volumes/Share/Work").is_some());
        assert!(manifest.find_by_path("/Volumes/Share-1/Work").is_some());
        assert!(manifest.find_by_identity(&record.identity).is_some());

        // Test save atomic
        manifest.save_atomic(tmp.path()).unwrap();
        let loaded = VolumeManifest::load_from_dir(tmp.path());
        assert_eq!(loaded.records.len(), 1);
        assert_eq!(loaded.records[0].volume_id, record.volume_id);

        // Test remove
        manifest.remove_by_path_or_id(&record.volume_id);
        assert_eq!(manifest.records.len(), 0);
    }

    #[test]
    fn partition_index_paths_nested_subpath_handling() {
        let mut cfg = AppConfig::default();
        // Sibling subpaths on same volume + nested child path on same volume
        cfg.index.index_paths = vec![
            "/Volumes/NAS/Work".into(),
            "/Volumes/NAS/Media".into(),
            "/Volumes/NAS/Work/Deep".into(),
        ];
        let manifest = VolumeManifest::default();
        let mounts = vec![MountedFsInfo {
            mount_point: "/Volumes/NAS".into(),
            fstype: "smbfs".into(),
            from_name: "//nas/NAS".into(),
            is_local: false,
            uuid: None,
            total_bytes: 1_000_000,
            volume_name: "NAS".into(),
        }];

        let part = partition_index_paths(&cfg, &manifest, &mounts);
        // Work and Media must remain distinct slots; Deep must be dropped as strictly nested child of Work
        assert_eq!(part.mounted_targets.len(), 2);
        let paths: Vec<PathBuf> = part
            .mounted_targets
            .into_iter()
            .map(|t| t.configured_path)
            .collect();
        assert!(paths.contains(&PathBuf::from("/Volumes/NAS/Work")));
        assert!(paths.contains(&PathBuf::from("/Volumes/NAS/Media")));
        assert!(!paths.contains(&PathBuf::from("/Volumes/NAS/Work/Deep")));
    }

    /// Issue #61：默认排除 `~/Library` 时，显式索引的 `~/Library/xxx` 必须穿透排除墙。
    #[test]
    fn partition_keeps_primary_child_root_behind_excluded_ancestor() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let library = home.join("Library");
        let sub = library.join("xxx");
        let plain = home.join("Docs").join("Deep");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(sub.join("note.txt"), b"x").unwrap();

        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec![
            home.to_string_lossy().into_owned(),
            sub.to_string_lossy().into_owned(),
            plain.to_string_lossy().into_owned(),
        ];
        cfg.index.exclude_paths = vec![library.to_string_lossy().into_owned()];
        let mounts = vec![MountedFsInfo {
            mount_point: "/".into(),
            fstype: "apfs".into(),
            from_name: "/dev/disk3s1s1".into(),
            is_local: true,
            uuid: Some("ROOT-UUID".into()),
            total_bytes: 1_000_000,
            volume_name: "Macintosh HD".into(),
        }];

        let part = partition_index_paths(&cfg, &VolumeManifest::default(), &mounts);
        assert!(part.primary_paths.contains(&home));
        assert!(part.primary_paths.contains(&sub), "{:?}", part.primary_paths);
        // 沿途无排除墙的嵌套子根仍按冗余去重
        assert!(!part.primary_paths.contains(&plain));

        let filter = crate::filter::CompiledFilter::from_primary_config(&cfg, &part.primary_paths, &[]);
        let entries = crate::scanner::scan_directories(
            &part.primary_paths,
            std::sync::Arc::new(filter),
            false,
            std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        );
        assert!(entries.iter().any(|e| e.name == "note.txt"));
    }

    #[test]
    fn partition_keeps_mounted_child_root_behind_excluded_ancestor() {
        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec!["/Volumes/NAS".into(), "/Volumes/NAS/Private/Keep".into()];
        cfg.index.exclude_paths = vec!["/Volumes/NAS/Private".into()];
        let mounts = vec![MountedFsInfo {
            mount_point: "/Volumes/NAS".into(),
            fstype: "smbfs".into(),
            from_name: "//nas/NAS".into(),
            is_local: false,
            uuid: None,
            total_bytes: 1_000_000,
            volume_name: "NAS".into(),
        }];

        let part = partition_index_paths(&cfg, &VolumeManifest::default(), &mounts);
        let paths: Vec<PathBuf> = part.mounted_targets.into_iter().map(|t| t.configured_path).collect();
        assert!(paths.contains(&PathBuf::from("/Volumes/NAS")));
        assert!(paths.contains(&PathBuf::from("/Volumes/NAS/Private/Keep")));
    }

    #[test]
    fn volumes_entry_symlink_to_system_root_redirects_to_primary_path() {
        let volumes_root = TempDir::new().unwrap();
        let root = volumes_root.path();
        let boot_link = root.join("Macintosh HD");
        std::os::unix::fs::symlink("/", &boot_link).unwrap();
        let system_mount = MountedFsInfo {
            mount_point: "/".into(),
            fstype: "apfs".into(),
            from_name: "/dev/disk3s1s1".into(),
            is_local: true,
            uuid: Some("ROOT-UUID".into()),
            total_bytes: 1_000_000,
            volume_name: "Macintosh HD".into(),
        };
        let mounts = vec![system_mount.clone()];

        assert_eq!(
            resolve_volumes_entry_symlink(&root.join("Macintosh HD/Users/dev"), &mounts, root),
            Some(PathBuf::from("/Users/dev"))
        );
        assert_eq!(
            resolve_volumes_entry_symlink(&boot_link, &mounts, root),
            Some(PathBuf::from("/"))
        );

        // 真实挂载点不读软链
        let real_mount = root.join("NAS");
        std::fs::create_dir(&real_mount).unwrap();
        let mounts_with_nas = vec![
            system_mount,
            MountedFsInfo {
                mount_point: real_mount.to_string_lossy().into_owned(),
                ..mounts[0].clone()
            },
        ];
        assert_eq!(
            resolve_volumes_entry_symlink(&real_mount.join("docs"), &mounts_with_nas, root),
            None
        );

        // 软链指向真实挂载卷时保持原路径，继续交给卷分片
        let link_to_mount = root.join("LinkToMount");
        std::os::unix::fs::symlink(&real_mount, &link_to_mount).unwrap();
        assert_eq!(
            resolve_volumes_entry_symlink(&link_to_mount.join("docs"), &mounts_with_nas, root),
            None
        );
    }

    #[test]
    fn test_list_mounted_volumes_fast_skips_uuid_lookup() {
        let fast = list_mounted_volumes_fast();
        assert!(
            fast.iter().all(|m| m.uuid.is_none()),
            "fast mount listing must not invoke getattrlist UUID lookup"
        );
        #[cfg(target_os = "macos")]
        assert!(
            fast.iter().any(|m| m.mount_point == "/"),
            "fast mount listing on macOS must include root mount"
        );
    }

    #[test]
    fn strip_mount_drift_suffix_handles_macos_collision_numbers_only() {
        assert_eq!(strip_mount_drift_suffix("USB-1"), "USB");
        assert_eq!(strip_mount_drift_suffix("NO NAME-2"), "NO NAME");
        assert_eq!(strip_mount_drift_suffix("Backup-99"), "Backup");
        assert_eq!(strip_mount_drift_suffix("Photos-2025"), "Photos-2025");
        assert_eq!(strip_mount_drift_suffix("Disk-01"), "Disk-01");
        assert_eq!(strip_mount_drift_suffix("Disk-0"), "Disk-0");
        assert_eq!(strip_mount_drift_suffix("Disk-100"), "Disk-100");
        assert_eq!(strip_mount_drift_suffix("Disk-v2"), "Disk-v2");
        assert_eq!(strip_mount_drift_suffix("-1"), "-1");
    }

    #[test]
    fn local_fallback_volume_id_stable_across_device_node_and_drift_suffix() {
        let original = VolumeIdentity::LocalFallback {
            fstype: "exfat".into(),
            source: "/dev/disk4s1".into(),
            total_bytes: 64_000_000_000,
            volume_name: "MyUSB".into(),
            subpath: "Docs".into(),
            exact_name_key: false,
        };
        let replugged_drifted = VolumeIdentity::LocalFallback {
            fstype: "ExFAT".into(),
            source: "/dev/disk6s1".into(),
            total_bytes: 64_000_000_000,
            volume_name: "MyUSB-1".into(),
            subpath: "Docs".into(),
            exact_name_key: false,
        };
        assert_eq!(original.volume_id(), replugged_drifted.volume_id());
    }

    #[test]
    fn legacy_volume_filter_fingerprint_is_nonzero_and_reflects_filter_inputs() {
        let base = AppConfig::default();
        let fp_no_fda = legacy_volume_filter_fingerprint(&base, false);
        let fp_fda = legacy_volume_filter_fingerprint(&base, true);
        assert_ne!(fp_no_fda, 0);
        assert_ne!(fp_fda, 0);
        assert_ne!(fp_no_fda, fp_fda);

        let mut edited = base.clone();
        edited.index.exclude.push("custom_excluded_dir".to_string());
        let fp_edited = legacy_volume_filter_fingerprint(&edited, true);
        assert_ne!(fp_edited, 0);
        assert_ne!(fp_edited, fp_fda);
    }

    #[test]
    fn fstype_persistent_journal_and_rotational_device_guards() {
        assert!(fstype_supports_persistent_fsevents_journal("apfs"));
        assert!(fstype_supports_persistent_fsevents_journal("APFS"));
        assert!(fstype_supports_persistent_fsevents_journal("hfs"));
        assert!(!fstype_supports_persistent_fsevents_journal("exfat"));
        assert!(!fstype_supports_persistent_fsevents_journal("msdos"));
        assert!(!fstype_supports_persistent_fsevents_journal("ntfs"));
        assert!(!fstype_supports_persistent_fsevents_journal("smbfs"));
        assert!(!fstype_supports_persistent_fsevents_journal("nfs"));

        // 网络路径、空字符串或不存在的设备名安全保守返回 false
        assert!(!is_rotational_device(""));
        assert!(!is_rotational_device("//nas.local/share"));
        assert!(!is_rotational_device("/dev/disk9999s99"));
    }

    #[test]
    fn policy_root_dedup_preserves_non_shallow_child_under_shallow_app_root() {
        let mut cfg = AppConfig::default();
        cfg.index.index_paths = vec!["/Applications/Utilities".into()];
        cfg.index.index_apps = true;
        let shallow_roots = cfg.resolve_shallow_app_roots();
        assert!(shallow_roots.contains(&PathBuf::from("/Applications")));

        let filter = crate::filter::CompiledFilter::from_config_lexical(&cfg);
        let candidates = vec![
            PathBuf::from("/Applications/Utilities"),
            PathBuf::from("/Applications"),
        ];
        // 策略根去重保留两根，使 filter.include_roots 同时持有浅层 /Applications 与非浅层 Utilities
        let policy_roots =
            deduplicate_primary_policy_roots(&candidates, &shallow_roots, &filter, false);
        assert!(policy_roots.contains(&PathBuf::from("/Applications")));
        assert!(policy_roots.contains(&PathBuf::from("/Applications/Utilities")));

        // 扫描器遍历起点去重继续沿用原 deduplicate_scan_roots：仅从 /Applications 出发遍历一次
        let scan_roots = crate::scanner::deduplicate_scan_roots(&policy_roots, &filter, false);
        assert_eq!(scan_roots, vec![PathBuf::from("/Applications")]);
    }
}
