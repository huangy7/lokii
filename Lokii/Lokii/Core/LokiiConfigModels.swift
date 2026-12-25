import Foundation

// MARK: - Config Model

/// 前端可编辑的配置视图。字段、默认值、遗留键迁移与取值规约都由核心定义，
/// 与核心之间以强类型 UniFFI Record 传递，字段增删在编译期即可发现，不再维护 JSON 键名与默认值回退。
struct LokiiConfig: Equatable {
    enum DockIconMode: String, CaseIterable, Hashable {
        case always
        case whenOpen = "when_open"
        case never

        init(ffi: FfiDockIconMode) {
            switch ffi {
            case .always: self = .always
            case .whenOpen: self = .whenOpen
            case .never: self = .never
            }
        }

        var ffi: FfiDockIconMode {
            switch self {
            case .always: return .always
            case .whenOpen: return .whenOpen
            case .never: return .never
            }
        }
    }

    var general: GeneralConfig
    var index: IndexConfig
    var window: WindowConfig

    /// 出厂默认配置，来自核心 `AppConfig::default()`
    static let defaultConfig = LokiiConfig(defaultAppConfig())

    init(general: GeneralConfig, index: IndexConfig, window: WindowConfig) {
        self.general = general
        self.index = index
        self.window = window
    }

    init(_ raw: FfiAppConfig) {
        general = GeneralConfig(
            language: raw.general.language,
            dockIconMode: DockIconMode(ffi: raw.general.dockIconMode),
            showMenuBarIcon: raw.general.showMenuBarIcon,
            terminalBundleId: raw.general.terminalBundleId,
            hideResultsWhenEmpty: raw.general.hideResultsWhenEmpty,
            defaultSort: raw.general.defaultSort
        )
        index = IndexConfig(
            indexPaths: raw.index.indexPaths,
            indexApps: raw.index.indexApps,
            exclude: raw.index.exclude,
            excludeGlobs: raw.index.excludeGlobs,
            excludePaths: raw.index.excludePaths,
            includeHidden: raw.index.includeHidden,
            excludeSensitive: raw.index.excludeSensitive,
            sensitiveNames: raw.index.sensitiveNames,
            maxResults: Int(clamping: raw.index.maxResults),
            networkLiveWatch: raw.index.networkLiveWatch,
            networkRescanEnabled: raw.index.networkRescanEnabled,
            networkRescanMinutes: Int(clamping: raw.index.networkRescanMinutes),
            serialScanPaths: raw.index.serialScanPaths
        )
        window = WindowConfig(
            hideOnBlur: raw.window.hideOnBlur,
            rememberPosition: raw.window.rememberPosition
        )
    }

    var ffi: FfiAppConfig {
        FfiAppConfig(
            general: FfiGeneralConfig(
                language: general.language,
                dockIconMode: general.dockIconMode.ffi,
                showMenuBarIcon: general.showMenuBarIcon,
                terminalBundleId: general.terminalBundleId,
                hideResultsWhenEmpty: general.hideResultsWhenEmpty,
                defaultSort: general.defaultSort
            ),
            index: FfiIndexConfig(
                indexPaths: index.indexPaths,
                indexApps: index.indexApps,
                exclude: index.exclude,
                excludeGlobs: index.excludeGlobs,
                excludePaths: index.excludePaths,
                includeHidden: index.includeHidden,
                excludeSensitive: index.excludeSensitive,
                sensitiveNames: index.sensitiveNames,
                maxResults: UInt64(max(0, index.maxResults)),
                networkLiveWatch: index.networkLiveWatch,
                networkRescanEnabled: index.networkRescanEnabled,
                networkRescanMinutes: UInt64(max(0, index.networkRescanMinutes)),
                serialScanPaths: index.serialScanPaths
            ),
            window: FfiWindowConfig(
                hideOnBlur: window.hideOnBlur,
                rememberPosition: window.rememberPosition
            )
        )
    }

    struct GeneralConfig: Equatable {
        var language: String
        var dockIconMode: DockIconMode
        var showMenuBarIcon: Bool
        var terminalBundleId: String
        var hideResultsWhenEmpty: Bool
        var defaultSort: FfiSearchSort

        /// 未指定的字段取出厂默认值
        init(
            language: String? = nil,
            dockIconMode: DockIconMode? = nil,
            showMenuBarIcon: Bool? = nil,
            terminalBundleId: String? = nil,
            hideResultsWhenEmpty: Bool? = nil,
            defaultSort: FfiSearchSort? = nil
        ) {
            let defaults = LokiiConfig.defaultGeneral
            self.language = language ?? defaults.language
            self.dockIconMode = dockIconMode ?? DockIconMode(ffi: defaults.dockIconMode)
            self.showMenuBarIcon = showMenuBarIcon ?? defaults.showMenuBarIcon
            self.terminalBundleId = terminalBundleId ?? defaults.terminalBundleId
            self.hideResultsWhenEmpty = hideResultsWhenEmpty ?? defaults.hideResultsWhenEmpty
            self.defaultSort = defaultSort ?? defaults.defaultSort
        }
    }

