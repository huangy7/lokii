import AppKit
import Combine
import Foundation

/// Wraps a `CoreClient` (Rust via UniFFI in production) with a Swift-friendly async interface.
final class SearchEngine: @unchecked Sendable {
    struct VolumeStatusUpdate: Equatable {
        let statuses: [FfiVolumeStatus]
        let lifecycleChanged: Bool
    }

    private let core: CoreClient
    private let defaults: UserDefaults
    private let deliverOnMain: @Sendable (@escaping () -> Void) -> Void
    private let queue = DispatchQueue(label: "com.lokii.engine", qos: .userInitiated)
    private let volumeEventQueue = DispatchQueue(label: "com.lokii.volumeEvents", qos: .userInitiated)
    private let statusRefreshQueue = DispatchQueue(label: "com.lokii.engine.volumeStatus", qos: .userInitiated)
    private let statusLock = NSLock()
    private var cachedConfig: LokiiConfig?
    private var cachedVolumeStatuses: [FfiVolumeStatus] = []
    /// 缓存是否存在离线或缺失卷槽位，所有卷均在线或未配置外部卷时可让 isPathOffline O(1) 零分配返回
    private var cachedHasOfflineStatus = false
    /// statusLock 保护的离线结果开关镜像，供后台检索线程安全读取，避免跨线程竞争
    private var cachedIncludeOfflineResults = true
    /// 合并高频卷状态刷新时记录是否出现过生命周期变化，避免亚秒级 .online -> .syncing -> .online 漏发通知
    private var pendingLifecycleNotification = false
    private var statusSequence: UInt64 = 0
    private var workspaceObservers: [NSObjectProtocol] = []
    private var pendingWakeWorkItem: DispatchWorkItem?
    private let volumeStatusUpdateSubject = PassthroughSubject<VolumeStatusUpdate, Never>()

    private static let includeOfflineDefaultsKey = "lokii.includeOfflineResults"

    /// 索引生命周期状态：核心回调在主线程折叠为类型化状态，各界面只订阅渲染
    let indexStatus = IndexStatusModel()
    /// Posted on main thread when config.toml is reloaded.
    static let configReloadedNotification = Notification.Name("LokiiConfigReloaded")

    /// Latest volume statuses snapshot published on the main queue.
    private(set) var volumeStatuses: [FfiVolumeStatus] = []

    /// 主线程卷状态唯一事件流：仅在首次非空加载或状态真实变化后发出，跳过冷启动初始空快照重放，
    /// 并显式携带 `lifecycleChanged` 标志以便订阅方避免进度空刷。
    var volumeStatusUpdates: AnyPublisher<VolumeStatusUpdate, Never> {
        volumeStatusUpdateSubject.eraseToAnyPublisher()
    }

    /// 核心是否已完成至少一次卷状态快照拉取。
    var hasLoadedVolumeStatuses: Bool {
        statusLock.lock()
        defer { statusLock.unlock() }
        return statusSequence > 0
    }

    /// Whether searches should include indexed entries from disconnected volumes.
    var includeOfflineResults: Bool {
        didSet {
            guard oldValue != includeOfflineResults else { return }
            statusLock.lock()
            cachedIncludeOfflineResults = includeOfflineResults
            statusLock.unlock()
            defaults.set(includeOfflineResults, forKey: Self.includeOfflineDefaultsKey)
            let publish = { [weak self] in
                guard let self else { return }
                self.volumeStatusUpdateSubject.send(
                    VolumeStatusUpdate(statuses: self.volumeStatuses, lifecycleChanged: true)
                )
            }
            if Thread.isMainThread {
                publish()
            } else {
                deliverOnMain(publish)
            }
        }
    }

