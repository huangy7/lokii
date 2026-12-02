import Foundation
import SwiftUI

/// 大文件查询引擎抽象，用于隔离底层 UniFFI 实现并支持单元测试注入。
protocol LargeFilesEngineClient: AnyObject, Sendable {
    func getVolumeStatuses() -> [FfiVolumeStatus]
    func queryLargeFiles(request: FfiLargeFilesRequest) -> FfiLargeFilesResponse
    func isItemOffline(_ path: String) -> Bool
}

extension SearchEngine: LargeFilesEngineClient {
    func isItemOffline(_ path: String) -> Bool {
        isPathOffline(path)
    }
}

/// 供界面展示与范围勾选的卷选项快照。
struct ToolkitVolumeOption: Identifiable, Equatable {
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

/// 大文件列表可点击排序列。
enum LargeFileSortColumn: String, CaseIterable, Identifiable {
    case name
    case modified
    case size

    var id: String { rawValue }

    /// 首次点击该列时的默认方向：文件名升序，修改时间与大小均降序。
    var defaultAscending: Bool {
        switch self {
        case .name:
            return true
        case .modified, .size:
            return false
        }
    }
}

/// 大文件分类过滤项；与 Rust 侧 7 类实体文件分类（含「其他文件」）精确一一对应。
enum LargeFileCategoryFilter: String, CaseIterable, Identifiable {
    case all
    case video
    case audio
    case image
    case document
    case archive
    case code
    case other

    var id: String { rawValue }

    var ffiCategory: String? {
        switch self {
        case .all:
            return nil
        case .video:
            return "video"
        case .audio:
            return "audio"
        case .image:
            return "image"
        case .document:
            return "doc"
        case .archive:
            return "archive"
        case .code:
            return "code"
        case .other:
            return "other"
        }
    }

    func stat(in breakdown: FfiLargeFilesCategoryBreakdown) -> FfiLargeFilesCategoryStat {
        switch self {
        case .all:
            return breakdown.all
        case .video:
            return breakdown.video
        case .audio:
            return breakdown.audio
        case .image:
            return breakdown.image
        case .document:
            return breakdown.document
        case .archive:
            return breakdown.archive
        case .code:
            return breakdown.code
        case .other:
            return breakdown.other
        }
    }

    var iconName: String {
        switch self {
        case .all:
            return "square.stack.3d.up.fill"
        case .video:
            return "play.rectangle.fill"
        case .audio:
            return "music.note"
        case .image:
            return "photo.fill"
        case .document:
            return "doc.text.fill"
        case .archive:
            return "archivebox.fill"
        case .code:
            return "chevron.left.forwardslash.chevron.right"
        case .other:
            return "shippingbox.fill"
        }
    }

    var iconGradientColors: (top: Color, bottom: Color) {
        switch self {
        case .all:
            return (Color(red: 0.21, green: 0.60, blue: 1.00), Color(red: 0.00, green: 0.48, blue: 1.00))
        case .video:
            return (Color(red: 0.68, green: 0.42, blue: 0.98), Color(red: 0.52, green: 0.24, blue: 0.88))
        case .audio:
            return (Color(red: 0.98, green: 0.42, blue: 0.58), Color(red: 0.88, green: 0.24, blue: 0.44))
        case .image:
            return (Color(red: 1.00, green: 0.64, blue: 0.26), Color(red: 0.94, green: 0.46, blue: 0.10))
        case .document:
            return (Color(red: 0.24, green: 0.80, blue: 0.48), Color(red: 0.10, green: 0.66, blue: 0.34))
        case .archive:
            return (Color(red: 0.39, green: 0.54, blue: 0.99), Color(red: 0.24, green: 0.36, blue: 0.88))
        case .code:
            return (Color(red: 0.24, green: 0.78, blue: 0.86), Color(red: 0.04, green: 0.58, blue: 0.72))
        case .other:
            return (Color(red: 0.60, green: 0.64, blue: 0.70), Color(red: 0.44, green: 0.48, blue: 0.54))
        }
    }
}

/// 预格式化的大文件展示行模型，避免在侧边栏伸缩或视图重绘期间重复排序与格式化文本。
struct LargeFileDisplayRow: Identifiable, Equatable {
    var id: String { item.path }
    let item: FfiLargeFileItem
    let displayParent: String
    let formattedSize: String
    let formattedModified: String
    let isExternalOrNetwork: Bool
}

/// 大文件清理视图模型：基于内存 `CompactIndex` 即时聚合分类空间占比与文件排行。
@MainActor
final class LargeFilesViewModel: ObservableObject {
    @Published var includePrimary: Bool = true
    @Published var selectedVolumeIds: Set<String> = []
    @Published private(set) var volumeOptions: [ToolkitVolumeOption] = []
    @Published var scopePath: String? = nil
    @Published var minSizeBytes: UInt64 = ToolkitMinSizePreset.hundredMB.rawValue
    @Published var categoryFilter: LargeFileCategoryFilter = .all
    @Published var sortColumn: LargeFileSortColumn = .size {
        didSet {
            guard !isBatchUpdatingSort, sortColumn != oldValue else { return }
            rebuildDisplayedState()
        }
    }
    @Published var sortAscending: Bool = false {
        didSet {
            guard !isBatchUpdatingSort, sortAscending != oldValue else { return }
            rebuildDisplayedState()
        }
    }
    @Published var searchQuery: String = "" {
        didSet {
            guard searchQuery != oldValue else { return }
            rebuildDisplayedState()
        }
    }

