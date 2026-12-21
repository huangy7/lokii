import AppKit
import Combine
import Darwin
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

/// 通过系统隐私框架 `TCCAccessRequest` 直接发起单目录授权确认框，
/// 避免仅依赖目录读取探测时受 `com.apple.macl` 历史访问标记影响而跳过系统授权持久化。
enum TCCFolderAccessRequester {
    private typealias TCCAccessPreflightFn = @convention(c) (
        CFString,
        CFDictionary?
    ) -> Int32

    private typealias TCCAccessRequestFn = @convention(c) (
        CFString,
        CFDictionary?,
        @escaping @convention(block) (DarwinBoolean) -> Void
    ) -> Void

    private struct ResolvedAPI {
        let preflight: TCCAccessPreflightFn?
        let request: TCCAccessRequestFn?
        let desktopKey: CFString
        let documentsKey: CFString
        let downloadsKey: CFString

        func key(for kind: FfiProtectedFolderKind) -> CFString {
            switch kind {
            case .desktop: return desktopKey
            case .documents: return documentsKey
            case .downloads: return downloadsKey
            }
        }
    }

    private static let api: ResolvedAPI = {
        let fallbackDesktop = "kTCCServiceSystemPolicyDesktopFolder" as CFString
        let fallbackDocuments = "kTCCServiceSystemPolicyDocumentsFolder" as CFString
        let fallbackDownloads = "kTCCServiceSystemPolicyDownloadsFolder" as CFString
        guard let handle = dlopen("/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC", RTLD_LAZY | RTLD_LOCAL) else {
            return ResolvedAPI(
                preflight: nil,
                request: nil,
                desktopKey: fallbackDesktop,
                documentsKey: fallbackDocuments,
                downloadsKey: fallbackDownloads
            )
        }
        let preflightFn: TCCAccessPreflightFn? = dlsym(handle, "TCCAccessPreflight").map {
            unsafeBitCast($0, to: TCCAccessPreflightFn.self)
        }
        let reqFn: TCCAccessRequestFn? = dlsym(handle, "TCCAccessRequest").map {
            unsafeBitCast($0, to: TCCAccessRequestFn.self)
        }
        func resolveKey(_ symbol: String, fallback: CFString) -> CFString {
            guard let ptr = dlsym(handle, symbol) else { return fallback }
            let cfPtr = ptr.assumingMemoryBound(to: CFString?.self).pointee
            return cfPtr ?? fallback
        }
        return ResolvedAPI(
            preflight: preflightFn,
            request: reqFn,
            desktopKey: resolveKey("kTCCServiceSystemPolicyDesktopFolder", fallback: fallbackDesktop),
            documentsKey: resolveKey("kTCCServiceSystemPolicyDocumentsFolder", fallback: fallbackDocuments),
            downloadsKey: resolveKey("kTCCServiceSystemPolicyDownloadsFolder", fallback: fallbackDownloads)
        )
    }()

    /// 在无缓存子进程中执行单次无弹窗预检：0=已授权，1=已拒绝，2=未决定或不可用。
    static func preflightRaw(_ kind: FfiProtectedFolderKind) -> Int32 {
        guard let preflight = api.preflight else { return 2 }
        let code = preflight(api.key(for: kind), nil)
        return (code == 0 || code == 1) ? code : 2
    }

    /// 供 `--check-disk-access` 子进程入口调用：仅向 stdout 输出三项预检码并立即退出，避免连接 WindowServer 或触发单实例锁。
    static func runPreflightProbeAndExit() -> Never {
        let desktop = preflightRaw(.desktop)
        let documents = preflightRaw(.documents)
        let downloads = preflightRaw(.downloads)
        let line = "\(desktop),\(documents),\(downloads)\n"
        line.withCString { ptr in
            _ = fputs(ptr, stdout)
        }
        fflush(stdout)
        Darwin._exit(0)
    }

    /// 阻塞等待系统授权回调返回；调用方必须在后台线程执行。
    static func requestDirect(_ kind: FfiProtectedFolderKind, timeout: TimeInterval = 120) -> Bool? {
        guard let request = api.request else { return nil }
        let key = api.key(for: kind)
        let semaphore = DispatchSemaphore(value: 0)
        let lock = NSLock()
        var grantedResult: Bool?
        request(key, nil) { granted in
            lock.lock()
            grantedResult = granted.boolValue
            lock.unlock()
            semaphore.signal()
        }
        guard semaphore.wait(timeout: .now() + timeout) == .success else {
            return nil
        }
        lock.lock()
        defer { lock.unlock() }
        return grantedResult
    }
}

