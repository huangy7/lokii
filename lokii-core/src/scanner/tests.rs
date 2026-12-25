use super::*;
use std::fs;
use tempfile::Builder;

fn make_progress() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

fn make_temp_dir() -> tempfile::TempDir {
    Builder::new().prefix("lokii_test_").tempdir().unwrap()
}

#[test]
fn access_resolution_respects_physical_parents_protection_and_link_limits() {
    use std::os::unix::fs::symlink;

    let tmp = make_temp_dir();
    let root = tmp.path().canonicalize().unwrap();
    let deep = root.join("target/deep");
    let sibling = root.join("target/sibling");
    fs::create_dir_all(&deep).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    symlink(&deep, root.join("link")).unwrap();
    symlink("target/deep", root.join("relative")).unwrap();
    symlink("loop_second", root.join("loop_first")).unwrap();
    symlink("loop_first", root.join("loop_second")).unwrap();

    for path in [
        "target/deep/../sibling",
        "link/../sibling",
        "relative/../sibling",
    ] {
        assert_eq!(
            resolve_path_for_access(&root.join(path), &[]),
            PathResolution::Resolved(sibling.clone())
        );
    }
    assert_eq!(
        resolve_path_for_access(&root.join("link"), &[]),
        PathResolution::Resolved(deep)
    );
    assert_eq!(
        resolve_path_for_access(&root.join("link/../sibling"), &[sibling]),
        PathResolution::Protected
    );
    let absent = root.join("absent");
    symlink(&absent, root.join("dangling")).unwrap();
    assert_eq!(
        resolve_path_for_access(&root.join("dangling/sub"), &[]),
        PathResolution::Missing
    );
    assert_eq!(
        resolve_path_for_access(&root.join("dangling/sub"), &[absent]),
        PathResolution::Protected
    );
    assert_eq!(
        resolve_path_for_access(&root.join("loop_first"), &[]),
        PathResolution::SymlinkLoop
    );
    fs::write(root.join("file"), "not a directory").unwrap();
    assert_eq!(
        resolve_path_for_access(&root.join("file/../target"), &[]),
        PathResolution::Missing
    );
}

#[test]
fn access_resolution_distinguishes_permission_denied_from_missing() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let tmp = make_temp_dir();
    let locked = tmp.path().join("locked");
    fs::create_dir(&locked).unwrap();
    let file = locked.join("note.txt");
    fs::write(&file, "text").unwrap();
    let permissions = fs::metadata(&locked).unwrap().permissions();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let resolution = resolve_path_for_access(&file, &[]);
    fs::set_permissions(&locked, permissions).unwrap();

    assert_eq!(resolution, PathResolution::Inaccessible);
}

#[test]
fn test_scan_basic() {
    let tmp = make_temp_dir();
    fs::write(tmp.path().join("file1.txt"), "hello").unwrap();
    fs::write(tmp.path().join("file2.rs"), "fn main() {}").unwrap();
    fs::write(tmp.path().join("file3.md"), "# README").unwrap();

    let progress = make_progress();
    let entries = scan_directories(
        &[tmp.path().to_path_buf()],
        dummy_filter(),
        true, // include hidden so we don't filter anything
        progress.clone(),
    );

    // Should have the root dir + 3 files = 4, or just 3 files
    // Scanner includes the root directory entry
    assert!(
        entries.len() >= 3,
        "Expected at least 3 entries, got {}",
        entries.len()
    );

    // Verify entries have non-empty names and paths
    for entry in &entries {
        assert!(!entry.name.is_empty());
        assert!(!entry.path.is_empty());
    }

    // Verify specific files exist
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"file1.txt"));
    assert!(names.contains(&"file2.rs"));
    assert!(names.contains(&"file3.md"));
}

#[test]
fn test_scan_exclude_dir() {
    let tmp = make_temp_dir();
    fs::create_dir_all(tmp.path().join("node_modules/pkg")).unwrap();
    fs::write(
        tmp.path().join("node_modules/pkg/index.js"),
        "module.exports = {}",
    )
    .unwrap();
    fs::write(tmp.path().join("app.rs"), "fn main() {}").unwrap();

    let progress = make_progress();
    let entries = scan_directories(&[tmp.path().to_path_buf()], dummy_filter(), true, progress);

    // No entry should contain "node_modules" in its path
    for entry in &entries {
        assert!(
            !entry.path.contains("node_modules"),
            "Found excluded directory in results: {}",
            entry.path
        );
    }

    // app.rs should be present
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"app.rs"));
}