    @Published private(set) var isLoading: Bool = false
    @Published private(set) var items: [FfiLargeFileItem] = []
    @Published private(set) var displayedItems: [FfiLargeFileItem] = []
    @Published private(set) var displayedRows: [LargeFileDisplayRow] = []
    @Published private(set) var stats: FfiLargeFilesStats? = nil
    @Published private(set) var errorMessage: String? = nil
    @Published private(set) var selectedPaths: Set<String> = []

    private struct ScopeSignature: Equatable {
        let includePrimary: Bool
        let activeVolumeIds: [String]
        let scopePath: String?
        let minSizeBytes: UInt64

        func sameLocation(as other: ScopeSignature) -> Bool {
            includePrimary == other.includePrimary
                && activeVolumeIds == other.activeVolumeIds
                && scopePath == other.scopePath
        }
    }

    private let engine: LargeFilesEngineClient
    private let maxResults: UInt32
    private var hasInitializedVolumes: Bool = false
    private var knownOnlineVolumeIds: Set<String> = []
    private(set) var queryGeneration: UInt64 = 0
    private var inFlightTask: Task<Void, Never>?
    private var lastQueryScope: ScopeSignature?
    private var selectedItemsByPath: [String: FfiLargeFileItem] = [:]
    private var isBatchUpdatingSort = false

    private static let homeDirectoryPath: String = {
        let raw = NSHomeDirectory()
        return raw.hasSuffix("/") && raw.count > 1 ? String(raw.dropLast()) : raw
    }()

    private static let videoExtensions: Set<String> = [
        "mp4", "mov", "mkv", "avi", "webm", "m4v", "flv", "wmv", "ts",
    ]
    private static let audioExtensions: Set<String> = [
        "mp3", "m4a", "wav", "flac", "aac", "ogg", "aiff", "wma",
    ]
    private static let archiveExtensions: Set<String> = [
        "zip", "tar", "gz", "tgz", "7z", "rar", "bz2", "xz", "zst", "dmg", "iso", "pkg",
    ]
    private static let imageExtensions: Set<String> = [
        "png", "jpg", "jpeg", "gif", "webp", "svg", "heic", "heif",
        "tiff", "bmp", "ico", "psd", "ai", "raw",
    ]
    private static let documentExtensions: Set<String> = [
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md",
        "markdown", "rtf", "pages", "numbers", "key", "keynote", "csv", "epub", "mobi", "odt",
    ]
    private static let codeExtensions: Set<String> = [
        "rs", "swift", "c", "cpp", "h", "hpp", "m", "mm", "go", "py", "js", "ts",
        "jsx", "tsx", "vue", "svelte", "html", "css", "scss", "json", "yaml", "yml",
        "toml", "xml", "sql", "sh", "zsh", "bash", "kt", "java", "rb", "php", "lua",
        "zig", "dart", "proto", "graphql",
    ]

    init(engine: LargeFilesEngineClient, maxResults: UInt32 = 500) {
        self.engine = engine
        self.maxResults = maxResults
        refreshVolumeScopes()
    }

    deinit {
        inFlightTask?.cancel()
    }

