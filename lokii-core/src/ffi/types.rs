use super::*;

// ── UniFFI Records ──────────────────────────────────────────────────────

/// Search result exposed to Swift via UniFFI.
#[derive(uniffi::Record)]
pub struct FfiSearchResult {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
    pub created: u64,
    pub extension: String,
    pub score: f64,
    pub match_positions: Vec<FfiMatchRange>,
    pub parent_match_positions: Vec<FfiMatchRange>,
    pub search_mode: FfiSearchMode,
    pub is_offline: bool,
    pub volume_name: Option<String>,
}

/// A byte range for match highlighting.
#[derive(uniffi::Record)]
pub struct FfiMatchRange {
    pub start: u32,
    pub end: u32,
}

/// Index statistics exposed to Swift.
#[derive(uniffi::Record)]
pub struct FfiIndexStats {
    pub total_count: u64,
    pub is_ready: bool,
}

/// Search response including optional error string and case sensitivity flag.
#[derive(uniffi::Record)]
pub struct FfiSearchResponse {
    pub results: Vec<FfiSearchResult>,
    pub error: Option<String>,
    pub is_case_sensitive: bool,
    pub effective_mode: FfiSearchMode,
    /// 结果为空且查询路径命中排除规则时的命中片段，供界面解释「为什么搜不到」。
    pub hint: Option<String>,
}

/// Status snapshot for a configured mounted volume slot.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiVolumeStatus {
    pub volume_id: String,
    pub configured_path: String,
    pub active_path: Option<String>,
    pub display_name: String,
    pub kind: String,
    pub state: FfiVolumeState,
    pub entry_count: u64,
    pub last_sync_at: Option<u64>,
    pub is_remounted: bool,
    pub has_cache: bool,
    pub confirm_reason: Option<FfiVolumeConfirmReason>,
    pub scanned_count: u64,
    pub supports_persistent_journal: bool,
    pub update_mode: FfiVolumeUpdateMode,
}

/// 卷内容如何保持最新；`explicit` 表示用户已为该卷单独设置过重扫方式
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiVolumeUpdateMode {
    Live,
    Periodic { minutes: u64, explicit: bool },
    Manual {
        reason: FfiManualUpdateReason,
        explicit: bool,
    },
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiManualUpdateReason {
    NetworkShare,
    NoEventJournal,
}

/// 用户为单个卷选择的定时重扫方式
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiVolumeRescanSetting {
    /// 跟随全局默认
    Inherit,
    /// 不自动更新
    Off,
    Every { minutes: u64 },
}

impl From<crate::volume_manager::VolumeUpdateMode> for FfiVolumeUpdateMode {
    fn from(mode: crate::volume_manager::VolumeUpdateMode) -> Self {
        use crate::volume_manager::{ManualUpdateReason, VolumeUpdateMode};
        match mode {
            VolumeUpdateMode::Live => Self::Live,
            VolumeUpdateMode::Periodic { minutes, explicit } => Self::Periodic { minutes, explicit },
            VolumeUpdateMode::Manual { reason, explicit } => Self::Manual {
                reason: match reason {
                    ManualUpdateReason::NetworkShare => FfiManualUpdateReason::NetworkShare,
                    ManualUpdateReason::NoEventJournal => FfiManualUpdateReason::NoEventJournal,
                },
                explicit,
            },
        }
    }
}

impl From<FfiVolumeRescanSetting> for config::VolumeRescanSetting {
    fn from(setting: FfiVolumeRescanSetting) -> Self {
        match setting {
            FfiVolumeRescanSetting::Inherit => Self::Inherit,
            FfiVolumeRescanSetting::Off => Self::Off,
            FfiVolumeRescanSetting::Every { minutes } => Self::EveryMinutes(minutes),
        }
    }
}

/// Real-time query semantic preview flags for frontend toolbar badges.
#[derive(uniffi::Record, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FfiQueryPreview {
    pub has_effective_uppercase: bool,
    pub has_regex_sugar: bool,
}

/// macOS Dock icon visibility policy exposed via UniFFI.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiDockIconMode {
    Always,
    WhenOpen,
    Never,
}

