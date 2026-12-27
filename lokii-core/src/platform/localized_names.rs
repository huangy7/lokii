use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use crate::string_pool::find_ascii_ignore_case;

const MAX_PLIST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 2_048;

/// 单个应用包或顶层系统目录对应的本地化展示名与检索别名集合。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LocalizedAliasSet {
    /// 首选展示名（例如 `"微信"`、`"备忘录"`、`"桌面"`）；无非冗余别名时为 `None`。
    pub(crate) display_name: Option<String>,
    /// 去重后的可检索别名集合，按展示优先级排序（首选展示名排在首位）。
    pub(crate) aliases: Vec<String>,
}

static APP_ALIAS_CACHE: OnceLock<Mutex<HashMap<(String, u64), LocalizedAliasSet>>> =
    OnceLock::new();

fn app_alias_cache() -> &'static Mutex<HashMap<(String, u64), LocalizedAliasSet>> {
    APP_ALIAS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn strip_app_suffix(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".app") {
        &s[..bytes.len() - 4]
    } else {
        s
    }
}

/// 清理以 `.app` 结尾的冗余扩展名后缀，并将明显与磁盘包名等价或已被 ASCII 词干包含的候选剔除。
fn normalize_candidate(raw: &str, disk_name: &str, disk_stem: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned = strip_app_suffix(trimmed).trim();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.eq_ignore_ascii_case(disk_name) || cleaned.eq_ignore_ascii_case(disk_stem) {
        return None;
    }
    let cleaned_fold = crate::cjk::fold_cow(cleaned);
    let stem_fold = crate::cjk::fold_cow(disk_stem);
    if cleaned_fold.as_ref() == stem_fold.as_ref() {
        return None;
    }
    if cleaned.is_ascii()
        && disk_stem.is_ascii()
        && find_ascii_ignore_case(disk_stem.as_bytes(), cleaned.as_bytes()).is_some()
    {
        return None;
    }
    Some(cleaned.to_owned())
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.iter().any(|existing| existing == &value) {
        list.push(value);
    }
}

fn read_bounded_file(path: &Path) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_PLIST_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    file.take(MAX_PLIST_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_PLIST_BYTES {
        return None;
    }
    Some(buf)
}

#[cfg(target_os = "macos")]
mod macos_cf {
    use fsevent_sys::core_foundation as cf;
    use std::ffi::CStr;
    use std::os::raw::c_char;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;

    type CFTypeID = usize;
    type CFOptionFlags = usize;
    type Boolean = u8;

    const K_CF_PROPERTY_LIST_IMMUTABLE: CFOptionFlags = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFURLLocalizedNameKey: cf::CFRef;