    // MARK: - 体积阈值与路径展示格式化

    /// 解析用户输入的最小体积字符串；空值、负数、非有限数或超出 `UInt64` 上限时返回 `nil`。
    static func parseCustomSizeBytes(text: String, unit: ToolkitSizeUnit) -> UInt64? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let value = Double(trimmed), value.isFinite, value >= 0 else {
            return nil
        }
        if value == 0 {
            return 0
        }
        let scaled = value * Double(unit.multiplier)
        guard scaled.isFinite, scaled <= Double(UInt64.max) else {
            return nil
        }
        let rounded = scaled.rounded()
        guard rounded >= 0, rounded < Double(UInt64.max) else {
            return nil
        }
        return UInt64(rounded)
    }

    /// 将当前字节阈值格式化为紧凑的按钮文案（如 `全部大小`、`≥ 100 MB`、`≥ 1.5 GB`）。
    static func formattedThresholdLabel(bytes: UInt64) -> String {
        guard bytes > 0 else {
            return L("toolkit.minSize.all")
        }
        let units: [(threshold: UInt64, suffix: String)] = [
            (ToolkitSizeUnit.gb.multiplier, "GB"),
            (ToolkitSizeUnit.mb.multiplier, "MB"),
            (ToolkitSizeUnit.kb.multiplier, "KB"),
        ]
        for entry in units where bytes >= entry.threshold {
            let value = Double(bytes) / Double(entry.threshold)
            return "≥ \(formatTrimmedDecimal(value)) \(entry.suffix)"
        }
        return "≥ \(bytes) B"
    }

    /// 将位于当前用户主目录前缀下的路径折叠为 `~`，同时保护 `/Users/alice2` 等兄弟路径边界。
    static func abbreviateHomePath(_ path: String, homeDirectory: String? = nil) -> String {
        let resolvedHome = homeDirectory ?? homeDirectoryPath
        guard !resolvedHome.isEmpty, resolvedHome != "/" else {
            return path
        }
        if path == resolvedHome {
            return "~"
        }
        let prefix = resolvedHome + "/"
        if path.hasPrefix(prefix) {
            return "~/" + path.dropFirst(prefix.count)
        }
        return path
    }