/// Wraps LokiiCore (Rust via UniFFI) with a Swift-friendly async interface.
final class SearchEngine: ObservableObject, @unchecked Sendable {
    private let core: LokiiCore
    private let queue = DispatchQueue(label: "com.lokii.engine", qos: .userInitiated)
    private let volumeEventQueue = DispatchQueue(label: "com.lokii.volumeEvents", qos: .userInitiated)
    private let statusRefreshQueue = DispatchQueue(label: "com.lokii.engine.volumeStatus", qos: .userInitiated)
    private let statusLock = NSLock()
    private var cachedVolumeStatuses: [FfiVolumeStatus] = []
    /// 缓存是否存在离线或缺失卷槽位，所有卷均在线或未配置外部卷时可让 isPathOffline O(1) 零分配返回
    private var cachedHasOfflineStatus = false
    /// statusLock 保护的离线结果开关镜像，供后台检索线程安全读取，避免跨线程读写 @Published 产生数据竞争
    private var cachedIncludeOfflineResults = true
    /// 合并高频卷状态刷新时记录是否出现过生命周期变化，避免亚秒级 .online -> .syncing -> .online 漏发通知
    private var pendingLifecycleNotification = false
    private var statusSequence: UInt64 = 0
    private var workspaceObservers: [NSObjectProtocol] = []
    private var pendingWakeWorkItem: DispatchWorkItem?

    private static let includeOfflineDefaultsKey = "lokii.includeOfflineResults"

    /// 索引生命周期状态：核心回调在主线程折叠为类型化状态，各界面只订阅渲染
    let indexStatus = IndexStatusModel()
    /// Posted on main thread when config.toml is reloaded.
    static let configReloadedNotification = Notification.Name("LokiiConfigReloaded")
    /// Posted on main thread when mounted/offline volume statuses change.
    static let volumeStatusesChangedNotification = Notification.Name("LokiiVolumeStatusesChanged")

    /// Latest volume statuses snapshot published on the main queue for SwiftUI views.
    @Published private(set) var volumeStatuses: [FfiVolumeStatus] = []

    /// Whether searches should include indexed entries from disconnected volumes.
    @Published var includeOfflineResults: Bool {
        didSet {
            guard oldValue != includeOfflineResults else { return }
            statusLock.lock()
            cachedIncludeOfflineResults = includeOfflineResults
            statusLock.unlock()
            UserDefaults.standard.set(includeOfflineResults, forKey: Self.includeOfflineDefaultsKey)
            // 通知主搜索窗口立即按新偏好重刷结果列表
            if Thread.isMainThread {
                NotificationCenter.default.post(name: Self.volumeStatusesChangedNotification, object: nil)
            } else {
                DispatchQueue.main.async {
                    NotificationCenter.default.post(name: Self.volumeStatusesChangedNotification, object: nil)
                }
            }
        }
    }

    init() {
        core = LokiiCore()
        let initialIncludeOffline: Bool
        if let stored = UserDefaults.standard.object(forKey: Self.includeOfflineDefaultsKey) as? Bool {
            initialIncludeOffline = stored
        } else {
            initialIncludeOffline = true
        }
        includeOfflineResults = initialIncludeOffline
        cachedIncludeOfflineResults = initialIncludeOffline
    }

    deinit {
        statusLock.lock()
        pendingWakeWorkItem?.cancel()
        pendingWakeWorkItem = nil
        statusLock.unlock()
        let workspaceCenter = NSWorkspace.shared.notificationCenter
        for observer in workspaceObservers {
            workspaceCenter.removeObserver(observer)
        }
        workspaceObservers.removeAll()
    }

