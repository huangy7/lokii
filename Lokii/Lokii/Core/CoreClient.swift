import Foundation

/// 检索引擎与底层 UniFFI 核心之间的最小接缝协议。
///
/// 生产环境由 `LokiiCore` 直接遵循，单元测试通过 `InMemoryCoreAdapter` 注入可控替身，
/// 消除对真实磁盘索引或源码字符串匹配测试的依赖。
protocol CoreClient: AnyObject, Sendable {
    func startQueryServer()
    func peekStartupIsColdStart() -> Bool
    func initialize(eventHandler: EventHandler) -> FfiStartupMode
    func startWatcher(eventHandler: EventHandler)
    func startConfigWatcher(eventHandler: EventHandler)

    func notifyVolumeMounted(mountPath: String)
    func notifyVolumeWillUnmount(mountPath: String)
    func notifyVolumeDidUnmount(mountPath: String)
    func notifySystemDidWake()

    func getVolumeStatuses() -> [FfiVolumeStatus]
    func rescanVolume(pathOrId: String) throws -> Bool
    func confirmVolumeScan(pathOrId: String) throws -> Bool
    func confirmAllPendingVolumeScans() -> UInt32
    func cancelVolumeScan(pathOrId: String) throws -> Bool
    func setVolumeRescan(configuredPath: String, setting: FfiVolumeRescanSetting) -> Bool
    func clearVolumeCache(pathOrId: String) throws -> Bool

    func searchWithRequest(request: FfiSearchRequest) -> FfiSearchResponse
    func getStats() -> FfiIndexStats
    func isScanning() -> Bool
    func rebuildIndex(eventHandler: EventHandler) -> Bool
    func rebuildPrimaryIndex(eventHandler: EventHandler) -> Bool

    func previewScopeAction(draft: FfiAppConfig) -> FfiPrimaryScopeAction
    func diagnosePathWith(path: String, draft: FfiAppConfig) -> FfiPathDiagnosis
    func queryLargeFiles(request: FfiLargeFilesRequest) -> FfiLargeFilesResponse
    func persistIndex()

    func checkFda() -> Bool
    func checkDiskAccess() -> FfiDiskAccessState
    func requestFolderAccess(kind: FfiProtectedFolderKind) -> FfiFolderAccessStatus
    func refreshPermissions()

    func openFile(path: String) throws -> Bool
    func revealInFinder(path: String) throws -> Bool

    func getConfig() -> FfiAppConfig
    func updateConfig(config: FfiAppConfig) -> Bool
}

extension LokiiCore: CoreClient {}

enum CoreClientFactory {
    static func makeLive() -> CoreClient {
        LokiiCore()
    }
}
