import SwiftUI
import AppKit
import Combine
import ServiceManagement


// MARK: - Preferences ViewModel
class PreferencesViewModel: ObservableObject {
    let engine: SearchEngine

    @Published var dockIconMode: LokiiConfig.DockIconMode = .whenOpen {
        didSet {
            guard dockIconMode != oldValue else { return }
            saveGeneralConfig()
        }
    }

    var dockIconModeDescription: String {
        switch dockIconMode {
        case .always:
            return L("prefs.dockIconMode.description.always")
        case .whenOpen:
            return L("prefs.dockIconMode.description.whenOpen")
        case .never:
            return showMenuBarIcon
                ? L("prefs.dockIconMode.description.never")
                : L("prefs.dockIconMode.description.neverWithoutMenuBar")
        }
    }

    @Published var showMenuBarIcon: Bool = LokiiConfig.defaultConfig.general.showMenuBarIcon {
        didSet {
            guard showMenuBarIcon != oldValue else { return }
            saveGeneralConfig()
        }
    }

    var showMenuBarIconDescription: String {
        showMenuBarIcon
            ? L("prefs.showMenuBarIcon.description.shown")
            : L("prefs.showMenuBarIcon.description.hidden")
    }

    @Published var hideOnBlur: Bool = true {
        didSet {
            guard hideOnBlur != oldValue else { return }
            saveGeneralConfig()
        }
    }

    @Published var rememberPosition: Bool = false {
        didSet {
            guard rememberPosition != oldValue else { return }
            saveGeneralConfig()
        }
    }

    @Published var hasCustomWindowSizes: Bool = WindowFrameManager().hasCustomSizes
    @Published var windowPresentationMode: WindowPresentationMode = WindowPresentationModeStore.shared.currentMode {
        didSet {
            guard !isLoading, windowPresentationMode != oldValue else { return }
            WindowPresentationModeStore.shared.currentMode = windowPresentationMode
        }
    }
    var windowSizeObserver: NSObjectProtocol?
    var windowPresentationModeObserver: NSObjectProtocol?

    func refreshWindowSizeState() {
        hasCustomWindowSizes = WindowFrameManager().hasCustomSizes
    }

    func resetWindowSizes() {
        NotificationCenter.default.post(name: .lokiiResetWindowSize, object: nil)
        refreshWindowSizeState()
    }

    @Published var maxResults: Int = 500 {
        didSet {
            guard maxResults != oldValue else { return }
            saveGeneralConfig()
        }
    }

    @Published var hideResultsWhenEmpty: Bool = true {
        didSet {
            guard hideResultsWhenEmpty != oldValue else { return }
            saveGeneralConfig()
        }
    }

    @Published var defaultSort: FfiSearchSort = LokiiConfig.defaultConfig.general.defaultSort {
        didSet {
            guard defaultSort != oldValue else { return }
            saveGeneralConfig()
        }
    }

    @Published var language: String = "zh-Hans" {
        didSet {
            guard language != oldValue else { return }
            saveGeneralConfig()
            L10n.configure(language: language)
        }
    }

    @Published var theme: AppTheme = ThemeManager.shared.currentTheme {
        didSet {
            guard theme != oldValue, !isLoading else { return }
            ThemeManager.shared.applyTheme(theme)
        }
    }

    @Published var terminalBundleId: String = TerminalLauncher.systemTerminalBundleId {
        didSet {
            guard terminalBundleId != oldValue, !isLoading else { return }
            saveGeneralConfig()
            refreshAvailableTerminals()
        }
    }

    @Published var availableTerminals: [TerminalAppItem] = []

    /// 命令行工具安装状态（未安装 / 安装中 / 已安装 / 安装失败）
    @Published var cliState: CliInstallState = .notInstalled

    let cliTarget = "/usr/local/bin/lokii"
    var cliSource: String {
        Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/lokii").path
    }

    /// 失败后的“重试”重做刚才失败的动作，而不是一律执行安装
    var lastCliActionWasUninstall = false

    func retryCommandLineTool() {
        if lastCliActionWasUninstall {
            uninstallCommandLineTool()
        } else {
            installCommandLineTool()
        }
    }

