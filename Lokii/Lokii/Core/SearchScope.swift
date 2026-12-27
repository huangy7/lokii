import Foundation

/// 独立于输入框文本的结构化检索作用域，统一表达侧边栏「位置」、聚焦子树根与子目录精筛状态。
///
/// 位置路由使用稳定的 `volumeId` 而非易变的挂载路径，确保外置卷发生挂载点漂移或处于离线缓存态时
/// 依然能精确定向至目标分片；`focusedDirectoryRoot` 与 `directoryPath` 分离维护以支持三级逐级退栈。
struct SearchScope: Equatable {
    struct DisplayInfo: Equatable {
        let name: String
        let entryCount: UInt64
        let isOffline: Bool
        let resolvedScope: SearchScope
    }

    var location: FfiSearchLocation
    var directoryPath: String?
    var locationDisplayName: String?
    var focusedDirectoryRoot: String?

    static let all = SearchScope(
        location: .all,
        directoryPath: nil,
        locationDisplayName: nil,
        focusedDirectoryRoot: nil
    )

    var isUnconstrained: Bool {
        location == .all && directoryPath == nil && focusedDirectoryRoot == nil
    }

    var normalizedDirectoryPath: String? {
        directoryPath.map(Self.normalizePath).flatMap { $0.isEmpty ? nil : $0 }
    }

    var normalizedFocusedRoot: String? {
        focusedDirectoryRoot.map(Self.normalizePath).flatMap { $0.isEmpty ? nil : $0 }
    }

    /// 是否选中了聚焦根以外的子目录精筛（归一化比较，消除尾斜杠或未展开波浪号差异）。
    var hasUnfocusedSubdirectory: Bool {
        guard let dir = normalizedDirectoryPath else { return false }
        return dir != normalizedFocusedRoot
    }

    /// 供「以 `in:` 插入搜索框」动作使用的当前最具体目录路径
    var activePathForInsertIn: String? {
        normalizedDirectoryPath ?? normalizedFocusedRoot
    }

    /// 将当前位置段解析为面向 UI 展示的标题；`.all` 与 `.localOnly` 始终按当前语言动态求值。
    var resolvedLocationTitle: String {
        switch location {
        case .all:
            return L("search.sidebar.location.all")
        case .localOnly:
            return L("search.sidebar.location.local")
        case .volume(let volumeId):
            let trimmed = locationDisplayName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return trimmed.isEmpty ? volumeId : trimmed
        }
    }

    /// 核对当前选中的卷位置是否仍存在于合法可浏览卷列表中：
    /// - 离线或仍保留缓存的缺失/待确认卷继续保留选中态；
    /// - 缓存被清空后从列表移除（或退化为无缓存占位）时安全回退至 `.all`。
    func reconciled(againstVolumeStatuses statuses: [FfiVolumeStatus]) -> SearchScope {
        guard case .volume(let volumeId) = location else {
            return self
        }
        let isValid = statuses.contains { $0.volumeId == volumeId && $0.hasBrowsableCache }
        return isValid ? self : .all
    }

    /// 解析当前作用域对应的规范名称、条目数、离线标志与补齐显示名后的作用域副本，
    /// 供标准窗口、悬浮搜索条与作用域准备/空态共用。
    func displayInfo(
        volumeStatuses: [FfiVolumeStatus],
        stats: FfiIndexStats
    ) -> DisplayInfo {
        let isOffline: Bool
        let entryCount: UInt64
        var resolvedScope = self

        switch location {
        case .all:
            isOffline = false
            entryCount = stats.totalCount
        case .localOnly:
            isOffline = false
            entryCount = stats.primaryCount
        case .volume(let volumeId):
            if let status = volumeStatuses.first(where: { $0.volumeId == volumeId }) {
                isOffline = status.isOfflineOrMissing
                entryCount = status.displayEntryCount
                if resolvedScope.locationDisplayName?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true {
                    resolvedScope.locationDisplayName = status.resolvedDisplayName
                }
            } else {
                isOffline = false
                entryCount = 0
            }
        }

        let name: String
        if let focused = normalizedFocusedRoot {
            name = Self.displayName(forPath: focused)
        } else {
            name = resolvedScope.resolvedLocationTitle
        }
        return DisplayInfo(
            name: name,
            entryCount: entryCount,
            isOffline: isOffline,
            resolvedScope: resolvedScope
        )
    }