#[test]
fn test_scan_package_dir_is_shallow_container() {
    let tmp = make_temp_dir();
    fs::create_dir_all(tmp.path().join("Demo.app/Resources")).unwrap();
    fs::write(tmp.path().join("Demo.app/Resources/tool"), "bin").unwrap();
    fs::write(tmp.path().join("Demo.app/Info.plist"), "plist").unwrap();
    fs::write(tmp.path().join("notes.txt"), "hello").unwrap();

    let scan = |shallow_root: bool, index_apps: bool| {
        let mut config = crate::config::AppConfig::default();
        config.index.index_paths = vec![tmp.path().to_string_lossy().into_owned()];
        config.index.index_apps = index_apps;
        let filter = if shallow_root {
            let snap = crate::scope_diff::PrimaryScopeSnapshot {
                schema_version: crate::scope_diff::PRIMARY_SCOPE_SCHEMA_VERSION,
                filter_rules_version: crate::scope_diff::FILTER_RULES_VERSION,
                primary_roots: vec![tmp.path().to_string_lossy().into_owned()],
                shallow_app_roots: vec![tmp.path().to_string_lossy().into_owned()],
                excluded_mount_roots: vec![],
                exclude_paths: vec![],
                exclude: config.index.exclude.clone(),
                exclude_globs: vec![],
                include_hidden: true,
                exclude_sensitive: true,
                sensitive_names: config.index.sensitive_names.clone(),
                has_fda: true,
                granted_protected_dirs: vec![],
            };
            crate::filter::CompiledFilter::from_primary_snapshot(&snap)
        } else {
            crate::filter::CompiledFilter::from_config(&config)
        };
        scan_directories(
            &[tmp.path().to_path_buf()],
            std::sync::Arc::new(filter),
            true,
            make_progress(),
        )
    };

    // 用户显式根（无论 index_apps 开关状态）：应用包按常规规则递归
    let names_off: Vec<String> = scan(false, false).iter().map(|e| e.name.clone()).collect();
    assert!(names_off.contains(&"Info.plist".to_string()));
    assert!(names_off.contains(&"tool".to_string()));

    let names_explicit_on: Vec<String> =
        scan(false, true).iter().map(|e| e.name.clone()).collect();
    assert!(names_explicit_on.contains(&"Info.plist".to_string()));
    assert!(names_explicit_on.contains(&"tool".to_string()));

    // 浅层应用根：包目录自身收录，内部整棵不扫
    let names_shallow: Vec<String> = scan(true, true).iter().map(|e| e.name.clone()).collect();
    assert!(
        names_shallow.contains(&"Demo.app".to_string()),
        "包目录自身应被收录"
    );
    assert!(
        !names_shallow.contains(&"Info.plist".to_string()),
        "包内文件不应被收录"
    );
    assert!(
        !names_shallow.contains(&"Resources".to_string()),
        "包内目录不应被收录"
    );
    assert!(names_shallow.contains(&"notes.txt".to_string()));
}

#[test]
fn test_scan_hidden_files_excluded() {
    let tmp = make_temp_dir();
    fs::write(tmp.path().join(".hidden"), "secret").unwrap();
    fs::write(tmp.path().join("visible"), "public").unwrap();

    let progress = make_progress();
    let entries = scan_directories(
        &[tmp.path().to_path_buf()],
        dummy_filter(),
        false, // exclude hidden
        progress,
    );

    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"visible"), "visible file should be present");
    assert!(
        !names.contains(&".hidden"),
        ".hidden file should be excluded"
    );
}

#[test]
fn test_scan_hidden_files_included() {
    let tmp = make_temp_dir();
    fs::write(tmp.path().join(".hidden"), "secret").unwrap();
    fs::write(tmp.path().join("visible"), "public").unwrap();

    let progress = make_progress();
    let entries = scan_directories(
        &[tmp.path().to_path_buf()],
        dummy_filter(),
        true, // include hidden
        progress,
    );

    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"visible"), "visible file should be present");
    assert!(
        names.contains(&".hidden"),
        ".hidden file should be included"
    );
}

#[test]
fn test_scan_progress_counter() {
    let tmp = make_temp_dir();
    fs::write(tmp.path().join("a.txt"), "a").unwrap();
    fs::write(tmp.path().join("b.txt"), "b").unwrap();

    let progress = make_progress();
    let _entries = scan_directories(
        &[tmp.path().to_path_buf()],
        dummy_filter(),
        true,
        progress.clone(),
    );

    assert!(
        progress.load(Ordering::Relaxed) > 0,
        "Progress counter should be > 0"
    );
}

#[test]
fn test_scan_nonexistent_path() {
    let progress = make_progress();
    let entries = scan_directories(
        &[PathBuf::from("/nonexistent/path/that/does/not/exist")],
        dummy_filter(),
        true,
        progress,
    );
    assert!(
        entries.is_empty(),
        "Scanning nonexistent path should return empty"
    );
}

