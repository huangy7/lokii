import Foundation
@testable import LokiiAppLib

/// 线程安全的内存 `CoreClient` 替身，用于在不接触真实磁盘索引与 UniFFI 运行时的条件下驱动 `SearchEngine` 测试。
final class InMemoryCoreAdapter: CoreClient, @unchecked Sendable {
    private let lock = NSLock()

    private var _config: FfiAppConfig
    private var _volumeStatuses: [FfiVolumeStatus]
    private var _stats: FfiIndexStats
    private var _scanning: Bool
    private var _startupIsColdStart: Bool
    private var _startupMode: FfiStartupMode
    private var _fdaGranted: Bool
    private var _diskAccessState: FfiDiskAccessState
    private var _callOrder: [String] = []
    private var _updateConfigCalls: [FfiAppConfig] = []
    private var _rebuildIndexCallCount = 0
    private var _rebuildPrimaryIndexCallCount = 0
    private var _watcherHandler: EventHandler?
    private var _configWatcherHandler: EventHandler?
    private var _mountedEvents: [String] = []
    private var _willUnmountEvents: [String] = []
    private var _didUnmountEvents: [String] = []
    private var _wakeCount = 0
    private var _persistCount = 0

    var scopeActionProvider: @Sendable (FfiAppConfig) -> FfiPrimaryScopeAction
    var diagnosisProvider: @Sendable (String, FfiAppConfig) -> FfiPathDiagnosis
    var searchHandler: @Sendable (FfiSearchRequest) -> FfiSearchResponse
    var largeFilesHandler: @Sendable (FfiLargeFilesRequest) -> FfiLargeFilesResponse
    var rebuildIndexResult: Bool = true
    var rebuildPrimaryIndexResult: Bool = true
    var confirmAllPendingResult: UInt32 = 0
    var setVolumeRescanResult: Bool = true
    var updateConfigResult: Bool = true
    var rescanVolumeResult: Result<Bool, Error> = .success(true)
    var confirmVolumeScanResult: Result<Bool, Error> = .success(true)
    var cancelVolumeScanResult: Result<Bool, Error> = .success(true)
    var clearVolumeCacheResult: Result<Bool, Error> = .success(true)
    var openFileResult: Result<Bool, Error> = .success(true)
    var revealInFinderResult: Result<Bool, Error> = .success(true)
    var requestFolderAccessResult: FfiFolderAccessStatus = .granted

    init(
        config: FfiAppConfig = LokiiConfig.defaultConfig.ffi,
        volumeStatuses: [FfiVolumeStatus] = [],
        stats: FfiIndexStats = FfiIndexStats(
            totalCount: 0,
            primaryCount: 0,
            isReady: true
        ),
        scanning: Bool = false,
        startupIsColdStart: Bool = false,
        startupMode: FfiStartupMode = .hotStart(cachedCount: 0),
        fdaGranted: Bool = true,
        diskAccessState: FfiDiskAccessState = FfiDiskAccessState(hasFda: true, folders: []),
        scopeActionProvider: @escaping @Sendable (FfiAppConfig) -> FfiPrimaryScopeAction = { _ in .pruneOnly },
        diagnosisProvider: @escaping @Sendable (String, FfiAppConfig) -> FfiPathDiagnosis = { path, _ in
            FfiPathDiagnosis(
                normalizedPath: path,
                status: .indexed,
                matchedRoot: "~",
                matchedRule: nil,
                isPresetRule: false,
                piercedExcludePath: nil,
                symlinkTarget: nil,
                suggestedIndexPath: nil,
                alsoRequiresFda: false,
                existsOnDisk: true
            )
        },
        searchHandler: @escaping @Sendable (FfiSearchRequest) -> FfiSearchResponse = { req in
            FfiSearchResponse(
                results: [],
                error: nil,
                isCaseSensitive: false,
                effectiveMode: req.mode,
                hint: nil,
                hasMore: false
            )
        },
        largeFilesHandler: @escaping @Sendable (FfiLargeFilesRequest) -> FfiLargeFilesResponse = { _ in
            let zero = FfiLargeFilesCategoryStat(count: 0, bytes: 0)
            let breakdown = FfiLargeFilesCategoryBreakdown(
                all: zero,
                video: zero,
                audio: zero,
                image: zero,
                document: zero,
                archive: zero,
                code: zero,
                other: zero
            )
            return FfiLargeFilesResponse(
                items: [],
                stats: FfiLargeFilesStats(
                    matchedFiles: 0,
                    matchedBytes: 0,
                    truncatedCount: 0,
                    skippedOfflineVolumes: 0,
                    durationMs: 0,
                    categories: breakdown
                ),
                error: nil
            )
        }
    ) {
        self._config = config
        self._volumeStatuses = volumeStatuses
        self._stats = stats
        self._scanning = scanning
        self._startupIsColdStart = startupIsColdStart
        self._startupMode = startupMode
        self._fdaGranted = fdaGranted
        self._diskAccessState = diskAccessState
        self.scopeActionProvider = scopeActionProvider
        self.diagnosisProvider = diagnosisProvider
        self.searchHandler = searchHandler
        self.largeFilesHandler = largeFilesHandler
    }