    /// 推导零命中空态与引导提示使用的作用域描述文案（无约束时返回 `nil`）。
    func noMatchScopeName(
        volumeStatuses: [FfiVolumeStatus],
        stats: FfiIndexStats
    ) -> String? {
        guard !isUnconstrained else { return nil }
        let info = displayInfo(volumeStatuses: volumeStatuses, stats: stats)
        if hasUnfocusedSubdirectory, let dir = normalizedDirectoryPath {
            let dirName = Self.displayName(forPath: dir)
            return location == .all ? dirName : "\(info.name) / \(dirName)"
        }
        return info.name
    }

    /// 推导左侧「目录分布」树应剥离的公共根前缀，减少窄侧边栏中无意义的卷/家目录顶层缩进：
    /// 1. 若已显式聚焦子树，优先以 `focusedDirectoryRoot` 为根；
    /// 2. 选中特定卷分片时，取该卷的有效根路径；
    /// 3. 选中 `.localOnly` 且剔除卷子树后仅剩单一本机根目录时，取该本机根；
    /// 4. 其余情况返回 `nil`，保留完整多根视图。
    func effectiveTreeRootPrefix(volumeStatuses: [FfiVolumeStatus], localRoots: [String]) -> String? {
        if let focused = normalizedFocusedRoot {
            return focused
        }

        switch location {
        case .all:
            return nil
        case .volume(let volumeId):
            guard let status = volumeStatuses.first(where: { $0.volumeId == volumeId }) else {
                return nil
            }
            let root = status.effectiveRootPath
            return root.isEmpty ? nil : root
        case .localOnly:
            let uniqueLocalRoots = Self.filterLocalRoots(localRoots, excludingVolumes: volumeStatuses)
            return uniqueLocalRoots.count == 1 ? uniqueLocalRoots[0] : nil
        }
    }

    /// 提取已配置本机根路径，剔除归属于外置/网络卷的子树，按大小写折叠去重并做自然排序。
    static func filterLocalRoots(
        _ rawPaths: [String],
        excludingVolumes volumeStatuses: [FfiVolumeStatus]
    ) -> [String] {
        let volumeRoots = volumeStatuses.flatMap { status -> [String] in
            var roots = [normalizePath(status.configuredPath)]
            if let active = status.activePath,
               !active.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                roots.append(normalizePath(active))
            }
            return roots.filter { !$0.isEmpty }
        }

        var uniqueRoots: [String] = []
        var seenLowerKeys = Set<String>()
        for raw in rawPaths {
            let normalized = normalizePath(raw)
            guard !normalized.isEmpty else { continue }
            if volumeRoots.contains(where: { SettingsPathStatusResolver.isPath(normalized, insideOrEqual: $0) }) {
                continue
            }
            let lowerKey = normalized.lowercased()
            if seenLowerKeys.insert(lowerKey).inserted {
                uniqueRoots.append(normalized)
            }
        }

        return uniqueRoots.sorted { lhs, rhs in
            let titleOrder = displayName(forPath: lhs).localizedStandardCompare(displayName(forPath: rhs))
            if titleOrder != .orderedSame {
                return titleOrder == .orderedAscending
            }
            return lhs.localizedStandardCompare(rhs) == .orderedAscending
        }
    }

    static func displayName(forPath path: String) -> String {
        let normalized = normalizePath(path)
        if normalized == "/" {
            return "/"
        }
        let component = (normalized as NSString).lastPathComponent
        return component.isEmpty ? normalized : component
    }

    /// 归一化路径：展开波浪号并移除尾部多余斜杠（保留根目录 `/`），复用设置页共享规则。
    static func normalizePath(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        return SettingsPathStatusResolver.normalizePath(trimmed)
    }
}