    private static func formatTrimmedDecimal(_ value: Double) -> String {
        let rounded = (value * 100).rounded() / 100
        if rounded.truncatingRemainder(dividingBy: 1) == 0 {
            return String(Int64(rounded))
        }
        var text = String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), rounded)
        while text.hasSuffix("0") {
            text.removeLast()
        }
        if text.hasSuffix(".") {
            text.removeLast()
        }
        return text
    }

    static func normalizedScopePath(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    func applyMinSizePreset(_ preset: ToolkitMinSizePreset) {
        minSizeBytes = preset.rawValue
    }

    @discardableResult
    func applyCustomMinSize(text: String, unit: ToolkitSizeUnit) -> Bool {
        guard let parsed = Self.parseCustomSizeBytes(text: text, unit: unit) else {
            return false
        }
        minSizeBytes = parsed
        return true
    }

    // MARK: - 卷范围与即时内存查询

    /// 刷新可用卷列表与在线勾选集合：
    /// - 离线或已消失的卷始终从 `selectedVolumeIds` 移除，但仍保留在 `volumeOptions` 中展示禁用态；
    /// - 对已知在线卷保留用户的显式勾选/取消状态；
    /// - 对首次加载或新上线卷，默认预选本地外置卷（`local_external`），排除网络卷（`network`）。
    func refreshVolumeScopes() {
        let options = engine.getVolumeStatuses().map(ToolkitVolumeOption.init(status:))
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

    var canQueryCurrentScope: Bool {
        if let scopePath, !scopePath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return true
        }
        return includePrimary || !selectedVolumeIds.isEmpty
    }

    /// 依据扩展名映射唯一具体文件分类（与 `lokii-core` 分类优先级保持一致）。
    static func concreteCategory(forExtension ext: String) -> LargeFileCategoryFilter {
        let extLower = ext.lowercased()
        if videoExtensions.contains(extLower) {
            return .video
        } else if audioExtensions.contains(extLower) {
            return .audio
        } else if imageExtensions.contains(extLower) {
            return .image
        } else if documentExtensions.contains(extLower) {
            return .document
        } else if archiveExtensions.contains(extLower) {
            return .archive
        } else if codeExtensions.contains(extLower) {
            return .code
        } else {
            return .other
        }
    }

    static func matchesCategory(_ ext: String, filter: LargeFileCategoryFilter) -> Bool {
        guard filter != .all else { return true }
        return concreteCategory(forExtension: ext) == filter
    }

    /// 立即在后台线程读取内存索引聚合大文件，通过代际令牌丢弃乱序到达的旧查询结果。
    func refresh(scopePathOverride: String? = nil) {
        if let scopePathOverride {
            scopePath = Self.normalizedScopePath(scopePathOverride)
        } else {
            scopePath = Self.normalizedScopePath(scopePath)
        }

        inFlightTask?.cancel()
        queryGeneration &+= 1
        let generation = queryGeneration

        let onlineIds = Set(volumeOptions.filter { !$0.isOffline }.map(\.volumeId))
        let activeVolumeIds = selectedVolumeIds.intersection(onlineIds).sorted()
        let activeCategory = categoryFilter
        let scopeSignature = ScopeSignature(
            includePrimary: includePrimary,
            activeVolumeIds: activeVolumeIds,
            scopePath: scopePath,
            minSizeBytes: minSizeBytes
        )

        guard scopePath != nil || includePrimary || !activeVolumeIds.isEmpty else {
            isLoading = false
            items = []
            stats = nil
            errorMessage = nil
            selectedItemsByPath.removeAll()
            selectedPaths = []
            lastQueryScope = nil
            rebuildDisplayedState()
            return
        }

        isLoading = true
        errorMessage = nil

        let request = FfiLargeFilesRequest(
            includePrimary: includePrimary,
            volumeIds: activeVolumeIds,
            scopePath: scopePath,
            minSizeBytes: minSizeBytes,
            category: activeCategory.ffiCategory,
            maxResults: maxResults
        )
        let client = engine

        inFlightTask = Task.detached(priority: .userInitiated) { [weak viewModel = self] in
            let response = client.queryLargeFiles(request: request)
            await viewModel?.applyQueryResponse(
                response,
                generation: generation,
                scope: scopeSignature,
                category: activeCategory
            )
        }
    }

    private func applyQueryResponse(
        _ response: FfiLargeFilesResponse,
        generation: UInt64,
        scope: ScopeSignature,
        category: LargeFileCategoryFilter
    ) {
        guard queryGeneration == generation else { return }
        isLoading = false
        if let error = response.error, !error.isEmpty {
            errorMessage = error
            items = []
            stats = nil
            selectedItemsByPath.removeAll()
            selectedPaths = []
            lastQueryScope = nil
        } else {
            errorMessage = nil
            items = response.items
            stats = response.stats
            let itemsByPath = Dictionary(response.items.map { ($0.path, $0) }, uniquingKeysWith: { first, _ in first })

            if let previous = lastQueryScope {
                if !previous.sameLocation(as: scope) {
                    selectedItemsByPath.removeAll()
                } else {
                    if previous.minSizeBytes != scope.minSizeBytes {
                        selectedItemsByPath = selectedItemsByPath.filter { _, item in
                            item.size >= scope.minSizeBytes
                        }
                    }
                    if response.stats.truncatedCount == 0 {
                        selectedItemsByPath = selectedItemsByPath.filter { path, item in
                            if Self.matchesCategory(item.extension, filter: category) {
                                return itemsByPath[path] != nil
                            }
                            return true
                        }
                    }
                }
            }

            for (path, item) in itemsByPath where selectedItemsByPath[path] != nil {
                selectedItemsByPath[path] = item
            }
            lastQueryScope = scope
            selectedPaths = Set(selectedItemsByPath.keys)
        }
        rebuildDisplayedState()
    }

    /// 从搜索结果右键目录动作直达大文件清理：刷新卷状态后以规范化目录路径立即查询。
    func openWithScopeDirectory(_ scopePath: String) {
        refreshVolumeScopes()
        refresh(scopePathOverride: scopePath)
    }

    /// 判断条目是否位于已离线或缺失的卷上，供打开/定位/清理前置守卫使用（零磁盘阻塞）。
    func isItemOffline(_ item: FfiLargeFileItem) -> Bool {
        if let volumeId = item.volumeId,
           let option = volumeOptions.first(where: { $0.volumeId == volumeId }),
           option.isOffline {
            return true
        }
        return engine.isItemOffline(item.path)
    }

    // MARK: - 列表过滤与排序（预计算缓存）

    /// 点击表头列时切换当前排序方向或按默认方向切到目标列。
    func toggleSort(by column: LargeFileSortColumn) {
        if sortColumn == column {
            sortAscending.toggle()
        } else {
            isBatchUpdatingSort = true
            sortColumn = column
            sortAscending = column.defaultAscending
            isBatchUpdatingSort = false
            rebuildDisplayedState()
        }
    }

    private func rebuildDisplayedState() {
        let query = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        let filtered: [FfiLargeFileItem]
        if query.isEmpty {
            filtered = items
        } else {
            filtered = items.filter { item in
                item.name.localizedCaseInsensitiveContains(query)
                    || item.path.localizedCaseInsensitiveContains(query)
            }
        }

        let sorted = filtered.sorted { lhs, rhs in
            switch sortColumn {
            case .size:
                if lhs.size != rhs.size {
                    return sortAscending ? (lhs.size < rhs.size) : (lhs.size > rhs.size)
                }
                return lhs.path < rhs.path

            case .modified:
                if lhs.modified != rhs.modified {
                    return sortAscending ? (lhs.modified < rhs.modified) : (lhs.modified > rhs.modified)
                }
                if lhs.size != rhs.size {
                    return lhs.size > rhs.size
                }
                return lhs.path < rhs.path

            case .name:
                let cmp = lhs.name.localizedCaseInsensitiveCompare(rhs.name)
                if cmp != .orderedSame {
                    return sortAscending ? (cmp == .orderedAscending) : (cmp == .orderedDescending)
                }
                if lhs.size != rhs.size {
                    return lhs.size > rhs.size
                }
                return lhs.path < rhs.path
            }
        }

        displayedItems = sorted
        displayedRows = sorted.map { item in
            let isExternal = item.volumeId != nil
                || SearchResultsViewController.isUnderVolumesNamespace(item.path)
            return LargeFileDisplayRow(
                item: item,
                displayParent: Self.abbreviateHomePath(item.parent),
                formattedSize: LargeFilesPane.formatBytes(item.size),
                formattedModified: LargeFilesPane.formatTimestamp(item.modified),
                isExternalOrNetwork: isExternal
            )
        }
    }

    // MARK: - 跨分类持久选择与清理统计

    func toggleSelection(for path: String) {
        if selectedItemsByPath.removeValue(forKey: path) != nil {
            selectedPaths.remove(path)
            return
        }
        guard let item = items.first(where: { $0.path == path })
            ?? displayedItems.first(where: { $0.path == path }) else {
            return
        }
        selectedItemsByPath[path] = item
        selectedPaths.insert(path)
    }

    func isAllDisplayedSelected() -> Bool {
        let visible = displayedItems
        guard !visible.isEmpty else { return false }
        return visible.allSatisfy { selectedPaths.contains($0.path) }
    }

    func isPartiallyDisplayedSelected() -> Bool {
        let visible = displayedItems
        guard !visible.isEmpty else { return false }
        var hasSelected = false
        var hasUnselected = false
        for item in visible {
            if selectedPaths.contains(item.path) {
                hasSelected = true
            } else {
                hasUnselected = true
            }
            if hasSelected && hasUnselected {
                return true
            }
        }
        return false
    }

    func toggleSelectAllDisplayed() {
        let visible = displayedItems
        guard !visible.isEmpty else { return }
        if isAllDisplayedSelected() {
            for item in visible {
                selectedItemsByPath.removeValue(forKey: item.path)
                selectedPaths.remove(item.path)
            }
        } else {
            for item in visible {
                selectedItemsByPath[item.path] = item
                selectedPaths.insert(item.path)
            }
        }
    }

    func clearSelection() {
        selectedItemsByPath.removeAll()
        selectedPaths.removeAll()
    }

    var selectedItems: [FfiLargeFileItem] {
        selectedItemsByPath.values.sorted { lhs, rhs in
            if lhs.size != rhs.size {
                return lhs.size > rhs.size
            }
            return lhs.path < rhs.path
        }
    }

    var selectedCount: Int {
        selectedItemsByPath.count
    }

    func selectedCount(in category: LargeFileCategoryFilter) -> Int {
        guard category != .all else { return selectedItemsByPath.count }
        return selectedItemsByPath.values.reduce(into: 0) { count, item in
            if Self.concreteCategory(forExtension: item.extension) == category {
                count += 1
            }
        }
    }

    var selectedTotalBytes: UInt64 {
        selectedItemsByPath.values.reduce(into: UInt64(0)) { total, item in
            let (sum, overflow) = total.addingReportingOverflow(item.size)
            total = overflow ? .max : sum
        }
    }

    var totalMatchedBytes: UInt64 {
        if let stats {
            return stats.matchedBytes
        }
        return items.reduce(into: UInt64(0)) { total, item in
            let (sum, overflow) = total.addingReportingOverflow(item.size)
            total = overflow ? .max : sum
        }
    }

    var allFilesTotalBytes: UInt64 {
        stats?.categories.all.bytes ?? totalMatchedBytes
    }

    /// 移入废纸篓成功后同步剔除已清理条目，并精确扣减全量统计与各分类数量/字节汇总（含跨分类勾选条目）。
    func removeTrashedPaths(_ trashedPaths: Set<String>) {
        guard !trashedPaths.isEmpty else { return }

        var removedByPath: [String: FfiLargeFileItem] = [:]
        for item in items where trashedPaths.contains(item.path) {
            removedByPath[item.path] = item
        }
        for (path, item) in selectedItemsByPath where trashedPaths.contains(path) {
            removedByPath[path] = removedByPath[path] ?? item
        }

        for path in trashedPaths {
            selectedItemsByPath.removeValue(forKey: path)
            selectedPaths.remove(path)
        }

        let removedItems = Array(removedByPath.values)
        guard !removedItems.isEmpty else { return }

        items.removeAll { trashedPaths.contains($0.path) }
        rebuildDisplayedState()

        if var currentStats = stats {
            let activeMatchedRemoved = removedItems.filter {
                Self.matchesCategory($0.extension, filter: categoryFilter)
            }
            let activeRemovedCount = UInt64(activeMatchedRemoved.count)
            let activeRemovedBytes = activeMatchedRemoved.reduce(into: UInt64(0)) { sum, item in
                let (next, overflow) = sum.addingReportingOverflow(item.size)
                sum = overflow ? .max : next
            }
            currentStats.matchedFiles -= min(currentStats.matchedFiles, activeRemovedCount)
            currentStats.matchedBytes -= min(currentStats.matchedBytes, activeRemovedBytes)

            let totalRemovedCount = UInt64(removedItems.count)
            let totalRemovedBytes = removedItems.reduce(into: UInt64(0)) { sum, item in
                let (next, overflow) = sum.addingReportingOverflow(item.size)
                sum = overflow ? .max : next
            }
            var breakdown = currentStats.categories
            breakdown.all.count -= min(breakdown.all.count, totalRemovedCount)
            breakdown.all.bytes -= min(breakdown.all.bytes, totalRemovedBytes)

            for item in removedItems {
                let size = item.size
                switch Self.concreteCategory(forExtension: item.extension) {
                case .video:
                    breakdown.video.count -= min(breakdown.video.count, 1)
                    breakdown.video.bytes -= min(breakdown.video.bytes, size)
                case .audio:
                    breakdown.audio.count -= min(breakdown.audio.count, 1)
                    breakdown.audio.bytes -= min(breakdown.audio.bytes, size)
                case .image:
                    breakdown.image.count -= min(breakdown.image.count, 1)
                    breakdown.image.bytes -= min(breakdown.image.bytes, size)
                case .document:
                    breakdown.document.count -= min(breakdown.document.count, 1)
                    breakdown.document.bytes -= min(breakdown.document.bytes, size)
                case .archive:
                    breakdown.archive.count -= min(breakdown.archive.count, 1)
                    breakdown.archive.bytes -= min(breakdown.archive.bytes, size)
                case .code:
                    breakdown.code.count -= min(breakdown.code.count, 1)
                    breakdown.code.bytes -= min(breakdown.code.bytes, size)
                case .other:
                    breakdown.other.count -= min(breakdown.other.count, 1)
                    breakdown.other.bytes -= min(breakdown.other.bytes, size)
                case .all:
                    break
                }
            }
            currentStats.categories = breakdown
            stats = currentStats
        }
    }
}