    private var _getConfigCallCount = 0
    var getConfigCallCount: Int {
        lock.withLock { _getConfigCallCount }
    }

    var config: FfiAppConfig {
        get { lock.withLock { _config } }
        set { lock.withLock { _config = newValue } }
    }

    var volumeStatuses: [FfiVolumeStatus] {
        get { lock.withLock { _volumeStatuses } }
        set { lock.withLock { _volumeStatuses = newValue } }
    }

    var stats: FfiIndexStats {
        get { lock.withLock { _stats } }
        set { lock.withLock { _stats = newValue } }
    }

    var scanning: Bool {
        get { lock.withLock { _scanning } }
        set { lock.withLock { _scanning = newValue } }
    }

    var startupIsColdStart: Bool {
        get { lock.withLock { _startupIsColdStart } }
        set { lock.withLock { _startupIsColdStart = newValue } }
    }

    var startupMode: FfiStartupMode {
        get { lock.withLock { _startupMode } }
        set { lock.withLock { _startupMode = newValue } }
    }

    var fdaGranted: Bool {
        get { lock.withLock { _fdaGranted } }
        set { lock.withLock { _fdaGranted = newValue } }
    }

    var diskAccessState: FfiDiskAccessState {
        get { lock.withLock { _diskAccessState } }
        set { lock.withLock { _diskAccessState = newValue } }
    }

    var callOrder: [String] { lock.withLock { _callOrder } }
    var updateConfigCalls: [FfiAppConfig] { lock.withLock { _updateConfigCalls } }
    var rebuildIndexCallCount: Int { lock.withLock { _rebuildIndexCallCount } }
    var rebuildPrimaryIndexCallCount: Int { lock.withLock { _rebuildPrimaryIndexCallCount } }
    var watcherHandler: EventHandler? { lock.withLock { _watcherHandler } }
    var configWatcherHandler: EventHandler? { lock.withLock { _configWatcherHandler } }
    var mountedEvents: [String] { lock.withLock { _mountedEvents } }
    var willUnmountEvents: [String] { lock.withLock { _willUnmountEvents } }
    var didUnmountEvents: [String] { lock.withLock { _didUnmountEvents } }
    var wakeCount: Int { lock.withLock { _wakeCount } }
    var persistCount: Int { lock.withLock { _persistCount } }

    private func record(_ step: String) {
        lock.withLock { _callOrder.append(step) }
    }

    // MARK: - CoreClient

    func startQueryServer() {
        record("startQueryServer")
    }

    func peekStartupIsColdStart() -> Bool {
        record("peekStartupIsColdStart")
        return lock.withLock { _startupIsColdStart }
    }

    func initialize(eventHandler: EventHandler) -> FfiStartupMode {
        record("initialize")
        return lock.withLock { _startupMode }
    }

    func startWatcher(eventHandler: EventHandler) {
        record("startWatcher")
        lock.withLock { _watcherHandler = eventHandler }
    }

