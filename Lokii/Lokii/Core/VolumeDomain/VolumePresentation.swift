import Foundation

/// 外置卷类型分类，统一封装规范 SF Symbol 与本地化标签。
enum VolumeKind: String, Equatable, Hashable, Sendable {
    case localExternal = "local_external"
    case network = "network"

    init(rawKind: String) {
        self = (rawKind == Self.network.rawValue) ? .network : .localExternal
    }

    var symbolName: String {
        switch self {
        case .network:
            return "externaldrive.connected.to.line.below"
        case .localExternal:
            return "externaldrive"
        }
    }

    var localizedTitleKey: String {
        switch self {
        case .network:
            return "prefs.volume.kind.network"
        case .localExternal:
            return "prefs.volume.kind.localExternal"
        }
    }

    var localizedTitle: String {
        L(localizedTitleKey)
    }

    static func symbolName(forRawKind kind: String) -> String {
        VolumeKind(rawKind: kind).symbolName
    }

    static func localizedTitle(forRawKind kind: String) -> String {
        VolumeKind(rawKind: kind).localizedTitle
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

    /// 强类型卷分类。
    var volumeKind: VolumeKind {
        VolumeKind(rawKind: kind)
    }

    /// 对应卷类型的规范 SF Symbol 名称。
    var symbolName: String {
        volumeKind.symbolName
    }

    /// 在线、无法实时更新、且仍跟随全局默认（默认未开启定时重扫）的卷：用户可能并不知道改动不会自动进入索引，
    /// 需要提示一次让其做出选择。任一选择都会写入该卷的独立设置（explicit），提示随之永久消失。
    var awaitsUpdateModeChoice: Bool {
        guard state == .online, case let .manual(_, explicit) = updateMode else { return false }
        return !explicit
    }

    /// 卷是否处于离线或缺失状态（共享判据，避免双端窗口与大文件工具重复拼接枚举条件）。
    var isOfflineOrMissing: Bool {
        state == .offline || state == .missing
    }

    /// 该卷槽位是否存在可供用户点击浏览的历史缓存（排除既无挂载又无缓存的缺失/待确认占位）。
    var hasBrowsableCache: Bool {
        !(state == .missing && entryCount == 0)
            && !(state == .needsConfirmation && entryCount == 0)
    }

    /// 是否应在侧边栏「位置」列表及首页外置卷胶囊中展示（跳过无缓存的缺失占位卷）。
    var isVisibleInScopeList: Bool {
        !(state == .missing && entryCount == 0)
    }

    /// 归一化有效根路径：优先使用当前激活挂载点，否则回落配置根路径。
    var effectiveRootPath: String {
        if let active = activePath, !active.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return VolumePath.normalizeTrimmed(active)
        }
        return VolumePath.normalizeTrimmed(configuredPath)
    }

    /// 解析后的面向用户展示名称：优先 `displayName`，空时退回有效根路径末段或 `volumeId`。
    var resolvedDisplayName: String {
        let trimmed = displayName.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty {
            return trimmed
        }
        let pathName = VolumePath.displayName(forPath: effectiveRootPath)
        return pathName.isEmpty ? volumeId : pathName
    }

    /// 展示在范围胶囊与准备态卡片上的条目标数（同步中取已扫描计数，其余取已建库计数）。
    var displayEntryCount: UInt64 {
        state == .syncing ? scannedCount : entryCount
    }

    /// 侧边栏与范围列表的规范排序权重：在线/同步/有缓存待确认优先，离线其次，无缓存待确认置后。
    var scopeSortRank: Int {
        switch state {
        case .online, .syncing:
            return 0
        case .needsConfirmation:
            return hasBrowsableCache ? 0 : 2
        case .offline, .missing:
            return 1
        }
    }

    /// 规范卷排序比较器：权重 -> 展示名 -> `volumeId`。
    static func compareCanonical(_ lhs: FfiVolumeStatus, _ rhs: FfiVolumeStatus) -> Bool {
        if lhs.scopeSortRank != rhs.scopeSortRank {
            return lhs.scopeSortRank < rhs.scopeSortRank
        }
        let titleOrder = lhs.resolvedDisplayName.localizedStandardCompare(rhs.resolvedDisplayName)
        if titleOrder != .orderedSame {
            return titleOrder == .orderedAscending
        }
        return lhs.volumeId.localizedStandardCompare(rhs.volumeId) == .orderedAscending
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
        status.resolvedDisplayName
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
