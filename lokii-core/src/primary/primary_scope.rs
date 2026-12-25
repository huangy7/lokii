//! 主索引范围与有效 TCC 保护策略的单一事实来源。
//!
//! 统一封装主本地索引域的根目录划分、挂载排除集合、编译过滤策略、受保护路径列表
//! 与快照指纹，使冷启动、手动重建、监听对账和热缓存裁剪共享同一套判定与防探针守卫。

use std::path::{Path, PathBuf};

use crate::config::AppConfig;
use crate::filter::{CompiledFilter, ScopeDecision};
use crate::path_utils::{path_starts_with_ci, paths_equal_ci};
use crate::permissions::{self, DiskAccessState};
use crate::scope_diff::PrimaryScopeSnapshot;
use crate::volumes::{self, MountedFsInfo, VolumeManifest};

/// 主本地索引域的完整解析结果。
pub(crate) struct PrimaryScope {
    pub(crate) snapshot: PrimaryScopeSnapshot,
    pub(crate) fingerprint: u64,
    pub(crate) filter: CompiledFilter,
    pub(crate) has_fda: bool,
    pub(crate) granted_protected_dirs: Vec<String>,
    pub(crate) protected: Vec<PathBuf>,
    /// 挂流的根：保留未受权限阻塞的原始主根，避免拆根耗尽 WatchRoot 描述符或漏听新兄弟目录。
    pub(crate) watch_paths: Vec<PathBuf>,
    /// 全量对账扫描的根。
    pub(crate) scan_paths: Vec<PathBuf>,
    /// 由卷协调器接管且需从主域剔除的挂载根目录。
    pub(crate) excluded_mount_roots: Vec<PathBuf>,
    pub(crate) include_hidden: bool,
}

impl PrimaryScope {
    /// 过滤出可安全挂流的根目录：未获完全磁盘访问权限时跳过仍被 TCC 拦截的目录。
    pub(crate) fn watch_paths_for_roots(
        scan_paths: &[PathBuf],
        has_fda: bool,
        protected: &[PathBuf],
    ) -> Vec<PathBuf> {
        scan_paths
            .iter()
            .filter(|path| has_fda || !permissions::is_protected_or_descendant(path, protected))
            .cloned()
            .collect()
    }

    /// 划分主索引根与需排除的挂载根。
    ///
    /// 排除集合始终跟踪稳定的配置挂载目标；仅当实际挂载点位于某个主根下时才并入，
    /// 避免卸载或 `-1` 挂载点漂移频繁抖动主域指纹。
    pub(crate) fn partition_inputs(
        config: &AppConfig,
        manifest: &VolumeManifest,
        mounts: &[MountedFsInfo],
        active_protected: &[PathBuf],
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let partition =
            volumes::partition_index_paths_with_protected(config, manifest, mounts, active_protected);
        let mut excluded_mount_roots: Vec<PathBuf> = Vec::new();
        for target in &partition.mounted_targets {
            if !excluded_mount_roots
                .iter()
                .any(|p| paths_equal_ci(p, &target.configured_path))
            {
                excluded_mount_roots.push(target.configured_path.clone());
            }
            if let Some(ref resolved) = target.mounted {
                if partition
                    .primary_paths
                    .iter()
                    .any(|root| path_starts_with_ci(&resolved.mount_root, root))
                    && !excluded_mount_roots
                        .iter()
                        .any(|p| paths_equal_ci(p, &resolved.mount_root))
                {
                    excluded_mount_roots.push(resolved.mount_root.clone());
                }
            }
        }
        excluded_mount_roots.sort();
        excluded_mount_roots.dedup();
        (partition.primary_paths, excluded_mount_roots)
    }

    /// 从卷缓存目录读取 manifest 并使用轻量挂载快照（不唤醒休眠外置盘）划分主索引输入。
    pub(crate) fn resolve_inputs_from_dir(
        config: &AppConfig,
        volumes_dir: &Path,
        active_protected: &[PathBuf],
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let manifest = VolumeManifest::load_from_dir(volumes_dir);
        let mounts = volumes::list_mounted_volumes_fast();
        Self::partition_inputs(config, &manifest, &mounts, active_protected)
    }

    /// 轻量计算当前主域快照，不构造过滤规则表。
    pub(crate) fn snapshot_fast(
        config: &AppConfig,
        has_fda: bool,
        granted_protected_dirs: &[String],
        manifest: &VolumeManifest,
        mounts: &[MountedFsInfo],
    ) -> PrimaryScopeSnapshot {
        let active_protected =
            permissions::active_protected_paths(has_fda, granted_protected_dirs);
        let (primary_roots, excluded_mount_roots) =
            Self::partition_inputs(config, manifest, mounts, &active_protected);
        PrimaryScopeSnapshot::from_inputs_with_granted(
            config,
            &primary_roots,
            &excluded_mount_roots,
            has_fda,
            granted_protected_dirs,
        )
    }