    /// 在后台线程初始化索引，生命周期事件经 `indexStatus` 发布。
    ///
    /// 事件顺序：`.startupMode` 在阻塞的 `core.initialize()` 开始前投递到主队列，
    /// 核心在初始化过程中回调的 `.ready` 随后才入队，因此主队列上的顺序恒为：
    ///   1. `.startupMode` → 界面决定呈现冷启动遮罩还是热启动文案
    ///   2. `.ready`       → 界面收起对应的进度指示
    func initialize() {
        startWorkspaceMonitoring()
        let initHandler = makeEventHandler(source: .initialize)
        // watcher 负责配置宽化后的唯一全量重建与后台卷监控，需以重建来源驱动进度与刷表，
        // 同时保留卷状态刷新以更新顶部横幅与设置页卷行。
        let watcherHandler = makeEventHandler(source: .rebuild)
        queue.async { [weak self, core] in
            // Bind the CLI socket before the blocking initialize(): during a cold-start scan the
            // CLI then gets empty results instead of "cannot connect", and a failed init no longer
            // leaves the socket missing forever.
            core.startQueryServer()

            // Query startup mode via FFI before the blocking initialize() call so cold-start
            // covers both missing primary cache and uninitialized configured volume caches.
            let isColdStart = core.peekStartupIsColdStart()
            DispatchQueue.main.async {
                self?.indexStatus.send(.startupMode(isColdStart: isColdStart))
            }

            let mode = core.initialize(eventHandler: initHandler)
            switch mode {
            case let .hotStart(cachedCount):
                print("[Lokii] Hot start: \(cachedCount) cached entries")
            case let .coldStart(scannedCount):
                print("[Lokii] Cold start: scanned \(scannedCount) entries")
            case let .failed(message):
                DispatchQueue.main.async {
                    self?.indexStatus.send(.initializationFailed(message: message))
                }
                return
            }
            core.startWatcher(eventHandler: watcherHandler)
            core.startConfigWatcher(eventHandler: initHandler)
            self?.refreshVolumeStatusesSync()
        }
    }

    /// 核心回调处理器：索引事件折叠进本引擎的索引状态，卷与配置变化触发状态刷新
    func makeEventHandler(source: IndexEventSource) -> EngineEventHandler {
        EngineEventHandler(
            source: source,
            onEvent: { [weak self] event in self?.indexStatus.send(event) },
            onVolumeChanged: { [weak self] in self?.scheduleVolumeStatusesRefresh() }
        )
    }

    /// Register NSWorkspace mount/unmount notifications and forward them to the Rust engine.
    private func startWorkspaceMonitoring() {
        guard workspaceObservers.isEmpty else { return }
        let workspaceCenter = NSWorkspace.shared.notificationCenter

        let didMount = workspaceCenter.addObserver(
            forName: NSWorkspace.didMountNotification,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let path = (note.userInfo?[NSWorkspace.volumeURLUserInfoKey] as? URL)?.path else { return }
            self?.volumeEventQueue.async { [weak self] in
                guard let self else { return }
                self.core.notifyVolumeMounted(mountPath: path)
                self.refreshVolumeStatusesSync()
            }
        }

        let willUnmount = workspaceCenter.addObserver(
            forName: NSWorkspace.willUnmountNotification,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let path = (note.userInfo?[NSWorkspace.volumeURLUserInfoKey] as? URL)?.path else { return }
            self?.volumeEventQueue.async { [weak self] in
                guard let self else { return }
                self.core.notifyVolumeWillUnmount(mountPath: path)
                self.refreshVolumeStatusesSync()
            }
        }

        let didUnmount = workspaceCenter.addObserver(
            forName: NSWorkspace.didUnmountNotification,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let path = (note.userInfo?[NSWorkspace.volumeURLUserInfoKey] as? URL)?.path else { return }
            self?.volumeEventQueue.async { [weak self] in
                guard let self else { return }
                self.core.notifyVolumeDidUnmount(mountPath: path)
                self.refreshVolumeStatusesSync()
            }
        }

        let didWake = workspaceCenter.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            let item = DispatchWorkItem { [weak self] in
                guard let self else { return }
                self.core.notifySystemDidWake()
                self.refreshVolumeStatusesSync()
            }
            self.statusLock.lock()
            self.pendingWakeWorkItem?.cancel()
            self.pendingWakeWorkItem = item
            self.statusLock.unlock()
            self.volumeEventQueue.asyncAfter(deadline: .now() + .seconds(3), execute: item)
        }

