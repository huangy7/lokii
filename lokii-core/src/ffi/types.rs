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
    pub display_name: Option<String>,
    pub display_match_positions: Vec<FfiMatchRange>,
}

/// A byte range for match highlighting.
#[derive(uniffi::Record)]
pub struct FfiMatchRange {
    pub start: u32,
    pub end: u32,
}

/// Target index shard scope for structured GUI searches.
#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq, Default)]
pub enum FfiSearchLocation {
    #[default]
    All,
    LocalOnly,
    Volume {
        volume_id: String,
    },
}

/// Index statistics exposed to Swift.
#[derive(uniffi::Record)]
pub struct FfiIndexStats {
    pub total_count: u64,
    pub primary_count: u64,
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
    /// 基于 K+1 探测判断当前查询在所选作用域内是否存在更多匹配条目。
    pub has_more: bool,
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
    pub network_live_watch_state: FfiNetworkLiveWatchState,
    pub mount_url: Option<String>,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiNetworkLiveWatchState {
    Disabled,
    Listening,
    Active,
}

impl From<crate::volume_manager::NetworkLiveWatchState> for FfiNetworkLiveWatchState {
    fn from(state: crate::volume_manager::NetworkLiveWatchState) -> Self {
        use crate::volume_manager::NetworkLiveWatchState;
        match state {
            NetworkLiveWatchState::Disabled => Self::Disabled,
            NetworkLiveWatchState::Listening => Self::Listening,
            NetworkLiveWatchState::Active => Self::Active,
        }
    }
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

/// Structured search request exposed to Swift via UniFFI.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiSearchRequest {
    pub query: String,
    pub mode: FfiSearchMode,
    pub case_sensitivity: FfiCaseSensitivity,
    pub include_offline: bool,
    pub sort: FfiSearchSort,
    pub match_path: bool,
    pub location: FfiSearchLocation,
    pub scope_dir: Option<String>,
    pub limit_override: Option<u64>,
}

/// Real-time query semantic preview flags for frontend toolbar badges.
#[derive(uniffi::Record, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FfiQueryPreview {
    pub has_effective_uppercase: bool,
    pub has_regex_sugar: bool,
    pub has_path_syntax: bool,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiModifiedTimePreset {
    Last7Days,
    Last30Days,
    OlderThan90Days,
    OlderThan180Days,
    OlderThan1Year,
}

impl From<crate::search::filter::ModifiedTimePreset> for FfiModifiedTimePreset {
    fn from(preset: crate::search::filter::ModifiedTimePreset) -> Self {
        use crate::search::filter::ModifiedTimePreset;
        match preset {
            ModifiedTimePreset::Last7Days => Self::Last7Days,
            ModifiedTimePreset::Last30Days => Self::Last30Days,
            ModifiedTimePreset::OlderThan90Days => Self::OlderThan90Days,
            ModifiedTimePreset::OlderThan180Days => Self::OlderThan180Days,
            ModifiedTimePreset::OlderThan1Year => Self::OlderThan1Year,
        }
    }
}

#[derive(uniffi::Record, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FfiFilterHighlightSpan {
    pub key_start_utf16: u32,
    pub key_len_utf16: u32,
    pub value_start_utf16: u32,
    pub value_len_utf16: u32,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiQueryAnalysis {
    pub preview: FfiQueryPreview,
    pub keyword: String,
    pub selected_types: Vec<FfiFileType>,
    pub min_size_bytes: Option<u64>,
    pub max_size_bytes: Option<u64>,
    pub modified_preset: Option<FfiModifiedTimePreset>,
    pub custom_modified_tokens: Vec<String>,
    pub highlight_spans: Vec<FfiFilterHighlightSpan>,
    pub diagnostic_path_candidate: Option<String>,
    pub has_inline_scope: bool,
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
    pub show_menu_bar_icon: bool,
    pub terminal_bundle_id: String,
    pub hide_results_when_empty: bool,
    pub default_sort: FfiSearchSort,
}

/// Typed index settings exposed via UniFFI for compile-time safe defaults.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiIndexConfig {
    pub index_paths: Vec<String>,
    pub index_apps: bool,
    pub exclude: Vec<String>,
    pub exclude_globs: Vec<String>,
    pub exclude_paths: Vec<String>,
    pub include_hidden: bool,
    pub exclude_sensitive: bool,
    pub sensitive_names: Vec<String>,
    pub max_results: u64,
    pub network_live_watch: bool,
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

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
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
    ExcludedByGlob,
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

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FfiProtectedFolderKind {
    Desktop,
    Documents,
    Downloads,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiFolderAccessStatus {
    Granted,
    Denied,
    NotDetermined,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiFolderAccessEntry {
    pub kind: FfiProtectedFolderKind,
    pub path: String,
    pub status: FfiFolderAccessStatus,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiDiskAccessState {
    pub has_fda: bool,
    pub folders: Vec<FfiFolderAccessEntry>,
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

// ── Large Files UniFFI Types ─────────────────────────────────────────

/// Pure in-memory scope and threshold parameters passed across UniFFI for large file discovery.
#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiLargeFilesRequest {
    pub include_primary: bool,
    pub volume_ids: Vec<String>,
    pub scope_path: Option<String>,
    pub min_size_bytes: u64,
    pub category: Option<String>,
    pub max_results: u32,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiLargeFileCategory {
    Video,
    Audio,
    Image,
    Document,
    Archive,
    Code,
    Other,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiLargeFileItem {
    pub path: String,
    pub name: String,
    pub parent: String,
    pub extension: String,
    pub category: FfiLargeFileCategory,
    pub size: u64,
    pub modified: u64,
    pub created_at: u64,
    pub volume_id: Option<String>,
    pub volume_name: Option<String>,
}

#[derive(uniffi::Record, Clone, Debug, Default)]
pub struct FfiLargeFilesCategoryStat {
    pub count: u64,
    pub bytes: u64,
}

#[derive(uniffi::Record, Clone, Debug, Default)]
pub struct FfiLargeFilesCategoryBreakdown {
    pub all: FfiLargeFilesCategoryStat,
    pub video: FfiLargeFilesCategoryStat,
    pub audio: FfiLargeFilesCategoryStat,
    pub image: FfiLargeFilesCategoryStat,
    pub document: FfiLargeFilesCategoryStat,
    pub archive: FfiLargeFilesCategoryStat,
    pub code: FfiLargeFilesCategoryStat,
    pub other: FfiLargeFilesCategoryStat,
}

#[derive(uniffi::Record, Clone, Debug, Default)]
pub struct FfiLargeFilesStats {
    pub matched_files: u64,
    pub matched_bytes: u64,
    pub truncated_count: u64,
    pub skipped_offline_volumes: u64,
    pub duration_ms: u64,
    pub categories: FfiLargeFilesCategoryBreakdown,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiLargeFilesResponse {
    pub items: Vec<FfiLargeFileItem>,
    pub stats: FfiLargeFilesStats,
    pub error: Option<String>,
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

impl From<search::SearchSort> for FfiSearchSort {
    fn from(sort: search::SearchSort) -> Self {
        match sort {
            search::SearchSort::Relevance => FfiSearchSort::Relevance,
            search::SearchSort::SizeDesc => FfiSearchSort::SizeDesc,
            search::SearchSort::SizeAsc => FfiSearchSort::SizeAsc,
            search::SearchSort::ModifiedDesc => FfiSearchSort::ModifiedDesc,
            search::SearchSort::ModifiedAsc => FfiSearchSort::ModifiedAsc,
            search::SearchSort::CreatedDesc => FfiSearchSort::CreatedDesc,
            search::SearchSort::CreatedAsc => FfiSearchSort::CreatedAsc,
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
            crate::filter::PathDiagnosisStatus::ExcludedByGlob => Self::ExcludedByGlob,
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

impl From<crate::permissions::ProtectedFolderKind> for FfiProtectedFolderKind {
    fn from(kind: crate::permissions::ProtectedFolderKind) -> Self {
        match kind {
            crate::permissions::ProtectedFolderKind::Desktop => Self::Desktop,
            crate::permissions::ProtectedFolderKind::Documents => Self::Documents,
            crate::permissions::ProtectedFolderKind::Downloads => Self::Downloads,
        }
    }
}

impl From<FfiProtectedFolderKind> for crate::permissions::ProtectedFolderKind {
    fn from(kind: FfiProtectedFolderKind) -> Self {
        match kind {
            FfiProtectedFolderKind::Desktop => Self::Desktop,
            FfiProtectedFolderKind::Documents => Self::Documents,
            FfiProtectedFolderKind::Downloads => Self::Downloads,
        }
    }
}

impl From<crate::permissions::FolderAccessStatus> for FfiFolderAccessStatus {
    fn from(status: crate::permissions::FolderAccessStatus) -> Self {
        match status {
            crate::permissions::FolderAccessStatus::Granted => Self::Granted,
            crate::permissions::FolderAccessStatus::Denied => Self::Denied,
            crate::permissions::FolderAccessStatus::NotDetermined => Self::NotDetermined,
        }
    }
}

impl From<crate::permissions::FolderAccessEntry> for FfiFolderAccessEntry {
    fn from(entry: crate::permissions::FolderAccessEntry) -> Self {
        Self {
            kind: entry.kind.into(),
            path: entry.path,
            status: entry.status.into(),
        }
    }
}

impl From<crate::permissions::DiskAccessState> for FfiDiskAccessState {
    fn from(state: crate::permissions::DiskAccessState) -> Self {
        let folders = state.entries().into_iter().map(Into::into).collect();
        Self {
            has_fda: state.has_fda,
            folders,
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
            network_live_watch_state: info.network_live_watch_state.into(),
            mount_url: info.mount_url,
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
            display_name: item.result.display_name,
            display_match_positions: convert_ranges(item.result.display_match_positions),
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
        config.general.show_menu_bar_icon = self.general.show_menu_bar_icon;
        config.general.terminal_bundle_id = self.general.terminal_bundle_id;
        config.general.hide_results_when_empty = self.general.hide_results_when_empty;
        config.general.default_sort = self.general.default_sort.into();
        config.index.index_paths = self.index.index_paths;
        config.index.index_apps = self.index.index_apps;
        config.index.exclude = self.index.exclude;
        config.index.exclude_globs = self.index.exclude_globs;
        config.index.exclude_paths = self.index.exclude_paths;
        config.index.include_hidden = self.index.include_hidden;
        config.index.exclude_sensitive = self.index.exclude_sensitive;
        config.index.sensitive_names = self.index.sensitive_names;
        config.index.max_results = usize::try_from(self.index.max_results).unwrap_or(usize::MAX);
        config.index.network_live_watch = self.index.network_live_watch;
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
            show_menu_bar_icon: cfg.general.show_menu_bar_icon,
            terminal_bundle_id: cfg.general.terminal_bundle_id,
            hide_results_when_empty: cfg.general.hide_results_when_empty,
            default_sort: cfg.general.default_sort.into(),
        },
        index: FfiIndexConfig {
            index_paths: cfg.index.index_paths,
            index_apps: cfg.index.index_apps,
            exclude: cfg.index.exclude,
            exclude_globs: cfg.index.exclude_globs,
            exclude_paths: cfg.index.exclude_paths,
            include_hidden: cfg.index.include_hidden,
            exclude_sensitive: cfg.index.exclude_sensitive,
            sensitive_names: cfg.index.sensitive_names,
            max_results: cfg.index.max_results as u64,
            network_live_watch: cfg.index.network_live_watch,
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

impl From<FfiLargeFilesRequest> for crate::large_files::LargeFilesRequest {
    fn from(req: FfiLargeFilesRequest) -> Self {
        Self {
            include_primary: req.include_primary,
            volume_ids: req.volume_ids,
            scope_path: req.scope_path,
            min_size_bytes: req.min_size_bytes,
            category: req.category,
            max_results: req.max_results,
        }
    }
}

impl From<crate::search::filter::ConcreteFileCategory> for FfiLargeFileCategory {
    fn from(cat: crate::search::filter::ConcreteFileCategory) -> Self {
        match cat {
            crate::search::filter::ConcreteFileCategory::Video => Self::Video,
            crate::search::filter::ConcreteFileCategory::Audio => Self::Audio,
            crate::search::filter::ConcreteFileCategory::Image => Self::Image,
            crate::search::filter::ConcreteFileCategory::Document => Self::Document,
            crate::search::filter::ConcreteFileCategory::Archive => Self::Archive,
            crate::search::filter::ConcreteFileCategory::Code => Self::Code,
            crate::search::filter::ConcreteFileCategory::Other => Self::Other,
        }
    }
}

impl From<crate::large_files::LargeFileItem> for FfiLargeFileItem {
    fn from(item: crate::large_files::LargeFileItem) -> Self {
        Self {
            path: item.path,
            name: item.name,
            parent: item.parent,
            extension: item.extension,
            category: item.category.into(),
            size: item.size,
            modified: item.modified,
            created_at: item.created_at,
            volume_id: item.volume_id,
            volume_name: item.volume_name,
        }
    }
}

impl From<crate::large_files::LargeFilesCategoryStat> for FfiLargeFilesCategoryStat {
    fn from(stat: crate::large_files::LargeFilesCategoryStat) -> Self {
        Self {
            count: stat.count,
            bytes: stat.bytes,
        }
    }
}

impl From<crate::large_files::LargeFilesCategoryBreakdown> for FfiLargeFilesCategoryBreakdown {
    fn from(breakdown: crate::large_files::LargeFilesCategoryBreakdown) -> Self {
        Self {
            all: breakdown.all.into(),
            video: breakdown.video.into(),
            audio: breakdown.audio.into(),
            image: breakdown.image.into(),
            document: breakdown.document.into(),
            archive: breakdown.archive.into(),
            code: breakdown.code.into(),
            other: breakdown.other.into(),
        }
    }
}

impl From<crate::large_files::LargeFilesStats> for FfiLargeFilesStats {
    fn from(stats: crate::large_files::LargeFilesStats) -> Self {
        Self {
            matched_files: stats.matched_files,
            matched_bytes: stats.matched_bytes,
            truncated_count: stats.truncated_count,
            skipped_offline_volumes: stats.skipped_offline_volumes,
            duration_ms: stats.duration_ms,
            categories: stats.categories.into(),
        }
    }
}

impl From<crate::large_files::LargeFilesReport> for FfiLargeFilesResponse {
    fn from(report: crate::large_files::LargeFilesReport) -> Self {
        Self {
            items: report.items.into_iter().map(Into::into).collect(),
            stats: report.stats.into(),
            error: None,
        }
    }
}