    /// 在先完成权限判定后解析完整主索引范围，确保后续路径检查全程受到 TCC 守卫保护。
    pub(crate) fn resolve(
        config: &AppConfig,
        access: &DiskAccessState,
        manifest: &VolumeManifest,
        mounts: &[MountedFsInfo],
    ) -> Self {
        let granted = access.granted_protected_dirs();
        let active_protected = permissions::active_protected_paths(access.has_fda, &granted);
        let (primary_paths, excluded_mount_roots) =
            Self::partition_inputs(config, manifest, mounts, &active_protected);
        Self::from_parts(
            config,
            primary_paths,
            excluded_mount_roots,
            access.has_fda,
            &granted,
        )
    }

    /// 从卷缓存目录与已采集的权限状态解析完整主索引范围。
    pub(crate) fn resolve_from_dir(
        config: &AppConfig,
        access: &DiskAccessState,
        volumes_dir: &Path,
    ) -> Self {
        let manifest = VolumeManifest::load_from_dir(volumes_dir);
        let mounts = volumes::list_mounted_volumes_fast();
        Self::resolve(config, access, &manifest, &mounts)
    }

    /// 由已知主根、排除挂载根及权限状态构建主索引范围。
    pub(crate) fn from_parts(
        config: &AppConfig,
        scan_paths: Vec<PathBuf>,
        excluded_mount_roots: Vec<PathBuf>,
        has_fda: bool,
        granted_protected_dirs: &[String],
    ) -> Self {
        let filter =
            CompiledFilter::from_primary_config(config, &scan_paths, &excluded_mount_roots);
        let snapshot = PrimaryScopeSnapshot::from_inputs_with_granted(
            config,
            &scan_paths,
            &excluded_mount_roots,
            has_fda,
            granted_protected_dirs,
        );
        let protected =
            permissions::active_protected_paths(snapshot.has_fda, &snapshot.granted_protected_dirs);
        Self::from_resolved_snapshot(config, snapshot, scan_paths, excluded_mount_roots, protected, filter)
    }

    /// 复用已计算完成的结构化快照与受保护列表构建主索引范围，避免二次推导。
    pub(crate) fn from_resolved_snapshot(
        config: &AppConfig,
        snapshot: PrimaryScopeSnapshot,
        scan_paths: Vec<PathBuf>,
        excluded_mount_roots: Vec<PathBuf>,
        protected: Vec<PathBuf>,
        filter: CompiledFilter,
    ) -> Self {
        let watch_paths = Self::watch_paths_for_roots(&scan_paths, snapshot.has_fda, &protected);
        let fingerprint = snapshot.fingerprint_fnv1a();
        let has_fda = snapshot.has_fda;
        let granted_protected_dirs = snapshot.granted_protected_dirs.clone();
        Self {
            snapshot,
            fingerprint,
            filter,
            has_fda,
            granted_protected_dirs,
            protected,
            watch_paths,
            scan_paths,
            excluded_mount_roots,
            include_hidden: config.index.include_hidden,
        }
    }

    /// 仅基于本地配置（无卷排除）构建范围。
    pub(crate) fn from_local_config(
        config: &AppConfig,
        has_fda: bool,
        granted_protected_dirs: &[String],
    ) -> Self {
        let normalized_granted = if has_fda {
            Vec::new()
        } else {
            granted_protected_dirs.to_vec()
        };
        let protected = permissions::active_protected_paths(has_fda, &normalized_granted);
        let scan_paths = config.resolve_paths_with_protected(&protected);
        let filter = CompiledFilter::from_config(config);
        let snapshot = PrimaryScopeSnapshot::from_inputs_with_granted(
            config,
            &scan_paths,
            &[],
            has_fda,
            &normalized_granted,
        );
        Self::from_resolved_snapshot(config, snapshot, scan_paths, Vec::new(), protected, filter)
    }

    /// 从持久化或运行时快照恢复范围判定能力（如热启动预裁剪）。
    pub(crate) fn from_snapshot(snapshot: PrimaryScopeSnapshot) -> Self {
        let filter = CompiledFilter::from_primary_snapshot(&snapshot);
        let protected =
            permissions::active_protected_paths(snapshot.has_fda, &snapshot.granted_protected_dirs);
        let scan_paths: Vec<PathBuf> = snapshot.primary_roots.iter().map(PathBuf::from).collect();
        let excluded_mount_roots: Vec<PathBuf> = snapshot
            .excluded_mount_roots
            .iter()
            .map(PathBuf::from)
            .collect();
        let watch_paths = Self::watch_paths_for_roots(&scan_paths, snapshot.has_fda, &protected);
        let fingerprint = snapshot.fingerprint_fnv1a();
        let has_fda = snapshot.has_fda;
        let granted_protected_dirs = snapshot.granted_protected_dirs.clone();
        let include_hidden = snapshot.include_hidden;
        Self {
            snapshot,
            fingerprint,
            filter,
            has_fda,
            granted_protected_dirs,
            protected,
            watch_paths,
            scan_paths,
            excluded_mount_roots,
            include_hidden,
        }
    }

    #[inline]
    pub(crate) fn is_protected_blocked(&self, path: &Path) -> bool {
        !self.has_fda && permissions::is_protected_or_descendant(path, &self.protected)
    }