        workspaceObservers = [didMount, willUnmount, didUnmount, didWake]
    }

    /// Schedule an off-main-thread refresh of the cached volume status snapshot.
    func scheduleVolumeStatusesRefresh() {
        statusRefreshQueue.async { [weak self] in
            self?.refreshVolumeStatusesOnSerialQueue()
        }
    }

    private func refreshVolumeStatusesSync() {
        statusRefreshQueue.sync { [weak self] in
            self?.refreshVolumeStatusesOnSerialQueue()
        }
    }

    private func refreshVolumeStatusesOnSerialQueue() {
        let latest = core.getVolumeStatuses()
        statusLock.lock()
        guard statusSequence == 0 || latest != cachedVolumeStatuses else {
            statusLock.unlock()
            return
        }
        let stepLifecycleChanged = statusSequence == 0 || !cachedVolumeStatuses.elementsEqual(latest) {
            $0.hasSameLifecycle(as: $1)
        }
        if stepLifecycleChanged {
            pendingLifecycleNotification = true
        }
        statusSequence &+= 1
        let seq = statusSequence
        cachedVolumeStatuses = latest
        cachedHasOfflineStatus = latest.contains { $0.state == .offline || $0.state == .missing }
        statusLock.unlock()

        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.statusLock.lock()
            let isLatest = (seq == self.statusSequence)
            let shouldPostNotification = isLatest && self.pendingLifecycleNotification
            if isLatest {
                self.pendingLifecycleNotification = false
            }
            self.statusLock.unlock()
            guard isLatest else { return }
            let changed = latest != self.volumeStatuses
            if changed {
                self.volumeStatuses = latest
            }
            if shouldPostNotification {
                NotificationCenter.default.post(
                    name: SearchEngine.volumeStatusesChangedNotification,
                    object: self
                )
            }
        }
    }

    /// Thread-safe snapshot of the last known volume statuses (strictly in-memory, zero FFI/disk I/O on caller thread).
    func getVolumeStatuses() -> [FfiVolumeStatus] {
        statusLock.lock()
        let copy = cachedVolumeStatuses
        let needsRefresh = (statusSequence == 0)
        statusLock.unlock()
        if needsRefresh {
            scheduleVolumeStatusesRefresh()
        }
        return copy
    }

    /// Return the most specific configured/active volume status matching `path`, without touching disk.
    func volumeStatus(forPath path: String) -> FfiVolumeStatus? {
        Self.matchVolumeStatus(forPath: path, in: getVolumeStatuses())
    }

    static func matchVolumeStatus(forPath path: String, in statuses: [FfiVolumeStatus]) -> FfiVolumeStatus? {
        SettingsPathStatusResolver.matchVolumeStatus(forPath: path, in: statuses)
    }

    /// Return true when `path` belongs to a disconnected or missing volume slot (zero FFI/disk I/O on caller thread).
    func isPathOffline(_ path: String) -> Bool {
        statusLock.lock()
        let needsRefresh = (statusSequence == 0)
        let hasOffline = cachedHasOfflineStatus
        let statuses = hasOffline ? cachedVolumeStatuses : []
        statusLock.unlock()

        if needsRefresh {
            scheduleVolumeStatusesRefresh()
        }
        guard hasOffline,
              let status = Self.matchVolumeStatus(forPath: path, in: statuses) else {
            return false
        }
        return status.state == .offline || status.state == .missing
    }

    /// Trigger an asynchronous rescan for a volume identified by configured path or volumeId.
    func rescanVolume(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let outcome: FileActionOutcome
            do {
                let started = try self.core.rescanVolume(pathOrId: pathOrId)
                outcome = FileActionOutcome(
                    succeeded: started,
                    errorMessage: started ? nil : L("prefs.volume.actionFailed")
                )
            } catch let FfiError.IoError(message) {
                outcome = FileActionOutcome(succeeded: false, errorMessage: message)
            } catch {
                outcome = FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
            }
            self.refreshVolumeStatusesSync()
            if let completion {
                DispatchQueue.main.async { completion(outcome) }
            }
        }
    }

    /// Confirm and start scanning a single volume waiting in `NeedsConfirmation`.
    func confirmVolumeScan(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let outcome: FileActionOutcome
            do {
                let started = try self.core.confirmVolumeScan(pathOrId: pathOrId)
                outcome = FileActionOutcome(
                    succeeded: started,
                    errorMessage: started ? nil : L("prefs.volume.actionFailed")
                )
            } catch let FfiError.IoError(message) {
                outcome = FileActionOutcome(succeeded: false, errorMessage: message)
            } catch {
                outcome = FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
            }
            self.refreshVolumeStatusesSync()
            if let completion {
                DispatchQueue.main.async { completion(outcome) }
            }
        }
    }

    /// Confirm and start scanning all currently mounted volumes waiting in `NeedsConfirmation`.
    func confirmAllPendingVolumeScans(completion: ((UInt32) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let started = self.core.confirmAllPendingVolumeScans()
            self.refreshVolumeStatusesSync()
            if let completion {
                DispatchQueue.main.async { completion(started) }
            }
        }
    }

    /// Cancel an active scan for a volume while preserving its prior cached entries.
    func cancelVolumeScan(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let outcome: FileActionOutcome
            do {
                let cancelled = try self.core.cancelVolumeScan(pathOrId: pathOrId)
                outcome = FileActionOutcome(
                    succeeded: cancelled,
                    errorMessage: cancelled ? nil : L("prefs.volume.actionFailed")
                )
            } catch let FfiError.IoError(message) {
                outcome = FileActionOutcome(succeeded: false, errorMessage: message)
            } catch {
                outcome = FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
            }
            self.refreshVolumeStatusesSync()
            if let completion {
                DispatchQueue.main.async { completion(outcome) }
            }
        }
    }

    /// 为单个卷设置定时重扫方式；核心立即落盘并推送卷状态，无需重建索引。
    func setVolumeRescan(
        configuredPath: String,
        setting: FfiVolumeRescanSetting,
        completion: ((FileActionOutcome) -> Void)? = nil
    ) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let saved = self.core.setVolumeRescan(configuredPath: configuredPath, setting: setting)
            self.refreshVolumeStatusesSync()
            if let completion {
                let outcome = FileActionOutcome(
                    succeeded: saved,
                    errorMessage: saved ? nil : L("prefs.volume.actionFailed")
                )
                DispatchQueue.main.async { completion(outcome) }
            }
        }
    }

    /// Clear cached index entries for an offline or unmounted volume slot.
    func clearVolumeCache(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let outcome: FileActionOutcome
            do {
                let cleared = try self.core.clearVolumeCache(pathOrId: pathOrId)
                outcome = FileActionOutcome(
                    succeeded: cleared,
                    errorMessage: cleared ? nil : L("prefs.volume.actionFailed")
                )
            } catch let FfiError.IoError(message) {
                outcome = FileActionOutcome(succeeded: false, errorMessage: message)
            } catch {
                outcome = FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
            }
            self.refreshVolumeStatusesSync()
            if let completion {
                DispatchQueue.main.async { completion(outcome) }
            }
        }
    }

    /// Search synchronously (fast — sub-millisecond for in-memory index).
    func search(
        query: String,
        mode: FfiSearchMode = .auto,
        caseSensitivity: FfiCaseSensitivity = .auto,
        includeOffline: Bool? = nil,
        sort: FfiSearchSort = .relevance,
        matchPath: Bool = false
    ) -> FfiSearchResponse {
        let shouldIncludeOffline: Bool
        if let includeOffline {
            shouldIncludeOffline = includeOffline
        } else {
            statusLock.lock()
            shouldIncludeOffline = cachedIncludeOfflineResults
            statusLock.unlock()
        }
        return core.searchWithRequest(
            request: FfiSearchRequest(
                query: query,
                mode: mode,
                caseSensitivity: caseSensitivity,
                includeOffline: shouldIncludeOffline,
                sort: sort,
                matchPath: matchPath
            )
        )
    }

    /// Get current index stats.
    var stats: FfiIndexStats {
        core.getStats()
    }

    /// Check if a background scan is currently running.
    var isScanning: Bool {
        core.isScanning()
    }

    /// Rebuild both the local primary index and all online mounted external/network volumes.
    func rebuildIndex() {
        runRebuild { core, handler in core.rebuildIndex(eventHandler: handler) }
    }

    /// Rebuild only the local primary index without triggering any external/network volume rescan.
    func rebuildPrimaryIndex() {
        runRebuild { core, handler in core.rebuildPrimaryIndex(eventHandler: handler) }
    }

    /// 后端因并发扫描冲突或扫描失败提前返回 false 时不会触发 on_index_ready，
    /// 此时显式送出「重建中止」结束重建阶段，防止各界面永久停留在重建中。
    private func runRebuild(_ start: @escaping (LokiiCore, EngineEventHandler) -> Bool) {
        let handler = makeEventHandler(source: .rebuild)
        DispatchQueue.global(qos: .userInitiated).async { [weak self, core] in
            let completed = start(core, handler)
            if !completed {
                let total = core.getStats().totalCount
                DispatchQueue.main.async {
                    self?.indexStatus.send(.rebuildAborted(total: total))
                }
            }
            self?.scheduleVolumeStatusesRefresh()
        }
    }

    /// Preview what primary index scope action a draft configuration would trigger via Rust scope_diff.
    func previewPrimaryScopeAction(_ draftConfig: LokiiConfig) -> FfiPrimaryScopeAction? {
        core.previewScopeAction(draft: draftConfig.ffi)
    }

    /// Diagnose why a path is or is not indexed under the provided draft configuration.
    func diagnosePath(_ path: String, draftConfig: LokiiConfig) -> FfiPathDiagnosis? {
        core.diagnosePathWith(path: path, draft: draftConfig.ffi)
    }

    /// Pure in-memory aggregation of largest indexed files across selected scopes.
    func queryLargeFiles(request: FfiLargeFilesRequest) -> FfiLargeFilesResponse {
        core.queryLargeFiles(request: request)
    }

    /// Save the index with its replay checkpoint (blocking; call on quit).
    func persistIndex() {
        core.persistIndex()
    }

    /// Check Full Disk Access permission.
    var hasFullDiskAccess: Bool {
        core.checkFda()
    }

    /// Query Full Disk Access and per-folder TCC permissions without prompting.
    func checkDiskAccess() -> FfiDiskAccessState {
        core.checkDiskAccess()
    }

    /// Trigger the native macOS permission prompt for a single folder (only when undetermined)
    /// and wake the primary watcher to re-check permissions immediately.
    /// Blocking — must be called off the main thread.
    func requestFolderAccess(_ kind: FfiProtectedFolderKind) -> FfiFolderAccessStatus {
        let before = core.checkDiskAccess()
        if before.hasFda {
            core.refreshPermissions()
            return .granted
        }
        let beforeStatus = before.folders.first(where: { $0.kind == kind })?.status ?? .notDetermined
        if beforeStatus == .granted {
            core.refreshPermissions()
            return .granted
        }
        if beforeStatus == .denied {
            return .denied
        }

        _ = TCCFolderAccessRequester.requestDirect(kind)
        // 先使短期预检缓存失效，确保紧随其后的读取拿到弹窗结束后的最新系统状态。
        core.refreshPermissions()
        let afterDirect = core.checkDiskAccess()
        if afterDirect.hasFda {
            core.refreshPermissions()
            return .granted
        }
        if let directStatus = afterDirect.folders.first(where: { $0.kind == kind })?.status,
           directStatus != .notDetermined {
            core.refreshPermissions()
            return directStatus
        }

        return core.requestFolderAccess(kind: kind)
    }

    /// Wake the primary watcher to re-check disk permissions immediately.
    func refreshPermissions() {
        core.refreshPermissions()
    }

    /// Open file off the main thread so hung network mounts or `open` subprocess execution never freeze UI.
    func openFileAsync(path: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let outcome = self.openFile(path: path)
            if let completion {
                DispatchQueue.main.async { completion(outcome) }
            }
        }
    }

    /// Open file with default app, surfacing any volume offline or I/O error message from Rust.
    @discardableResult
    func openFile(path: String) -> FileActionOutcome {
        do {
            let opened = try core.openFile(path: path)
            return FileActionOutcome(
                succeeded: opened,
                errorMessage: opened ? nil : L("search.offline.actionBlocked")
            )
        } catch let FfiError.IoError(message) {
            return FileActionOutcome(succeeded: false, errorMessage: message)
        } catch {
            return FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
        }
    }

    /// Reveal file in Finder, surfacing any volume offline or I/O error message from Rust.
    @discardableResult
    func revealInFinder(path: String) -> FileActionOutcome {
        do {
            let revealed = try core.revealInFinder(path: path)
            return FileActionOutcome(
                succeeded: revealed,
                errorMessage: revealed ? nil : L("search.offline.actionBlocked")
            )
        } catch let FfiError.IoError(message) {
            return FileActionOutcome(succeeded: false, errorMessage: message)
        } catch {
            return FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
        }
    }

    /// 读取当前生效配置
    func getConfig() -> LokiiConfig? {
        LokiiConfig(core.getConfig())
    }

    /// 写回配置并原子落盘；前端未建模的字段由核心沿用当前值
    func updateConfig(_ config: LokiiConfig) -> Bool {
        let success = core.updateConfig(config: config.ffi)
        if success {
            scheduleVolumeStatusesRefresh()
            DispatchQueue.main.async {
                NotificationCenter.default.post(name: Self.configReloadedNotification, object: nil)
            }
        }
        return success
    }
}