#[test]
fn test_scan_file_entry_correctness() {
    let tmp = make_temp_dir();
    let subdir = tmp.path().join("subdir");
    fs::create_dir(&subdir).unwrap();
    fs::write(subdir.join("test.txt"), "content").unwrap();

    let progress = make_progress();
    let entries = scan_directories(&[tmp.path().to_path_buf()], dummy_filter(), true, progress);

    // Find the test.txt entry
    let test_entry = entries.iter().find(|e| e.name == "test.txt");
    assert!(test_entry.is_some(), "test.txt should be in results");
    let test_entry = test_entry.unwrap();
    assert!(!test_entry.is_dir);
    assert_eq!(test_entry.size, 7); // "content" is 7 bytes
    assert!(test_entry.modified > 0);
    assert!(test_entry.path.ends_with("test.txt"));
    assert_eq!(test_entry.extension, "txt");

    // Find the subdir entry
    let dir_entry = entries.iter().find(|e| e.name == "subdir");
    assert!(dir_entry.is_some(), "subdir should be in results");
    assert!(dir_entry.unwrap().is_dir);
    assert_eq!(dir_entry.unwrap().extension, "");
}

#[test]
fn test_scan_extension_extraction() {
    let tmp = make_temp_dir();
    fs::write(tmp.path().join("test.rs"), "fn main() {}").unwrap();
    fs::write(tmp.path().join("report.PDF"), "pdf content").unwrap();
    fs::write(tmp.path().join("Makefile"), "all:").unwrap();
    fs::create_dir(tmp.path().join("mydir")).unwrap();

    let progress = make_progress();
    let entries = scan_directories(&[tmp.path().to_path_buf()], dummy_filter(), true, progress);

    let rs_entry = entries.iter().find(|e| e.name == "test.rs").unwrap();
    assert_eq!(rs_entry.extension, "rs");

    let pdf_entry = entries.iter().find(|e| e.name == "report.PDF").unwrap();
    assert_eq!(pdf_entry.extension, "pdf"); // lowercased

    let makefile_entry = entries.iter().find(|e| e.name == "Makefile").unwrap();
    assert_eq!(makefile_entry.extension, ""); // no extension

    let dir_entry = entries.iter().find(|e| e.name == "mydir").unwrap();
    assert_eq!(dir_entry.extension, ""); // directories have no extension
}

#[test]
fn test_deduplicate_scan_roots() {
    let tmp = make_temp_dir();
    let parent = tmp.path().join("parent");
    let child = parent.join("child");
    let blocked_parent = tmp.path().join("blocked_parent");
    let blocked_library = blocked_parent.join("Library");
    let pierced_sub = blocked_library.join("PiercedSub");

    fs::create_dir_all(&child).unwrap();
    fs::create_dir_all(&pierced_sub).unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.index_paths = vec![
        parent.to_string_lossy().to_string(),
        child.to_string_lossy().to_string(),
        blocked_parent.to_string_lossy().to_string(),
        pierced_sub.to_string_lossy().to_string(),
    ];
    config.index.exclude_paths = vec![blocked_library.to_string_lossy().to_string()];

    let filter = crate::filter::CompiledFilter::from_config(&config);

    let input_roots = vec![
        parent.clone(),
        child.clone(),
        blocked_parent.clone(),
        pierced_sub.clone(),
    ];
    let deduplicated = deduplicate_scan_roots(&input_roots, &filter, false);

    // child 完全被 parent 覆盖且中间无排除阻断，应被去重
    assert!(deduplicated.contains(&parent));
    assert!(!deduplicated.contains(&child));

    // pierced_sub 虽在 blocked_parent 下，但中间存在 blocked_library 排除剪枝，必须保留独立扫描
    assert!(deduplicated.contains(&blocked_parent));
    assert!(deduplicated.contains(&pierced_sub));
}

#[test]
fn test_deduplicate_scan_roots_preserves_explicit_hidden_roots_when_hidden_excluded() {
    let tmp = make_temp_dir();
    let home = tmp.path().join("home");
    let dot_config = home.join(".config");
    let nvim = dot_config.join("nvim");

    fs::create_dir_all(&nvim).unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.index_paths = vec![
        home.to_string_lossy().to_string(),
        nvim.to_string_lossy().to_string(),
    ];

    let filter = crate::filter::CompiledFilter::from_config(&config);
    let input_roots = vec![home.clone(), nvim.clone()];

    // 当 include_hidden = false 时，上层 home 扫描会剪枝跳过 .config，
    // 故显式配置的 nvim 绝不可被去重丢弃，必须保留独立扫描
    let roots_no_hidden = deduplicate_scan_roots(&input_roots, &filter, false);
    assert!(roots_no_hidden.contains(&home));
    assert!(roots_no_hidden.contains(&nvim));

    // 验证子根自身直接为隐藏目录（如 home 与 home/.config）的边界情况
    let direct_hidden_roots = vec![home.clone(), dot_config.clone()];
    let direct_res = deduplicate_scan_roots(&direct_hidden_roots, &filter, false);
    assert!(direct_res.contains(&home));
    assert!(direct_res.contains(&dot_config));

    // 当 include_hidden = true 时，上层 home 扫描会自然遍历进入 .config/nvim，
    // 此时子根作为冗余项正常去重
    let roots_with_hidden = deduplicate_scan_roots(&input_roots, &filter, true);
    assert!(roots_with_hidden.contains(&home));
    assert!(!roots_with_hidden.contains(&nvim));
}

