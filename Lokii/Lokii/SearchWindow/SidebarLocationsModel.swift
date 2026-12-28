import Foundation

// MARK: - SidebarSectionHeaderItem

/// 侧边栏分组标题行模型（位置 / 目录分布）
///
/// 使用引用类型满足 NSOutlineView 的对象标识稳定性；在代理中标记为不可选中且隐藏折叠箭头。
final class SidebarSectionHeaderItem: NSObject {
    enum Kind: Equatable {
        case locations
        case directories
    }

    let kind: Kind
    var title: String

    init(kind: Kind, title: String) {
        self.kind = kind
        self.title = title
    }

    override func isEqual(_ object: Any?) -> Bool {
        guard let other = object as? SidebarSectionHeaderItem else { return false }
        return kind == other.kind && title == other.title
    }

    override var hash: Int {
        var hasher = Hasher()
        hasher.combine(kind)
        return hasher.finalize()
    }
}

// MARK: - SidebarLocationItem

/// 侧边栏「位置」分组条目模型
///
/// 保持引用语义供 NSOutlineView 跟踪展开态与行索引，同时按值语义重写 isEqual/hash
/// 以支持快照结构体的等价断言与差异比较。
final class SidebarLocationItem: NSObject {
    enum Kind: Equatable {
        case all
        case localOnly
        case localRoot(path: String)
        case volume(FfiVolumeStatus)
    }

    var kind: Kind
    let id: String
    var title: String
    var iconName: String
    var count: UInt64?
    var badgeText: String?
    var isOffline: Bool
    var isSyncing: Bool
    var needsConfirmationWithoutCache: Bool
    let location: FfiSearchLocation
    var targetPath: String?
    var children: [SidebarLocationItem]

    init(
        kind: Kind,
        id: String,
        title: String,
        iconName: String,
        count: UInt64?,
        badgeText: String?,
        isOffline: Bool,
        isSyncing: Bool,
        needsConfirmationWithoutCache: Bool,
        location: FfiSearchLocation,
        targetPath: String?,
        children: [SidebarLocationItem] = []
    ) {
        self.kind = kind
        self.id = id
        self.title = title
        self.iconName = iconName
        self.count = count
        self.badgeText = badgeText
        self.isOffline = isOffline
        self.isSyncing = isSyncing
        self.needsConfirmationWithoutCache = needsConfirmationWithoutCache
        self.location = location
        self.targetPath = targetPath
        self.children = children
    }

    override func isEqual(_ object: Any?) -> Bool {
        guard let other = object as? SidebarLocationItem else { return false }
        return kind == other.kind
            && id == other.id
            && title == other.title
            && iconName == other.iconName
            && count == other.count
            && badgeText == other.badgeText
            && isOffline == other.isOffline
            && isSyncing == other.isSyncing
            && needsConfirmationWithoutCache == other.needsConfirmationWithoutCache
            && location == other.location
            && targetPath == other.targetPath
            && children == other.children
    }

    /// 比较节点拓扑结构（标识、作用域语义与子节点顺序），不含可变展示文案/计数/徽标。
    func hasSameStructure(as other: SidebarLocationItem) -> Bool {
        id == other.id
            && location == other.location
            && children.count == other.children.count
            && zip(children, other.children).allSatisfy { $0.hasSameStructure(as: $1) }
    }

    /// 在节点结构一致的前提下就地同步全部展示与状态字段，保留对象引用以规避整树 `reloadData()`。
    func updateDisplayFields(from other: SidebarLocationItem) {
        kind = other.kind
        title = other.title
        iconName = other.iconName
        count = other.count
        badgeText = other.badgeText
        isOffline = other.isOffline
        isSyncing = other.isSyncing
        needsConfirmationWithoutCache = other.needsConfirmationWithoutCache
        targetPath = other.targetPath
        for (existing, incoming) in zip(children, other.children) {
            existing.updateDisplayFields(from: incoming)
        }
    }

    override var hash: Int {
        var hasher = Hasher()
        hasher.combine(id)
        return hasher.finalize()
    }
}

// MARK: - SidebarLocationsSnapshot

/// 侧边栏「位置」分组的不可变构建快照
///
/// 通过纯函数从索引统计、已配置本地根目录与卷状态列表中提取并排序可展示节点，
/// 避免在视图控制器内混杂路径去重、卷子树剔除与状态徽标裁决逻辑。
struct SidebarLocationsSnapshot: Equatable {
    let items: [SidebarLocationItem]
    let localRoots: [String]

    /// 比较两组快照的根目录集合与树形拓扑是否完全一致（仅展示字段变化时可走就地更新）。
    func hasSameStructure(as other: SidebarLocationsSnapshot) -> Bool {
        localRoots == other.localRoots
            && items.count == other.items.count
            && zip(items, other.items).allSatisfy { $0.hasSameStructure(as: $1) }
    }