    /// 内存裁剪统一谓词：先做低成本前缀/规则过滤挡掉海量噪声（如 `~/Library`），
    /// 再校验有效受保护目录，避免无谓扫描几十条 TCC 规则。
    pub(crate) fn retains_entry(&self, path: &Path, is_dir: bool) -> bool {
        self.filter
            .evaluate_with_hidden(path, is_dir, self.include_hidden)
            != ScopeDecision::HardDrop
            && !self.is_protected_blocked(path)
    }

    /// 事件是否该处理：先剔除受保护路径与策略硬丢弃项，免得逐条 stat（受保护路径还会触发 TCC 弹窗）。
    pub(crate) fn admits(&self, path: &Path) -> bool {
        self.retains_entry(path, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::FolderAccessStatus;
    use tempfile::TempDir;

    fn test_config(roots: &[PathBuf]) -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.index.index_paths = roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        cfg.index.exclude = vec!["node_modules".into()];
        cfg.index.exclude_paths = vec![];
        cfg.index.include_hidden = true;
        cfg
    }

    fn root_mount() -> MountedFsInfo {
        MountedFsInfo {
            mount_point: "/".to_string(),
            fstype: "apfs".to_string(),
            from_name: "/dev/disk3s1".to_string(),
            is_local: true,
            uuid: None,
            total_bytes: 0,
            volume_name: "Macintosh HD".to_string(),
        }
    }

    #[test]
    fn resolve_with_partial_grant_updates_protected_watch_and_retains() {
        let home = dirs::home_dir().expect("home dir");
        let desktop = home.join("Desktop");
        let documents = home.join("Documents");
        let downloads = home.join("Downloads");
        let cfg = test_config(&[desktop.clone(), documents.clone()]);
        let access = DiskAccessState {
            has_fda: false,
            desktop: FolderAccessStatus::Granted,
            documents: FolderAccessStatus::Denied,
            downloads: FolderAccessStatus::NotDetermined,
        };
        let manifest = VolumeManifest::default();
        let mounts = [root_mount()];

        let scope = PrimaryScope::resolve(&cfg, &access, &manifest, &mounts);
        assert!(!scope.protected.contains(&desktop));
        assert!(!scope
            .protected
            .contains(&PathBuf::from("/System/Volumes/Data").join(desktop.strip_prefix("/").unwrap())));
        assert!(scope.protected.contains(&documents));
        assert!(scope.protected.contains(&downloads));
        assert!(scope.watch_paths.contains(&desktop));
        assert!(!scope.watch_paths.contains(&documents));

        assert!(scope.retains_entry(&desktop.join("report.pdf"), false));
        assert!(!scope.retains_entry(&documents.join("secret.txt"), false));
        assert!(!scope.retains_entry(&desktop.join("node_modules/pkg.js"), false));
    }

    #[test]
    fn resolve_respects_active_protected_for_configured_root() {
        let tmp = TempDir::new().unwrap();
        let normal_root = tmp.path().join("work");
        std::fs::create_dir_all(&normal_root).unwrap();
        let home = dirs::home_dir().expect("home dir");
        let documents = home.join("Documents");
        let cfg = test_config(&[normal_root.clone(), documents.clone()]);
        let access = DiskAccessState::from_fda_only(false);
        let manifest = VolumeManifest::default();
        let mounts = [root_mount()];

        let expected = volumes::partition_index_paths_with_protected(
            &cfg,
            &manifest,
            &mounts,
            &access.active_protected_paths(),
        );
        let scope = PrimaryScope::resolve(&cfg, &access, &manifest, &mounts);
        assert_eq!(scope.scan_paths, expected.primary_paths);
        assert!(scope
            .scan_paths
            .iter()
            .any(|p| paths_equal_ci(p, &documents)));
        assert!(!scope.watch_paths.iter().any(|p| paths_equal_ci(p, &documents)));
    }

    #[test]
    fn from_snapshot_matches_resolve_retains_entry() {
        let home = dirs::home_dir().expect("home dir");
        let desktop = home.join("Desktop");
        let documents = home.join("Documents");
        let cfg = test_config(&[home.clone(), desktop.clone()]);
        let access = DiskAccessState {
            has_fda: false,
            desktop: FolderAccessStatus::Granted,
            documents: FolderAccessStatus::Denied,
            downloads: FolderAccessStatus::NotDetermined,
        };
        let manifest = VolumeManifest::default();

        let resolved = PrimaryScope::resolve(&cfg, &access, &manifest, &[]);
        let restored = PrimaryScope::from_snapshot(resolved.snapshot.clone());

        for (path, is_dir) in [
            (desktop.join("a.txt"), false),
            (desktop.join("sub"), true),
            (documents.join("b.txt"), false),
            (desktop.join("node_modules/x.js"), false),
            (home.join("Projects/main.rs"), false),
        ] {
            assert_eq!(
                resolved.retains_entry(&path, is_dir),
                restored.retains_entry(&path, is_dir),
                "mismatch for {path:?}"
            );
        }
    }
}
