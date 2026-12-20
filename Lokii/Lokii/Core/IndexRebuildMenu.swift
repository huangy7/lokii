import Foundation

/// 手动索引重建的目标粒度：全部、仅本地主索引、或单个已挂载的外置/网络卷。
enum IndexRebuildTarget: Equatable, Hashable {
    case all
    case primaryOnly
    case volume(volumeId: String)
}

/// 统一执行入口的即时反馈结果：区分成功派发、被当前扫描占用拦截，以及目标卷已离线不可用。
enum IndexRebuildExecutionResult: Equatable {
    case started
    case rejectedBusy
    case unavailable
}

/// 单个重建菜单项的纯值描述，供 AppKit NSMenu 与 SwiftUI Menu 共用。
struct IndexRebuildMenuItem: Equatable, Identifiable {
    let id: String
    let target: IndexRebuildTarget
    let title: String
    let symbolName: String
    let isEnabled: Bool
}

/// 统一重建索引菜单的状态快照：所有入口（托盘、App 主菜单、主窗按钮、设置页）共享同一份条目、文案与启用规则。
struct IndexRebuildMenuModel: Equatable {
    let hasMountedVolumes: Bool
    let isParentEnabled: Bool
    let isAnyScanning: Bool
    let parentTitle: String
    let rebuildAll: IndexRebuildMenuItem
    let primary: IndexRebuildMenuItem
    let volumes: [IndexRebuildMenuItem]

    /// 过滤出可出现在菜单中的已挂载卷（含待扫描与扫描中）；离线与缺失卷无法触发扫描，不列入菜单。
    static func mountedVolumes(in statuses: [FfiVolumeStatus]) -> [FfiVolumeStatus] {
        statuses.filter {
            $0.state == .online || $0.state == .needsConfirmation || $0.state == .syncing
        }
    }

    static func make(
        indexPhase: IndexPhase,
        primaryScannedCount: UInt64,
        isPrimaryBackgroundScanning: Bool,
        volumeStatuses: [FfiVolumeStatus],
        baseTitleKey: String = "menu.rebuildIndex",
        isBlockedByUnsavedChanges: Bool = false,
        localize: (String) -> String = { L($0) }
    ) -> IndexRebuildMenuModel {
        let mounted = mountedVolumes(in: volumeStatuses)
        let hasMountedVolumes = !mounted.isEmpty
        let anyVolumeSyncing = mounted.contains { $0.state == .syncing }
        let isPhaseBlocked = (indexPhase == .initializing || indexPhase == .failed)
        let isPrimaryRebuilding = (indexPhase == .rebuilding)
        let isPrimaryBusy = isPhaseBlocked || isPrimaryRebuilding || isPrimaryBackgroundScanning
        let isAnyScanning = isPrimaryRebuilding || isPrimaryBackgroundScanning || anyVolumeSyncing

        let isParentEnabled: Bool
        if isPhaseBlocked || isBlockedByUnsavedChanges {
            isParentEnabled = false
        } else if hasMountedVolumes {
            // 有外置卷时即使本地正在重建也允许展开子菜单查看进度或触发其他空闲卷
            isParentEnabled = true
        } else {
            isParentEnabled = !isPrimaryBusy
        }

        let parentTitle: String
        if hasMountedVolumes {
            parentTitle = isAnyScanning ? localize("rebuild.menu.parentScanning") : localize(baseTitleKey)
        } else if isPrimaryRebuilding {
            parentTitle = primaryScannedCount > 0
                ? String(format: localize("rebuild.menu.leafScanning"), formatFileCount(primaryScannedCount))
                : localize("rebuild.menu.leafScanningNoCount")
        } else {
            parentTitle = localize(baseTitleKey)
        }

        let rebuildAll = IndexRebuildMenuItem(
            id: "all",
            target: .all,
            title: localize("rebuild.menu.all"),
            symbolName: "arrow.clockwise",
            isEnabled: !isPhaseBlocked && !isBlockedByUnsavedChanges && !isPrimaryBusy && !anyVolumeSyncing
        )

        let primaryTitle: String
        if isPrimaryRebuilding {
            primaryTitle = primaryScannedCount > 0
                ? String(format: localize("rebuild.menu.localScanning"), formatFileCount(primaryScannedCount))
                : localize("rebuild.menu.localScanningNoCount")
        } else {
            primaryTitle = localize("rebuild.menu.local")
        }
        let primary = IndexRebuildMenuItem(
            id: "primary",
            target: .primaryOnly,
            title: primaryTitle,
            symbolName: "internaldrive",
            isEnabled: !isPhaseBlocked && !isBlockedByUnsavedChanges && !isPrimaryBusy
        )

        let rawNames = mounted.map { VolumeBannerResolver.displayName(for: $0) }
        var nameCounts: [String: Int] = [:]
        for name in rawNames {
            nameCounts[name.lowercased(), default: 0] += 1
        }

        let volumeItems: [IndexRebuildMenuItem] = zip(mounted, rawNames).map { status, rawName in
            let label = (nameCounts[rawName.lowercased(), default: 0] > 1)
                ? "\(rawName) (\(status.configuredPath))"
                : rawName
            let symbolName = status.kind == "network"
                ? "externaldrive.connected.to.line.below"
                : "externaldrive"

            let title: String
            let isEnabled: Bool
            switch status.state {
            case .syncing:
                isEnabled = false
                title = status.scannedCount > 0
                    ? String(format: localize("rebuild.menu.volumeScanning"), label, formatFileCount(status.scannedCount))
                    : String(format: localize("rebuild.menu.volumeScanningNoCount"), label)
            case .needsConfirmation:
                isEnabled = !isPhaseBlocked && !isBlockedByUnsavedChanges
                title = String(format: localize("rebuild.menu.volumeNeedsScan"), label)
            case .online:
                isEnabled = !isPhaseBlocked && !isBlockedByUnsavedChanges
                title = label
            case .offline, .missing:
                isEnabled = false
                title = label
            }

            return IndexRebuildMenuItem(
                id: "volume:\(status.volumeId)",
                target: .volume(volumeId: status.volumeId),
                title: title,
                symbolName: symbolName,
                isEnabled: isEnabled
            )
        }

        return IndexRebuildMenuModel(
            hasMountedVolumes: hasMountedVolumes,
            isParentEnabled: isParentEnabled,
            isAnyScanning: isAnyScanning,
            parentTitle: parentTitle,
            rebuildAll: rebuildAll,
            primary: primary,
            volumes: volumeItems
        )
    }