#[test]
fn test_deduplicate_scan_roots_preserves_root_inside_shallow_container() {
    let tmp = make_temp_dir();
    let home = tmp.path().join("home");
    let nm = home.join("node_modules");
    let pkg = nm.join("my_pkg");
    fs::create_dir_all(&pkg).unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.index_paths = vec![
        home.to_string_lossy().to_string(),
        pkg.to_string_lossy().to_string(),
    ];
    config.index.include_hidden = true;
    let filter = crate::filter::CompiledFilter::from_config(&config);

    let roots = deduplicate_scan_roots(&[home.clone(), pkg.clone()], &filter, true);
    assert!(roots.contains(&home));
    assert!(
        roots.contains(&pkg),
        "explicit root inside shallow container must remain independent because parent stops at container"
    );
}
#[test]
fn test_protected_paths_allows_system_applications() {
    let protected = crate::permissions::all_protected_paths();
    assert!(
        !protected.contains(&PathBuf::from("/System/Applications")),
        "/System/Applications must not be blocked in protected_paths"
    );
}

#[test]
fn test_active_protected_paths_removes_granted_dir_and_data_alias() {
    let home = Path::new("/Users/tester");
    let granted = vec!["/Users/tester/Downloads".to_string()];
    let active =
        crate::permissions::active_protected_paths_with_home(false, &granted, Some(home));
    assert!(!active.contains(&PathBuf::from("/Users/tester/Downloads")));
    assert!(!active.contains(&PathBuf::from("/System/Volumes/Data/Users/tester/Downloads")));
    assert!(active.contains(&PathBuf::from("/Users/tester/Desktop")));
    assert!(active.contains(&PathBuf::from("/System/Volumes/Data/Users/tester/Desktop")));
    assert!(active.contains(&PathBuf::from("/Users/tester/Documents")));
    assert!(active.contains(&PathBuf::from("/System/Volumes/Data/Users/tester/Documents")));
    assert!(
        crate::permissions::active_protected_paths_with_home(true, &granted, Some(home))
            .is_empty()
    );
}

#[test]
fn test_is_disconnect_error_matrix() {
    use std::io::Error;

    let disconnect_codes = [
        libc::ENOTCONN,
        libc::ETIMEDOUT,
        libc::ESTALE,
        libc::EHOSTDOWN,
        libc::ENETDOWN,
        libc::EIO,
        libc::ENXIO,
    ];
    for code in disconnect_codes {
        let err = Error::from_raw_os_error(code);
        assert!(
            is_disconnect_error(&err, &|| true),
            "code {code} must be disconnect error"
        );
        assert!(
            is_disconnect_error(&err, &|| false),
            "code {code} must be disconnect error regardless of is_mounted"
        );
    }

    let noent = Error::from_raw_os_error(libc::ENOENT);
    assert!(
        is_disconnect_error(&noent, &|| false),
        "ENOENT when unmounted must be disconnect error"
    );
    assert!(
        !is_disconnect_error(&noent, &|| true),
        "ENOENT when mounted must NOT be disconnect error"
    );

    let local_errors = [libc::EACCES, libc::EPERM, libc::ELOOP];
    for code in local_errors {
        let err = Error::from_raw_os_error(code);
        assert!(
            !is_disconnect_error(&err, &|| true),
            "code {code} must NOT be disconnect error"
        );
        assert!(
            !is_disconnect_error(&err, &|| false),
            "code {code} must NOT be disconnect error"
        );
    }
}

#[test]
fn test_scan_volume_compact_atomic_cancelled() {
    use std::sync::atomic::AtomicBool;

    let tmp = make_temp_dir();
    fs::write(tmp.path().join("file.txt"), "hello").unwrap();

    let config = crate::config::AppConfig::default();
    let filter = crate::filter::CompiledFilter::for_volume(&config, tmp.path());
    let cancel = Arc::new(AtomicBool::new(true));
    let mut progress_count = 0u64;

    let res = scan_volume_compact_atomic(
        tmp.path(),
        &filter,
        &cancel,
        &|| true,
        &mut |count| progress_count = count,
    );

    assert!(matches!(res, Err(VolumeScanError::Cancelled)));
}

