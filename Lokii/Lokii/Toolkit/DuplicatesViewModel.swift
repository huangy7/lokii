import Combine
import Foundation

/// 重复扫描引擎抽象，用于隔离底层 UniFFI 实现并支持单元测试注入。
protocol DuplicateScanEngineClient: AnyObject, Sendable {
    func getVolumeStatuses() -> [FfiVolumeStatus]
    func startDuplicateScan(request: FfiDuplicateScanRequest, callback: DuplicateScanCallback) -> UInt64
    func cancelDuplicateScan(taskId: UInt64)
    func isItemOffline(_ path: String) -> Bool
}

extension SearchEngine: DuplicateScanEngineClient {
    func isItemOffline(_ path: String) -> Bool {
        isPathOffline(path)
    }
}

/// 一键保留策略：决定每组重复文件中默认保留哪一份。
enum DuplicateRetentionPolicy: String, CaseIterable, Identifiable {
    case keepNewestModified
    case keepOldestCreated
    case keepShortestPath

    var id: String { rawValue }
}

/// 最小文件体积阈值预设，默认 10 MB 以聚焦可观的空间回收。
enum DuplicateMinSizePreset: UInt64, CaseIterable, Identifiable {
    case all = 0
    case oneMB = 1_048_576
    case tenMB = 10_485_760
    case hundredMB = 104_857_600

    var id: UInt64 { rawValue }
}

/// 文件类别过滤预设；`ffiCategory` 对应底层扫描请求参数。
enum DuplicateCategoryFilter: String, CaseIterable, Identifiable {
    case all
    case image
    case media
    case document
    case archive
    case code

    var id: String { rawValue }

    var ffiCategory: String? {
        switch self {
        case .all:
            return nil
        case .image:
            return "image"
        case .media:
            return "media"
        case .document:
            return "doc"
        case .archive:
            return "archive"
        case .code:
            return "code"
        }
    }
}

/// 供界面展示与范围勾选的卷选项快照。
struct DuplicateVolumeOption: Identifiable, Equatable {
    let volumeId: String
    let displayName: String
    let kind: String
    let isOffline: Bool
    let activeOrConfiguredPath: String?

    var id: String { volumeId }
    var isNetwork: Bool { kind == "network" }
    var isLocalExternal: Bool { !isNetwork }

    init(
        volumeId: String,
        displayName: String,
        kind: String,
        isOffline: Bool,
        activeOrConfiguredPath: String?
    ) {
        self.volumeId = volumeId
        self.displayName = displayName
        self.kind = kind
        self.isOffline = isOffline
        self.activeOrConfiguredPath = activeOrConfiguredPath
    }

    init(status: FfiVolumeStatus) {
        let resolvedName: String
        if !status.displayName.isEmpty {
            resolvedName = status.displayName
        } else {
            let lastComponent = (status.configuredPath as NSString).lastPathComponent
            resolvedName = lastComponent.isEmpty ? status.volumeId : lastComponent
        }

        let resolvedPath: String?
        if let activePath = status.activePath, !activePath.isEmpty {
            resolvedPath = activePath
        } else if !status.configuredPath.isEmpty {
            resolvedPath = status.configuredPath
        } else {
            resolvedPath = nil
        }

        self.volumeId = status.volumeId
        self.displayName = resolvedName
        self.kind = status.kind
        self.isOffline = (status.state == .offline || status.state == .missing)
        self.activeOrConfiguredPath = resolvedPath
    }
}

/// 将后台 Rust 工作线程触发的 `DuplicateScanCallback` 异步转发至 `@MainActor`。
/// 由于底层回调遵循 `Sendable` 且在非主线程调用，通过 `@unchecked Sendable` 持有弱引用，
/// 并确保所有状态读写均在 `Task { @MainActor }` 内完成。
final class DuplicateScanCallbackBridge: DuplicateScanCallback, @unchecked Sendable {
    private weak var viewModel: DuplicatesViewModel?

    init(viewModel: DuplicatesViewModel) {
        self.viewModel = viewModel
    }