    func startConfigWatcher(eventHandler: EventHandler) {
        record("startConfigWatcher")
        lock.withLock { _configWatcherHandler = eventHandler }
    }

    func notifyVolumeMounted(mountPath: String) {
        lock.withLock { _mountedEvents.append(mountPath) }
    }

    func notifyVolumeWillUnmount(mountPath: String) {
        lock.withLock { _willUnmountEvents.append(mountPath) }
    }

    func notifyVolumeDidUnmount(mountPath: String) {
        lock.withLock { _didUnmountEvents.append(mountPath) }
    }

    func notifySystemDidWake() {
        lock.withLock { _wakeCount += 1 }
    }

    func getVolumeStatuses() -> [FfiVolumeStatus] {
        record("getVolumeStatuses")
        return lock.withLock { _volumeStatuses }
    }

    func rescanVolume(pathOrId: String) throws -> Bool {
        try rescanVolumeResult.get()
    }

    func confirmVolumeScan(pathOrId: String) throws -> Bool {
        try confirmVolumeScanResult.get()
    }

    func confirmAllPendingVolumeScans() -> UInt32 {
        confirmAllPendingResult
    }

    func cancelVolumeScan(pathOrId: String) throws -> Bool {
        try cancelVolumeScanResult.get()
    }

    func setVolumeRescan(configuredPath: String, setting: FfiVolumeRescanSetting) -> Bool {
        setVolumeRescanResult
    }

    func clearVolumeCache(pathOrId: String) throws -> Bool {
        try clearVolumeCacheResult.get()
    }

    func searchWithRequest(request: FfiSearchRequest) -> FfiSearchResponse {
        searchHandler(request)
    }

    func getStats() -> FfiIndexStats {
        lock.withLock { _stats }
    }

    func isScanning() -> Bool {
        lock.withLock { _scanning }
    }

    func rebuildIndex(eventHandler: EventHandler) -> Bool {
        lock.withLock { _rebuildIndexCallCount += 1 }
        return rebuildIndexResult
    }

    func rebuildPrimaryIndex(eventHandler: EventHandler) -> Bool {
        lock.withLock { _rebuildPrimaryIndexCallCount += 1 }
        return rebuildPrimaryIndexResult
    }

    func previewScopeAction(draft: FfiAppConfig) -> FfiPrimaryScopeAction {
        scopeActionProvider(draft)
    }

    func diagnosePathWith(path: String, draft: FfiAppConfig) -> FfiPathDiagnosis {
        diagnosisProvider(path, draft)
    }

    func queryLargeFiles(request: FfiLargeFilesRequest) -> FfiLargeFilesResponse {
        largeFilesHandler(request)
    }

    func persistIndex() {
        lock.withLock { _persistCount += 1 }
    }

    func checkFda() -> Bool {
        lock.withLock { _fdaGranted }
    }

    func checkDiskAccess() -> FfiDiskAccessState {
        lock.withLock { _diskAccessState }
    }

    func requestFolderAccess(kind: FfiProtectedFolderKind) -> FfiFolderAccessStatus {
        requestFolderAccessResult
    }

    func refreshPermissions() {
        record("refreshPermissions")
    }

    func openFile(path: String) throws -> Bool {
        try openFileResult.get()
    }

    func revealInFinder(path: String) throws -> Bool {
        try revealInFinderResult.get()
    }

    func getConfig() -> FfiAppConfig {
        lock.withLock {
            _getConfigCallCount += 1
            return _config
        }
    }

    func updateConfig(config: FfiAppConfig) -> Bool {
        lock.withLock {
            _updateConfigCalls.append(config)
            if updateConfigResult {
                _config = config
            }
            return updateConfigResult
        }
    }
}

extension SearchEngine {
    static func makeInMemoryForTesting(
        core: InMemoryCoreAdapter = InMemoryCoreAdapter(),
        defaults: UserDefaults? = nil
    ) -> SearchEngine {
        let suite = defaults ?? UserDefaults(suiteName: "LokiiTests.SearchEngine.\(UUID().uuidString)")!
        return SearchEngine(
            core: core,
            defaults: suite,
            deliverOnMain: { $0() }
        )
    }
}