extension FfiVolumeStatus {
    /// 忽略高频跳动的条目计数与实时扫描进度，避免 150ms 节流进度触发重搜或 IOKit 挂载表轮询。
    func hasSameLifecycle(as other: Self) -> Bool {
        var status = self
        status.entryCount = other.entryCount
        status.scannedCount = other.scannedCount
        return status == other
    }

    /// 在线、无法实时更新、且仍跟随全局默认（默认未开启定时重扫）的卷：用户可能并不知道改动不会自动进入索引，
    /// 需要提示一次让其做出选择。任一选择都会写入该卷的独立设置（explicit），提示随之永久消失。
    var awaitsUpdateModeChoice: Bool {
        guard state == .online, case let .manual(_, explicit) = updateMode else { return false }
        return !explicit
    }
}

/// 主窗口顶部内嵌提示条的展示状态。只承载需要用户做决定的事；扫描进度属于后台状态，显示在底栏。
enum VolumeBannerState: Equatable {
    case hidden
    case needsConfirmation(volumes: [FfiVolumeStatus])
    /// 在线卷不会自动更新且用户尚未为其选择更新方式
    case manualUpdate(volumes: [FfiVolumeStatus])
}

/// 会话级横幅收起记录，按横幅类别分开记：卷离开对应状态即遗忘，下次再进入该状态时重新提示。
/// 两类分开是因为同一块卷可能先被收起「待确认」，扫描完成后又需要「不会自动更新」的提示。
struct VolumeBannerDismissals: Equatable {
    var confirmation: Set<String> = []
    var manualUpdate: Set<String> = []