    func onProgress(progress: FfiDuplicateScanProgress) {
        Task { @MainActor [weak viewModel] in
            viewModel?.handleProgress(progress)
        }
    }

    func onCompleted(report: FfiDuplicateScanReport) {
        Task { @MainActor [weak viewModel] in
            viewModel?.handleCompleted(report)
        }
    }

    func onCancelled(taskId: UInt64) {
        Task { @MainActor [weak viewModel] in
            viewModel?.handleCancelled(taskId: taskId)
        }
    }

    func onError(taskId: UInt64, message: String) {
        Task { @MainActor [weak viewModel] in
            viewModel?.handleError(taskId: taskId, message: message)
        }
    }
}

/// 跨隔离域安全保存当前活跃扫描任务 ID，供 `nonisolated deinit` 无警告读取并取消后台任务。
private final class LockedTaskSlot: @unchecked Sendable {
    private let lock = NSLock()
    private var taskId: UInt64?

    func set(_ id: UInt64?) {
        lock.lock()
        taskId = id
        lock.unlock()
    }

    func take() -> UInt64? {
        lock.lock()
        defer { lock.unlock() }
        let current = taskId
        taskId = nil
        return current
    }
}

/// 重复文件清理视图模型：管理扫描范围、异步任务生命周期、保留策略以及安全删除硬守卫。
@MainActor
final class DuplicatesViewModel: ObservableObject {
    @Published var includePrimary: Bool = true
    @Published var selectedVolumeIds: Set<String> = []
    @Published private(set) var volumeOptions: [DuplicateVolumeOption] = []
    @Published var scopePath: String? = nil
    @Published var minSizePreset: DuplicateMinSizePreset = .tenMB
    @Published var categoryFilter: DuplicateCategoryFilter = .all

    @Published private(set) var isScanning: Bool = false
    @Published private(set) var progress: FfiDuplicateScanProgress? = nil
    @Published private(set) var groups: [FfiDuplicateGroup] = []
    @Published private(set) var stats: FfiDuplicateScanStats? = nil
    @Published private(set) var errorMessage: String? = nil
    @Published private(set) var selectedPaths: Set<String> = []
    @Published var expandedGroupHashes: Set<String> = []

    private(set) var currentTaskId: UInt64? {
        didSet {
            activeTaskSlot.set(currentTaskId)
        }
    }
    private let activeTaskSlot = LockedTaskSlot()
    private let engine: DuplicateScanEngineClient
    private let maxGroups: UInt32
    private var hasInitializedVolumes: Bool = false
    private var knownOnlineVolumeIds: Set<String> = []

    init(engine: DuplicateScanEngineClient, maxGroups: UInt32 = 1000) {
        self.engine = engine
        self.maxGroups = maxGroups
        refreshVolumeScopes()
    }

    deinit {
        if let activeTaskId = activeTaskSlot.take() {
            engine.cancelDuplicateScan(taskId: activeTaskId)
        }
    }

    /// 刷新可用卷列表与在线勾选集合：
    /// - 离线或已消失的卷始终从 `selectedVolumeIds` 移除，但仍保留在 `volumeOptions` 中展示禁用态；
    /// - 对已知在线卷保留用户的显式勾选/取消状态；
    /// - 对首次加载或新上线卷，默认预选本地外置卷（`local_external`），排除网络卷（`network`）以避免意外触发高延迟远程哈希。
    func refreshVolumeScopes() {
        let options = engine.getVolumeStatuses().map(DuplicateVolumeOption.init(status:))
        let onlineIds = Set(options.filter { !$0.isOffline }.map(\.volumeId))

        var updatedSelection = selectedVolumeIds.intersection(onlineIds)

        for option in options where !option.isOffline {
            let isNewlyOnline = !hasInitializedVolumes || !knownOnlineVolumeIds.contains(option.volumeId)
            if isNewlyOnline && option.isLocalExternal {
                updatedSelection.insert(option.volumeId)
            }
        }

        volumeOptions = options
        selectedVolumeIds = updatedSelection
        knownOnlineVolumeIds = onlineIds
        hasInitializedVolumes = true
    }