    struct IndexConfig: Equatable {
        var indexPaths: [String]
        var indexApps: Bool
        var exclude: [String]
        var excludeGlobs: [String]
        var excludePaths: [String]
        var includeHidden: Bool
        var excludeSensitive: Bool
        var sensitiveNames: [String]
        var maxResults: Int
        var networkLiveWatch: Bool
        var networkRescanEnabled: Bool
        var networkRescanMinutes: Int
        var serialScanPaths: [String]

        static var defaultIndexPaths: [String] { LokiiConfig.defaultConfig.index.indexPaths }
        static var defaultExclude: [String] { LokiiConfig.defaultConfig.index.exclude }
        static var defaultExcludePaths: [String] { LokiiConfig.defaultConfig.index.excludePaths }
        static var defaultSensitiveNames: [String] { LokiiConfig.defaultConfig.index.sensitiveNames }
        static var defaultMaxResults: Int { LokiiConfig.defaultConfig.index.maxResults }
        static var defaultNetworkLiveWatch: Bool { LokiiConfig.defaultConfig.index.networkLiveWatch }
        static var defaultNetworkRescanEnabled: Bool { LokiiConfig.defaultConfig.index.networkRescanEnabled }
        static var defaultNetworkRescanMinutes: Int { LokiiConfig.defaultConfig.index.networkRescanMinutes }
        static var defaultSerialScanPaths: [String] { LokiiConfig.defaultConfig.index.serialScanPaths }

        /// 未指定的字段取出厂默认值
        init(
            indexPaths: [String]? = nil,
            indexApps: Bool? = nil,
            exclude: [String]? = nil,
            excludeGlobs: [String]? = nil,
            excludePaths: [String]? = nil,
            includeHidden: Bool? = nil,
            excludeSensitive: Bool? = nil,
            sensitiveNames: [String]? = nil,
            maxResults: Int? = nil,
            networkLiveWatch: Bool? = nil,
            networkRescanEnabled: Bool? = nil,
            networkRescanMinutes: Int? = nil,
            serialScanPaths: [String]? = nil
        ) {
            let defaults = LokiiConfig.defaultIndex
            self.indexPaths = indexPaths ?? defaults.indexPaths
            self.indexApps = indexApps ?? defaults.indexApps
            self.exclude = exclude ?? defaults.exclude
            self.excludeGlobs = excludeGlobs ?? defaults.excludeGlobs
            self.excludePaths = excludePaths ?? defaults.excludePaths
            self.includeHidden = includeHidden ?? defaults.includeHidden
            self.excludeSensitive = excludeSensitive ?? defaults.excludeSensitive
            self.sensitiveNames = sensitiveNames ?? defaults.sensitiveNames
            self.maxResults = maxResults ?? Int(clamping: defaults.maxResults)
            self.networkLiveWatch = networkLiveWatch ?? defaults.networkLiveWatch
            self.networkRescanEnabled = networkRescanEnabled ?? defaults.networkRescanEnabled
            self.networkRescanMinutes = networkRescanMinutes ?? Int(clamping: defaults.networkRescanMinutes)
            self.serialScanPaths = serialScanPaths ?? defaults.serialScanPaths
        }
    }

    struct WindowConfig: Equatable {
        var hideOnBlur: Bool
        var rememberPosition: Bool

        /// 未指定的字段取出厂默认值
        init(hideOnBlur: Bool? = nil, rememberPosition: Bool? = nil) {
            let defaults = LokiiConfig.defaultWindow
            self.hideOnBlur = hideOnBlur ?? defaults.hideOnBlur
            self.rememberPosition = rememberPosition ?? defaults.rememberPosition
        }
    }

    // 默认值直接取自核心 Record，避免各段默认构造器与 `defaultConfig` 互相递归初始化
    private static let rawDefaults = defaultAppConfig()
    fileprivate static var defaultGeneral: FfiGeneralConfig { rawDefaults.general }
    fileprivate static var defaultIndex: FfiIndexConfig { rawDefaults.index }
    fileprivate static var defaultWindow: FfiWindowConfig { rawDefaults.window }
}

extension FfiSearchSort {
    /// 偏好设置下拉菜单中展示的排序选项顺序（与核心全量排序枚举一一对应）。
    static let displayOrder: [FfiSearchSort] = [
        .relevance,
        .modifiedDesc,
        .modifiedAsc,
        .createdDesc,
        .createdAsc,
        .sizeDesc,
        .sizeAsc,
    ]

    var localizationKey: String {
        switch self {
        case .relevance: return "prefs.defaultSort.relevance"
        case .modifiedDesc: return "prefs.defaultSort.modifiedDesc"
        case .modifiedAsc: return "prefs.defaultSort.modifiedAsc"
        case .createdDesc: return "prefs.defaultSort.createdDesc"
        case .createdAsc: return "prefs.defaultSort.createdAsc"
        case .sizeDesc: return "prefs.defaultSort.sizeDesc"
        case .sizeAsc: return "prefs.defaultSort.sizeAsc"
        }
    }

    var localizedTitle: String {
        L(localizationKey)
    }
}

/// Result of attempting a filesystem action (open / reveal) through the core engine.
struct FileActionOutcome {
    let succeeded: Bool
    let errorMessage: String?
}