    init(
        core: CoreClient = CoreClientFactory.makeLive(),
        defaults: UserDefaults = .standard,
        deliverOnMain: @escaping @Sendable (@escaping () -> Void) -> Void = { DispatchQueue.main.async(execute: $0) }
    ) {
        self.core = core
        self.defaults = defaults
        self.deliverOnMain = deliverOnMain
        let initialIncludeOffline: Bool
        if let stored = defaults.object(forKey: Self.includeOfflineDefaultsKey) as? Bool {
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
    func initialize() {
        startWorkspaceMonitoring()
        let initHandler = makeEventHandler(source: .initialize)
        let watcherHandler = makeEventHandler(source: .rebuild)
        queue.async { [weak self, core, deliverOnMain] in
            core.startQueryServer()

            let isColdStart = core.peekStartupIsColdStart()
            deliverOnMain {
                self?.indexStatus.send(.startupMode(isColdStart: isColdStart))
            }

            let mode = core.initialize(eventHandler: initHandler)
            switch mode {
            case let .hotStart(cachedCount):
                print("[Lokii] Hot start: \(cachedCount) cached entries")
            case let .coldStart(scannedCount):
                print("[Lokii] Cold start: scanned \(scannedCount) entries")
            case let .failed(message):
                deliverOnMain {
                    self?.indexStatus.send(.initializationFailed(message: message))
                }
                return
            }
            core.startWatcher(eventHandler: watcherHandler)
            core.startConfigWatcher(eventHandler: initHandler)
            _ = self?.refreshCachedConfig()
            self?.refreshVolumeStatusesSync()
        }
    }

    /// 核心回调处理器：索引事件折叠进本引擎的索引状态，卷与配置变化触发状态刷新
    func makeEventHandler(source: IndexEventSource) -> EngineEventHandler {
        EngineEventHandler(
            source: source,
            onEvent: { [weak self] event in self?.indexStatus.send(event) },
            onVolumeChanged: { [weak self] in self?.scheduleVolumeStatusesRefresh() },
            onConfigReloaded: { [weak self] in _ = self?.refreshCachedConfig() }
        )
    }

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
            guard let self, let delivery = self.computeVolumeStatusDeliveryOnSerialQueue() else { return }
            self.deliverOnMain(delivery)
        }
    }

    /// Synchronously pull the latest volume snapshot on the serial refresh queue and deliver outside locks
    /// so synchronous test dispatchers cannot deadlock.
    func refreshVolumeStatusesSync() {
        let delivery = statusRefreshQueue.sync { [weak self] in
            self?.computeVolumeStatusDeliveryOnSerialQueue()
        }
        if let delivery {
            deliverOnMain(delivery)
        }
    }