    static func build(
        stats: FfiIndexStats,
        localIndexPaths: [String],
        volumeStatuses: [FfiVolumeStatus]
    ) -> SidebarLocationsSnapshot {
        let localRoots = extractLocalRoots(from: localIndexPaths, excludingVolumes: volumeStatuses)

        let allItem = SidebarLocationItem(
            kind: .all,
            id: "all",
            title: L("search.sidebar.location.all"),
            iconName: "square.stack.3d.up",
            count: stats.totalCount,
            badgeText: nil,
            isOffline: false,
            isSyncing: false,
            needsConfirmationWithoutCache: false,
            location: .all,
            targetPath: nil
        )

        let localChildren: [SidebarLocationItem]
        if localRoots.count > 1 {
            localChildren = localRoots.map { root in
                SidebarLocationItem(
                    kind: .localRoot(path: root),
                    id: "local-root:\(root.lowercased())",
                    title: displayName(forPath: root),
                    iconName: "folder",
                    // 后端统计仅提供主分片汇总值，不对单个本地根虚构估算计数
                    count: nil,
                    badgeText: nil,
                    isOffline: false,
                    isSyncing: false,
                    needsConfirmationWithoutCache: false,
                    location: .localOnly,
                    targetPath: root
                )
            }
        } else {
            localChildren = []
        }

        let localItem = SidebarLocationItem(
            kind: .localOnly,
            id: "local",
            title: L("search.sidebar.location.local"),
            iconName: "laptopcomputer",
            count: stats.primaryCount,
            badgeText: nil,
            isOffline: false,
            isSyncing: false,
            needsConfirmationWithoutCache: false,
            location: .localOnly,
            targetPath: localRoots.count == 1 ? localRoots[0] : nil,
            children: localChildren
        )

        let volumeItems = buildVolumeItems(from: volumeStatuses)
        return SidebarLocationsSnapshot(
            items: [allItem, localItem] + volumeItems,
            localRoots: localRoots
        )
    }

    private static func extractLocalRoots(
        from rawPaths: [String],
        excludingVolumes volumeStatuses: [FfiVolumeStatus]
    ) -> [String] {
        SearchScope.filterLocalRoots(rawPaths, excludingVolumes: volumeStatuses)
    }

    private static func buildVolumeItems(from volumeStatuses: [FfiVolumeStatus]) -> [SidebarLocationItem] {
        let ranked: [(rank: Int, item: SidebarLocationItem)] = volumeStatuses.compactMap { status in
            // 跳过既无挂载又无历史缓存的无效占位卷
            guard status.isVisibleInScopeList else {
                return nil
            }

            let iconName = status.kind == "network"
                ? "externaldrive.connected.to.line.below"
                : "externaldrive"

            let normalizedPath = status.effectiveRootPath
            let title = status.resolvedDisplayName

            let count: UInt64?
            let badgeText: String?
            let isOffline: Bool
            let isSyncing: Bool
            let needsConfirmationWithoutCache: Bool
            let sortRank: Int

            switch status.state {
            case .online:
                count = status.entryCount
                badgeText = nil
                isOffline = false
                isSyncing = false
                needsConfirmationWithoutCache = false
                sortRank = 0
            case .syncing:
                count = status.scannedCount
                badgeText = L("search.sidebar.location.syncing")
                isOffline = false
                isSyncing = true
                needsConfirmationWithoutCache = false
                sortRank = 0
            case .needsConfirmation:
                if status.hasBrowsableCache {
                    // 保留旧缓存的待确认卷仍允许直接浏览检索历史缓存
                    count = status.entryCount
                    badgeText = nil
                    isOffline = false
                    isSyncing = false
                    needsConfirmationWithoutCache = false
                    sortRank = 0
                } else {
                    count = nil
                    badgeText = nil
                    isOffline = false
                    isSyncing = false
                    needsConfirmationWithoutCache = true
                    sortRank = 2
                }
            case .offline, .missing:
                count = status.entryCount
                badgeText = L("search.sidebar.location.offlineBadge")
                isOffline = true
                isSyncing = false
                needsConfirmationWithoutCache = false
                sortRank = 1
            }

            let targetPath: String? = (isOffline || normalizedPath.isEmpty) ? nil : normalizedPath

            let item = SidebarLocationItem(
                kind: .volume(status),
                id: "volume:\(status.volumeId)",
                title: title,
                iconName: iconName,
                count: count,
                badgeText: badgeText,
                isOffline: isOffline,
                isSyncing: isSyncing,
                needsConfirmationWithoutCache: needsConfirmationWithoutCache,
                location: .volume(volumeId: status.volumeId),
                targetPath: targetPath
            )
            return (sortRank, item)
        }

        return ranked
            .sorted { lhs, rhs in
                if lhs.rank != rhs.rank {
                    return lhs.rank < rhs.rank
                }
                let titleOrder = lhs.item.title.localizedStandardCompare(rhs.item.title)
                if titleOrder != .orderedSame {
                    return titleOrder == .orderedAscending
                }
                return lhs.item.id.localizedStandardCompare(rhs.item.id) == .orderedAscending
            }
            .map(\.item)
    }

    static func displayName(forPath path: String) -> String {
        SearchScope.displayName(forPath: path)
    }
}