impl From<config::DockIconMode> for FfiDockIconMode {
    fn from(mode: config::DockIconMode) -> Self {
        match mode {
            config::DockIconMode::Always => Self::Always,
            config::DockIconMode::WhenOpen => Self::WhenOpen,
            config::DockIconMode::Never => Self::Never,
        }
    }
}

/// Typed general settings exposed via UniFFI for compile-time safe defaults.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiGeneralConfig {
    pub language: String,
    pub dock_icon_mode: FfiDockIconMode,
    pub terminal_bundle_id: String,
    pub hide_results_when_empty: bool,
}

/// Typed index settings exposed via UniFFI for compile-time safe defaults.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiIndexConfig {
    pub index_paths: Vec<String>,
    pub index_apps: bool,
    pub exclude: Vec<String>,
    pub exclude_paths: Vec<String>,
    pub include_hidden: bool,
    pub exclude_sensitive: bool,
    pub sensitive_names: Vec<String>,
    pub max_results: u64,
    pub network_rescan_enabled: bool,
    pub network_rescan_minutes: u64,
    pub serial_scan_paths: Vec<String>,
}

/// Typed window settings exposed via UniFFI for compile-time safe defaults.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiWindowConfig {
    pub hide_on_blur: bool,
    pub remember_position: bool,
}

/// Typed application configuration snapshot exposed via UniFFI.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiAppConfig {
    pub general: FfiGeneralConfig,
    pub index: FfiIndexConfig,
    pub window: FfiWindowConfig,
}

// ── UniFFI Enums & Errors ───────────────────────────────────────────────

/// Errors surfaced across the UniFFI boundary.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum FfiError {
    IoError { message: String },
}