/// 桌面端底栏渐进式「加载更多」倍增分页策略。
///
/// 按 `max(baseLimit, 1_000) * 2^clickCount` 递增单次结果上限并钳制至 `max(baseLimit, 10_000)`，
/// 全程采用饱和无符号算术避免极端点击次数引发整型溢出。
enum SearchPaginationPolicy {
    static let maxResultsCap: UInt64 = 10_000
    static let minimumFirstStep: UInt64 = 1_000

    static func effectiveCap(baseLimit: UInt64) -> UInt64 {
        max(baseLimit, maxResultsCap)
    }

    static func nextLoadMore(
        baseLimit: UInt64,
        currentCount: Int,
        hasMore: Bool,
        clickCount: Int
    ) -> (newLimit: UInt64, delta: UInt64, cap: UInt64)? {
        let cap = effectiveCap(baseLimit: baseLimit)
        let safeCount = UInt64(max(0, currentCount))
        guard hasMore, safeCount < cap else { return nil }

        let currentLimit = limitForClickCount(baseLimit: baseLimit, clickCount: clickCount, cap: cap)
        guard currentLimit < cap else { return nil }

        let firstStep = max(baseLimit, minimumFirstStep)
        let step = saturatingStep(firstStep: firstStep, clickIndex: max(0, clickCount))
        let newLimit = min(saturatingAdd(currentLimit, step), cap)
        guard newLimit > currentLimit else { return nil }
        return (newLimit: newLimit, delta: newLimit - currentLimit, cap: cap)
    }

    static func isAtCap(currentCount: Int, hasMore: Bool, baseLimit: UInt64) -> Bool {
        hasMore && UInt64(max(0, currentCount)) >= effectiveCap(baseLimit: baseLimit)
    }

    private static func limitForClickCount(baseLimit: UInt64, clickCount: Int, cap: UInt64) -> UInt64 {
        let firstStep = max(baseLimit, minimumFirstStep)
        var limit = min(baseLimit, cap)
        let safeClicks = max(0, clickCount)
        for index in 0..<safeClicks {
            if limit >= cap { return cap }
            let step = saturatingStep(firstStep: firstStep, clickIndex: index)
            limit = min(saturatingAdd(limit, step), cap)
        }
        return limit
    }

    private static func saturatingStep(firstStep: UInt64, clickIndex: Int) -> UInt64 {
        guard clickIndex < 64 else { return UInt64.max }
        let multiplier = UInt64(1) << UInt64(clickIndex)
        let (product, overflow) = firstStep.multipliedReportingOverflow(by: multiplier)
        return overflow ? UInt64.max : product
    }

    private static func saturatingAdd(_ lhs: UInt64, _ rhs: UInt64) -> UInt64 {
        let (sum, overflow) = lhs.addingReportingOverflow(rhs)
        return overflow ? UInt64.max : sum
    }
}

/// 将侧边栏目录或位置作用域格式化为行内 `in:` 查询语法：直接委托给 Rust 核心词法器，
/// 确保顶层 `|` 并集判定、引号转义与正则保护规则在全应用范围内保持唯一真源。
enum SearchScopeQueryFormatter {
    static func formatInToken(path: String) -> String {
        let normalized = SearchScope.normalizePath(path)
        return formatInScopeToken(path: normalized)
    }

    static func insertInScope(
        path: String,
        into query: String,
        mode: FfiSearchMode = .auto
    ) -> String {
        let normalized = SearchScope.normalizePath(path)
        guard !normalized.isEmpty else { return query }
        return rewriteQueryInScope(query: query, path: normalized, mode: mode)
    }
}