#[test]
fn test_scan_volume_compact_atomic_root_unavailable() {
    use std::sync::atomic::AtomicBool;

    let non_existent = PathBuf::from("/non_existent_volume_path_404");
    let config = crate::config::AppConfig::default();
    let filter = crate::filter::CompiledFilter::for_volume(&config, &non_existent);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut progress_count = 0u64;

    let res_mounted = scan_volume_compact_atomic(
        &non_existent,
        &filter,
        &cancel,
        &|| true,
        &mut |count| progress_count = count,
    );
    assert!(matches!(res_mounted, Err(VolumeScanError::RootUnavailable(_))));

    let res_unmounted = scan_volume_compact_atomic(
        &non_existent,
        &filter,
        &cancel,
        &|| false,
        &mut |count| progress_count = count,
    );
    assert!(matches!(res_unmounted, Err(VolumeScanError::Disconnected(_))));
}

#[test]
fn test_scan_volume_compact_atomic_success() {
    use std::sync::atomic::AtomicBool;

    let tmp = make_temp_dir();
    fs::write(tmp.path().join("file1.txt"), "hello").unwrap();
    fs::create_dir_all(tmp.path().join("sub")).unwrap();
    fs::write(tmp.path().join("sub/file2.rs"), "fn main() {}").unwrap();
    fs::create_dir_all(tmp.path().join("node_modules")).unwrap();
    fs::write(tmp.path().join("node_modules/bad.js"), "console.log()").unwrap();

    let config = crate::config::AppConfig::default();
    let filter = crate::filter::CompiledFilter::for_volume(&config, tmp.path());
    let cancel = Arc::new(AtomicBool::new(false));
    let mut progress_count = 0u64;

    let res = scan_volume_compact_atomic(
        tmp.path(),
        &filter,
        &cancel,
        &|| true,
        &mut |count| progress_count = count,
    )
    .unwrap();

    let names: Vec<String> = res.iter().map(|(_, v)| v.name.to_string()).collect();
    assert!(names.iter().any(|n| n == "file1.txt"));
    assert!(names.iter().any(|n| n == "file2.rs"));
    assert!(!names.iter().any(|n| n == "bad.js"));
    assert!(progress_count >= 2);
}

#[test]
fn test_scan_volume_compact_atomic_honors_scope_policy() {
    let tmp = make_temp_dir();
    let root = tmp.path().canonicalize().unwrap();
    for path in ["Demo.app", ".keys", ".visible", "excluded"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    for path in [
        "Demo.app/internal",
        ".keys/secret",
        ".visible/note",
        "excluded/file",
    ] {
        fs::write(root.join(path), "test").unwrap();
    }

    let mut config = crate::config::AppConfig::default();
    config.index.exclude_paths = vec![
        root.parent().unwrap().to_string_lossy().into_owned(),
        root.to_string_lossy().into_owned(),
        root.join("excluded").to_string_lossy().into_owned(),
    ];
    config.index.index_apps = true;
    config.index.include_hidden = true;
    config.index.exclude_sensitive = true;
    config.index.sensitive_names = vec![".keys".into()];
    let scan_names = |config: &crate::config::AppConfig| {
        let filter = crate::filter::CompiledFilter::for_volume(config, &root);
        scan_volume_compact_atomic(
            &root,
            &filter,
            &Arc::new(false.into()),
            &|| true,
            &mut |_| {},
        )
        .unwrap()
        .iter()
        .map(|(_, view)| view.name.to_string())
        .collect::<std::collections::HashSet<_>>()
    };

    let names = scan_names(&config);
    // 外置卷与 index_apps 彻底解耦：Demo.app 内非 Contents 路径正常收录
    for expected in ["Demo.app", "internal", ".visible", "note"] {
        assert!(names.contains(expected));
    }
    for dropped in [".keys", "secret", "excluded", "file"] {
        assert!(!names.contains(dropped));
    }

    config.index.index_apps = false;
    config.index.include_hidden = false;
    let names = scan_names(&config);
    assert!(names.contains("Demo.app"));
    assert!(names.contains("internal"));
    assert!(!names.contains(".visible"));
}

#[test]
fn test_scan_volume_compact_atomic_aborted_drains_cleanly_without_leaks() {
    use std::sync::atomic::AtomicBool;

    let tmp = make_temp_dir();
    for i in 0..10 {
        let dir = tmp.path().join(format!("dir_{i}"));
        fs::create_dir_all(&dir).unwrap();
        for j in 0..10 {
            fs::write(dir.join(format!("file_{j}.txt")), "data").unwrap();
        }
    }

    let config = crate::config::AppConfig::default();
    let filter = crate::filter::CompiledFilter::for_volume(&config, tmp.path());
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel);

    let res = scan_volume_compact_atomic(
        tmp.path(),
        &filter,
        &cancel,
        &|| true,
        &mut |count| {
            if count >= 3 {
                cancel_trigger.store(true, Ordering::Relaxed);
            }
        },
    );

    assert!(matches!(res, Err(VolumeScanError::Cancelled)));

    // After scan_volume_compact_atomic returns, all descriptors must be dropped immediately,
    // allowing clean removal of the directory tree without any EBUSY.
    fs::remove_dir_all(tmp.path()).unwrap();
}