impl std::fmt::Display for FfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FfiError::IoError { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for FfiError {}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiFileType {
    All,
    Document,
    Code,
    Image,
    Media,
    Archive,
    Folder,
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq, Eq)]
pub enum FfiCaseSensitivity {
    Auto,
    Sensitive,
    Insensitive,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiSearchMode {
    Auto,
    Substring,
    Wildcard,
    Regex,
    Fuzzy,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiSearchSort {
    Relevance,
    SizeDesc,
    SizeAsc,
    ModifiedDesc,
    ModifiedAsc,
    CreatedDesc,
    CreatedAsc,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiPrimaryScopeAction {
    NoOp,
    PruneOnly,
    IncrementalUpdate,
    FullRebuild,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiPathDiagnosisStatus {
    Indexed,
    OutsideIndexRoots,
    ExcludedByPathPrefix,
    ExcludedByName,
    ExcludedByHidden,
    ExcludedBySensitive,
    ExcludedByShallowApp,
    ExcludedByPackageBundle,
    ProtectedByFda,
    SymlinkNotFollowed,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiPathDiagnosis {
    pub normalized_path: String,
    pub status: FfiPathDiagnosisStatus,
    pub matched_root: Option<String>,
    pub matched_rule: Option<String>,
    pub is_preset_rule: bool,
    pub pierced_exclude_path: Option<String>,
    pub symlink_target: Option<String>,
    pub suggested_index_path: Option<String>,
    pub also_requires_fda: bool,
    pub exists_on_disk: Option<bool>,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiVolumeState {
    Online,
    Syncing,
    NeedsConfirmation,
    Offline,
    Missing,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiVolumeConfirmReason {
    InitialScan,
    FilterWidened,
    JournalInvalidated,
    SchemaUpgrade,
}

#[derive(uniffi::Enum)]
pub enum FfiStartupMode {
    HotStart { cached_count: u64 },
    ColdStart { scanned_count: u64 },
    Failed { message: String },
}

// ── Callback Interface ──────────────────────────────────────────────────

/// Callback interface for Rust -> Swift event notifications.
#[uniffi::export(with_foreign)]
pub trait EventHandler: Send + Sync {
    fn on_index_progress(&self, phase: String, scanned_files: u64);
    fn on_index_ready(&self, total: u64);
    fn on_index_updated(&self, new_total: u64);
    fn on_watcher_error(&self, msg: String);
    fn on_config_reloaded(&self);
    fn on_volume_statuses_changed(&self);
}

// ── Duplicate Finder UniFFI Types ───────────────────────────────────────

/// Scan scope and threshold parameters passed across UniFFI for duplicate file discovery.
#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiDuplicateScanRequest {
    pub include_primary: bool,
    pub volume_ids: Vec<String>,
    pub scope_path: Option<String>,
    pub min_size_bytes: u64,
    pub category: Option<String>,
    pub max_groups: u32,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiDuplicateScanPhase {
    Collecting,
    Sampling,
    Hashing,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiDuplicateScanProgress {
    pub task_id: u64,
    pub phase: FfiDuplicateScanPhase,
    pub processed_items: u64,
    pub total_items: u64,
    pub processed_bytes: u64,
    pub total_bytes: u64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiDuplicateItem {
    pub path: String,
    pub name: String,
    pub parent: String,
    pub size: u64,
    pub modified: u64,
    pub created_at: u64,
    pub volume_id: Option<String>,
    pub volume_name: Option<String>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiDuplicateGroup {
    pub content_hash: String,
    pub file_size: u64,
    pub reclaimable_bytes: u64,
    pub items: Vec<FfiDuplicateItem>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiDuplicateScanStats {
    pub bucketed_candidates: u64,
    pub sampling_eliminated: u64,
    pub verified_groups: u64,
    pub total_reclaimable_bytes: u64,
    pub truncated_group_count: u64,
    pub skipped_offline_volumes: u64,
    pub skipped_dataless_files: u64,
    pub skipped_hardlink_aliases: u64,
    pub skipped_symlinks: u64,
    pub skipped_unreadable_files: u64,
    pub skipped_missing_or_changed: u64,
    pub duration_ms: u64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiDuplicateScanReport {
    pub task_id: u64,
    pub groups: Vec<FfiDuplicateGroup>,
    pub stats: FfiDuplicateScanStats,
}

/// Callback interface for asynchronous duplicate scan progress and terminal outcomes.
#[uniffi::export(with_foreign)]
pub trait DuplicateScanCallback: Send + Sync {
    fn on_progress(&self, progress: FfiDuplicateScanProgress);
    fn on_completed(&self, report: FfiDuplicateScanReport);
    fn on_cancelled(&self, task_id: u64);
    fn on_error(&self, task_id: u64, message: String);
}

// ── Conversion helpers ──────────────────────────────────────────────────

impl From<&FfiSearchMode> for SearchMode {
    fn from(m: &FfiSearchMode) -> Self {
        match m {
            FfiSearchMode::Auto => SearchMode::Auto,
            FfiSearchMode::Substring => SearchMode::Substring,
            FfiSearchMode::Wildcard => SearchMode::Wildcard,
            FfiSearchMode::Regex => SearchMode::Regex,
            FfiSearchMode::Fuzzy => SearchMode::Fuzzy,
        }
    }
}

impl From<SearchMode> for FfiSearchMode {
    fn from(m: SearchMode) -> Self {
        match m {
            SearchMode::Auto => FfiSearchMode::Auto,
            SearchMode::Substring => FfiSearchMode::Substring,
            SearchMode::Wildcard => FfiSearchMode::Wildcard,
            SearchMode::Regex => FfiSearchMode::Regex,
            SearchMode::Fuzzy => FfiSearchMode::Fuzzy,
        }
    }
}

impl From<FfiSearchSort> for search::SearchSort {
    fn from(sort: FfiSearchSort) -> Self {
        match sort {
            FfiSearchSort::Relevance => search::SearchSort::Relevance,
            FfiSearchSort::SizeDesc => search::SearchSort::SizeDesc,
            FfiSearchSort::SizeAsc => search::SearchSort::SizeAsc,
            FfiSearchSort::ModifiedDesc => search::SearchSort::ModifiedDesc,
            FfiSearchSort::ModifiedAsc => search::SearchSort::ModifiedAsc,
            FfiSearchSort::CreatedDesc => search::SearchSort::CreatedDesc,
            FfiSearchSort::CreatedAsc => search::SearchSort::CreatedAsc,
        }
    }
}

impl From<FfiCaseSensitivity> for search::CaseSensitivity {
    fn from(mode: FfiCaseSensitivity) -> Self {
        match mode {
            FfiCaseSensitivity::Auto => search::CaseSensitivity::Auto,
            FfiCaseSensitivity::Sensitive => search::CaseSensitivity::Sensitive,
            FfiCaseSensitivity::Insensitive => search::CaseSensitivity::Insensitive,
        }
    }
}

impl From<PrimaryScopeAction> for FfiPrimaryScopeAction {
    fn from(action: PrimaryScopeAction) -> Self {
        match action {
            PrimaryScopeAction::NoOp => FfiPrimaryScopeAction::NoOp,
            PrimaryScopeAction::PruneOnly => FfiPrimaryScopeAction::PruneOnly,
            PrimaryScopeAction::IncrementalUpdate { .. } => {
                FfiPrimaryScopeAction::IncrementalUpdate
            }
            PrimaryScopeAction::FullRebuild => FfiPrimaryScopeAction::FullRebuild,
        }
    }
}

impl From<crate::filter::PathDiagnosisStatus> for FfiPathDiagnosisStatus {
    fn from(status: crate::filter::PathDiagnosisStatus) -> Self {
        match status {
            crate::filter::PathDiagnosisStatus::Indexed => Self::Indexed,
            crate::filter::PathDiagnosisStatus::OutsideIndexRoots => Self::OutsideIndexRoots,
            crate::filter::PathDiagnosisStatus::ExcludedByPathPrefix => Self::ExcludedByPathPrefix,
            crate::filter::PathDiagnosisStatus::ExcludedByName => Self::ExcludedByName,
            crate::filter::PathDiagnosisStatus::ExcludedByHidden => Self::ExcludedByHidden,
            crate::filter::PathDiagnosisStatus::ExcludedBySensitive => Self::ExcludedBySensitive,
            crate::filter::PathDiagnosisStatus::ExcludedByShallowApp => Self::ExcludedByShallowApp,
            crate::filter::PathDiagnosisStatus::ExcludedByPackageBundle => {
                Self::ExcludedByPackageBundle
            }
            crate::filter::PathDiagnosisStatus::ProtectedByFda => Self::ProtectedByFda,
            crate::filter::PathDiagnosisStatus::SymlinkNotFollowed => Self::SymlinkNotFollowed,
        }
    }
}

impl From<crate::filter::PathDiagnosis> for FfiPathDiagnosis {
    fn from(diag: crate::filter::PathDiagnosis) -> Self {
        Self {
            normalized_path: diag.normalized_path,
            status: diag.status.into(),
            matched_root: diag.matched_root,
            matched_rule: diag.matched_rule,
            is_preset_rule: diag.is_preset_rule,
            pierced_exclude_path: diag.pierced_exclude_path,
            symlink_target: diag.symlink_target,
            suggested_index_path: diag.suggested_index_path,
            also_requires_fda: diag.also_requires_fda,
            exists_on_disk: diag.exists_on_disk,
        }
    }
}

impl From<VolumeState> for FfiVolumeState {
    fn from(state: VolumeState) -> Self {
        match state {
            VolumeState::Online => FfiVolumeState::Online,
            VolumeState::Syncing => FfiVolumeState::Syncing,
            VolumeState::NeedsConfirmation => FfiVolumeState::NeedsConfirmation,
            VolumeState::Offline => FfiVolumeState::Offline,
            VolumeState::Missing => FfiVolumeState::Missing,
        }
    }
}

impl From<VolumeConfirmReason> for FfiVolumeConfirmReason {
    fn from(reason: VolumeConfirmReason) -> Self {
        match reason {
            VolumeConfirmReason::InitialScan => FfiVolumeConfirmReason::InitialScan,
            VolumeConfirmReason::FilterWidened => FfiVolumeConfirmReason::FilterWidened,
            VolumeConfirmReason::JournalInvalidated => FfiVolumeConfirmReason::JournalInvalidated,
            VolumeConfirmReason::SchemaUpgrade => FfiVolumeConfirmReason::SchemaUpgrade,
        }
    }
}

pub(super) fn volume_kind_str(kind: VolumeKind) -> String {
    match kind {
        VolumeKind::LocalExternal => "local_external".to_string(),
        VolumeKind::Network => "network".to_string(),
    }
}

impl From<VolumeStatusInfo> for FfiVolumeStatus {
    fn from(info: VolumeStatusInfo) -> Self {
        Self {
            volume_id: info.volume_id,
            configured_path: info.configured_path,
            active_path: info.active_path,
            display_name: info.display_name,
            kind: volume_kind_str(info.kind),
            state: info.state.into(),
            entry_count: info.entry_count,
            last_sync_at: info.last_sync_at,
            is_remounted: info.is_remounted,
            has_cache: info.has_cache,
            confirm_reason: info.confirm_reason.map(Into::into),
            scanned_count: info.scanned_count,
            supports_persistent_journal: info.supports_persistent_journal,
            update_mode: info.update_mode.into(),
        }
    }
}

pub(super) fn convert_multi_results(results: Vec<MultiSearchResult>) -> Vec<FfiSearchResult> {
    results
        .into_iter()
        .map(|item| FfiSearchResult {
            name: item.result.entry.name,
            path: item.result.entry.path,
            is_dir: item.result.entry.is_dir,
            size: item.result.entry.size,
            modified: item.result.entry.modified,
            created: item.result.entry.created_at,
            extension: item.result.entry.extension,
            score: item.result.score,
            match_positions: convert_ranges(item.result.match_positions),
            parent_match_positions: convert_ranges(item.result.parent_match_positions),
            search_mode: item.result.search_mode.into(),
            is_offline: item.is_offline,
            volume_name: item.volume_name,
        })
        .collect()
}

/// Convert search byte ranges to FFI match range records.
pub(super) fn convert_ranges(ranges: Vec<(usize, usize)>) -> Vec<FfiMatchRange> {
    ranges
        .into_iter()
        .map(|(s, e)| FfiMatchRange {
            start: s as u32,
            end: e as u32,
        })
        .collect()
}

impl From<search::FileType> for FfiFileType {
    fn from(value: search::FileType) -> Self {
        match value {
            search::FileType::All => Self::All,
            search::FileType::Document => Self::Document,
            search::FileType::Code => Self::Code,
            search::FileType::Image => Self::Image,
            search::FileType::Media => Self::Media,
            search::FileType::Archive => Self::Archive,
            search::FileType::Folder => Self::Folder,
        }
    }
}

impl From<FfiDockIconMode> for config::DockIconMode {
    fn from(mode: FfiDockIconMode) -> Self {
        match mode {
            FfiDockIconMode::Always => Self::Always,
            FfiDockIconMode::WhenOpen => Self::WhenOpen,
            FfiDockIconMode::Never => Self::Never,
        }
    }
}

impl FfiAppConfig {
    /// 把前端可编辑的配置叠加到当前生效配置上：前端未建模的字段（如全局快捷键）原样保留，
    /// 网络卷重扫间隔按与读取配置文件相同的规则规约。
    pub(super) fn applied_to(self, base: &AppConfig) -> AppConfig {
        let (network_rescan_enabled, network_rescan_minutes) = config::normalize_network_rescan(
            self.index.network_rescan_enabled,
            self.index.network_rescan_minutes,
        );
        let mut config = base.clone();
        config.general.language = self.general.language;
        config.general.dock_icon_mode = self.general.dock_icon_mode.into();
        config.general.terminal_bundle_id = self.general.terminal_bundle_id;
        config.general.hide_results_when_empty = self.general.hide_results_when_empty;
        config.index.index_paths = self.index.index_paths;
        config.index.index_apps = self.index.index_apps;
        config.index.exclude = self.index.exclude;
        config.index.exclude_paths = self.index.exclude_paths;
        config.index.include_hidden = self.index.include_hidden;
        config.index.exclude_sensitive = self.index.exclude_sensitive;
        config.index.sensitive_names = self.index.sensitive_names;
        config.index.max_results = usize::try_from(self.index.max_results).unwrap_or(usize::MAX);
        config.index.network_rescan_enabled = network_rescan_enabled;
        config.index.network_rescan_minutes = network_rescan_minutes;
        config.index.serial_scan_paths = self.index.serial_scan_paths;
        config.window.hide_on_blur = self.window.hide_on_blur;
        config.window.remember_position = self.window.remember_position;
        config
    }
}

impl From<AppConfig> for FfiAppConfig {
    fn from(cfg: AppConfig) -> Self {
        FfiAppConfig {
        general: FfiGeneralConfig {
            language: cfg.general.language,
            dock_icon_mode: cfg.general.dock_icon_mode.into(),
            terminal_bundle_id: cfg.general.terminal_bundle_id,
            hide_results_when_empty: cfg.general.hide_results_when_empty,
        },
        index: FfiIndexConfig {
            index_paths: cfg.index.index_paths,
            index_apps: cfg.index.index_apps,
            exclude: cfg.index.exclude,
            exclude_paths: cfg.index.exclude_paths,
            include_hidden: cfg.index.include_hidden,
            exclude_sensitive: cfg.index.exclude_sensitive,
            sensitive_names: cfg.index.sensitive_names,
            max_results: cfg.index.max_results as u64,
            network_rescan_enabled: cfg.index.network_rescan_enabled,
            network_rescan_minutes: cfg.index.network_rescan_minutes,
            serial_scan_paths: cfg.index.serial_scan_paths,
        },
        window: FfiWindowConfig {
            hide_on_blur: cfg.window.hide_on_blur,
            remember_position: cfg.window.remember_position,
        },
        }
    }
}

impl From<FfiDuplicateScanRequest> for crate::duplicates::DuplicateScanRequest {
    fn from(req: FfiDuplicateScanRequest) -> Self {
        Self {
            include_primary: req.include_primary,
            volume_ids: req.volume_ids,
            scope_path: req.scope_path,
            min_size_bytes: req.min_size_bytes,
            category: req.category,
            max_groups: req.max_groups,
        }
    }
}

impl From<crate::duplicates::DuplicateScanPhase> for FfiDuplicateScanPhase {
    fn from(phase: crate::duplicates::DuplicateScanPhase) -> Self {
        match phase {
            crate::duplicates::DuplicateScanPhase::Collecting => Self::Collecting,
            crate::duplicates::DuplicateScanPhase::Sampling => Self::Sampling,
            crate::duplicates::DuplicateScanPhase::Hashing => Self::Hashing,
        }
    }
}

impl From<(u64, crate::duplicates::DuplicateScanProgress)> for FfiDuplicateScanProgress {
    fn from((task_id, progress): (u64, crate::duplicates::DuplicateScanProgress)) -> Self {
        Self {
            task_id,
            phase: progress.phase.into(),
            processed_items: progress.processed_items,
            total_items: progress.total_items,
            processed_bytes: progress.processed_bytes,
            total_bytes: progress.total_bytes,
        }
    }
}

impl From<crate::duplicates::DuplicateItem> for FfiDuplicateItem {
    fn from(item: crate::duplicates::DuplicateItem) -> Self {
        Self {
            path: item.path,
            name: item.name,
            parent: item.parent,
            size: item.size,
            modified: item.modified,
            created_at: item.created_at,
            volume_id: item.volume_id,
            volume_name: item.volume_name,
        }
    }
}

impl From<crate::duplicates::DuplicateGroup> for FfiDuplicateGroup {
    fn from(group: crate::duplicates::DuplicateGroup) -> Self {
        Self {
            content_hash: group.content_hash,
            file_size: group.file_size,
            reclaimable_bytes: group.reclaimable_bytes,
            items: group.items.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<crate::duplicates::DuplicateScanStats> for FfiDuplicateScanStats {
    fn from(stats: crate::duplicates::DuplicateScanStats) -> Self {
        Self {
            bucketed_candidates: stats.bucketed_candidates,
            sampling_eliminated: stats.sampling_eliminated,
            verified_groups: stats.verified_groups,
            total_reclaimable_bytes: stats.total_reclaimable_bytes,
            truncated_group_count: stats.truncated_group_count,
            skipped_offline_volumes: stats.skipped_offline_volumes,
            skipped_dataless_files: stats.skipped_dataless_files,
            skipped_hardlink_aliases: stats.skipped_hardlink_aliases,
            skipped_symlinks: stats.skipped_symlinks,
            skipped_unreadable_files: stats.skipped_unreadable_files,
            skipped_missing_or_changed: stats.skipped_missing_or_changed,
            duration_ms: stats.duration_ms,
        }
    }
}

impl From<(u64, crate::duplicates::DuplicateScanReport)> for FfiDuplicateScanReport {
    fn from((task_id, report): (u64, crate::duplicates::DuplicateScanReport)) -> Self {
        Self {
            task_id,
            groups: report.groups.into_iter().map(Into::into).collect(),
            stats: report.stats.into(),
        }
    }
}
