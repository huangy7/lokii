import AppKit
import Combine
import Darwin
import Foundation


/// Wraps LokiiCore (Rust via UniFFI) with a Swift-friendly async interface.
final class SearchEngine: ObservableObject, @unchecked Sendable {
    struct VolumeStatusUpdate: Equatable {
        let statuses: [FfiVolumeStatus]
        let lifecycleChanged: Bool
    }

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
    private let volumeStatusUpdateSubject = PassthroughSubject<VolumeStatusUpdate, Never>()

    private static let includeOfflineDefaultsKey = "lokii.includeOfflineResults"

    /// 索引生命周期状态：核心回调在主线程折叠为类型化状态，各界面只订阅渲染
    let indexStatus = IndexStatusModel()
    /// Posted on main thread when config.toml is reloaded.
    static let configReloadedNotification = Notification.Name("LokiiConfigReloaded")
    /// Posted on main thread when mounted/offline volume statuses change.
    static let volumeStatusesChangedNotification = Notification.Name("LokiiVolumeStatusesChanged")

    /// Latest volume statuses snapshot published on the main queue for SwiftUI views.
    @Published private(set) var volumeStatuses: [FfiVolumeStatus] = []

    /// 主线程卷状态增量事件流：仅在首次非空加载或状态真实变化后发出，跳过冷启动初始空快照重放，
    /// 并显式携带 `lifecycleChanged` 标志以便视窗订阅方避免双通道重复检索与 150ms 进度空刷。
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
    @Published var includeOfflineResults: Bool {
        didSet {
            guard oldValue != includeOfflineResults else { return }
            statusLock.lock()
            cachedIncludeOfflineResults = includeOfflineResults
            statusLock.unlock()
            UserDefaults.standard.set(includeOfflineResults, forKey: Self.includeOfflineDefaultsKey)
            // 通知主搜索窗口与悬浮搜索条按新偏好重刷结果列表
            let publish = { [weak self] in
                guard let self else { return }
                self.volumeStatusUpdateSubject.send(
                    VolumeStatusUpdate(statuses: self.volumeStatuses, lifecycleChanged: true)
                )
                NotificationCenter.default.post(name: Self.volumeStatusesChangedNotification, object: nil)
            }
            if Thread.isMainThread {
                publish()
            } else {
                DispatchQueue.main.async(execute: publish)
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
        if statusSequence == 0 && latest.isEmpty {
            // 冷启动首次拉取若确认无已配置卷，静默推进序列号而不向外发空变更，
            // 避免视窗在移交期间误将「尚未出现卷」解读为「目标卷被移除」。
            statusSequence = 1
            cachedVolumeStatuses = []
            cachedHasOfflineStatus = false
            statusLock.unlock()
            return
        }
        guard statusSequence == 0 || latest != cachedVolumeStatuses else {
            statusLock.unlock()
            return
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
            if changed || shouldPostNotification {
                self.volumeStatusUpdateSubject.send(
                    VolumeStatusUpdate(statuses: latest, lifecycleChanged: shouldPostNotification)
                )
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
        return status.isOfflineOrMissing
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

    /// 仅用于单元测试注入卷状态快照
    func setVolumeStatusesForTesting(_ statuses: [FfiVolumeStatus], lifecycleChanged: Bool = true) {
        statusLock.lock()
        statusSequence &+= 1
        cachedVolumeStatuses = statuses
        cachedHasOfflineStatus = statuses.contains(where: \.isOfflineOrMissing)
        statusLock.unlock()
        let applyOnMain = { [weak self] in
            guard let self else { return }
            self.volumeStatuses = statuses
            self.volumeStatusUpdateSubject.send(
                VolumeStatusUpdate(statuses: statuses, lifecycleChanged: lifecycleChanged)
            )
        }
        if Thread.isMainThread {
            applyOnMain()
        } else {
            DispatchQueue.main.async(execute: applyOnMain)
        }
    }

    /// Notify the Rust volume coordinator that a network volume was just mounted manually/via reconnect.
    func notifyVolumeMounted(mountPath: String) {
        volumeEventQueue.async { [weak self] in
            guard let self else { return }
            self.core.notifyVolumeMounted(mountPath: mountPath)
            self.refreshVolumeStatusesSync()
        }
    }

    /// Pure in-memory lookup of volume reconnect metadata for an offline path (zero disk I/O).
    func offlineReconnectDescriptor(forPath path: String) -> OfflineVolumeDescriptor? {
        guard let status = SettingsPathStatusResolver.matchVolumeStatus(forPath: path, in: getVolumeStatuses()) else {
            return nil
        }
        let name = status.displayName.isEmpty
            ? (status.configuredPath as NSString).lastPathComponent
            : status.displayName
        return OfflineVolumeDescriptor(
            displayName: name,
            configuredPath: status.configuredPath,
            kind: status.kind,
            mountUrl: status.mountUrl
        )
    }

    /// Build a clear user-facing message when an offline volume cannot be auto-reconnected.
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
        if descriptor.kind == "network" {
            return String(format: L("search.offline.reconnect.missingUrl"), descriptor.displayName)
        }
        return String(format: L("search.offline.reconnect.localPrompt"), descriptor.displayName)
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