#[test]
fn test_scan_volume_compact_atomic_collects_expected_entries_and_handles_cancel() {
    use std::sync::atomic::AtomicBool;

    let tmp = make_temp_dir();
    let root = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("sub/nested")).unwrap();
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(root.join("Demo.app/Contents/MacOS")).unwrap();
    fs::create_dir_all(root.join(".ssh")).unwrap();
    fs::write(root.join("alpha.TXT"), "hello world").unwrap();
    fs::write(root.join("sub/nested/文档.md"), "测试内容").unwrap();
    fs::write(root.join("node_modules/pkg/drop.js"), "ignored").unwrap();
    fs::write(root.join("Demo.app/Contents/MacOS/Demo"), "bin").unwrap();
    fs::write(root.join(".visible"), "dotfile").unwrap();
    fs::write(root.join(".ssh/id_ed25519"), "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("sub"), root.join("sub_link")).unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.include_hidden = true;
    config.index.exclude_sensitive = true;
    config.index.index_apps = true;
    let filter = crate::filter::CompiledFilter::for_volume(&config, &root);

    let cancel = Arc::new(AtomicBool::new(false));
    let mut compact_progress = 0u64;
    let compact = scan_volume_compact_atomic(
        &root,
        &filter,
        &cancel,
        &|| true,
        &mut |c| compact_progress = c,
    )
    .unwrap();

    assert_eq!(compact_progress, compact.len() as u64);

    let mut compact_map: std::collections::HashMap<String, (bool, String, u64)> =
        std::collections::HashMap::new();
    let mut path_buf = String::new();
    for (_, view) in compact.iter() {
        view.path_into(&mut path_buf);
        compact_map.insert(
            path_buf.clone(),
            (view.is_dir, view.extension.to_string(), if view.is_dir { 0 } else { view.size }),
        );
    }

    let mut expected: std::collections::HashMap<String, (bool, String, u64)> =
        std::collections::HashMap::from([
            (root.to_string_lossy().into_owned(), (true, String::new(), 0)),
            (root.join("sub").to_string_lossy().into_owned(), (true, String::new(), 0)),
            (root.join("sub/nested").to_string_lossy().into_owned(), (true, String::new(), 0)),
            (
                root.join("sub/nested/文档.md").to_string_lossy().into_owned(),
                (false, "md".into(), "测试内容".len() as u64),
            ),
            (
                root.join("alpha.TXT").to_string_lossy().into_owned(),
                (false, "txt".into(), "hello world".len() as u64),
            ),
            (
                root.join("Demo.app").to_string_lossy().into_owned(),
                (true, String::new(), 0),
            ),
            (
                root.join(".visible").to_string_lossy().into_owned(),
                (false, String::new(), "dotfile".len() as u64),
            ),
        ]);
    #[cfg(unix)]
    {
        let link_meta = fs::symlink_metadata(root.join("sub_link")).unwrap();
        expected.insert(
            root.join("sub_link").to_string_lossy().into_owned(),
            (false, String::new(), link_meta.len()),
        );
    }
    assert_eq!(compact_map, expected);

    // 取消时应立刻中止并释放全部目录描述符
    let cancel_mid = Arc::new(AtomicBool::new(false));
    let trigger = Arc::clone(&cancel_mid);
    let cancelled = scan_volume_compact_atomic(
        &root,
        &filter,
        &cancel_mid,
        &|| true,
        &mut |count| {
            if count >= 2 {
                trigger.store(true, Ordering::Relaxed);
            }
        },
    );
    assert!(matches!(cancelled, Err(VolumeScanError::Cancelled)));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn test_scan_volume_compact_atomic_parallel_matches_serial_and_handles_cancel() {
    let root = std::env::temp_dir().join(format!(
        "lokii_vol_parallel_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(root.join("a/b/c")).unwrap();
    fs::create_dir_all(root.join("d/e")).unwrap();
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(root.join("App.app/Contents/MacOS")).unwrap();
    fs::create_dir_all(root.join(".ssh")).unwrap();
    fs::write(root.join("root.txt"), "root").unwrap();
    fs::write(root.join("a/b/c/deep.rs"), "fn main() {}").unwrap();
    fs::write(root.join("d/e/中文报告.md"), "内容").unwrap();
    fs::write(root.join("node_modules/pkg/drop.js"), "ignored").unwrap();
    fs::write(root.join("App.app/Contents/MacOS/App"), "bin").unwrap();
    fs::write(root.join(".ssh/id_rsa"), "secret").unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.include_hidden = true;
    config.index.exclude_sensitive = true;
    config.index.index_apps = true;
    let filter = crate::filter::CompiledFilter::for_volume(&config, &root);

    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut serial_progress = 0u64;
    let serial = scan_volume_compact_atomic(
        &root,
        &filter,
        &cancel,
        &|| true,
        &mut |c| serial_progress = c,
    )
    .unwrap();

    let mut parallel_progress = 0u64;
    let parallel = scan_volume_compact_atomic_parallel(
        &root,
        &filter,
        &cancel,
        &|| true,
        &mut |c| parallel_progress = c,
    )
    .unwrap();

    assert_eq!(parallel.len(), serial.len());
    assert_eq!(parallel_progress, parallel.len() as u64);
    assert_eq!(serial_progress, serial.len() as u64);

    let collect_map = |idx: &crate::compact_index::CompactIndex| {
        let mut map = std::collections::HashMap::new();
        let mut path_buf = String::new();
        for (_, view) in idx.iter() {
            view.path_into(&mut path_buf);
            map.insert(
                path_buf.clone(),
                (
                    view.is_dir,
                    view.extension.to_string(),
                    if view.is_dir { 0 } else { view.size },
                ),
            );
        }
        map
    };
    assert_eq!(collect_map(&parallel), collect_map(&serial));

    // 预取消与未挂载均应快速返回对应错误
    let cancelled = scan_volume_compact_atomic_parallel(
        &root,
        &filter,
        &Arc::new(std::sync::atomic::AtomicBool::new(true)),
        &|| true,
        &mut |_| {},
    );
    assert!(matches!(cancelled, Err(VolumeScanError::Cancelled)));

    let disconnected = scan_volume_compact_atomic_parallel(
        &root,
        &filter,
        &cancel,
        &|| false,
        &mut |_| {},
    );
    assert!(matches!(disconnected, Err(VolumeScanError::Disconnected(_))));

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn scan_treats_document_and_media_package_bundles_as_shallow_and_preserves_attr_flags_parsing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();
    let pages_dir = root.join("Q4.pages");
    let pages_inner = pages_dir.join("Index");
    let photos_dir = root.join("Album.photoslibrary");
    let photos_inner = photos_dir.join("originals");
    let normal_dir = root.join("Docs");
    fs::create_dir_all(&pages_inner).unwrap();
    fs::create_dir_all(&photos_inner).unwrap();
    fs::create_dir_all(&normal_dir).unwrap();

    fs::write(pages_inner.join("Document.iwa"), b"iwa-bytes").unwrap();
    fs::write(photos_inner.join("photo.jpg"), b"jpg").unwrap();
    fs::write(normal_dir.join("notes.md"), b"hello world!").unwrap();
    fs::write(root.join("id_ed25519.key"), b"secret-key").unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.index_paths = vec![root.to_string_lossy().into_owned()];
    config.index.exclude_paths = vec![];
    config.index.exclude = vec![];
    config.index.include_hidden = true;
    let filter = Arc::new(crate::filter::CompiledFilter::from_config(&config));
    let entries = scan_directories(
        &[root.to_path_buf()],
        filter,
        true,
        Arc::new(AtomicUsize::new(0)),
    );

    let paths: std::collections::HashMap<String, (bool, u64)> = entries
        .iter()
        .map(|e| (e.path.clone(), (e.is_dir, e.size)))
        .collect();

    assert_eq!(paths.get(&pages_dir.to_string_lossy().into_owned()), Some(&(true, 0)));
    assert_eq!(paths.get(&photos_dir.to_string_lossy().into_owned()), Some(&(true, 0)));
    assert_eq!(
        paths.get(&normal_dir.join("notes.md").to_string_lossy().into_owned()),
        Some(&(false, 12))
    );
    assert_eq!(
        paths.get(&root.join("id_ed25519.key").to_string_lossy().into_owned()),
        Some(&(false, 10))
    );
    assert!(!paths.contains_key(&pages_inner.join("Document.iwa").to_string_lossy().into_owned()));
    assert!(!paths.contains_key(&photos_inner.join("photo.jpg").to_string_lossy().into_owned()));
}

#[test]
fn scan_filters_files_and_dirs_by_exclude_wildcard_rules() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();
    let docs = root.join("Docs");
    let cache_dir = root.join("app_cache_v2");
    let keep_dir = root.join("my_node_modules");
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&keep_dir).unwrap();

    fs::write(docs.join("~$Budget.xlsx"), b"lock").unwrap();
    fs::write(docs.join("Budget.xlsx"), b"sheet").unwrap();
    fs::write(docs.join("Scratch.tmp"), b"tmp").unwrap();
    fs::write(cache_dir.join("entry.bin"), b"cached").unwrap();
    fs::write(keep_dir.join("pkg.json"), b"{}").unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.index_paths = vec![root.to_string_lossy().into_owned()];
    config.index.exclude_paths = vec![];
    config.index.exclude = vec!["node_modules".into()];
    config.index.exclude_globs = vec![
        "~$*".into(),
        "*.tmp".into(),
        "*cache*".into(),
    ];
    config.index.include_hidden = true;
    let filter = Arc::new(crate::filter::CompiledFilter::from_config(&config));
    let entries = scan_directories(
        &[root.to_path_buf()],
        filter,
        true,
        Arc::new(AtomicUsize::new(0)),
    );

    let paths: std::collections::HashSet<String> =
        entries.into_iter().map(|e| e.path).collect();

    assert!(!paths.contains(&docs.join("~$Budget.xlsx").to_string_lossy().into_owned()));
    assert!(!paths.contains(&docs.join("Scratch.tmp").to_string_lossy().into_owned()));
    assert!(!paths.contains(&cache_dir.to_string_lossy().into_owned()));
    assert!(!paths.contains(&cache_dir.join("entry.bin").to_string_lossy().into_owned()));

    assert!(paths.contains(&docs.join("Budget.xlsx").to_string_lossy().into_owned()));
    assert!(paths.contains(&keep_dir.join("pkg.json").to_string_lossy().into_owned()));
}

#[test]
fn list_dir_shallow_and_scan_subtree_serial_handle_filters_and_errors() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let target = root.join("Target");
    let nested = target.join("Nested");
    let bundle = target.join("Q4.pages");
    let excluded = target.join("node_modules");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(bundle.join("Index")).unwrap();
    fs::create_dir_all(&excluded).unwrap();

    fs::write(target.join("top.txt"), "hello").unwrap();
    fs::write(nested.join("inner.txt"), "world!").unwrap();
    fs::write(bundle.join("Index/Document.iwa"), "iwa").unwrap();
    fs::write(excluded.join("pkg.js"), "ignored").unwrap();

    let mut config = crate::config::AppConfig::default();
    config.index.include_hidden = false;
    let filter = crate::filter::CompiledFilter::for_volume(&config, &root);
    let cancel = std::sync::atomic::AtomicBool::new(false);

    match list_dir_shallow(&target, &filter, &cancel, &|| true) {
        ShallowDirResult::Entries(items) => {
            let names: std::collections::HashMap<String, (bool, bool)> = items
                .into_iter()
                .map(|e| (e.name, (e.is_dir, e.is_shallow_container)))
                .collect();
            assert_eq!(names.get("top.txt"), Some(&(false, false)));
            assert_eq!(names.get("Nested"), Some(&(true, false)));
            assert_eq!(names.get("Q4.pages"), Some(&(true, true)));
            assert!(!names.contains_key("node_modules"));
            assert!(!names.contains_key("inner.txt"));
        }
        other => panic!("expected Entries, got {other:?}"),
    }

    assert!(matches!(
        list_dir_shallow(&target.join("missing_dir"), &filter, &cancel, &|| true),
        ShallowDirResult::NotFound
    ));
    assert!(matches!(
        list_dir_shallow(&target.join("top.txt"), &filter, &cancel, &|| true),
        ShallowDirResult::NotADir
    ));
    assert!(matches!(
        list_dir_shallow(&target.join("missing_dir"), &filter, &cancel, &|| false),
        ShallowDirResult::TransientError
    ));
    let cancelled = std::sync::atomic::AtomicBool::new(true);
    assert!(matches!(
        list_dir_shallow(&target, &filter, &cancelled, &|| true),
        ShallowDirResult::TransientError
    ));

    let subtree = scan_subtree_serial(&target, &filter, &cancel, &|| true).unwrap();
    let sub_paths: std::collections::HashSet<String> =
        subtree.into_iter().map(|e| e.path).collect();
    assert!(sub_paths.contains(&target.to_string_lossy().into_owned()));
    assert!(sub_paths.contains(&target.join("top.txt").to_string_lossy().into_owned()));
    assert!(sub_paths.contains(&nested.to_string_lossy().into_owned()));
    assert!(sub_paths.contains(&nested.join("inner.txt").to_string_lossy().into_owned()));
    assert!(sub_paths.contains(&bundle.to_string_lossy().into_owned()));
    assert!(!sub_paths.contains(&bundle.join("Index/Document.iwa").to_string_lossy().into_owned()));
    assert!(!sub_paths.contains(&excluded.to_string_lossy().into_owned()));

    assert!(matches!(
        scan_subtree_serial(&target, &filter, &cancelled, &|| true),
        Err(VolumeScanError::Cancelled)
    ));
    assert!(matches!(
        scan_subtree_serial(&target, &filter, &cancel, &|| false),
        Err(VolumeScanError::Disconnected(_))
    ));

    #[cfg(unix)]
    if unsafe { libc::geteuid() != 0 } {
        use std::os::unix::fs::PermissionsExt;
        let locked_dir = root.join("Locked");
        fs::create_dir_all(&locked_dir).unwrap();
        fs::write(locked_dir.join("secret.txt"), "data").unwrap();
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();
        let res = list_dir_shallow(&locked_dir, &filter, &cancel, &|| true);
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(res, ShallowDirResult::TransientError));
    }
}