    /// 发起重复扫描；若存在进行中的任务会先请求取消，并清空上一轮过时结果。
    func startScan(scopePathOverride: String? = nil) {
        if let scopePathOverride {
            scopePath = Self.normalizedScopePath(scopePathOverride)
        } else {
            scopePath = Self.normalizedScopePath(scopePath)
        }

        if let previousTaskId = currentTaskId {
            engine.cancelDuplicateScan(taskId: previousTaskId)
            currentTaskId = nil
        }

        errorMessage = nil
        progress = nil
        groups = []
        stats = nil
        selectedPaths = []
        expandedGroupHashes = []
        isScanning = true

        let onlineIds = Set(volumeOptions.filter { !$0.isOffline }.map(\.volumeId))
        let activeVolumeIds = selectedVolumeIds.intersection(onlineIds).sorted()

        let request = FfiDuplicateScanRequest(
            includePrimary: includePrimary,
            volumeIds: activeVolumeIds,
            scopePath: scopePath,
            minSizeBytes: minSizePreset.rawValue,
            category: categoryFilter.ffiCategory,
            maxGroups: maxGroups
        )

        let bridge = DuplicateScanCallbackBridge(viewModel: self)
        let returnedTaskId = engine.startDuplicateScan(request: request, callback: bridge)
        // `startScan` 运行在 `@MainActor` 且中间无任何挂起点，而回调桥接仅通过 `Task { @MainActor }` 异步入队，
        // 因此此处同步写入 `currentTaskId` 必定早于任何回调体执行，可避免极快完成回调被误判为过期任务。
        currentTaskId = returnedTaskId
    }

    /// 从目录动作直达重复查找面板：刷新卷状态后以规范化目录路径立即启动扫描。
    func openWithScopeDirectory(_ scopePath: String) {
        refreshVolumeScopes()
        startScan(scopePathOverride: scopePath)
    }

    /// 判断重复条目是否位于已离线或缺失的卷上，供打开/定位等操作前置守卫使用（零磁盘阻塞）。
    func isItemOffline(_ item: FfiDuplicateItem) -> Bool {
        if let volumeId = item.volumeId,
           let option = volumeOptions.first(where: { $0.volumeId == volumeId }),
           option.isOffline {
            return true
        }
        return engine.isItemOffline(item.path)
    }

    /// 取消当前正在进行的扫描任务并重置扫描状态。
    func cancelScan() {
        if let activeTaskId = currentTaskId {
            engine.cancelDuplicateScan(taskId: activeTaskId)
        }
        currentTaskId = nil
        isScanning = false
        progress = nil
    }

    // MARK: - 回调处理（仅在 @MainActor 执行）

    fileprivate func handleProgress(_ progress: FfiDuplicateScanProgress) {
        guard progress.taskId == currentTaskId else { return }
        self.progress = progress
    }

    fileprivate func handleCompleted(_ report: FfiDuplicateScanReport) {
        guard report.taskId == currentTaskId else { return }
        currentTaskId = nil
        isScanning = false
        progress = nil
        errorMessage = nil
        groups = report.groups
        stats = report.stats
    }

    fileprivate func handleCancelled(taskId: UInt64) {
        guard taskId == currentTaskId else { return }
        currentTaskId = nil
        isScanning = false
        progress = nil
    }

    fileprivate func handleError(taskId: UInt64, message: String) {
        guard taskId == currentTaskId else { return }
        currentTaskId = nil
        isScanning = false
        progress = nil
        errorMessage = message
    }

    // MARK: - 保留策略与硬守卫

    /// 根据保留策略确定重复组中应优先保留的条目索引，具备完整且确定的多级平局决胜规则。
    /// - Note: 当 `items.count <= 1`（含空数组）时固定返回 `0`；调用方在以返回值下标访问 `items` 前须确保数组非空。
    static func preferredKeepIndex(
        in items: [FfiDuplicateItem],
        policy: DuplicateRetentionPolicy
    ) -> Int {
        guard items.count > 1 else { return 0 }

        var bestIndex = 0
        for candidateIndex in 1..<items.count {
            if isPreferredKeep(
                items[candidateIndex],
                index: candidateIndex,
                over: items[bestIndex],
                bestIndex: bestIndex,
                policy: policy
            ) {
                bestIndex = candidateIndex
            }
        }
        return bestIndex
    }