    /// 当前生效的终端项，供菜单标签与图标统一取值
    var selectedTerminal: TerminalAppItem? {
        availableTerminals.first { $0.id == terminalBundleId }
    }

    // 索引配置草稿态
    @Published var indexPaths: [String] = LokiiConfig.IndexConfig.defaultIndexPaths {
        didSet {
            guard !isLoading else { return }
            refreshLocalPathChecks()
            recomputePendingSaveRequiresRebuild()
            refreshDiagnosticIfNeeded()
        }
    }
    @Published var indexApps: Bool = false {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
            refreshDiagnosticIfNeeded()
        }
    }
    @Published var excludePatterns: [String] = LokiiConfig.IndexConfig.defaultExclude {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
            refreshDiagnosticIfNeeded()
        }
    }
    @Published var excludeGlobs: [String] = LokiiConfig.defaultConfig.index.excludeGlobs {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
            refreshDiagnosticIfNeeded()
        }
    }
    @Published var excludePaths: [String] = LokiiConfig.IndexConfig.defaultExcludePaths {
        didSet {
            guard !isLoading else { return }
            refreshLocalPathChecks()
            recomputePendingSaveRequiresRebuild()
            refreshDiagnosticIfNeeded()
        }
    }
    @Published var includeHidden: Bool = false {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
            refreshDiagnosticIfNeeded()
        }
    }
    @Published var excludeSensitive: Bool = true {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
            refreshDiagnosticIfNeeded()
        }
    }
    @Published var networkLiveWatch: Bool = LokiiConfig.IndexConfig.defaultNetworkLiveWatch {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
        }
    }
    @Published var networkRescanEnabled: Bool = LokiiConfig.IndexConfig.defaultNetworkRescanEnabled {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
        }
    }
    @Published var networkRescanMinutes: Int = LokiiConfig.IndexConfig.defaultNetworkRescanMinutes {
        didSet {
            guard !isLoading else { return }
            recomputePendingSaveRequiresRebuild()
        }
    }

    /// 内存缓存的外部卷/网络卷状态快照，由检索引擎卷生命周期通知驱动更新
    @Published var volumeStatuses: [FfiVolumeStatus] = []
    /// 后台探测到的本机当前已挂载外部卷/网络卷列表
    @Published var mountedVolumes: [MountedVolumeEntry] = []
    /// 后台探测到的本机云盘根目录列表
    @Published var discoveredCloudDrives: [CloudDriveEntry] = []
    /// 路径诊断与规则反查输入文本
    @Published var diagnosticInput: String = "" {
        didSet {
            guard !isLoading else { return }
            refreshDiagnostic()
        }
    }
    /// 路径诊断或关键词匹配结果
    @Published var diagnosticResult: IndexDiagnosticResult = .empty
    /// 规则定位后临时高亮的排除规则文本
    @Published var highlightedRule: String? = nil
    /// 搜索结果是否包含已断开外部卷/网络卷的离线缓存条目（即时生效，独立于索引草稿）
    @Published var includeOfflineResults: Bool = true {
        didSet {
            guard !isLoading, includeOfflineResults != oldValue else { return }
            engine.includeOfflineResults = includeOfflineResults
        }
    }
    /// 非卷本地目录的后台存在性探测缓存（键为规范化路径）
    @Published var localPathAvailability: [String: Bool] = [:]
    /// 最近一次卷重扫或缓存清理失败提示
    @Published var volumeActionErrorMessage: String? = nil
    @Published private(set) var reconnectingVolumeIds: Set<String> = []
    var volumeReconnectService: VolumeReconnectService = .shared {
        didSet {
            guard volumeReconnectService !== oldValue else { return }
            bindReconnectService()
        }
    }
    /// 索引配置保存失败提示
    @Published var indexSaveErrorMessage: String? = nil
    /// 后台主索引重建进行中标记与实时扫描计数，用于设置页底部闭环反馈
    /// 镜像引擎共享索引状态的阶段与重建标记，与主视窗、悬浮条对「是否正在重建」的判断保持一致
    @Published private(set) var indexPhase: IndexPhase = .initializing
    @Published private(set) var isRebuildingIndex: Bool = false
    @Published var rebuildScannedCount: UInt64 = 0
    /// 缓存当前索引草稿保存是否触发全量重建：仅在草稿/已存配置/卷挂载生命周期/FDA 变更时重算，避免 SwiftUI 高频重绘反复跨 FFI。
    @Published private(set) var pendingSaveRequiresRebuild: Bool = false

    var volumeStatusObserver: NSObjectProtocol?
    var indexStatusSubscriptions: Set<AnyCancellable> = []
    var volumeStatusSubscription: AnyCancellable?
    private var reconnectStateSubscription: AnyCancellable?
    var workspaceVolumeObservers: [NSObjectProtocol] = []
    let pathProbeQueue = DispatchQueue(label: "com.lokii.prefs.pathProbe", qos: .utility)
    let mountedVolumeProbeQueue = DispatchQueue(label: "com.lokii.prefs.mountedVolumes", qos: .utility)
    var localProbeGeneration: UInt64 = 0
    var cliProbeGeneration: UInt64 = 0
    var diagnosticGeneration: UInt64 = 0
    var highlightClearWorkItem: DispatchWorkItem?

    /// 已持久化的索引配置，用于脏状态比对与放弃更改恢复
    @Published private(set) var savedIndex: IndexSettings = .defaults
    var sensitiveNames: [String] = LokiiConfig.IndexConfig.defaultSensitiveNames
    var serialScanPaths: [String] = LokiiConfig.IndexConfig.defaultSerialScanPaths

    /// 当前索引草稿：各字段仍以独立 @Published 属性绑定到表单控件，整体读写经由此值完成
    var indexDraft: IndexSettings {
        get {
            var draft = IndexSettings.defaults
            draft.indexPaths = indexPaths
            draft.indexApps = indexApps
            draft.excludePatterns = excludePatterns
            draft.excludeGlobs = excludeGlobs
            draft.excludePaths = excludePaths
            draft.includeHidden = includeHidden
            draft.excludeSensitive = excludeSensitive
            draft.networkLiveWatch = networkLiveWatch
            draft.networkRescanEnabled = networkRescanEnabled
            draft.networkRescanMinutes = networkRescanMinutes
            return draft
        }
        set {
            indexPaths = newValue.indexPaths
            indexApps = newValue.indexApps
            excludePatterns = newValue.excludePatterns
            excludeGlobs = newValue.excludeGlobs
            excludePaths = newValue.excludePaths
            includeHidden = newValue.includeHidden
            excludeSensitive = newValue.excludeSensitive
            networkLiveWatch = newValue.networkLiveWatch
            networkRescanEnabled = newValue.networkRescanEnabled
            networkRescanMinutes = newValue.networkRescanMinutes
        }
    }

    /// 设置页不编辑、但保存时必须原样写回的索引字段
    var nonEditableIndexBase: LokiiConfig.IndexConfig {
        LokiiConfig.IndexConfig(
            sensitiveNames: sensitiveNames,
            maxResults: maxResults,
            serialScanPaths: serialScanPaths
        )
    }

    @Published var hasFullDiskAccess: Bool = false
    @Published var folderAccessEntries: [FfiFolderAccessEntry] = []
    @Published var requestingFolders: Set<FfiProtectedFolderKind> = []
    @Published var selectedTab: String = "general"
    var permissionProbeGeneration: UInt64 = 0
    @Published var launchAtLogin: Bool = false {
        didSet {
            guard !isLoading, launchAtLogin != oldValue else { return }
            setLaunchAtLogin(enabled: launchAtLogin)
        }
    }

    var isLoading = false

    init(engine: SearchEngine) {
        self.engine = engine
        self.volumeStatuses = engine.getVolumeStatuses()
        self.includeOfflineResults = engine.includeOfflineResults
        loadConfig()
        updateFDAStatus()
        refreshLaunchAtLoginStatus()
        refreshCliStatus()
        volumeStatusSubscription = engine.$volumeStatuses.dropFirst().sink { [weak self] statuses in
            self?.volumeStatuses = statuses
        }
        bindReconnectService()
        volumeStatusObserver = NotificationCenter.default.addObserver(
            forName: SearchEngine.volumeStatusesChangedNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.refreshLocalPathChecks()
            self?.refreshMountedVolumes()
            self?.recomputePendingSaveRequiresRebuild()
        }
        engine.indexStatus.$phase
            .removeDuplicates()
            .sink { [weak self] phase in
                guard let self else { return }
                if self.indexPhase != phase {
                    self.indexPhase = phase
                }
                let rebuilding = phase == .rebuilding
                if rebuilding != self.isRebuildingIndex {
                    self.isRebuildingIndex = rebuilding
                    self.rebuildScannedCount = 0
                }
            }
            .store(in: &indexStatusSubscriptions)
        engine.indexStatus.effects
            .sink { [weak self] effect in
                guard let self else { return }
                switch effect {
                case let .progress(scanned, _) where self.isRebuildingIndex:
                    self.rebuildScannedCount = scanned
                case let .rebuildFailed(message):
                    let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
                    self.indexSaveErrorMessage = trimmed.isEmpty ? L("prefs.index.saveFailed") : trimmed
                default:
                    break
                }
            }
            .store(in: &indexStatusSubscriptions)
        windowSizeObserver = NotificationCenter.default.addObserver(
            forName: .lokiiWindowSizesDidChange,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.refreshWindowSizeState()
        }
        windowPresentationModeObserver = NotificationCenter.default.addObserver(
            forName: WindowPresentationModeStore.didChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            let latest = WindowPresentationModeStore.shared.currentMode
            if self.windowPresentationMode != latest {
                self.windowPresentationMode = latest
            }
        }
        let wsCenter = NSWorkspace.shared.notificationCenter
        for name in [NSWorkspace.didMountNotification, NSWorkspace.didUnmountNotification] {
            let obs = wsCenter.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                self?.refreshMountedVolumes()
            }
            workspaceVolumeObservers.append(obs)
        }
    }

    private func bindReconnectService() {
        reconnectStateSubscription = volumeReconnectService.$activeVolumePaths
            .sink { [weak self] paths in
                guard let self else { return }
                if Thread.isMainThread {
                    if self.reconnectingVolumeIds != paths {
                        self.reconnectingVolumeIds = paths
                    }
                } else {
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.reconnectingVolumeIds != paths else { return }
                        self.reconnectingVolumeIds = paths
                    }
                }
            }
    }

    deinit {
        if let observer = volumeStatusObserver {
            NotificationCenter.default.removeObserver(observer)
        }
        if let observer = windowSizeObserver {
            NotificationCenter.default.removeObserver(observer)
        }
        if let observer = windowPresentationModeObserver {
            NotificationCenter.default.removeObserver(observer)
        }
        let wsCenter = NSWorkspace.shared.notificationCenter
        for observer in workspaceVolumeObservers {
            wsCenter.removeObserver(observer)
        }
    }

    /// 供「索引路径」分组展示的目录列表：过滤掉已由「外置磁盘与网络卷」分组统一托管的整卷根路径，避免重复展示
    var nonVolumeIndexPaths: [String] {
        indexPaths.filter { !SettingsPathStatusResolver.isVolumeRootPath($0) }
    }

    /// 供「索引路径」分组展示的常规目录列表：同时过滤掉已由「本机云盘」分组托管的云盘根路径
    var regularIndexPaths: [String] {
        nonVolumeIndexPaths.filter { !CloudDriveDiscovery.isCloudDriveRootPath($0) }
    }

    /// 供「本机云盘」分组展示的统一云盘清单（合并后台发现云盘与已配置云盘根路径）
    var managedCloudDrives: [ManagedCloudDriveItem] {
        let indexedSet = Set(indexPaths.map { SettingsPathStatusResolver.normalizePath($0).lowercased() })
        let savedIndexedSet = Set(savedIndex.indexPaths.map { SettingsPathStatusResolver.normalizePath($0).lowercased() })
        var seenKeys: Set<String> = []
        var items: [ManagedCloudDriveItem] = []

        for entry in discoveredCloudDrives {
            let key = SettingsPathStatusResolver.normalizePath(entry.path).lowercased()
            guard seenKeys.insert(key).inserted else { continue }
            items.append(ManagedCloudDriveItem(
                id: key,
                path: entry.path,
                displayName: entry.displayName,
                providerHint: entry.providerHint,
                isIndexed: indexedSet.contains(key),
                isSavedIndexed: savedIndexedSet.contains(key),
                isAvailableOnDisk: entry.existsOnDisk,
                volumeStatus: SettingsPathStatusResolver.matchVolumeStatus(forPath: entry.path, in: volumeStatuses)
            ))
        }

        for rawPath in (indexPaths + savedIndex.indexPaths) where CloudDriveDiscovery.isCloudDriveRootPath(rawPath) {
            let normPath = SettingsPathStatusResolver.normalizePath(rawPath)
            let key = normPath.lowercased()
            guard seenKeys.insert(key).inserted else { continue }
            let isIcloud = normPath.lowercased().hasSuffix("/com~apple~clouddocs")
            let displayName = isIcloud ? L("prefs.cloudDrive.icloudName") : (normPath as NSString).lastPathComponent
            items.append(ManagedCloudDriveItem(
                id: key,
                path: rawPath,
                displayName: displayName,
                providerHint: isIcloud ? "icloud" : "cloud_storage",
                isIndexed: indexedSet.contains(key),
                isSavedIndexed: savedIndexedSet.contains(key),
                isAvailableOnDisk: localPathAvailability[normPath] ?? false,
                volumeStatus: SettingsPathStatusResolver.matchVolumeStatus(forPath: rawPath, in: volumeStatuses)
            ))
        }

        return items.sorted { lhs, rhs in
            if lhs.isIndexed != rhs.isIndexed {
                return lhs.isIndexed && !rhs.isIndexed
            }
            if lhs.isAvailableOnDisk != rhs.isAvailableOnDisk {
                return lhs.isAvailableOnDisk && !rhs.isAvailableOnDisk
            }
            return lhs.displayName.localizedStandardCompare(rhs.displayName) == .orderedAscending
        }
    }


    func loadConfig() {
        guard let config = engine.getConfig() else { return }

        isLoading = true
        self.hideOnBlur = config.window.hideOnBlur
        self.rememberPosition = config.window.rememberPosition
        self.dockIconMode = config.general.dockIconMode
        self.showMenuBarIcon = config.general.showMenuBarIcon
        self.hideResultsWhenEmpty = config.general.hideResultsWhenEmpty
        self.defaultSort = config.general.defaultSort
        self.maxResults = config.index.maxResults
        self.language = config.general.language
        self.terminalBundleId = config.general.terminalBundleId
        self.theme = ThemeManager.shared.currentTheme
        self.windowPresentationMode = WindowPresentationModeStore.shared.currentMode

        let loadedIndex = IndexSettings(config.index)
        self.indexDraft = loadedIndex
        self.savedIndex = loadedIndex
        self.sensitiveNames = config.index.sensitiveNames
        self.serialScanPaths = config.index.serialScanPaths
        self.includeOfflineResults = engine.includeOfflineResults
        isLoading = false
        recomputePendingSaveRequiresRebuild()
        refreshAvailableTerminals()
        volumeStatuses = engine.getVolumeStatuses()
        engine.scheduleVolumeStatusesRefresh()
        refreshLocalPathChecks()
        refreshMountedVolumes()
        refreshCloudDrives()
        refreshDiagnosticIfNeeded()
    }

    func saveGeneralConfig() {
        guard !isLoading else { return }
        _ = engine.updateConfig(LokiiConfig(
            general: .init(
                language: language,
                dockIconMode: dockIconMode,
                showMenuBarIcon: showMenuBarIcon,
                terminalBundleId: terminalBundleId,
                hideResultsWhenEmpty: hideResultsWhenEmpty,
                defaultSort: defaultSort
            ),
            index: savedIndex.applied(to: nonEditableIndexBase),
            window: .init(
                hideOnBlur: hideOnBlur,
                rememberPosition: rememberPosition
            )
        ))
    }

    /// 按当前草稿拼装完整配置对象，供 `previewPrimaryScopeAction` 与保存路径共用。
    func draftIndexConfig(base: LokiiConfig? = nil) -> LokiiConfig {
        var config = base ?? LokiiConfig(
            general: .init(
                language: language,
                dockIconMode: dockIconMode,
                showMenuBarIcon: showMenuBarIcon,
                terminalBundleId: terminalBundleId,
                hideResultsWhenEmpty: hideResultsWhenEmpty,
                defaultSort: defaultSort
            ),
            index: nonEditableIndexBase,
            window: .init(
                hideOnBlur: hideOnBlur,
                rememberPosition: rememberPosition
            )
        )
        config.index = indexDraft.applied(to: config.index)
        return config
    }

    var isIndexDirty: Bool {
        indexDraft != savedIndex
    }

    /// 重算当前草稿保存是否需要主索引全量重建（直接委托 Rust `preview_primary_scope_action` 单一真相源），
    /// 供草稿变更、保存、放弃、恢复默认、FDA 与卷挂载变化时按需刷新缓存，避免在 SwiftUI body 内高频调用 FFI。
    func recomputePendingSaveRequiresRebuild() {
        guard !isLoading else { return }
        let next = isIndexDirty
            ? (engine.previewPrimaryScopeAction(draftIndexConfig()) == .fullRebuild)
            : false
        if pendingSaveRequiresRebuild != next {
            pendingSaveRequiresRebuild = next
        }
    }

    var rebuildMenuModel: IndexRebuildMenuModel {
        let anyVolumeSyncing = volumeStatuses.contains { $0.state == .syncing }
        let bgPrimaryScanning = (indexPhase == .idle) && !anyVolumeSyncing && engine.isScanning
        return IndexRebuildMenuModel.make(
            indexPhase: indexPhase,
            primaryScannedCount: rebuildScannedCount,
            isPrimaryBackgroundScanning: bgPrimaryScanning,
            volumeStatuses: volumeStatuses,
            baseTitleKey: "prefs.index.rebuildNow",
            isBlockedByUnsavedChanges: isIndexDirty
        )
    }

    @discardableResult
    func performRebuild(_ target: IndexRebuildTarget) -> IndexRebuildExecutionResult {
        guard !isIndexDirty else { return .rejectedBusy }
        if target == .all || target == .primaryOnly {
            indexSaveErrorMessage = nil
        } else {
            volumeActionErrorMessage = nil
        }
        return IndexRebuildCoordinator.execute(target, on: engine) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            self.volumeActionErrorMessage = outcome.errorMessage ?? L("prefs.volume.actionFailed")
        }
    }

    func saveIndexChanges() -> Bool {
        indexSaveErrorMessage = nil
        guard let currentConfig = engine.getConfig() else {
            indexSaveErrorMessage = L("prefs.index.saveFailed")
            return false
        }
        let draftConfig = draftIndexConfig(base: currentConfig)

        // 单一路径驱动：无论是否宽化均只调用 updateConfig，由 Rust watcher 唯一负责裁剪/增量补扫/主索引重建，
        // 绝不在此重复调用 rebuildIndex 或 rebuildPrimaryIndex，彻底消除双扫竞态与外置卷连坐。
        let success = engine.updateConfig(draftConfig)
        if success {
            savedIndex = indexDraft
            recomputePendingSaveRequiresRebuild()
            // 不在此预先进入重建阶段：watcher 开始全量对账时会以重建来源上报进度，共享索引状态随之进入重建；
            // 若由界面抢先进入而 watcher 最终判定无需重建，主视窗重建按钮将一直保持禁用。
            refreshDiagnosticIfNeeded()
        } else {
            indexSaveErrorMessage = L("prefs.index.saveFailed")
        }
        return success
    }

    func discardIndexChanges() {
        let wasLoading = isLoading
        isLoading = true
        indexDraft = savedIndex
        isLoading = wasLoading
        refreshLocalPathChecks()
        recomputePendingSaveRequiresRebuild()
        refreshDiagnosticIfNeeded()
    }

    func restoreIndexDefaults() {
        let wasLoading = isLoading
        isLoading = true
        indexDraft = .defaults
        isLoading = wasLoading
        refreshLocalPathChecks()
        recomputePendingSaveRequiresRebuild()
        refreshDiagnosticIfNeeded()
    }

}