    mutating func dismiss(_ state: VolumeBannerState) {
        switch state {
        case let .needsConfirmation(volumes):
            confirmation.formUnion(volumes.map(\.volumeId))
        case let .manualUpdate(volumes):
            manualUpdate.formUnion(volumes.map(\.volumeId))
        case .hidden:
            break
        }
    }

    mutating func prune(against statuses: [FfiVolumeStatus]) {
        confirmation.formIntersection(statuses.filter { $0.state == .needsConfirmation }.map(\.volumeId))
        // 手动重扫会让卷短暂进入扫描中；只在卷离线或用户已做出选择时才遗忘，避免重扫完成后提示又冒出来。
        manualUpdate.formIntersection(statuses.filter { status in
            guard status.state != .offline, status.state != .missing,
                  case let .manual(_, explicit) = status.updateMode else { return false }
            return !explicit
        }.map(\.volumeId))
    }
}

/// 纯函数状态解析器：按「待确认 > 不会自动更新 > 隐藏」优先级与会话级收起记录推导横幅状态与展示文案。
enum VolumeBannerResolver {
    static func resolve(
        statuses: [FfiVolumeStatus],
        dismissals: VolumeBannerDismissals
    ) -> VolumeBannerState {
        let pending = statuses.filter { $0.state == .needsConfirmation }
        if pending.contains(where: { !dismissals.confirmation.contains($0.volumeId) }) {
            return .needsConfirmation(volumes: pending)
        }

        // 只列出未收起的卷：横幅按钮会作用于列出的全部卷，不能替用户已收起的卷做决定。
        let manual = statuses.filter { $0.awaitsUpdateModeChoice && !dismissals.manualUpdate.contains($0.volumeId) }
        if !manual.isEmpty {
            return .manualUpdate(volumes: manual)
        }

        return .hidden
    }