    private static func isPreferredKeep(
        _ lhs: FfiDuplicateItem,
        index lhsIndex: Int,
        over rhs: FfiDuplicateItem,
        bestIndex rhsIndex: Int,
        policy: DuplicateRetentionPolicy
    ) -> Bool {
        switch policy {
        case .keepNewestModified:
            if lhs.modified != rhs.modified {
                return lhs.modified > rhs.modified
            }
            if lhs.createdAt != rhs.createdAt {
                return lhs.createdAt > rhs.createdAt
            }
            return isPathTieBreakPreferred(lhs, index: lhsIndex, over: rhs, bestIndex: rhsIndex)

        case .keepOldestCreated:
            // 部分文件系统或外部卷可能返回 `createdAt == 0`，将有效时间戳始终排在缺失值之前
            let lhsHasCreated = lhs.createdAt > 0
            let rhsHasCreated = rhs.createdAt > 0
            if lhsHasCreated != rhsHasCreated {
                return lhsHasCreated
            }
            if lhsHasCreated && lhs.createdAt != rhs.createdAt {
                return lhs.createdAt < rhs.createdAt
            }
            if lhs.modified != rhs.modified {
                return lhs.modified < rhs.modified
            }
            return isPathTieBreakPreferred(lhs, index: lhsIndex, over: rhs, bestIndex: rhsIndex)

        case .keepShortestPath:
            if lhs.path.count != rhs.path.count {
                return lhs.path.count < rhs.path.count
            }
            if lhs.modified != rhs.modified {
                return lhs.modified > rhs.modified
            }
            return isPathTieBreakPreferred(lhs, index: lhsIndex, over: rhs, bestIndex: rhsIndex)
        }
    }

    private static func isPathTieBreakPreferred(
        _ lhs: FfiDuplicateItem,
        index lhsIndex: Int,
        over rhs: FfiDuplicateItem,
        bestIndex rhsIndex: Int
    ) -> Bool {
        if lhs.path.count != rhs.path.count {
            return lhs.path.count < rhs.path.count
        }
        if lhs.path != rhs.path {
            return lhs.path < rhs.path
        }
        return lhsIndex < rhsIndex
    }

    /// 保留硬守卫：允许随时取消已勾选条目；勾选新条目时，必须保证同组至少保留 1 份未勾选副本。
    func canToggleSelection(path: String, inGroup group: FfiDuplicateGroup) -> Bool {
        if selectedPaths.contains(path) {
            return true
        }
        guard group.items.contains(where: { $0.path == path }) else {
            return false
        }
        let remainingUnselectedIfSelected = group.items.reduce(into: 0) { count, item in
            if item.path != path && !selectedPaths.contains(item.path) {
                count += 1
            }
        }
        return remainingUnselectedIfSelected >= 1
    }

    func toggleSelection(path: String, inGroup group: FfiDuplicateGroup) {
        if selectedPaths.contains(path) {
            selectedPaths.remove(path)
        } else if canToggleSelection(path: path, inGroup: group) {
            selectedPaths.insert(path)
        }
    }

    /// 按指定策略批量选中每组除保留项之外的其余副本，并强制确保每组至少保留 1 份文件。
    func applyRetentionPolicy(_ policy: DuplicateRetentionPolicy) {
        var nextSelected = Set<String>()
        for group in groups {
            guard group.items.count > 1 else { continue }
            let keepIndex = Self.preferredKeepIndex(in: group.items, policy: policy)
            let keepPath = group.items[keepIndex].path
            for (index, item) in group.items.enumerated() where index != keepIndex && item.path != keepPath {
                nextSelected.insert(item.path)
            }
        }
        selectedPaths = nextSelected
    }

    func clearSelection() {
        selectedPaths.removeAll()
    }