    static func make(
        engine: SearchEngine,
        baseTitleKey: String = "menu.rebuildIndex",
        isBlockedByUnsavedChanges: Bool = false
    ) -> IndexRebuildMenuModel {
        let statuses = engine.getVolumeStatuses()
        let anyVolumeSyncing = statuses.contains { $0.state == .syncing }
        // 核心的 isScanning 包含卷同步；仅在无卷同步时才把空闲期占用视为后台主索引扫描，避免卷扫描误锁本地重建
        let isPrimaryBackgroundScanning = (engine.indexStatus.phase == .idle)
            && !anyVolumeSyncing
            && engine.isScanning
        return make(
            indexPhase: engine.indexStatus.phase,
            primaryScannedCount: engine.indexStatus.rebuildScannedCount,
            isPrimaryBackgroundScanning: isPrimaryBackgroundScanning,
            volumeStatuses: statuses,
            baseTitleKey: baseTitleKey,
            isBlockedByUnsavedChanges: isBlockedByUnsavedChanges
        )
    }

    /// 托盘图标悬停提示文案：本地重建优先展示主索引计数，否则展示卷扫描摘要，空闲时回落为应用名。
    static func trayToolTip(
        indexPhase: IndexPhase,
        primaryScannedCount: UInt64,
        volumeStatuses: [FfiVolumeStatus],
        localize: (String) -> String = { L($0) }
    ) -> String {
        if indexPhase == .rebuilding {
            let statusText = primaryScannedCount > 0
                ? String(format: localize("search.indexingCount"), formatFileCount(primaryScannedCount))
                : localize("search.indexing")
            return String(format: localize("tray.tooltip.scanning"), statusText)
        }
        let syncing = VolumeScanProgress.syncingVolumes(in: volumeStatuses)
        if let summary = VolumeScanProgress.summary(for: syncing, localize: localize) {
            return String(format: localize("tray.tooltip.scanning"), summary)
        }
        return "Lokii"
    }
}

/// 统一执行入口：承接托盘菜单、App 主菜单、主窗底栏按钮与设置页四处触发动作，消除重复的并发检查与分派代码。
enum IndexRebuildCoordinator {
    @discardableResult
    static func execute(
        _ target: IndexRebuildTarget,
        indexPhase: IndexPhase,
        volumeStatuses: [FfiVolumeStatus],
        isEngineScanning: () -> Bool,
        beginRebuild: () -> Bool,
        rebuildAll: () -> Void,
        rebuildPrimary: () -> Void,
        rescanVolume: (String, ((FileActionOutcome) -> Void)?) -> Void,
        onVolumeOutcome: ((FileActionOutcome) -> Void)? = nil
    ) -> IndexRebuildExecutionResult {
        let anyVolumeSyncing = volumeStatuses.contains { $0.state == .syncing }

        switch target {
        case .all:
            guard indexPhase == .idle, !anyVolumeSyncing, !isEngineScanning() else {
                return .rejectedBusy
            }
            guard beginRebuild() else {
                return .rejectedBusy
            }
            rebuildAll()
            return .started

        case .primaryOnly:
            guard indexPhase == .idle, !(!anyVolumeSyncing && isEngineScanning()) else {
                return .rejectedBusy
            }
            guard beginRebuild() else {
                return .rejectedBusy
            }
            rebuildPrimary()
            return .started

        case let .volume(volumeId):
            guard indexPhase != .initializing, indexPhase != .failed else {
                return .rejectedBusy
            }
            guard let status = volumeStatuses.first(where: { $0.volumeId == volumeId }),
                  status.state != .offline,
                  status.state != .missing else {
                return .unavailable
            }
            guard status.state != .syncing else {
                return .rejectedBusy
            }
            rescanVolume(volumeId, onVolumeOutcome)
            return .started
        }
    }

    @discardableResult
    static func execute(
        _ target: IndexRebuildTarget,
        on engine: SearchEngine,
        onVolumeOutcome: ((FileActionOutcome) -> Void)? = nil
    ) -> IndexRebuildExecutionResult {
        execute(
            target,
            indexPhase: engine.indexStatus.phase,
            volumeStatuses: engine.getVolumeStatuses(),
            isEngineScanning: { engine.isScanning },
            beginRebuild: { engine.indexStatus.beginRebuild() },
            rebuildAll: { engine.rebuildIndex() },
            rebuildPrimary: { engine.rebuildPrimaryIndex() },
            rescanVolume: { volumeId, completion in
                engine.rescanVolume(pathOrId: volumeId, completion: completion)
            },
            onVolumeOutcome: onVolumeOutcome
        )
    }
}