    static func displayName(for status: FfiVolumeStatus) -> String {
        if !status.displayName.isEmpty {
            return status.displayName
        }
        return (status.configuredPath as NSString).lastPathComponent
    }

    static func message(
        for state: VolumeBannerState,
        localize: (String) -> String = { L($0) }
    ) -> String {
        switch state {
        case .hidden:
            return ""
        case let .needsConfirmation(volumes):
            guard let first = volumes.first else { return "" }
            let name = displayName(for: first)
            guard volumes.count == 1 else {
                return String(format: localize("volume.banner.confirm.multi"), name, volumes.count)
            }
            switch first.confirmReason ?? .initialScan {
            case .initialScan:
                return String(format: localize("volume.banner.confirm.initialScan"), name)
            case .filterWidened:
                return String(format: localize("volume.banner.confirm.filterWidened"), name)
            case .journalInvalidated:
                return String(format: localize("volume.banner.confirm.journalInvalidated"), name)
            case .schemaUpgrade:
                return String(format: localize("volume.banner.confirm.schemaUpgrade"), name)
            }
        case let .manualUpdate(volumes):
            guard let first = volumes.first else { return "" }
            let name = displayName(for: first)
            if volumes.count > 1 {
                if volumes.allSatisfy({ $0.networkLiveWatchState != .disabled }) {
                    return String(format: localize("volume.banner.manual.multi.liveWatch"), name, volumes.count)
                }
                if volumes.contains(where: { $0.networkLiveWatchState != .disabled }) {
                    return String(format: localize("volume.banner.manual.multi.mixed"), name, volumes.count)
                }
                return String(format: localize("volume.banner.manual.multi"), name, volumes.count)
            }
            guard case let .manual(reason, _) = first.updateMode else { return "" }
            switch reason {
            case .networkShare:
                if first.networkLiveWatchState != .disabled {
                    return String(format: localize("volume.banner.manual.networkShare.liveWatch"), name)
                }
                return String(format: localize("volume.banner.manual.networkShare"), name)
            case .noEventJournal:
                return String(format: localize("volume.banner.manual.noEventJournal"), name)
            }
        }
    }
}

