use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "macos")]
fn component_eq_ci(a: Component<'_>, b: Component<'_>) -> bool {
    match (a, b) {
        (Component::Normal(sa), Component::Normal(sb)) => {
            if sa == sb {
                return true;
            }
            let la = sa.to_string_lossy();
            let lb = sb.to_string_lossy();
            if la.is_ascii() && lb.is_ascii() {
                la.eq_ignore_ascii_case(&lb)
            } else {
                la.to_lowercase() == lb.to_lowercase()
            }
        }
        _ => a == b,
    }
}

/// 纯词法规范化：消解 `.` 与 `..`（不越过根目录），绝不触碰磁盘；空结果返回 `.`。
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir) | Some(Component::ParentDir)
                ) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// 展开开头的 `~` / `~/...`；`home` 为 `None`（无法取得家目录）时返回 `None`，由调用方决定回退策略。
/// 不以 `~` 开头的输入原样返回。
pub fn expand_tilde_with(raw: &str, home: Option<PathBuf>) -> Option<PathBuf> {
    if raw == "~" {
        home
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.map(|h| h.join(rest))
    } else {
        Some(PathBuf::from(raw))
    }
}

/// 解码 `%XX` 转义字节；非法十六进制转义原样保留。UTF-8 合法性由调用方按场景处理。
pub fn percent_decode_bytes(input: &str) -> Vec<u8> {
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (nibble(bytes[i + 1]), nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Compare two paths by components, treating normal segments case-insensitively on macOS.
///
/// Component-level matching avoids UTF-8 byte-vs-char indexing mismatches on non-ASCII paths
/// and respects component boundaries (e.g. `/Volumes/Disk` does not match `/Volumes/Disk2`).
pub fn path_starts_with_ci(path: &Path, prefix: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut path_comps = path.components();
        for p_comp in prefix.components() {
            match path_comps.next() {
                Some(c) if component_eq_ci(c, p_comp) => {}
                _ => return false,
            }
        }
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        path.starts_with(prefix)
    }
}

/// Compare two paths for equality, ignoring ASCII/Unicode case differences on macOS.
pub fn paths_equal_ci(a: &Path, b: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut ac = a.components();
        let mut bc = b.components();
        loop {
            match (ac.next(), bc.next()) {
                (Some(ca), Some(cb)) if component_eq_ci(ca, cb) => {}
                (None, None) => return true,
                _ => return false,
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_ascii_and_boundary_matching() {
        assert!(path_starts_with_ci(
            Path::new("/Volumes/共享盘/项目/报告.pdf"),
            Path::new("/Volumes/共享盘")
        ));
        assert!(path_starts_with_ci(
            Path::new("/Volumes/共享盘"),
            Path::new("/Volumes/共享盘/")
        ));
        assert!(!path_starts_with_ci(
            Path::new("/Volumes/共享盘2/报告.pdf"),
            Path::new("/Volumes/共享盘")
        ));
        assert!(!path_starts_with_ci(
            Path::new("/Volumes/Disk2/file.txt"),
            Path::new("/Volumes/Disk")
        ));
        assert!(path_starts_with_ci(
            Path::new("/Volumes/Foo/bar"),
            Path::new("/")
        ));
        assert!(!path_starts_with_ci(Path::new("relative/path"), Path::new("/")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_case_insensitive_ascii_and_unicode() {
        assert!(path_starts_with_ci(
            Path::new("/Users/张三/文档/notes.md"),
            Path::new("/users/张三")
        ));
        assert!(path_starts_with_ci(
            Path::new("/Users/Café/notes.md"),
            Path::new("/users/café")
        ));
        assert!(paths_equal_ci(
            Path::new("/Volumes/共享盘/"),
            Path::new("/volumes/共享盘")
        ));
        assert!(!paths_equal_ci(
            Path::new("/Volumes/共享盘"),
            Path::new("/Volumes/共享盘2")
        ));
    }
}

#[cfg(test)]
mod shared_helper_tests {
    use super::*;

    #[test]
    fn normalize_lexical_resolves_dots_without_escaping_root() {
        assert_eq!(normalize_lexical(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(normalize_lexical(Path::new("/../x")), PathBuf::from("/x"));
        assert_eq!(normalize_lexical(Path::new("../x")), PathBuf::from("../x"));
        assert_eq!(normalize_lexical(Path::new("")), PathBuf::from("."));
    }

    #[test]
    fn expand_tilde_with_leaves_fallback_to_caller() {
        let home = Some(PathBuf::from("/Users/me"));
        assert_eq!(expand_tilde_with("~", home.clone()), Some(PathBuf::from("/Users/me")));
        assert_eq!(expand_tilde_with("~/a", home.clone()), Some(PathBuf::from("/Users/me/a")));
        assert_eq!(expand_tilde_with("~other", home), Some(PathBuf::from("~other")));
        assert_eq!(expand_tilde_with("~/a", None), None);
        assert_eq!(expand_tilde_with("/abs", None), Some(PathBuf::from("/abs")));
    }

    #[test]
    fn percent_decode_keeps_invalid_escapes() {
        assert_eq!(percent_decode_bytes("a%20b"), b"a b");
        assert_eq!(percent_decode_bytes("100%zz"), b"100%zz");
        assert_eq!(percent_decode_bytes("%E4%B8%AD"), "中".as_bytes());
    }
}