        fn CFGetTypeID(cf: cf::CFRef) -> CFTypeID;
        fn CFDictionaryGetTypeID() -> CFTypeID;
        fn CFDictionaryGetValue(dict: cf::CFRef, key: cf::CFRef) -> cf::CFRef;
        fn CFStringGetTypeID() -> CFTypeID;
        fn CFStringCreateWithBytes(
            alloc: cf::CFAllocatorRef,
            bytes: *const u8,
            num_bytes: cf::CFIndex,
            encoding: u32,
            is_external_representation: Boolean,
        ) -> cf::CFRef;
        fn CFStringGetLength(string: cf::CFRef) -> cf::CFIndex;
        fn CFStringGetMaximumSizeForEncoding(length: cf::CFIndex, encoding: u32) -> cf::CFIndex;
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: cf::CFAllocatorRef,
            buffer: *const u8,
            buf_len: cf::CFIndex,
            is_directory: Boolean,
        ) -> cf::CFRef;
        fn CFURLCopyResourcePropertyForKey(
            url: cf::CFRef,
            key: cf::CFRef,
            property_value_type_ref_ptr: *mut cf::CFRef,
            error: *mut cf::CFRef,
        ) -> Boolean;
        fn CFDataCreate(
            allocator: cf::CFAllocatorRef,
            bytes: *const u8,
            length: cf::CFIndex,
        ) -> cf::CFRef;
        fn CFPropertyListCreateWithData(
            allocator: cf::CFAllocatorRef,
            data: cf::CFRef,
            options: CFOptionFlags,
            format: *mut isize,
            error: *mut cf::CFRef,
        ) -> cf::CFRef;
    }

    struct OwnedCfRef(cf::CFRef);

    impl OwnedCfRef {
        unsafe fn from_owned(ptr: cf::CFRef) -> Option<Self> {
            (!ptr.is_null()).then(|| Self(ptr))
        }

        fn as_ptr(&self) -> cf::CFRef {
            self.0
        }
    }

    impl Drop for OwnedCfRef {
        fn drop(&mut self) {
            unsafe { cf::CFRelease(self.0) };
        }
    }

    unsafe fn make_cf_string(s: &str) -> Option<OwnedCfRef> {
        let ptr = CFStringCreateWithBytes(
            cf::kCFAllocatorDefault,
            s.as_ptr(),
            s.len() as cf::CFIndex,
            cf::kCFStringEncodingUTF8,
            0,
        );
        OwnedCfRef::from_owned(ptr)
    }

    unsafe fn cf_string_to_rust(str_ref: cf::CFRef) -> Option<String> {
        if str_ref.is_null() || CFGetTypeID(str_ref) != CFStringGetTypeID() {
            return None;
        }
        const STACK_CAP: usize = 512;
        let mut stack_buf = [0u8; STACK_CAP];
        if cf::CFStringGetCString(
            str_ref,
            stack_buf.as_mut_ptr() as *mut c_char,
            STACK_CAP as cf::CFIndex,
            cf::kCFStringEncodingUTF8,
        ) {
            let bytes = CStr::from_bytes_until_nul(&stack_buf).ok()?.to_bytes();
            return Some(String::from_utf8_lossy(bytes).into_owned());
        }
        let capacity = CFStringGetMaximumSizeForEncoding(
            CFStringGetLength(str_ref),
            cf::kCFStringEncodingUTF8,
        ) + 1;
        if capacity <= 0 {
            return None;
        }
        let mut heap_buf = vec![0u8; capacity as usize];
        if !cf::CFStringGetCString(
            str_ref,
            heap_buf.as_mut_ptr() as *mut c_char,
            capacity,
            cf::kCFStringEncodingUTF8,
        ) {
            return None;
        }
        let bytes = CStr::from_bytes_until_nul(&heap_buf).ok()?.to_bytes();
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    pub(super) fn localized_display_name_from_os(path: &Path) -> Option<String> {
        let bytes = path.as_os_str().as_bytes();
        if bytes.is_empty() {
            return None;
        }
        unsafe {
            let url = OwnedCfRef::from_owned(CFURLCreateFromFileSystemRepresentation(
                cf::kCFAllocatorDefault,
                bytes.as_ptr(),
                bytes.len() as cf::CFIndex,
                1,
            ))?;
            let mut prop: cf::CFRef = ptr::null_mut();
            let ok = CFURLCopyResourcePropertyForKey(
                url.as_ptr(),
                kCFURLLocalizedNameKey,
                &mut prop,
                ptr::null_mut(),
            );
            if ok == 0 || prop.is_null() {
                return None;
            }
            let prop_ref = OwnedCfRef::from_owned(prop)?;
            cf_string_to_rust(prop_ref.as_ptr())
        }
    }

    pub(super) fn parse_plist_dict_bundle_names(
        data: &[u8],
        nested_langs: Option<&[&str]>,
    ) -> Vec<(Option<String>, Option<String>)> {
        if data.is_empty() {
            return Vec::new();
        }
        unsafe {
            let Some(cf_data) = OwnedCfRef::from_owned(CFDataCreate(
                cf::kCFAllocatorDefault,
                data.as_ptr(),
                data.len() as cf::CFIndex,
            )) else {
                return Vec::new();
            };
            let Some(plist) = OwnedCfRef::from_owned(CFPropertyListCreateWithData(
                cf::kCFAllocatorDefault,
                cf_data.as_ptr(),
                K_CF_PROPERTY_LIST_IMMUTABLE,
                ptr::null_mut(),
                ptr::null_mut(),
            )) else {
                return Vec::new();
            };
            if CFGetTypeID(plist.as_ptr()) != CFDictionaryGetTypeID() {
                return Vec::new();
            }
            let Some(key_disp) = make_cf_string("CFBundleDisplayName") else {
                return Vec::new();
            };
            let Some(key_name) = make_cf_string("CFBundleName") else {
                return Vec::new();
            };

            let read_pair = |dict: cf::CFRef| -> (Option<String>, Option<String>) {
                let disp = cf_string_to_rust(CFDictionaryGetValue(dict, key_disp.as_ptr()));
                let name = cf_string_to_rust(CFDictionaryGetValue(dict, key_name.as_ptr()));
                (disp, name)
            };

            match nested_langs {
                Some(langs) => {
                    let mut out = Vec::new();
                    for lang in langs {
                        let Some(lang_key) = make_cf_string(lang) else {
                            continue;
                        };
                        let sub = CFDictionaryGetValue(plist.as_ptr(), lang_key.as_ptr());
                        if !sub.is_null() && CFGetTypeID(sub) == CFDictionaryGetTypeID() {
                            let pair = read_pair(sub);
                            if pair.0.is_some() || pair.1.is_some() {
                                out.push(pair);
                            }
                        }
                    }
                    out
                }
                None => {
                    let pair = read_pair(plist.as_ptr());
                    if pair.0.is_some() || pair.1.is_some() {
                        vec![pair]
                    } else {
                        Vec::new()
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod macos_cf {
    use std::path::Path;

    pub(super) fn localized_display_name_from_os(_path: &Path) -> Option<String> {
        None
    }

    pub(super) fn parse_plist_dict_bundle_names(
        _data: &[u8],
        _nested_langs: Option<&[&str]>,
    ) -> Vec<(Option<String>, Option<String>)> {
        Vec::new()
    }
}

const LOCTABLE_ZH_HANS_LANGS: &[&str] = &[
    "zh_CN~mac",
    "zh-Hans~mac",
    "zh_CN",
    "zh-Hans",
    "zh_Hans",
];
const LOCTABLE_OTHER_LANGS: &[&str] = &[
    "zh_TW~mac",
    "zh_HK~mac",
    "zh-Hant~mac",
    "zh_TW",
    "zh_HK",
    "zh-Hant",
    "en~mac",
    "en",
    "en_US",
];
const LPROJ_ZH_HANS_DIRS: &[&str] = &[
    "zh-Hans.lproj",
    "zh_CN.lproj",
    "zh-Hans-CN.lproj",
    "Simplified Chinese.lproj",
];
const LPROJ_OTHER_DIRS: &[&str] = &[
    "zh-Hant.lproj",
    "zh_TW.lproj",
    "zh_HK.lproj",
    "en.lproj",
    "Base.lproj",
];

/// 提取单个 `.app` 包的本地化名称集合（优先利用 `InfoPlist.loctable`、`*.lproj/InfoPlist.strings` 与 `Info.plist`）。
pub(crate) fn extract_app_localized_names(path: &Path, disk_name: &str) -> LocalizedAliasSet {
    let disk_stem = strip_app_suffix(disk_name);

    let os_name = macos_cf::localized_display_name_from_os(path)
        .and_then(|raw| normalize_candidate(&raw, disk_name, disk_stem));

    let mut zh_hans_aliases = Vec::new();
    let mut other_aliases = Vec::new();

    let mut collect_pairs = |pairs: Vec<(Option<String>, Option<String>)>, is_zh_hans: bool| {
        for (disp, name) in pairs {
            for candidate in [disp, name].into_iter().flatten() {
                if let Some(norm) = normalize_candidate(&candidate, disk_name, disk_stem) {
                    if is_zh_hans {
                        push_unique(&mut zh_hans_aliases, norm);
                    } else {
                        push_unique(&mut other_aliases, norm);
                    }
                }
            }
        }
    };

    let contents_dir = path.join("Contents");
    let resources_dir = contents_dir.join("Resources");

    // 1. 现代系统及多语言包普遍使用二进制 InfoPlist.loctable
    let loctable_path = resources_dir.join("InfoPlist.loctable");
    if let Some(data) = read_bounded_file(&loctable_path) {
        collect_pairs(
            macos_cf::parse_plist_dict_bundle_names(&data, Some(LOCTABLE_ZH_HANS_LANGS)),
            true,
        );
        collect_pairs(
            macos_cf::parse_plist_dict_bundle_names(&data, Some(LOCTABLE_OTHER_LANGS)),
            false,
        );
    }

    // 2. 传统 *.lproj/InfoPlist.strings（支持二进制 plist、XML plist 与 OpenStep 文本）
    for lproj in LPROJ_ZH_HANS_DIRS {
        let sf = resources_dir.join(lproj).join("InfoPlist.strings");
        if let Some(data) = read_bounded_file(&sf) {
            collect_pairs(macos_cf::parse_plist_dict_bundle_names(&data, None), true);
        }
    }
    for lproj in LPROJ_OTHER_DIRS {
        let sf = resources_dir.join(lproj).join("InfoPlist.strings");
        if let Some(data) = read_bounded_file(&sf) {
            collect_pairs(macos_cf::parse_plist_dict_bundle_names(&data, None), false);
        }
    }

    // 3. 兜底读取 Contents/Info.plist 中的 CFBundleDisplayName / CFBundleName
    let info_plist_path = contents_dir.join("Info.plist");
    if let Some(data) = read_bounded_file(&info_plist_path) {
        collect_pairs(macos_cf::parse_plist_dict_bundle_names(&data, None), false);
    }

    let preferred = os_name
        .clone()
        .or_else(|| zh_hans_aliases.first().cloned())
        .or_else(|| other_aliases.first().cloned());

    let Some(display_name) = preferred else {
        return LocalizedAliasSet::default();
    };

    let mut aliases = Vec::new();
    push_unique(&mut aliases, display_name.clone());
    for item in zh_hans_aliases {
        push_unique(&mut aliases, item);
    }
    if let Some(os) = os_name {
        push_unique(&mut aliases, os);
    }
    for item in other_aliases {
        push_unique(&mut aliases, item);
    }

    LocalizedAliasSet {
        display_name: Some(display_name),
        aliases,
    }
}

/// 带进程级只读缓存的应用本地化名提取入口（以规范路径 + 目录 mtime 作为缓存键）。
pub(crate) fn extract_app_localized_names_cached(
    path: &Path,
    disk_name: &str,
    modified: u64,
) -> LocalizedAliasSet {
    let key = (path.to_string_lossy().into_owned(), modified);
    {
        let cache = app_alias_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
    }

    let extracted = extract_app_localized_names(path, disk_name);

    let mut cache = app_alias_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, extracted.clone());
    extracted
}

struct SystemDirSpec {
    disk_name: &'static str,
    home_relative: bool,
    default_zh: &'static str,
    aliases: &'static [&'static str],
}

const SYSTEM_DIR_SPECS: &[SystemDirSpec] = &[
    SystemDirSpec {
        disk_name: "Desktop",
        home_relative: true,
        default_zh: "桌面",
        aliases: &["桌面"],
    },
    SystemDirSpec {
        disk_name: "Documents",
        home_relative: true,
        default_zh: "文稿",
        aliases: &["文稿", "文档", "我的文档"],
    },
    SystemDirSpec {
        disk_name: "Downloads",
        home_relative: true,
        default_zh: "下载",
        aliases: &["下载"],
    },
    SystemDirSpec {
        disk_name: "Pictures",
        home_relative: true,
        default_zh: "图片",
        aliases: &["图片"],
    },
    SystemDirSpec {
        disk_name: "Movies",
        home_relative: true,
        default_zh: "影片",
        aliases: &["影片", "视频"],
    },
    SystemDirSpec {
        disk_name: "Music",
        home_relative: true,
        default_zh: "音乐",
        aliases: &["音乐"],
    },
    SystemDirSpec {
        disk_name: "Public",
        home_relative: true,
        default_zh: "公共",
        aliases: &["公共"],
    },
    SystemDirSpec {
        disk_name: "Library",
        home_relative: true,
        default_zh: "资源库",
        aliases: &["资源库"],
    },
    SystemDirSpec {
        disk_name: "Applications",
        home_relative: false,
        default_zh: "应用程序",
        aliases: &["应用程序"],
    },
    SystemDirSpec {
        disk_name: "Users",
        home_relative: false,
        default_zh: "用户",
        aliases: &["用户"],
    },
];

/// O(1) 判断唯一名是否属于受支持的顶层系统目录候选名（避免遍历非目标目录）。
#[inline]
pub(crate) fn is_system_dir_candidate_name(name: &str) -> bool {
    matches!(
        name,
        "Desktop"
            | "Documents"
            | "Downloads"
            | "Pictures"
            | "Movies"
            | "Music"
            | "Public"
            | "Library"
            | "Applications"
            | "Users"
    )
}

/// 返回系统目录规格表匹配项（纯路径比对，不在索引读锁内触发磁盘或 Finder 查询）。
fn find_system_dir_spec(
    path: &Path,
    disk_name: &str,
    home_dir: Option<&Path>,
) -> Option<&'static SystemDirSpec> {
    let spec = SYSTEM_DIR_SPECS
        .iter()
        .find(|spec| spec.disk_name == disk_name)?;
    let matches_path = if spec.home_relative {
        home_dir.is_some_and(|home| home.join(spec.disk_name) == path)
    } else {
        Path::new("/").join(spec.disk_name) == path
    };
    matches_path.then_some(spec)
}

/// 纯内存判断路径是否精确命中受支持的 `$HOME` 顶层系统目录或 `/Applications`、`/Users`。
#[inline]
pub(crate) fn is_supported_system_dir_path(
    path: &Path,
    disk_name: &str,
    home_dir: Option<&Path>,
) -> bool {
    find_system_dir_spec(path, disk_name, home_dir).is_some()
}

/// 若路径精确命中 `$HOME` 顶层系统目录或 `/Applications`、`/Users`，提取其中文与系统显示别名。
pub(crate) fn extract_system_dir_localized_names(
    path: &Path,
    disk_name: &str,
    home_dir: Option<&Path>,
) -> Option<LocalizedAliasSet> {
    let spec = find_system_dir_spec(path, disk_name, home_dir)?;

    let os_name = macos_cf::localized_display_name_from_os(path)
        .and_then(|raw| normalize_candidate(&raw, disk_name, disk_name));

    let display_name = os_name
        .clone()
        .unwrap_or_else(|| spec.default_zh.to_owned());
    let mut aliases = Vec::new();
    push_unique(&mut aliases, display_name.clone());
    for &alias in spec.aliases {
        push_unique(&mut aliases, alias.to_owned());
    }
    if let Some(os) = os_name {
        push_unique(&mut aliases, os);
    }

    Some(LocalizedAliasSet {
        display_name: Some(display_name),
        aliases,
    })
}

/// 本地化名称解析接缝：隔离 CoreFoundation 资源查询、进程缓存与宿主机家目录依赖，
/// 便于生产路径与确定性单测各自提供独立实现。
pub(crate) trait LocalizedNameResolver {
    fn home_dir(&self) -> Option<&Path>;
    fn resolve_app(&self, path: &Path, disk_name: &str, modified: u64) -> LocalizedAliasSet;
    fn resolve_system_dir(&self, path: &Path, disk_name: &str) -> Option<LocalizedAliasSet>;
}

/// 生产环境本地化名称解析适配器：统一获取当前用户家目录并委托系统资源与缓存提取。
pub(crate) struct SystemLocalizedNameResolver {
    home_dir: Option<std::path::PathBuf>,
}

impl SystemLocalizedNameResolver {
    pub(crate) fn new() -> Self {
        Self {
            home_dir: dirs::home_dir(),
        }
    }
}

impl Default for SystemLocalizedNameResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalizedNameResolver for SystemLocalizedNameResolver {
    fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    fn resolve_app(&self, path: &Path, disk_name: &str, modified: u64) -> LocalizedAliasSet {
        extract_app_localized_names_cached(path, disk_name, modified)
    }

    fn resolve_system_dir(&self, path: &Path, disk_name: &str) -> Option<LocalizedAliasSet> {
        extract_system_dir_localized_names(path, disk_name, self.home_dir.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(target_os = "macos")]
    #[test]
    fn skips_malformed_strings_and_keeps_valid_bundle_names() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Example.app");
        let localized = app.join("Contents/Resources/zh_CN.lproj");
        fs::create_dir_all(&localized).unwrap();
        fs::write(localized.join("InfoPlist.strings"), b"{ CFBundleName = ").unwrap();
        fs::write(
            app.join("Contents/Info.plist"),
            r#"{ CFBundleDisplayName = "示例应用"; }"#,
        )
        .unwrap();

        let names = extract_app_localized_names(&app, "Example.app");
        assert!(names.aliases.iter().any(|name| name == "示例应用"));
    }

    #[test]
    fn extracts_openstep_strings_and_info_plist_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("WeChat.app");
        let res = app.join("Contents/Resources");
        fs::create_dir_all(res.join("zh-Hans.lproj")).unwrap();
        fs::create_dir_all(res.join("en.lproj")).unwrap();

        fs::write(
            app.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDisplayName</key>
    <string>WeChat</string>
    <key>CFBundleName</key>
    <string>WeChat</string>
</dict>
</plist>"#,
        )
        .unwrap();
        fs::write(
            res.join("zh-Hans.lproj/InfoPlist.strings"),
            "\"CFBundleDisplayName\" = \"微信\";\n\"CFBundleName\" = \"微信\";\n",
        )
        .unwrap();
        fs::write(
            res.join("en.lproj/InfoPlist.strings"),
            "CFBundleDisplayName = \"WeChat\";\n",
        )
        .unwrap();

        let extracted = extract_app_localized_names(&app, "WeChat.app");
        assert_eq!(extracted.display_name.as_deref(), Some("微信"));
        assert_eq!(extracted.aliases, vec!["微信"]);
    }

    #[test]
    fn extracts_xml_loctable_and_skips_ascii_substrings() {
        let dir = tempfile::tempdir().unwrap();
        let lark = dir.path().join("Lark.app");
        let lark_res = lark.join("Contents/Resources");
        fs::create_dir_all(&lark_res).unwrap();
        fs::write(
            lark_res.join("InfoPlist.loctable"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>zh_CN</key>
    <dict>
        <key>CFBundleDisplayName</key>
        <string>飞书</string>
    </dict>
    <key>zh_HK</key>
    <dict>
        <key>CFBundleDisplayName</key>
        <string>飛書</string>
    </dict>
    <key>en</key>
    <dict>
        <key>CFBundleDisplayName</key>
        <string>Feishu</string>
    </dict>
</dict>
</plist>"#,
        )
        .unwrap();

        let extracted = extract_app_localized_names(&lark, "Lark.app");
        assert_eq!(extracted.display_name.as_deref(), Some("飞书"));
        assert_eq!(extracted.aliases, vec!["飞书", "飛書", "Feishu"]);

        let vscode = dir.path().join("Visual Studio Code.app");
        fs::create_dir_all(vscode.join("Contents")).unwrap();
        fs::write(
            vscode.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Code</string>
</dict>
</plist>"#,
        )
        .unwrap();
        let vscode_extracted = extract_app_localized_names(&vscode, "Visual Studio Code.app");
        assert_eq!(vscode_extracted, LocalizedAliasSet::default());
    }

    #[test]
    fn matches_only_exact_top_level_system_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let desktop = home.join("Desktop");
        let docs = home.join("Documents");
        let nested_desktop = home.join("Work/Desktop");
        fs::create_dir_all(&desktop).unwrap();
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&nested_desktop).unwrap();

        let desktop_aliases =
            extract_system_dir_localized_names(&desktop, "Desktop", Some(&home)).unwrap();
        assert_eq!(desktop_aliases.display_name.as_deref(), Some("桌面"));
        assert!(desktop_aliases.aliases.contains(&"桌面".to_string()));

        let docs_aliases =
            extract_system_dir_localized_names(&docs, "Documents", Some(&home)).unwrap();
        assert_eq!(docs_aliases.display_name.as_deref(), Some("文稿"));
        assert_eq!(docs_aliases.aliases, vec!["文稿", "文档", "我的文档"]);

        assert!(
            extract_system_dir_localized_names(&nested_desktop, "Desktop", Some(&home)).is_none()
        );
        assert!(
            extract_system_dir_localized_names(
                Path::new("/Applications"),
                "Applications",
                Some(&home)
            )
            .is_some()
        );
    }
}