/// 外置卷/网络卷后台扫描在底栏的进度摘要，与本地索引重建共用底栏位置。
enum VolumeScanProgress {
    static func syncingVolumes(in statuses: [FfiVolumeStatus]) -> [FfiVolumeStatus] {
        statuses.filter { $0.state == .syncing }
    }

    /// 没有卷在扫描时返回 nil，底栏回到常规索引计数
    static func summary(
        for syncing: [FfiVolumeStatus],
        localize: (String) -> String = { L($0) }
    ) -> String? {
        guard let first = syncing.first else { return nil }
        let name = VolumeBannerResolver.displayName(for: first)
        let total = syncing.reduce(UInt64(0)) { $0 &+ $1.scannedCount }
        if syncing.count == 1 {
            return total > 0
                ? String(format: localize("volume.scanProgress.single"), name, formatFileCount(total))
                : String(format: localize("volume.scanProgress.singleNoCount"), name)
        }
        return total > 0
            ? String(format: localize("volume.scanProgress.multi"), syncing.count, formatFileCount(total))
            : String(format: localize("volume.scanProgress.multiNoCount"), syncing.count)
    }
}

// MARK: - Event Handler (Rust -> Swift callbacks)

final class EngineEventHandler: EventHandler, @unchecked Sendable {
    /// 事件来源，用于区分初始化与重建 / 运行期对账的完成与进度
    let source: IndexEventSource
    private let onEvent: @Sendable (IndexEvent) -> Void
    private let volumeChangedCallback: (@Sendable () -> Void)?

    init(
        source: IndexEventSource,
        onEvent: @escaping @Sendable (IndexEvent) -> Void,
        onVolumeChanged: (@Sendable () -> Void)? = nil
    ) {
        self.source = source
        self.onEvent = onEvent
        self.volumeChangedCallback = onVolumeChanged
    }

    private func deliver(_ event: IndexEvent) {
        DispatchQueue.main.async { [onEvent] in onEvent(event) }
    }

    func onIndexProgress(phase: String, scannedFiles: UInt64) {
        deliver(.progress(scanned: scannedFiles, source: source))
    }

    func onIndexReady(total: UInt64) {
        volumeChangedCallback?()
        deliver(.ready(total: total, source: source))
    }

    func onIndexUpdated(newTotal: UInt64) {
        deliver(.updated(total: newTotal))
    }

    func onWatcherError(msg: String) {
        print("[Lokii] Watcher error: \(msg)")
        deliver(.watcherError(message: msg, source: source))
    }

    func onConfigReloaded() {
        volumeChangedCallback?()
        DispatchQueue.main.async {
            NotificationCenter.default.post(name: SearchEngine.configReloadedNotification, object: nil)
        }
        print("[Lokii] Config reloaded")
    }

    func onVolumeStatusesChanged() {
        volumeChangedCallback?()
    }
}