    private func forEachUniqueSelectedItem(_ body: (FfiDuplicateItem) -> Void) {
        guard !selectedPaths.isEmpty else { return }
        var seenPaths = Set<String>()
        seenPaths.reserveCapacity(selectedPaths.count)
        for group in groups {
            for item in group.items where selectedPaths.contains(item.path) && seenPaths.insert(item.path).inserted {
                body(item)
            }
        }
    }

    /// 当前结果组中已勾选待删的文件数量（按路径去重，避免跨组重叠路径重复计数）。
    var selectedCount: Int {
        var count = 0
        forEachUniqueSelectedItem { _ in
            count += 1
        }
        return count
    }

    /// 当前结果组中已勾选待删文件的预计可回收总字节数（按路径去重）。
    var selectedReclaimableBytes: UInt64 {
        var total: UInt64 = 0
        forEachUniqueSelectedItem { item in
            total &+= item.size
        }
        return total
    }

    /// 生成待移入废纸篓的安全目标列表；内置跨组二次硬守卫，确保任何组都不可能全选清空，并对重叠路径去重。
    func safeTrashTargets() -> [SafeTrashTarget] {
        var protectedPaths = Set<String>()
        for group in groups {
            guard !group.items.isEmpty else { continue }
            let keptItems = group.items.filter { !selectedPaths.contains($0.path) }
            if keptItems.isEmpty {
                let fallbackIndex = Self.preferredKeepIndex(in: group.items, policy: .keepNewestModified)
                protectedPaths.insert(group.items[fallbackIndex].path)
            } else {
                for item in keptItems {
                    protectedPaths.insert(item.path)
                }
            }
        }

        var targets: [SafeTrashTarget] = []
        var seenPaths = Set<String>()
        for group in groups {
            guard group.items.count > 1 else { continue }
            for item in group.items where selectedPaths.contains(item.path)
                && !protectedPaths.contains(item.path)
                && seenPaths.insert(item.path).inserted
            {
                targets.append(SafeTrashTarget(path: item.path, name: item.name, isDir: false))
            }
        }
        return targets
    }

    /// 在批量移入废纸篓完成后同步清理列表：移除已删除条目、剔除退化为单副本的组、重算组内可回收空间并同步统计摘要。
    func applyTrashedPaths(_ trashedPaths: Set<String>) {
        guard !trashedPaths.isEmpty else { return }

        selectedPaths.subtract(trashedPaths)

        var survivingGroups: [FfiDuplicateGroup] = []
        survivingGroups.reserveCapacity(groups.count)
        var removedGroupCount: UInt64 = 0
        var reclaimableReduction: UInt64 = 0

        for var group in groups {
            let oldReclaimable = group.reclaimableBytes
            let remaining = group.items.filter { !trashedPaths.contains($0.path) }
            let newReclaimable: UInt64
            if remaining.count <= 1 {
                expandedGroupHashes.remove(group.contentHash)
                for leftover in remaining {
                    selectedPaths.remove(leftover.path)
                }
                removedGroupCount &+= 1
                newReclaimable = 0
            } else {
                group.items = remaining
                let (product, mulOverflow) = group.fileSize.multipliedReportingOverflow(by: UInt64(remaining.count - 1))
                newReclaimable = mulOverflow ? .max : product
                group.reclaimableBytes = newReclaimable
                survivingGroups.append(group)
            }
            let delta = oldReclaimable > newReclaimable ? oldReclaimable - newReclaimable : 0
            let (sum, overflow) = reclaimableReduction.addingReportingOverflow(delta)
            reclaimableReduction = overflow ? .max : sum
        }

        groups = survivingGroups

        if var currentStats = stats {
            currentStats.verifiedGroups -= min(currentStats.verifiedGroups, removedGroupCount)
            currentStats.totalReclaimableBytes -= min(currentStats.totalReclaimableBytes, reclaimableReduction)
            stats = currentStats
        }
    }

    private static func normalizedScopePath(_ rawPath: String?) -> String? {
        guard let rawPath else { return nil }
        let trimmed = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}
