use crate::config::{expand_tilde, AppConfig};
use crate::filter::{CompiledFilter, ScopeDecision};
use crate::path_utils::{path_starts_with_ci, paths_equal_ci};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// 主索引结构化范围快照协议版本。
pub const PRIMARY_SCOPE_SCHEMA_VERSION: u32 = 1;
/// 外置卷/网络卷结构化范围快照协议版本。
pub const VOLUME_SCOPE_SCHEMA_VERSION: u32 = 1;
pub const FILTER_RULES_VERSION: u32 = 1;

/// 外置卷/网络卷进入待确认状态的原因，按严格优先级排序：
/// `InitialScan > SchemaUpgrade > JournalInvalidated > FilterWidened`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeConfirmReason {
    InitialScan,
    FilterWidened,
    JournalInvalidated,
    SchemaUpgrade,
}

impl VolumeConfirmReason {
    #[inline]
    pub const fn priority(self) -> u8 {
        match self {
            VolumeConfirmReason::InitialScan => 4,
            VolumeConfirmReason::SchemaUpgrade => 3,
            VolumeConfirmReason::JournalInvalidated => 2,
            VolumeConfirmReason::FilterWidened => 1,
        }
    }

    /// 合并已有待确认原因与新触发原因，始终保留更高优先级原因，绝不降级覆盖。
    #[inline]
    pub const fn merge(current: Option<Self>, incoming: Self) -> Self {
        match current {
            Some(existing) if existing.priority() >= incoming.priority() => existing,
            _ => incoming,
        }
    }

    /// 仅当有效原因为 `FilterWidened` 时，才允许在待确认期间挂实时流并推进检查点。
    #[inline]
    pub const fn allows_live_stream(self) -> bool {
        matches!(self, VolumeConfirmReason::FilterWidened)
    }
}

/// 纯词法路径规范化：展开 `~`、清理 `.` 与冗余尾随 `/`（根 `/` 除外），绝不触碰磁盘。
pub fn normalize_lexical_path(raw: &str) -> String {
    let expanded = expand_tilde(raw.trim());
    normalize_lexical_pathbuf(&expanded)
}

pub fn normalize_lexical_pathbuf(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let out = crate::platform::path_utils::normalize_lexical(path);
    let s = out.to_string_lossy();
    if s == "/" {
        "/".to_string()
    } else {
        s.trim_end_matches('/').to_string()
    }
}

#[inline]
fn path_sort_key(path: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        path.to_lowercase()
    }
    #[cfg(not(target_os = "macos"))]
    {
        path.to_string()
    }
}

fn dedup_and_sort_paths(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut normalized: Vec<String> = paths
        .into_iter()
        .map(|p| normalize_lexical_path(&p))
        .filter(|p| !p.is_empty())
        .collect();
    normalized.sort_by(|a, b| path_sort_key(a).cmp(&path_sort_key(b)).then_with(|| a.cmp(b)));
    let mut out: Vec<String> = Vec::with_capacity(normalized.len());
    for p in normalized {
        if out
            .last()
            .is_none_or(|prev| path_sort_key(prev) != path_sort_key(&p))
        {
            out.push(p);
        }
    }
    out
}

fn dedup_and_sort_exact(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = items.into_iter().collect();
    out.sort();
    out.dedup();
    out
}

fn dedup_and_sort_lowercase(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = items.into_iter().map(|s| s.to_lowercase()).collect();
    out.sort();
    out.dedup();
    out
}

fn dedup_and_sort_subpaths(subpaths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut items: Vec<String> = subpaths
        .into_iter()
        .map(|s| s.trim_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    items.sort_by(|a, b| path_sort_key(a).cmp(&path_sort_key(b)).then_with(|| a.cmp(b)));
    let mut out: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        if out
            .last()
            .is_none_or(|prev| path_sort_key(prev) != path_sort_key(&item))
        {
            out.push(item);
        }
    }
    out
}

fn path_list_contains(list: &[String], target: &Path) -> bool {
    list.iter().any(|item| paths_equal_ci(Path::new(item), target))
}

fn path_sets_equal(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .all(|item| path_list_contains(b, Path::new(item)))
}

fn sensitive_sets_equal(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .all(|item| b.iter().any(|other| other.eq_ignore_ascii_case(item)))
}

fn deepest_matching_root<'a>(roots: &'a [String], path: &Path) -> Option<&'a str> {
    roots
        .iter()
        .filter(|root| path_starts_with_ci(path, Path::new(root)))
        .max_by_key(|root| Path::new(root).components().count())
        .map(String::as_str)
}