    private func computeVolumeStatusDeliveryOnSerialQueue() -> (() -> Void)? {
        let latest = core.getVolumeStatuses()
        statusLock.lock()
        if statusSequence == 0 && latest.isEmpty {
            // 冷启动首次拉取若确认无已配置卷，静默推进序列号而不向外发空变更，
            // 避免视窗在移交期间误将「尚未出现卷」解读为「目标卷被移除」。
            statusSequence = 1
            cachedVolumeStatuses = []
            cachedHasOfflineStatus = false
            statusLock.unlock()
            return nil
        }
        guard statusSequence == 0 || latest != cachedVolumeStatuses else {
            statusLock.unlock()
            return nil
        }
        let stepLifecycleChanged = (statusSequence == 0 && !latest.isEmpty)
            || !cachedVolumeStatuses.elementsEqual(latest) { $0.hasSameLifecycle(as: $1) }
        if stepLifecycleChanged {
            pendingLifecycleNotification = true
        }
        statusSequence &+= 1
        let seq = statusSequence
        cachedVolumeStatuses = latest
        cachedHasOfflineStatus = latest.contains(where: \.isOfflineOrMissing)
        statusLock.unlock()

        return { [weak self] in
            guard let self else { return }
            self.statusLock.lock()
            let isLatest = (seq == self.statusSequence)
            let shouldEmitLifecycle = isLatest && self.pendingLifecycleNotification
            if isLatest {
                self.pendingLifecycleNotification = false
            }
            self.statusLock.unlock()
            guard isLatest else { return }
            let changed = latest != self.volumeStatuses
            if changed {
                self.volumeStatuses = latest
            }
            if changed || shouldEmitLifecycle {
                self.volumeStatusUpdateSubject.send(
                    VolumeStatusUpdate(statuses: latest, lifecycleChanged: shouldEmitLifecycle)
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
        VolumePath.matchVolumeStatus(forPath: path, in: statuses)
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
        return status.isOfflineOrMissing
    }

    // MARK: - Async Volume Actions

    private func performVolumeAction(
        _ action: @escaping @Sendable (CoreClient) throws -> Bool,
        completion: ((FileActionOutcome) -> Void)?
    ) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let outcome: FileActionOutcome
            do {
                let succeeded = try action(self.core)
                outcome = FileActionOutcome(
                    succeeded: succeeded,
                    errorMessage: succeeded ? nil : L("prefs.volume.actionFailed")
                )
            } catch let FfiError.IoError(message) {
                outcome = FileActionOutcome(succeeded: false, errorMessage: message)
            } catch {
                outcome = FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
            }
            self.refreshVolumeStatusesSync()
            if let completion {
                self.deliverOnMain { completion(outcome) }
            }
        }
    }

    func rescanVolume(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        performVolumeAction({ try $0.rescanVolume(pathOrId: pathOrId) }, completion: completion)
    }

    func confirmVolumeScan(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        performVolumeAction({ try $0.confirmVolumeScan(pathOrId: pathOrId) }, completion: completion)
    }

    func cancelVolumeScan(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        performVolumeAction({ try $0.cancelVolumeScan(pathOrId: pathOrId) }, completion: completion)
    }

    func setVolumeRescan(
        configuredPath: String,
        setting: FfiVolumeRescanSetting,
        completion: ((FileActionOutcome) -> Void)? = nil
    ) {
        performVolumeAction({ $0.setVolumeRescan(configuredPath: configuredPath, setting: setting) }, completion: completion)
    }

    func clearVolumeCache(pathOrId: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        performVolumeAction({ try $0.clearVolumeCache(pathOrId: pathOrId) }, completion: completion)
    }

    func confirmAllPendingVolumeScans(completion: ((UInt32) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let started = self.core.confirmAllPendingVolumeScans()
            self.refreshVolumeStatusesSync()
            if let completion {
                self.deliverOnMain { completion(started) }
            }
        }
    }

    // MARK: - Search & Index Operations

    func search(
        query: String,
        mode: FfiSearchMode = .auto,
        caseSensitivity: FfiCaseSensitivity = .auto,
        includeOffline: Bool? = nil,
        sort: FfiSearchSort = .relevance,
        matchPath: Bool = false,
        location: FfiSearchLocation = .all,
        scopeDir: String? = nil,
        limitOverride: UInt64? = nil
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
                matchPath: matchPath,
                location: location,
                scopeDir: scopeDir,
                limitOverride: limitOverride
            )
        )
    }

    var stats: FfiIndexStats {
        core.getStats()
    }

    var isScanning: Bool {
        core.isScanning()
    }

    func rebuildIndex() {
        runRebuild { core, handler in core.rebuildIndex(eventHandler: handler) }
    }

    func rebuildPrimaryIndex() {
        runRebuild { core, handler in core.rebuildPrimaryIndex(eventHandler: handler) }
    }

    private func runRebuild(_ start: @escaping @Sendable (CoreClient, EngineEventHandler) -> Bool) {
        let handler = makeEventHandler(source: .rebuild)
        DispatchQueue.global(qos: .userInitiated).async { [weak self, core, deliverOnMain] in
            let completed = start(core, handler)
            if !completed {
                let total = core.getStats().totalCount
                deliverOnMain {
                    self?.indexStatus.send(.rebuildAborted(total: total))
                }
            }
            self?.scheduleVolumeStatusesRefresh()
        }
    }

    func previewPrimaryScopeAction(_ draftConfig: LokiiConfig) -> FfiPrimaryScopeAction? {
        core.previewScopeAction(draft: draftConfig.ffi)
    }

    func diagnosePath(_ path: String, draftConfig: LokiiConfig) -> FfiPathDiagnosis? {
        core.diagnosePathWith(path: path, draft: draftConfig.ffi)
    }

    func queryLargeFiles(request: FfiLargeFilesRequest) -> FfiLargeFilesResponse {
        core.queryLargeFiles(request: request)
    }

    func persistIndex() {
        core.persistIndex()
    }

    var hasFullDiskAccess: Bool {
        core.checkFda()
    }

    func checkDiskAccess() -> FfiDiskAccessState {
        core.checkDiskAccess()
    }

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

    func refreshPermissions() {
        core.refreshPermissions()
    }

    func notifyVolumeMounted(mountPath: String) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            self.core.notifyVolumeMounted(mountPath: mountPath)
            self.refreshVolumeStatusesSync()
        }
    }

    func offlineReconnectDescriptor(forPath path: String) -> OfflineVolumeDescriptor? {
        guard let status = VolumePath.matchVolumeStatus(forPath: path, in: getVolumeStatuses()) else {
            return nil
        }
        return OfflineVolumeDescriptor(
            displayName: status.resolvedDisplayName,
            configuredPath: status.configuredPath,
            kind: status.volumeKind,
            mountUrl: status.mountUrl
        )
    }

    func offlineUnavailableMessage(
        for descriptor: OfflineVolumeDescriptor?,
        fallbackVolumeName: String?
    ) -> String {
        let name = descriptor?.displayName ?? fallbackVolumeName?.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let descriptor else {
            if let name, !name.isEmpty {
                return String(format: L("search.offline.reconnect.localPrompt"), name)
            }
            return L("search.offline.actionBlocked")
        }
        if descriptor.kind == .network {
            return String(format: L("search.offline.reconnect.missingUrl"), descriptor.displayName)
        }
        return String(format: L("search.offline.reconnect.localPrompt"), descriptor.displayName)
    }

    // MARK: - File Actions

    private func performFileAction(_ action: () throws -> Bool) -> FileActionOutcome {
        do {
            let succeeded = try action()
            return FileActionOutcome(
                succeeded: succeeded,
                errorMessage: succeeded ? nil : L("search.offline.actionBlocked")
            )
        } catch let FfiError.IoError(message) {
            return FileActionOutcome(succeeded: false, errorMessage: message)
        } catch {
            return FileActionOutcome(succeeded: false, errorMessage: error.localizedDescription)
        }
    }

    func openFileAsync(path: String, completion: ((FileActionOutcome) -> Void)? = nil) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            let outcome = self.openFile(path: path)
            if let completion {
                self.deliverOnMain { completion(outcome) }
            }
        }
    }

    @discardableResult
    func openFile(path: String) -> FileActionOutcome {
        performFileAction { try core.openFile(path: path) }
    }

    @discardableResult
    func revealInFinder(path: String) -> FileActionOutcome {
        performFileAction { try core.revealInFinder(path: path) }
    }

    // MARK: - Config

    /// 先在锁外读取 UniFFI 配置快照，再短暂加锁写入缓存，避免跨层锁反转。
    private func refreshCachedConfig() -> LokiiConfig {
        let fresh = LokiiConfig(core.getConfig())
        statusLock.lock()
        cachedConfig = fresh
        statusLock.unlock()
        return fresh
    }

    func getConfig() -> LokiiConfig? {
        statusLock.lock()
        if let cached = cachedConfig {
            statusLock.unlock()
            return cached
        }
        statusLock.unlock()
        return refreshCachedConfig()
    }

    func updateConfig(_ config: LokiiConfig) -> Bool {
        let success = core.updateConfig(config: config.ffi)
        if success {
            _ = refreshCachedConfig()
            scheduleVolumeStatusesRefresh()
            deliverOnMain {
                NotificationCenter.default.post(name: Self.configReloadedNotification, object: nil)
            }
        }
        return success
    }
}

// MARK: - Event Handler (Rust -> Swift callbacks)

final class EngineEventHandler: EventHandler, @unchecked Sendable {
    let source: IndexEventSource
    private let onEvent: @Sendable (IndexEvent) -> Void
    private let volumeChangedCallback: (@Sendable () -> Void)?
    private let configReloadedCallback: (@Sendable () -> Void)?

    init(
        source: IndexEventSource,
        onEvent: @escaping @Sendable (IndexEvent) -> Void,
        onVolumeChanged: (@Sendable () -> Void)? = nil,
        onConfigReloaded: (@Sendable () -> Void)? = nil
    ) {
        self.source = source
        self.onEvent = onEvent
        self.volumeChangedCallback = onVolumeChanged
        self.configReloadedCallback = onConfigReloaded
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
        configReloadedCallback?()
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