#[inline]
fn fnv1a_feed_u64(hash: &mut u64, value: u64) {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    for &b in &value.to_le_bytes() {
        *hash ^= b as u64;
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

#[inline]
fn fnv1a_feed_bytes(hash: &mut u64, bytes: &[u8]) {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    fnv1a_feed_u64(hash, bytes.len() as u64);
    for &b in bytes {
        *hash ^= b as u64;
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

fn fnv1a_feed_path_list(hash: &mut u64, paths: &[String]) {
    fnv1a_feed_u64(hash, paths.len() as u64);
    for p in paths {
        let key = path_sort_key(p);
        fnv1a_feed_bytes(hash, key.as_bytes());
    }
}

fn fnv1a_feed_str_list(hash: &mut u64, items: &[String]) {
    fnv1a_feed_u64(hash, items.len() as u64);
    for item in items {
        fnv1a_feed_bytes(hash, item.as_bytes());
    }
}

fn scope_exclude_globs(config: &AppConfig) -> Vec<String> {
    dedup_and_sort_exact(
        config
            .index
            .exclude_globs
            .iter()
            .filter(|rule| crate::filter::exclude_glob::is_valid(rule))
            .cloned(),
    )
}

fn fnv1a_feed_exclude_globs(hash: &mut u64, globs: &[String]) {
    // 无通配规则时保留旧快照的指纹，已落盘的检查点可继续回放。
    if !globs.is_empty() {
        fnv1a_feed_bytes(hash, b"exclude_globs");
        fnv1a_feed_str_list(hash, globs);
    }
}

fn fnv1a_feed_granted_protected_dirs(hash: &mut u64, has_fda: bool, dirs: &[String]) {
    // 仅在无完全磁盘访问权限且存在单独授权目录时掺入指纹，保持既有 FDA / 无授权缓存指纹不变。
    if !has_fda && !dirs.is_empty() {
        fnv1a_feed_bytes(hash, b"granted_protected_dirs");
        fnv1a_feed_path_list(hash, dirs);
    }
}

/// 主索引结构化范围快照：与 `Checkpoint` 一起原子内嵌进 v6 `index.cache` 头部。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryScopeSnapshot {
    pub schema_version: u32,
    #[serde(default)]
    pub filter_rules_version: u32,
    pub primary_roots: Vec<String>,
    pub shallow_app_roots: Vec<String>,
    pub excluded_mount_roots: Vec<String>,
    pub exclude_paths: Vec<String>,
    pub exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_globs: Vec<String>,
    pub include_hidden: bool,
    pub exclude_sensitive: bool,
    pub sensitive_names: Vec<String>,
    pub has_fda: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub granted_protected_dirs: Vec<String>,
}

impl PrimaryScopeSnapshot {
    /// 根据当前配置、本地主根列表、挂载排除根与 FDA 状态构造规范化快照。
    pub fn from_inputs(
        config: &AppConfig,
        primary_roots: &[PathBuf],
        excluded_mount_roots: &[PathBuf],
        has_fda: bool,
    ) -> Self {
        Self::from_inputs_with_granted(config, primary_roots, excluded_mount_roots, has_fda, &[])
    }

    /// 根据当前配置、本地主根列表、挂载排除根与细粒度权限状态构造规范化快照。
    /// 已获 FDA 时强制清空 `granted_protected_dirs`，确保 `PartialEq` 与指纹归一化语义一致。
    pub fn from_inputs_with_granted(
        config: &AppConfig,
        primary_roots: &[PathBuf],
        excluded_mount_roots: &[PathBuf],
        has_fda: bool,
        granted_protected_dirs: &[String],
    ) -> Self {
        let normalized_primary = dedup_and_sort_paths(
            primary_roots
                .iter()
                .map(|p| normalize_lexical_pathbuf(p)),
        );
        let shallow_candidates = config.resolve_shallow_app_roots();
        let shallow_app_roots = dedup_and_sort_paths(
            normalized_primary
                .iter()
                .filter(|root| {
                    shallow_candidates
                        .iter()
                        .any(|candidate| paths_equal_ci(Path::new(root), candidate))
                })
                .cloned(),
        );
        let normalized_mounts = dedup_and_sort_paths(
            excluded_mount_roots
                .iter()
                .map(|p| normalize_lexical_pathbuf(p)),
        );
        let normalized_excludes = dedup_and_sort_paths(
            config
                .resolve_exclude_paths()
                .into_iter()
                .map(|p| normalize_lexical_pathbuf(&p)),
        );
        let normalized_granted = if has_fda {
            Vec::new()
        } else {
            dedup_and_sort_paths(granted_protected_dirs.iter().cloned())
        };

        Self {
            schema_version: PRIMARY_SCOPE_SCHEMA_VERSION,
            filter_rules_version: FILTER_RULES_VERSION,
            primary_roots: normalized_primary,
            shallow_app_roots,
            excluded_mount_roots: normalized_mounts,
            exclude_paths: normalized_excludes,
            exclude: dedup_and_sort_exact(config.index.exclude.iter().cloned()),
            exclude_globs: scope_exclude_globs(config),
            include_hidden: config.index.include_hidden,
            exclude_sensitive: config.index.exclude_sensitive,
            sensitive_names: dedup_and_sort_lowercase(config.index.sensitive_names.iter().cloned()),
            has_fda,
            granted_protected_dirs: normalized_granted,
        }
    }

    /// 跨工具链确定的 64 位 FNV-1a 范围指纹，永不返回 0（0 保留给无检查点哨兵）。
    pub fn fingerprint_fnv1a(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        let mut hash = FNV_OFFSET;
        fnv1a_feed_u64(&mut hash, self.schema_version as u64);
        fnv1a_feed_path_list(&mut hash, &self.primary_roots);
        fnv1a_feed_path_list(&mut hash, &self.shallow_app_roots);
        fnv1a_feed_path_list(&mut hash, &self.excluded_mount_roots);
        fnv1a_feed_path_list(&mut hash, &self.exclude_paths);
        fnv1a_feed_str_list(&mut hash, &self.exclude);
        let lower_sensitive = dedup_and_sort_lowercase(self.sensitive_names.iter().cloned());
        fnv1a_feed_str_list(&mut hash, &lower_sensitive);
        let flags = u64::from(self.include_hidden)
            | (u64::from(self.exclude_sensitive) << 1)
            | (u64::from(self.has_fda) << 2);
        fnv1a_feed_u64(&mut hash, flags);
        fnv1a_feed_exclude_globs(&mut hash, &self.exclude_globs);
        fnv1a_feed_granted_protected_dirs(&mut hash, self.has_fda, &self.granted_protected_dirs);
        if hash == 0 { 1 } else { hash }
    }
}

/// 提取严格落在该外置卷根目录之内的相对排除子路径（同时匹配配置根与 `-1` 漂移后的活跃根，
/// 忽略卷根自身与卷外路径），供 `VolumeScopeSnapshot` 与运行期过滤器共用，保证 100% 同源。
pub fn extract_volume_exclude_subpaths(
    config: &AppConfig,
    configured_path: &Path,
    active_configured_path: &Path,
) -> Vec<String> {
    let norm_configured = PathBuf::from(normalize_lexical_pathbuf(configured_path));
    let norm_active = PathBuf::from(normalize_lexical_pathbuf(active_configured_path));
    let mut subpaths = Vec::new();

    for raw_ex in config.resolve_exclude_paths() {
        let ex = PathBuf::from(normalize_lexical_pathbuf(&raw_ex));
        if ex.as_os_str().is_empty() {
            continue;
        }
        for anchor in [&norm_configured, &norm_active] {
            if anchor.as_os_str().is_empty() {
                continue;
            }
            if path_starts_with_ci(&ex, anchor) && !paths_equal_ci(&ex, anchor) {
                let anchor_depth = anchor.components().count();
                let rel_parts: Vec<String> = ex
                    .components()
                    .skip(anchor_depth)
                    .filter_map(|c| match c {
                        Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect();
                if !rel_parts.is_empty() {
                    subpaths.push(rel_parts.join("/"));
                }
            }
        }
    }

    dedup_and_sort_subpaths(subpaths)
}

/// 外置卷/网络卷独立结构化范围快照：与本地 `primary_roots`、`has_fda`、`index_apps` 彻底隔离。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeScopeSnapshot {
    pub schema_version: u32,
    #[serde(default)]
    pub filter_rules_version: u32,
    pub exclude_subpaths: Vec<String>,
    pub exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_globs: Vec<String>,
    pub include_hidden: bool,
    pub exclude_sensitive: bool,
    pub sensitive_names: Vec<String>,
}

impl VolumeScopeSnapshot {
    pub fn from_config(
        config: &AppConfig,
        configured_path: &Path,
        active_configured_path: &Path,
    ) -> Self {
        Self {
            schema_version: VOLUME_SCOPE_SCHEMA_VERSION,
            filter_rules_version: FILTER_RULES_VERSION,
            exclude_subpaths: extract_volume_exclude_subpaths(
                config,
                configured_path,
                active_configured_path,
            ),
            exclude: dedup_and_sort_exact(config.index.exclude.iter().cloned()),
            exclude_globs: scope_exclude_globs(config),
            include_hidden: config.index.include_hidden,
            exclude_sensitive: config.index.exclude_sensitive,
            sensitive_names: dedup_and_sort_lowercase(config.index.sensitive_names.iter().cloned()),
        }
    }

    pub fn fingerprint_fnv1a(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        let mut hash = FNV_OFFSET;
        fnv1a_feed_u64(&mut hash, self.schema_version as u64);
        fnv1a_feed_path_list(&mut hash, &self.exclude_subpaths);
        fnv1a_feed_str_list(&mut hash, &self.exclude);
        let lower_sensitive = dedup_and_sort_lowercase(self.sensitive_names.iter().cloned());
        fnv1a_feed_str_list(&mut hash, &lower_sensitive);
        let flags = u64::from(self.include_hidden) | (u64::from(self.exclude_sensitive) << 1);
        fnv1a_feed_u64(&mut hash, flags);
        fnv1a_feed_exclude_globs(&mut hash, &self.exclude_globs);
        if hash == 0 { 1 } else { hash }
    }

    pub fn semantically_eq(&self, other: &Self) -> bool {
        self.schema_version == other.schema_version
            && self.filter_rules_version == other.filter_rules_version
            && self.include_hidden == other.include_hidden
            && self.exclude_sensitive == other.exclude_sensitive
            && self.exclude == other.exclude
            && self.exclude_globs == other.exclude_globs
            && sensitive_sets_equal(&self.sensitive_names, &other.sensitive_names)
            && path_sets_equal(&self.exclude_subpaths, &other.exclude_subpaths)
    }
}

/// 外置卷范围变更动作决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeScopeAction {
    NoOp,
    PruneOnly,
    FullRebuild { reason: VolumeConfirmReason },
}

/// 主索引范围变更动作决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrimaryScopeAction {
    NoOp,
    PruneOnly,
    IncrementalUpdate {
        prune_first: bool,
        scan_roots: Vec<PathBuf>,
    },
    FullRebuild,
}

/// 外置卷安全三分法 Diff：优先检查协议升级与任意宽化，其余精确归类为 `NoOp` 或 `PruneOnly`。
pub fn diff_volume_scope(
    old: &VolumeScopeSnapshot,
    new: &VolumeScopeSnapshot,
    dirty_upper_bound: bool,
) -> VolumeScopeAction {
    if old.schema_version != new.schema_version {
        return VolumeScopeAction::FullRebuild {
            reason: VolumeConfirmReason::SchemaUpgrade,
        };
    }
    if old.filter_rules_version > new.filter_rules_version {
        return VolumeScopeAction::FullRebuild {
            reason: VolumeConfirmReason::SchemaUpgrade,
        };
    }

    let hidden_widened = !old.include_hidden && new.include_hidden;
    let sensitive_widened = old.exclude_sensitive
        && (!new.exclude_sensitive
            || old.sensitive_names.iter().any(|s| {
                !new.sensitive_names
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(s))
            }));
    let exclude_name_removed = old.exclude.iter().any(|e| !new.exclude.contains(e))
        || old.exclude_globs.iter().any(|e| !new.exclude_globs.contains(e));
    let exclude_subpath_removed = old.exclude_subpaths.iter().any(|p| {
        let old_p = Path::new(p);
        !new.exclude_subpaths
            .iter()
            .any(|q| path_starts_with_ci(old_p, Path::new(q)))
    });

    if hidden_widened || sensitive_widened || exclude_name_removed || exclude_subpath_removed {
        return VolumeScopeAction::FullRebuild {
            reason: VolumeConfirmReason::FilterWidened,
        };
    }

    if old.semantically_eq(new) {
        if dirty_upper_bound {
            VolumeScopeAction::PruneOnly
        } else {
            VolumeScopeAction::NoOp
        }
    } else {
        VolumeScopeAction::PruneOnly
    }
}

/// 判断从祖先根 `ancestor_root` 到目标路径 `target`（含两端）的每个目录节点，
/// 在指定词法过滤策略与受保护目录集合下是否全部允许正常递归遍历（无排除、隐藏、敏感或浅层截断）。
pub(crate) fn path_chain_admitted_normally(
    ancestor_root: &Path,
    target: &Path,
    filter: &CompiledFilter,
    include_hidden: bool,
    has_fda: bool,
    protected: &[PathBuf],
) -> bool {
    if !path_starts_with_ci(target, ancestor_root) {
        return false;
    }
    for node in target.ancestors() {
        if (!has_fda && crate::permissions::is_protected_or_descendant(node, protected))
            || filter.evaluate_with_hidden(node, true, include_hidden)
                != ScopeDecision::IndexNormally
        {
            return false;
        }
        if paths_equal_ci(node, ancestor_root) {
            return true;
        }
    }
    false
}

fn diff_primary_scope_with_access_and_home(
    old: &PrimaryScopeSnapshot,
    new: &PrimaryScopeSnapshot,
    home: Option<&Path>,
    path_exists: impl Fn(&Path) -> bool,
) -> PrimaryScopeAction {
    let old_base = crate::permissions::active_protected_base_paths_with_home(
        old.has_fda,
        &old.granted_protected_dirs,
        home,
    );
    let new_base = crate::permissions::active_protected_base_paths_with_home(
        new.has_fda,
        &new.granted_protected_dirs,
        home,
    );
    let newly_unlocked: Vec<PathBuf> = old_base
        .into_iter()
        .filter(|p| !new_base.iter().any(|np| paths_equal_ci(p, np)))
        .collect();
    let old_protected = crate::permissions::active_protected_paths_with_home(
        old.has_fda,
        &old.granted_protected_dirs,
        home,
    );
    let new_protected = crate::permissions::active_protected_paths_with_home(
        new.has_fda,
        &new.granted_protected_dirs,
        home,
    );
    diff_primary_scope_with_access(
        old,
        new,
        &old_protected,
        &new_protected,
        &newly_unlocked,
        path_exists,
    )
}

/// 判定新快照的有效受保护目录集合是否相对旧快照发生收窄（例如撤回 FDA 或取消某个 TCC 目录授权）。
pub(crate) fn primary_protection_narrowed(
    old: &PrimaryScopeSnapshot,
    new: &PrimaryScopeSnapshot,
) -> bool {
    let home = dirs::home_dir();
    let old_protected = crate::permissions::active_protected_paths_with_home(
        old.has_fda,
        &old.granted_protected_dirs,
        home.as_deref(),
    );
    let new_protected = crate::permissions::active_protected_paths_with_home(
        new.has_fda,
        &new.granted_protected_dirs,
        home.as_deref(),
    );
    new_protected
        .iter()
        .any(|p| !old_protected.iter().any(|op| paths_equal_ci(p, op)))
}

/// 主索引三分法 Diff（纯词法预览版，不触碰磁盘 `exists()`）。
pub fn diff_primary_scope_lexical(
    old: &PrimaryScopeSnapshot,
    new: &PrimaryScopeSnapshot,
) -> PrimaryScopeAction {
    let home = dirs::home_dir();
    diff_primary_scope_with_access_and_home(old, new, home.as_deref(), |_| true)
}

/// 主索引三分法 Diff（运行期版本，结合真实磁盘存在性判定移除挂载点与新解锁受保护目录）。
pub fn diff_primary_scope_runtime(
    old: &PrimaryScopeSnapshot,
    new: &PrimaryScopeSnapshot,
) -> PrimaryScopeAction {
    let home = dirs::home_dir();
    diff_primary_scope_with_access_and_home(old, new, home.as_deref(), |path| path.exists())
}

/// 主索引三分法 Diff 核心实现（兼容旧测试签名，假设前后使用同一受保护集合）。
pub fn diff_primary_scope_with(
    old: &PrimaryScopeSnapshot,
    new: &PrimaryScopeSnapshot,
    protected: &[PathBuf],
    path_exists: impl Fn(&Path) -> bool,
) -> PrimaryScopeAction {
    let empty: [PathBuf; 0] = [];
    let old_protected = if old.has_fda { &empty[..] } else { protected };
    let new_protected = if new.has_fda { &empty[..] } else { protected };
    let newly_unlocked: Vec<PathBuf> = old_protected
        .iter()
        .filter(|p| !new_protected.iter().any(|np| paths_equal_ci(p, np)))
        .cloned()
        .collect();
    diff_primary_scope_with_access(
        old,
        new,
        old_protected,
        new_protected,
        &newly_unlocked,
        path_exists,
    )
}

/// 主索引三分法 Diff 细粒度权限核心实现：支持注入前后有效受保护集合、新解锁候选目录与 `path_exists`。
pub fn diff_primary_scope_with_access(
    old: &PrimaryScopeSnapshot,
    new: &PrimaryScopeSnapshot,
    old_protected: &[PathBuf],
    new_protected: &[PathBuf],
    newly_unlocked_candidates: &[PathBuf],
    path_exists: impl Fn(&Path) -> bool,
) -> PrimaryScopeAction {
    if old.schema_version != new.schema_version {
        return PrimaryScopeAction::FullRebuild;
    }

    // 步骤 2：校验全局过滤规则是否发生宽化（excluded_mount_roots 增减交由步骤 3 精准分流）
    let hidden_widened = !old.include_hidden && new.include_hidden;
    let sensitive_widened = old.exclude_sensitive
        && (!new.exclude_sensitive
            || old.sensitive_names.iter().any(|s| {
                !new.sensitive_names
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(s))
            }));
    let exclude_name_removed = old.exclude.iter().any(|e| !new.exclude.contains(e))
        || old.exclude_globs.iter().any(|e| !new.exclude_globs.contains(e));
    let exclude_path_removed = old.exclude_paths.iter().any(|p| {
        let old_p = Path::new(p);
        let still_covered = new
            .exclude_paths
            .iter()
            .chain(new.excluded_mount_roots.iter())
            .any(|q| path_starts_with_ci(old_p, Path::new(q)));
        if still_covered {
            return false;
        }
        new.primary_roots.iter().any(|r| {
            let new_r = Path::new(r);
            path_starts_with_ci(old_p, new_r) || path_starts_with_ci(new_r, old_p)
        })
    });

    if hidden_widened
        || sensitive_widened
        || exclude_name_removed
        || exclude_path_removed
        || old.filter_rules_version > new.filter_rules_version
    {
        return PrimaryScopeAction::FullRebuild;
    }

    // 步骤 3：计算新增补扫目录 scan_roots 与兜底收窄标记 has_narrowing
    let old_filter = CompiledFilter::from_primary_snapshot(old);
    let new_filter = CompiledFilter::from_primary_snapshot(new);

    let mut scan_roots: Vec<PathBuf> = Vec::new();
    let push_unique_root = |roots: &mut Vec<PathBuf>, candidate: PathBuf| {
        if !roots.iter().any(|existing| paths_equal_ci(existing, &candidate)) {
            roots.push(candidate);
        }
    };

    // 3a. 严格覆盖判定（新增根、浅层应用根升格为普通根、先前受保护被拦截的子根刚获得授权）
    for new_root_str in &new.primary_roots {
        let new_root = Path::new(new_root_str);
        if (!new.has_fda && crate::permissions::is_protected_or_descendant(new_root, new_protected))
            || new_filter.evaluate_with_hidden(new_root, true, new.include_hidden)
                == ScopeDecision::HardDrop
        {
            continue;
        }

        let covered_by_old = match deepest_matching_root(&old.primary_roots, new_root) {
            Some(old_root_str) => {
                let old_root = Path::new(old_root_str);
                let chain_ok = path_chain_admitted_normally(
                    old_root,
                    new_root,
                    &old_filter,
                    old.include_hidden,
                    old.has_fda,
                    old_protected,
                );
                let old_was_shallow = path_list_contains(&old.shallow_app_roots, old_root);
                let new_is_shallow = path_list_contains(&new.shallow_app_roots, new_root);
                let upgraded_from_shallow = old_was_shallow && !new_is_shallow;
                chain_ok && !upgraded_from_shallow
            }
            None => false,
        };

        if !covered_by_old {
            push_unique_root(&mut scan_roots, new_root.to_path_buf());
        }
    }

    // 3b. 挂载排除根移除分流：先做权限与过滤判定，再触碰 path_exists，避免未授权目录弹窗
    for old_mount_str in &old.excluded_mount_roots {
        let old_mount = Path::new(old_mount_str);
        if path_list_contains(&new.excluded_mount_roots, old_mount) {
            continue;
        }
        let under_new_primary = new
            .primary_roots
            .iter()
            .any(|r| path_starts_with_ci(old_mount, Path::new(r)));
        if under_new_primary
            && (new.has_fda
                || !crate::permissions::is_protected_or_descendant(old_mount, new_protected))
            && new_filter.evaluate_with_hidden(old_mount, true, new.include_hidden)
                != ScopeDecision::HardDrop
            && path_exists(old_mount)
        {
            push_unique_root(&mut scan_roots, old_mount.to_path_buf());
        }
    }

    // 3c. 新解锁受保护目录（单独授权或升级 FDA）：仅补扫先前受阻且如今在新范围内可读的目录
    for path in newly_unlocked_candidates {
        let alias = crate::permissions::macos_data_volume_alias(path);
        let mut candidates = std::iter::once(path.as_path()).chain(alias.as_deref());
        if candidates.clone().any(|candidate| {
            scan_roots
                .iter()
                .any(|root| paths_equal_ci(root, candidate))
        }) {
            continue;
        }
        if let Some(candidate) = candidates.find(|candidate| {
            new.primary_roots
                .iter()
                .any(|root| path_starts_with_ci(candidate, Path::new(root)))
                && !crate::permissions::is_protected_or_descendant(candidate, new_protected)
                && new_filter.evaluate_with_hidden(candidate, true, new.include_hidden)
                    != ScopeDecision::HardDrop
                && path_exists(candidate)
        }) {
            push_unique_root(&mut scan_roots, candidate.to_path_buf());
        }
    }

    // 3d. 补集兜底判定 has_narrowing
    let root_removed_or_downgraded = old.primary_roots.iter().any(|old_root_str| {
        let old_root = Path::new(old_root_str);
        match deepest_matching_root(&new.primary_roots, old_root) {
            None => true,
            Some(new_root_str) => {
                let new_root = Path::new(new_root_str);
                let old_was_shallow = path_list_contains(&old.shallow_app_roots, old_root);
                let new_is_shallow = path_list_contains(&new.shallow_app_roots, new_root);
                if !old_was_shallow && new_is_shallow {
                    return true;
                }
                // 该根在新快照中仍原样保留，未发生删根；其余过滤或权限收窄由 protection_narrowed / regular_filter_changed 兜底。
                if paths_equal_ci(new_root, old_root) {
                    return false;
                }
                !path_chain_admitted_normally(
                    new_root,
                    old_root,
                    &new_filter,
                    new.include_hidden,
                    new.has_fda,
                    new_protected,
                )
            }
        }
    });
    let mount_exclude_added = new
        .excluded_mount_roots
        .iter()
        .any(|m| !path_list_contains(&old.excluded_mount_roots, Path::new(m)));
    let protection_narrowed = new_protected
        .iter()
        .any(|p| !old_protected.iter().any(|op| paths_equal_ci(p, op)));
    let regular_filter_changed = !path_sets_equal(&old.exclude_paths, &new.exclude_paths)
        || old.exclude != new.exclude
        || old.exclude_globs != new.exclude_globs
        || old.include_hidden != new.include_hidden
        || old.exclude_sensitive != new.exclude_sensitive
        || !sensitive_sets_equal(&old.sensitive_names, &new.sensitive_names);

    let has_narrowing = root_removed_or_downgraded
        || mount_exclude_added
        || protection_narrowed
        || regular_filter_changed
        || old.filter_rules_version < new.filter_rules_version;

    if !scan_roots.is_empty() {
        PrimaryScopeAction::IncrementalUpdate {
            prune_first: has_narrowing,
            scan_roots,
        }
    } else if has_narrowing {
        PrimaryScopeAction::PruneOnly
    } else {
        PrimaryScopeAction::NoOp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_lexical_pathbuf_collapses_parent_segments_and_preserves_empty() {
        assert_eq!(normalize_lexical_pathbuf(Path::new("/a/./b/../c/")), "/a/c");
        assert_eq!(normalize_lexical_pathbuf(Path::new("/../x")), "/x");
        assert_eq!(normalize_lexical_pathbuf(Path::new("/")), "/");
        assert_eq!(normalize_lexical_pathbuf(Path::new("")), "");
    }

    fn base_primary_snapshot() -> PrimaryScopeSnapshot {
        PrimaryScopeSnapshot {
            schema_version: PRIMARY_SCOPE_SCHEMA_VERSION,
            filter_rules_version: FILTER_RULES_VERSION,
            primary_roots: vec!["/Users/dev".into()],
            shallow_app_roots: vec![],
            excluded_mount_roots: vec![],
            exclude_paths: vec!["/System".into(), "/Users/dev/Library".into()],
            exclude: vec!["Contents".into(), "node_modules".into()],
            exclude_globs: vec![],
            include_hidden: false,
            exclude_sensitive: true,
            sensitive_names: vec![".aws".into(), ".ssh".into()],
            has_fda: false,
            granted_protected_dirs: vec![],
        }
    }

    fn base_volume_snapshot() -> VolumeScopeSnapshot {
        VolumeScopeSnapshot {
            schema_version: VOLUME_SCOPE_SCHEMA_VERSION,
            filter_rules_version: FILTER_RULES_VERSION,
            exclude_subpaths: vec!["Cache".into()],
            exclude: vec!["Contents".into(), "node_modules".into()],
            exclude_globs: vec![],
            include_hidden: false,
            exclude_sensitive: true,
            sensitive_names: vec![".aws".into(), ".ssh".into()],
        }
    }

    #[test]
    fn legacy_filter_rules_prune_without_changing_fingerprints() {
        fn legacy_json<T: Serialize>(snapshot: &T) -> serde_json::Value {
            let mut value = serde_json::to_value(snapshot).unwrap();
            value
                .as_object_mut()
                .unwrap()
                .remove("filter_rules_version");
            value
        }

        let current = base_primary_snapshot();
        let legacy: PrimaryScopeSnapshot = serde_json::from_value(legacy_json(&current)).unwrap();
        let home = Path::new("/Users/dev");
        let diff = |old: &PrimaryScopeSnapshot, new: &PrimaryScopeSnapshot| {
            diff_primary_scope_with_access_and_home(old, new, Some(home), |_| true)
        };
        assert_eq!(legacy.fingerprint_fnv1a(), current.fingerprint_fnv1a());
        assert_eq!(diff(&legacy, &current), PrimaryScopeAction::PruneOnly);
        assert_eq!(diff(&current, &legacy), PrimaryScopeAction::FullRebuild);

        let mut granted = current.clone();
        let documents = home.join("Documents");
        granted.granted_protected_dirs = vec![documents.to_string_lossy().into_owned()];
        assert_eq!(
            diff(&legacy, &granted),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: true,
                scan_roots: vec![documents],
            }
        );
        let mut widened = current;
        widened.include_hidden = true;
        assert_eq!(diff(&legacy, &widened), PrimaryScopeAction::FullRebuild);

        let current = base_volume_snapshot();
        let legacy: VolumeScopeSnapshot = serde_json::from_value(legacy_json(&current)).unwrap();
        assert_eq!(legacy.fingerprint_fnv1a(), current.fingerprint_fnv1a());
        assert_eq!(
            diff_volume_scope(&legacy, &current, false),
            VolumeScopeAction::PruneOnly
        );
        assert_eq!(
            diff_volume_scope(&current, &legacy, false),
            VolumeScopeAction::FullRebuild {
                reason: VolumeConfirmReason::SchemaUpgrade
            }
        );
        let mut widened = current.clone();
        widened.include_hidden = true;
        assert_eq!(
            diff_volume_scope(&legacy, &widened, false),
            VolumeScopeAction::FullRebuild {
                reason: VolumeConfirmReason::FilterWidened
            }
        );
        widened.filter_rules_version = legacy.filter_rules_version;
        assert_eq!(
            diff_volume_scope(&current, &widened, false),
            VolumeScopeAction::FullRebuild {
                reason: VolumeConfirmReason::SchemaUpgrade
            }
        );
    }

    #[test]
    fn confirm_reason_priority_never_downgrades() {
        use VolumeConfirmReason::*;
        assert_eq!(
            VolumeConfirmReason::merge(Some(FilterWidened), JournalInvalidated),
            JournalInvalidated
        );
        assert_eq!(
            VolumeConfirmReason::merge(Some(JournalInvalidated), FilterWidened),
            JournalInvalidated
        );
        assert_eq!(
            VolumeConfirmReason::merge(Some(JournalInvalidated), SchemaUpgrade),
            SchemaUpgrade
        );
        assert_eq!(
            VolumeConfirmReason::merge(Some(SchemaUpgrade), InitialScan),
            InitialScan
        );
        assert!(FilterWidened.allows_live_stream());
        assert!(!JournalInvalidated.allows_live_stream());
        assert!(!SchemaUpgrade.allows_live_stream());
        assert!(!InitialScan.allows_live_stream());
    }

    #[test]
    fn extract_volume_exclude_subpaths_handles_drift_and_ignores_outside_paths() {
        let mut cfg = AppConfig::default();
        cfg.index.exclude_paths = vec![
            "/Volumes".into(),
            "/Volumes/Disk".into(),
            "/Volumes/Disk/Cache/Tmp".into(),
            "/Volumes/Disk-1/Logs".into(),
            "/Users/dev/Downloads".into(),
            "/Volumes/OtherDisk/Secret".into(),
        ];

        let subpaths = extract_volume_exclude_subpaths(
            &cfg,
            Path::new("/Volumes/Disk"),
            Path::new("/Volumes/Disk-1"),
        );
        assert_eq!(subpaths, vec!["Cache/Tmp".to_string(), "Logs".to_string()]);
    }

    #[test]
    fn volume_diff_classifies_widening_narrowing_aba_and_noop() {
        let old = base_volume_snapshot();
        assert_eq!(diff_volume_scope(&old, &old, false), VolumeScopeAction::NoOp);
        assert_eq!(
            diff_volume_scope(&old, &old, true),
            VolumeScopeAction::PruneOnly
        );

        let mut schema_bumped = old.clone();
        schema_bumped.schema_version += 1;
        assert_eq!(
            diff_volume_scope(&old, &schema_bumped, false),
            VolumeScopeAction::FullRebuild {
                reason: VolumeConfirmReason::SchemaUpgrade
            }
        );

        // 新增本卷排除子路径 -> PruneOnly
        let mut narrowed = old.clone();
        narrowed.exclude_subpaths = vec!["Cache".into(), "Temp".into()];
        assert_eq!(
            diff_volume_scope(&old, &narrowed, false),
            VolumeScopeAction::PruneOnly
        );

        // 用更浅祖先替换原排除子路径仍属收窄（未宽化）
        let mut deeper_old = old.clone();
        deeper_old.exclude_subpaths = vec!["Cache/Sub".into()];
        assert_eq!(
            diff_volume_scope(&deeper_old, &old, false),
            VolumeScopeAction::PruneOnly
        );

        // 移除排除子路径 / 排除名 / 开启隐藏 / 关闭敏感保护均属宽化
        let mut widened = old.clone();
        widened.exclude_subpaths.clear();
        assert_eq!(
            diff_volume_scope(&old, &widened, false),
            VolumeScopeAction::FullRebuild {
                reason: VolumeConfirmReason::FilterWidened
            }
        );

        let mut hidden_on = old.clone();
        hidden_on.include_hidden = true;
        assert_eq!(
            diff_volume_scope(&old, &hidden_on, false),
            VolumeScopeAction::FullRebuild {
                reason: VolumeConfirmReason::FilterWidened
            }
        );
    }

    #[test]
    fn primary_diff_handles_roots_shallow_transitions_mounts_and_fda() {
        let protected = vec![PathBuf::from("/Users/dev/Desktop")];
        let old = base_primary_snapshot();

        // 1. 新增穿透排除墙的子根 -> IncrementalUpdate（需补扫）
        let mut add_pierced = old.clone();
        add_pierced.primary_roots.push("/Users/dev/Library/WeWork".into());
        assert_eq!(
            diff_primary_scope_with(&old, &add_pierced, &protected, |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: false,
                scan_roots: vec![PathBuf::from("/Users/dev/Library/WeWork")],
            }
        );

        // 2. 同时删根 + 增根 -> IncrementalUpdate { prune_first: true }
        let mut swap_roots = old.clone();
        swap_roots.primary_roots = vec!["/Users/dev/Work".into(), "/opt/code".into()];
        assert_eq!(
            diff_primary_scope_with(&old, &swap_roots, &protected, |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: true,
                scan_roots: vec![PathBuf::from("/opt/code")],
            }
        );

        // 3. 浅层应用根升格为普通根 (/Applications) -> IncrementalUpdate
        let mut with_shallow = old.clone();
        with_shallow.primary_roots.push("/Applications".into());
        with_shallow.shallow_app_roots.push("/Applications".into());

        let mut upgraded = with_shallow.clone();
        upgraded.shallow_app_roots.clear();
        assert_eq!(
            diff_primary_scope_with(&with_shallow, &upgraded, &protected, |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: false,
                scan_roots: vec![PathBuf::from("/Applications")],
            }
        );

        // 4. 普通根降格回浅层根 -> PruneOnly
        assert_eq!(
            diff_primary_scope_with(&upgraded, &with_shallow, &protected, |_| true),
            PrimaryScopeAction::PruneOnly
        );

        // 5. 子根 /Applications/Utilities 从普通降格回浅层 /Applications -> PruneOnly
        let mut with_utilities = with_shallow.clone();
        with_utilities
            .primary_roots
            .push("/Applications/Utilities".into());
        assert_eq!(
            diff_primary_scope_with(&with_shallow, &with_utilities, &protected, |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: false,
                scan_roots: vec![PathBuf::from("/Applications/Utilities")],
            }
        );
        assert_eq!(
            diff_primary_scope_with(&with_utilities, &with_shallow, &protected, |_| true),
            PrimaryScopeAction::PruneOnly
        );

        // 6. 失去 FDA -> PruneOnly；获得 FDA -> IncrementalUpdate 补扫受保护目录
        let mut with_fda = old.clone();
        with_fda.has_fda = true;
        assert_eq!(
            diff_primary_scope_with(&with_fda, &old, &protected, |_| true),
            PrimaryScopeAction::PruneOnly
        );
        assert_eq!(
            diff_primary_scope_with(&old, &with_fda, &protected, |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: false,
                scan_roots: vec![PathBuf::from("/Users/dev/Desktop")],
            }
        );

        // 7. 挂载排除根移除分流：漂移卸载（不在主根下）-> NoOp；嵌套卷移出配置且在主根下 -> IncrementalUpdate
        let mut with_external_mount = old.clone();
        with_external_mount
            .excluded_mount_roots
            .push("/Volumes/Disk-1".into());
        assert_eq!(
            diff_primary_scope_with(&with_external_mount, &old, &protected, |_| false),
            PrimaryScopeAction::NoOp
        );

        let mut with_nested_mount = old.clone();
        with_nested_mount
            .excluded_mount_roots
            .push("/Users/dev/mnt/share".into());
        assert_eq!(
            diff_primary_scope_with(&with_nested_mount, &old, &protected, |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: false,
                scan_roots: vec![PathBuf::from("/Users/dev/mnt/share")],
            }
        );

        // 8. 移除与主根完全无交集的排除路径不触发 FullRebuild
        let mut with_unrelated_ex = old.clone();
        with_unrelated_ex
            .exclude_paths
            .push("/Volumes/Ext/Cache".into());
        assert_eq!(
            diff_primary_scope_with(&with_unrelated_ex, &old, &protected, |_| true),
            PrimaryScopeAction::PruneOnly
        );

        // 9. 无 FDA 且包含受保护目录根时，相同快照必须判定为 NoOp，绝不误报 PruneOnly
        let protected_with_doc = vec![PathBuf::from("/Users/dev/Documents")];
        let mut no_fda_protected = old.clone();
        no_fda_protected.has_fda = false;
        no_fda_protected
            .primary_roots
            .push("/Users/dev/Documents".into());
        assert_eq!(
            diff_primary_scope_with(
                &no_fda_protected,
                &no_fda_protected,
                &protected_with_doc,
                |_| true
            ),
            PrimaryScopeAction::NoOp
        );

        // 10. 主根为 `/` 时移除落在新 excluded_mount_roots 下的外置卷子排除路径，不得误判主索引 FullRebuild
        let root_old = PrimaryScopeSnapshot {
            schema_version: PRIMARY_SCOPE_SCHEMA_VERSION,
            filter_rules_version: FILTER_RULES_VERSION,
            primary_roots: vec!["/".into()],
            shallow_app_roots: vec![],
            exclude_paths: vec!["/Volumes/ExtDisk/Cache".into()],
            excluded_mount_roots: vec!["/Volumes/ExtDisk".into()],
            exclude: vec![],
            exclude_globs: vec![],
            include_hidden: false,
            exclude_sensitive: true,
            sensitive_names: vec![],
            has_fda: true,
            granted_protected_dirs: vec![],
        };
        let mut root_new = root_old.clone();
        root_new.exclude_paths.clear();
        assert_eq!(
            diff_primary_scope_with(&root_old, &root_new, &[], |_| true),
            PrimaryScopeAction::PruneOnly
        );
    }

    #[test]
    fn legacy_exclude_names_keep_scope_fingerprints_and_skip_rebuild() {
        let legacy_config = AppConfig::from_toml(
            r#"[index]
index_paths = ["/Users/dev/Documents"]
exclude = ["release[1]", "*.tmp"]
exclude_paths = []
sensitive_names = []
"#,
        )
        .unwrap();
        assert!(legacy_config.index.exclude_globs.is_empty());

        let old_primary: PrimaryScopeSnapshot = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "primary_roots": ["/Users/dev/Documents"],
            "shallow_app_roots": [],
            "excluded_mount_roots": [],
            "exclude_paths": [],
            "exclude": ["*.tmp", "release[1]"],
            "include_hidden": false,
            "exclude_sensitive": true,
            "sensitive_names": [],
            "has_fda": true
        }))
        .unwrap();
        let old_volume: VolumeScopeSnapshot = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "exclude_subpaths": [],
            "exclude": ["*.tmp", "release[1]"],
            "include_hidden": false,
            "exclude_sensitive": true,
            "sensitive_names": []
        }))
        .unwrap();
        let primary_roots = [PathBuf::from("/Users/dev/Documents")];
        let volume_root = Path::new("/Volumes/Data");
        let primary = PrimaryScopeSnapshot::from_inputs(&legacy_config, &primary_roots, &[], true);
        let volume = VolumeScopeSnapshot::from_config(&legacy_config, volume_root, volume_root);
        assert_eq!(primary.fingerprint_fnv1a(), 0x3c69_fded_045e_4a59);
        assert_eq!(volume.fingerprint_fnv1a(), 0x23c0_8dd1_8da6_f5fc);
        assert_eq!(old_primary.fingerprint_fnv1a(), primary.fingerprint_fnv1a());
        assert_eq!(old_volume.fingerprint_fnv1a(), volume.fingerprint_fnv1a());
        assert_eq!(
            diff_primary_scope_lexical(&old_primary, &primary),
            PrimaryScopeAction::PruneOnly
        );
        assert_eq!(
            diff_volume_scope(&old_volume, &volume, false),
            VolumeScopeAction::PruneOnly
        );

        let mut new_config = legacy_config;
        new_config.index.exclude_globs = vec!["backup{old".into()];
        assert_eq!(
            PrimaryScopeSnapshot::from_inputs(&new_config, &primary_roots, &[], true),
            primary
        );
        assert_eq!(
            VolumeScopeSnapshot::from_config(&new_config, volume_root, volume_root),
            volume
        );
    }

    #[test]
    fn test_primary_and_volume_scope_diff_on_wildcard_exclude_changes() {
        let old = PrimaryScopeSnapshot {
            schema_version: PRIMARY_SCOPE_SCHEMA_VERSION,
            filter_rules_version: FILTER_RULES_VERSION,
            primary_roots: vec!["/Users/dev/Documents".into()],
            shallow_app_roots: vec![],
            exclude_paths: vec![],
            excluded_mount_roots: vec![],
            exclude: vec!["node_modules".into()],
            exclude_globs: vec![],
            include_hidden: false,
            exclude_sensitive: true,
            sensitive_names: vec![],
            has_fda: true,
            granted_protected_dirs: vec![],
        };

        let mut added_glob = old.clone();
        added_glob.exclude_globs.push("~$*".into());
        assert_eq!(
            diff_primary_scope_with(&old, &added_glob, &[], |_| true),
            PrimaryScopeAction::PruneOnly
        );
        assert_eq!(
            diff_primary_scope_with(&added_glob, &old, &[], |_| true),
            PrimaryScopeAction::FullRebuild
        );

        let policy = crate::filter::CompiledFilter::from_primary_snapshot(&added_glob);
        assert_eq!(
            policy.evaluate(Path::new("/Users/dev/Documents/~$Budget.xlsx"), false),
            crate::filter::ScopeDecision::HardDrop,
            "PruneOnly pass with updated snapshot policy must drop `~$*` entries"
        );
        assert_eq!(
            policy.evaluate(Path::new("/Users/dev/Documents/Budget.xlsx"), false),
            crate::filter::ScopeDecision::IndexNormally
        );

        let vol_old = VolumeScopeSnapshot {
            schema_version: VOLUME_SCOPE_SCHEMA_VERSION,
            filter_rules_version: FILTER_RULES_VERSION,
            exclude_subpaths: vec![],
            exclude: vec!["node_modules".into()],
            exclude_globs: vec![],
            include_hidden: false,
            exclude_sensitive: true,
            sensitive_names: vec![],
        };
        let mut vol_added = vol_old.clone();
        vol_added.exclude_globs.push("~$*".into());
        assert_eq!(
            diff_volume_scope(&vol_old, &vol_added, false),
            VolumeScopeAction::PruneOnly
        );
        assert!(matches!(
            diff_volume_scope(&vol_added, &vol_old, false),
            VolumeScopeAction::FullRebuild { .. }
        ));
    }

    #[test]
    fn protected_grants_scan_only_one_admitted_data_volume_representation() {
        let home = Path::new("/Users/dev");
        let normal = home.join("Documents");
        let data_home = Path::new("/System/Volumes/Data/Users/dev");
        let data = data_home.join("Documents");
        for (roots, fda, expected) in [
            (vec![home], false, &normal),
            (vec![data_home], false, &data),
            (vec![data_home], true, &data),
            (vec![Path::new("/")], false, &normal),
            (vec![data.as_path()], false, &data),
            (vec![Path::new("/"), data.as_path()], false, &data),
        ] {
            let mut old = base_primary_snapshot();
            old.primary_roots = roots
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            old.exclude_paths.clear();
            let mut new = old.clone();
            new.has_fda = fda;
            if !fda {
                new.granted_protected_dirs = vec![normal.to_string_lossy().into_owned()];
            }
            assert_eq!(
                diff_primary_scope_with_access_and_home(&old, &new, Some(home), |path| path
                    == normal
                    || path == data),
                PrimaryScopeAction::IncrementalUpdate {
                    prune_first: false,
                    scan_roots: vec![expected.clone()]
                },
                "roots={roots:?}, fda={fda}"
            );
        }
    }

    #[test]
    fn granted_protected_dirs_transitions_and_fingerprint_compat() {
        let home = Path::new("/Users/dev");
        let desktop = home.join("Desktop");
        let documents = home.join("Documents");
        let downloads = home.join("Downloads");

        // 1. has_fda = true normalizes granted_protected_dirs away and keeps identical fingerprint
        let mut fda_base = base_primary_snapshot();
        fda_base.has_fda = true;
        let cfg = AppConfig::default();
        let fda_with_extra = PrimaryScopeSnapshot::from_inputs_with_granted(
            &cfg,
            &[home.to_path_buf()],
            &[],
            true,
            &[downloads.to_string_lossy().into_owned()],
        );
        assert!(fda_with_extra.granted_protected_dirs.is_empty());
        let fda_clean = PrimaryScopeSnapshot::from_inputs(&cfg, &[home.to_path_buf()], &[], true);
        assert_eq!(fda_with_extra, fda_clean);
        assert_eq!(fda_with_extra.fingerprint_fnv1a(), fda_clean.fingerprint_fnv1a());

        // 2. Granting Downloads under ~ -> IncrementalUpdate scanning only ~/Downloads
        let none_granted = base_primary_snapshot();
        let mut dl_granted = none_granted.clone();
        dl_granted.granted_protected_dirs = vec![downloads.to_string_lossy().into_owned()];
        assert_ne!(
            none_granted.fingerprint_fnv1a(),
            dl_granted.fingerprint_fnv1a()
        );
        assert_eq!(
            diff_primary_scope_with_access_and_home(&none_granted, &dl_granted, Some(home), |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: false,
                scan_roots: vec![downloads.clone()],
            }
        );

        // 3. Revoking Downloads -> PruneOnly
        assert_eq!(
            diff_primary_scope_with_access_and_home(&dl_granted, &none_granted, Some(home), |_| true),
            PrimaryScopeAction::PruneOnly
        );

        // 4. Simultaneous grant Documents + revoke Downloads -> IncrementalUpdate with prune_first
        let mut doc_granted = none_granted.clone();
        doc_granted.granted_protected_dirs = vec![documents.to_string_lossy().into_owned()];
        assert_eq!(
            diff_primary_scope_with_access_and_home(&dl_granted, &doc_granted, Some(home), |_| true),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: true,
                scan_roots: vec![documents.clone()],
            }
        );

        // 5. Upgrading Downloads -> FDA does not redundantly rescan ~/Downloads
        let mut full_fda = none_granted.clone();
        full_fda.has_fda = true;
        full_fda.granted_protected_dirs.clear();
        let upgrade_action =
            diff_primary_scope_with_access_and_home(&dl_granted, &full_fda, Some(home), |_| true);
        match upgrade_action {
            PrimaryScopeAction::IncrementalUpdate {
                prune_first,
                scan_roots,
            } => {
                assert!(!prune_first);
                assert!(scan_roots.contains(&desktop));
                assert!(scan_roots.contains(&documents));
                assert!(!scan_roots.contains(&downloads));
            }
            other => panic!("expected IncrementalUpdate, got {other:?}"),
        }

        // 6. Downgrading FDA -> Downloads still granted triggers PruneOnly
        assert_eq!(
            diff_primary_scope_with_access_and_home(&full_fda, &dl_granted, Some(home), |_| true),
            PrimaryScopeAction::PruneOnly
        );

        // 7. Explicit subdir ~/Downloads/Work transitions from blocked -> IncrementalUpdate on grant
        let work = downloads.join("Work");
        let mut explicit_none = none_granted.clone();
        explicit_none.primary_roots = vec![work.to_string_lossy().into_owned()];
        let mut explicit_dl = explicit_none.clone();
        explicit_dl.granted_protected_dirs = vec![downloads.to_string_lossy().into_owned()];
        assert_eq!(
            diff_primary_scope_with_access_and_home(
                &explicit_none,
                &explicit_dl,
                Some(home),
                |_| true
            ),
            PrimaryScopeAction::IncrementalUpdate {
                prune_first: false,
                scan_roots: vec![work],
            }
        );
    }
}
