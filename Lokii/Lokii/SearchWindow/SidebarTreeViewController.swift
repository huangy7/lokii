import Cocoa

// MARK: - Sidebar Delegates

/// 左侧下区目录分布选区代理（仅连接主分栏协调器以执行结果切片与子树冻结）
protocol SidebarDirectorySelectionDelegate: AnyObject {
    /// 目录分布单选变更回调；选中顶节点（全部目录或当前聚焦根）时回调 nil，选中具体子目录时回调完整路径
    func sidebarDidSelectDirectory(path: String?)
}

/// 左侧上区位置与上下文导航代理（直连宿主窗口，跳过分栏中介透传）
protocol SidebarNavigationDelegate: AnyObject {
    /// 选中「位置」分组条目（全部位置 / 本机 / 本机多根目录 / 外置或网络卷）
    func sidebarDidSelectLocation(
        _ location: FfiSearchLocation,
        displayName: String?,
        preferredDirectoryPath: String?
    )
    /// 右键请求将指定目录聚焦为下区目录分布的新根节点
    func sidebarDidRequestFocusDirectory(path: String)
    /// 右键请求以 `in:` 条件写入搜索框
    func sidebarDidRequestInsertInScope(path: String)
    /// 右键请求在访达中定位路径
    func sidebarDidRequestRevealInFinder(path: String)
    /// 点击尚未产生缓存的待确认卷，请求打开索引规则设置页完成确认
    func sidebarDidRequestManageIndexRules()
}

extension SidebarNavigationDelegate {
    func sidebarDidSelectLocation(
        _ location: FfiSearchLocation,
        displayName: String?,
        preferredDirectoryPath: String?
    ) {}
    func sidebarDidRequestFocusDirectory(path: String) {}
    func sidebarDidRequestInsertInScope(path: String) {}
    func sidebarDidRequestRevealInFinder(path: String) {}
    func sidebarDidRequestManageIndexRules() {}
}

// MARK: - SidebarAllResultsItem

/// 「目录分布」顶节点模型（默认展示「全部目录」，聚焦子树时展示聚焦目录名）
final class SidebarAllResultsItem: NSObject {
    var count: Int
    var hasMore: Bool

    init(count: Int = 0, hasMore: Bool = false) {
        self.count = count
        self.hasMore = hasMore
    }
}

// MARK: - SidebarTreeViewController

/// 原生 AppKit `.sourceList` 双分区侧边栏控制器
///
/// 上区「位置」常驻显示全部位置、本机及外置/网络卷，在空态即可预选检索范围；
/// 下区「目录分布」仅在存在有效结果树时动态展现，并配合锚点高亮维持当前位置上下文可见。
final class SidebarTreeViewController: NSViewController {
    weak var directoryDelegate: SidebarDirectorySelectionDelegate?
    weak var navigationDelegate: SidebarNavigationDelegate?

    let outlineView = SidebarOutlineView()
    let scrollView = NSScrollView()
    let contextMenu = NSMenu()

    let locationsSectionItem = SidebarSectionHeaderItem(
        kind: .locations,
        title: L("search.sidebar.section.locations")
    )
    let directoriesSectionItem = SidebarSectionHeaderItem(
        kind: .directories,
        title: L("search.sidebar.section.directories")
    )
    let allResultsItem = SidebarAllResultsItem()

    private(set) var locationsSnapshot = SidebarLocationsSnapshot(items: [], localRoots: [])
    private(set) var showLocationCounts = true
    private(set) var activeLocation: FfiSearchLocation = .all
    private(set) var activeLocationDirectoryRoot: String?

    private(set) var currentTree: ResultDirectoryTree?
    private(set) var currentHasMore = false
    private(set) var currentFocusedRoot: String?
    private(set) var selectedPath: String?
    private(set) var expandedPathSet: Set<String> = []

    private var expandedLocationIds: Set<String> = []
    private var collapsedLocationIds: Set<String> = []
    private var isUpdatingTree = false
    private var allResultsTitle = L("search.sidebar.allDirectories")

    private static var symbolCache: [String: NSImage] = [:]
    private static let allResultsIcon = cachedSymbol(named: "magnifyingglass", description: "All Folders")
    private static let folderIcon = cachedSymbol(named: "folder", description: "Folder")

    private var hasDirectorySection: Bool {
        guard let tree = currentTree else { return false }
        return !tree.rootNodes.isEmpty
    }

    init() {
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    override func loadView() {
        let containerView = NSView()
        containerView.translatesAutoresizingMaskIntoConstraints = false

        scrollView.translatesAutoresizingMaskIntoConstraints = false
        scrollView.documentView = outlineView
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = false
        scrollView.autohidesScrollers = true
        scrollView.borderType = .noBorder
        scrollView.drawsBackground = false
        containerView.addSubview(scrollView)

        NSLayoutConstraint.activate([
            scrollView.topAnchor.constraint(equalTo: containerView.topAnchor),
            scrollView.bottomAnchor.constraint(equalTo: containerView.bottomAnchor),
            scrollView.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            scrollView.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
        ])

        self.view = containerView
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        setupOutlineView()
        scrollView.isHidden = false

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(onLanguageChanged),
            name: L10n.languageChangedNotification,
            object: nil
        )
    }

    private func setupOutlineView() {
        outlineView.style = .sourceList
        outlineView.rowHeight = 24
        outlineView.intercellSpacing = NSSize(width: 0, height: 2)
        outlineView.floatsGroupRows = false
        outlineView.headerView = nil
        outlineView.allowsMultipleSelection = false
        outlineView.allowsEmptySelection = false
        outlineView.selectionHighlightStyle = .regular

        let column = NSTableColumn(identifier: .sidebarColumn)
        column.isEditable = false
        outlineView.addTableColumn(column)
        outlineView.outlineTableColumn = column

        contextMenu.delegate = self
        outlineView.menu = contextMenu

        outlineView.dataSource = self
        outlineView.delegate = self
        outlineView.target = self
        outlineView.action = #selector(outlineViewClicked)
    }

    // MARK: - Click & Selection Handling

    @objc private func outlineViewClicked() {
        // 避免双击行时对不可选待确认卷等入口重复派发动作
        if let event = NSApp.currentEvent, event.type == .leftMouseUp, event.clickCount > 1 {
            return
        }
        handleClickedRow(outlineView.clickedRow)
    }

    /// 处理单击行动作：兜底拦截不可选的待确认卷、已聚焦状态下重复点击顶节点以及点击本机多根目录子节点
    func handleClickedRow(_ row: Int) {
        guard row >= 0, row < outlineView.numberOfRows,
              let item = outlineView.item(atRow: row) else {
            return
        }

        if item is SidebarAllResultsItem {
            let targetPath = currentFocusedRoot
            if selectedPath != targetPath {
                selectedPath = targetPath
                directoryDelegate?.sidebarDidSelectDirectory(path: nil)
                syncAnchorAppearance()
            }
            return
        }

        if let locItem = item as? SidebarLocationItem {
            if locItem.needsConfirmationWithoutCache {
                navigationDelegate?.sidebarDidRequestManageIndexRules()
                return
            }
            emitLocationSelectionIfNeeded(for: locItem)
        }
    }

    // MARK: - Public API

    /// 更新上区「位置」分组快照及当前作用域锚点，不触发代理回调
    func updateLocations(
        _ snapshot: SidebarLocationsSnapshot,
        activeScope: SearchScope,
        showCounts: Bool
    ) {
        isUpdatingTree = true
        defer { isUpdatingTree = false }

        let newLocation = activeScope.location
        let newDirRoot = activeScope.focusedDirectoryRoot.flatMap { Self.normalizedOrNil($0) }
        let newSelectedPath = activeScope.directoryPath.flatMap { Self.normalizedOrNil($0) }
        let outlineReady = outlineView.numberOfRows > 0 && outlineView.isItemExpanded(locationsSectionItem)
        let scopeUnchanged = newLocation == activeLocation
            && newDirRoot == activeLocationDirectoryRoot
            && newSelectedPath == selectedPath
        // 用户主动停留在下区「全部目录」且作用域未变更时，被动的位置刷新不应把选区拉回上区位置行。
        let preserveAllResultsSelection = scopeUnchanged
            && hasDirectorySection
            && currentFocusedRoot == nil
            && newSelectedPath == nil
            && isAllResultsItemSelected

        // 快照、作用域与计数开关均无变化且大纲已展开时直接早退，避免无谓的视图重建。
        if outlineReady
            && snapshot == locationsSnapshot
            && showCounts == showLocationCounts
            && scopeUnchanged {
            return
        }

        // 仅计数/徽标/文案或选区变化且节点拓扑一致时，保留现有模型引用就地更新可见行，避免整树 reloadData()。
        if outlineReady
            && !locationsSnapshot.items.isEmpty
            && locationsSnapshot.hasSameStructure(as: snapshot) {
            for (existing, incoming) in zip(locationsSnapshot.items, snapshot.items) {
                existing.updateDisplayFields(from: incoming)
            }
            showLocationCounts = showCounts
            activeLocation = newLocation
            activeLocationDirectoryRoot = newDirRoot
            selectedPath = reconcileSelectedPath(preferredDirectoryPath: newSelectedPath)

            restoreLocationExpansion()
            let targetRow = targetSelectionRow(
                matchingDirectoryPath: selectedPath,
                preserveAllResultsSelection: preserveAllResultsSelection
            )
            if let targetRow, targetRow != outlineView.selectedRow {
                outlineView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
            }
            updateVisibleLocationCellsInPlace()
            return
        }

        locationsSnapshot = snapshot
        showLocationCounts = showCounts
        activeLocation = newLocation
        activeLocationDirectoryRoot = newDirRoot
        selectedPath = newSelectedPath

        reloadAndRestoreOutline(
            preferredDirectoryPath: selectedPath,
            preserveAllResultsSelection: preserveAllResultsSelection
        )
    }

    /// 更新下区「目录分布」聚合树；树为空时仅隐藏下区，上区「位置」保持可交互
    func updateDirectoryTree(
        _ tree: ResultDirectoryTree?,
        hasMore: Bool,
        focusedRoot: String?,
        activeDirectoryPath: String?
    ) {
        isUpdatingTree = true
        defer { isUpdatingTree = false }

        let normalizedFocused = focusedRoot.flatMap { Self.normalizedOrNil($0) }
        let normalizedActive = activeDirectoryPath.flatMap { Self.normalizedOrNil($0) }

        guard let tree = tree, !tree.rootNodes.isEmpty else {
            let defaultTitle = L("search.sidebar.allDirectories")
            if currentTree == nil
                && currentFocusedRoot == nil
                && selectedPath == normalizedActive
                && allResultsItem.count == 0
                && !allResultsItem.hasMore
                && allResultsTitle == defaultTitle
                && outlineView.numberOfRows > 0 {
                return
            }
            currentTree = nil
            currentHasMore = false
            currentFocusedRoot = nil
            selectedPath = normalizedActive
            allResultsItem.count = 0
            allResultsItem.hasMore = false
            allResultsTitle = defaultTitle
            reloadAndRestoreOutline(preferredDirectoryPath: normalizedActive)
            return
        }

        currentTree = tree
        currentHasMore = hasMore
        currentFocusedRoot = normalizedFocused
        allResultsItem.count = tree.totalMatchCount
        allResultsItem.hasMore = hasMore
        allResultsTitle = Self.displayTitle(forFocusedRoot: normalizedFocused)

        reloadAndRestoreOutline(preferredDirectoryPath: normalizedActive)
    }

    /// 仅清空下区「目录分布」分组，保留上区「位置」可见与交互态
    func clearDirectoryTree() {
        updateDirectoryTree(nil, hasMore: false, focusedRoot: nil, activeDirectoryPath: nil)
    }

    /// 选中下区顶节点（全部目录或当前聚焦根）并通知代理清除子目录精筛
    func selectAllResults() {
        guard hasDirectorySection else { return }
        let targetRow = outlineView.row(forItem: allResultsItem)
        guard targetRow >= 0 else { return }
        outlineView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
        outlineView.scrollRowToVisible(targetRow)
        notifySelectionChanged()
    }

    /// 静默清空目录精筛高亮，不触发代理回调，供外部深链接接力前清除残留目录筛选
    func clearDirectoryFilterSilently() {
        selectedPath = currentFocusedRoot
        let wasUpdating = isUpdatingTree
        isUpdatingTree = true
        defer { isUpdatingTree = wasUpdating }
        if let targetRow = preferredSelectionRow(matchingDirectoryPath: nil) {
            outlineView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
            outlineView.scrollRowToVisible(targetRow)
        }
        syncAnchorAppearance()
    }

    /// 编程式选中指定目录节点并触发范围过滤（支持命中单链折叠段内的祖先路径）
    func selectDirectory(path: String) {
        guard let tree = currentTree else { return }
        let normalized = VolumePath.normalize(path)

        outlineView.beginUpdates()
        outlineView.expandItem(directoriesSectionItem)
        expandAncestors(of: normalized, in: tree.rootNodes)
        outlineView.endUpdates()

        let previousPath = selectedPath
        if let row = row(matchingScopePath: normalized) {
            let wasUpdating = isUpdatingTree
            isUpdatingTree = true
            outlineView.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
            outlineView.scrollRowToVisible(row)
            isUpdatingTree = wasUpdating
        }
        selectedPath = normalized
        syncAnchorAppearance()
        if previousPath != normalized {
            directoryDelegate?.sidebarDidSelectDirectory(path: normalized)
        }
    }

    /// 判断指定位置行当前是否应呈现锚点强调态（蓝选区位于下区目录分布时维持上区激活位置辨识度）
    func isActiveLocationAnchor(for item: SidebarLocationItem) -> Bool {
        guard isSelectionInDirectorySection else { return false }

        if case .localRoot(let path) = item.kind {
            guard activeLocation == .localOnly, let activeRoot = activeLocationDirectoryRoot else {
                return false
            }
            return VolumePath.isSamePath(path, activeRoot)
        }

        if case .localOnly = item.kind {
            guard activeLocation == .localOnly else { return false }
            if let activeRoot = activeLocationDirectoryRoot, !item.children.isEmpty {
                let matchingChild = item.children.first { child in
                    if case .localRoot(let path) = child.kind {
                        return VolumePath.isSamePath(path, activeRoot)
                    }
                    return false
                }
                if matchingChild != nil && outlineView.isItemExpanded(item) {
                    return false
                }
            }
            return true
        }

        return item.location == activeLocation
    }

    /// 动态填充指定行的上下文菜单条目（由 NSMenuDelegate 与单元测试共同调用）
    func populateContextMenu(_ menu: NSMenu, forRow row: Int) {
        menu.removeAllItems()
        guard row >= 0, row < outlineView.numberOfRows,
              let item = outlineView.item(atRow: row) else {
            return
        }

        if let node = item as? DirectoryTreeNode {
            addDirectoryMenuItems(to: menu, path: node.fullPath, allowFocus: true)
            return
        }

        if let locItem = item as? SidebarLocationItem {
            switch locItem.kind {
            case .localRoot(let path):
                addDirectoryMenuItems(to: menu, path: path, allowFocus: true)
            case .localOnly:
                if let path = locItem.targetPath {
                    addDirectoryMenuItems(to: menu, path: path, allowFocus: true)
                }
            case .volume:
                if !locItem.isOffline, let path = locItem.targetPath {
                    addDirectoryMenuItems(to: menu, path: path, allowFocus: false)
                }
            case .all:
                break
            }
            return
        }

        if item is SidebarAllResultsItem, let focused = currentFocusedRoot {
            addDirectoryMenuItems(to: menu, path: focused, allowFocus: false)
        }
    }

    // MARK: - Notifications

    @objc private func onLanguageChanged() {
        locationsSectionItem.title = L("search.sidebar.section.locations")
        directoriesSectionItem.title = L("search.sidebar.section.directories")
        allResultsTitle = Self.displayTitle(forFocusedRoot: currentFocusedRoot)
        for item in locationsSnapshot.items {
            switch item.kind {
            case .all:
                item.title = L("search.sidebar.location.all")
            case .localOnly:
                item.title = L("search.sidebar.location.local")
            case .volume:
                if item.isOffline {
                    item.badgeText = L("search.sidebar.location.offlineBadge")
                } else if item.isSyncing {
                    item.badgeText = L("search.sidebar.location.syncing")
                }
            case .localRoot:
                break
            }
        }

        let wasUpdating = isUpdatingTree
        isUpdatingTree = true
        defer { isUpdatingTree = wasUpdating }
        if !locationsSnapshot.items.isEmpty
            && outlineView.numberOfRows > 0
            && outlineView.isItemExpanded(locationsSectionItem) {
            for r in 0..<outlineView.numberOfRows {
                guard let item = outlineView.item(atRow: r) else { continue }
                if let header = item as? SidebarSectionHeaderItem,
                   let cell = outlineView.view(atColumn: 0, row: r, makeIfNecessary: false) as? SidebarSectionHeaderCellView {
                    cell.configure(title: header.title)
                } else if let locItem = item as? SidebarLocationItem,
                          let cell = outlineView.view(atColumn: 0, row: r, makeIfNecessary: false) as? SidebarTreeCellView {
                    configureLocationCell(cell, with: locItem)
                } else if let allResults = item as? SidebarAllResultsItem,
                          let cell = outlineView.view(atColumn: 0, row: r, makeIfNecessary: false) as? SidebarTreeCellView {
                    let formatted = formatFileCount(UInt64(max(0, allResults.count)))
                    let countText = allResults.hasMore ? "\(formatted)+" : formatted
                    cell.configure(
                        title: allResultsTitle,
                        countText: countText,
                        icon: Self.allResultsIcon
                    )
                    cell.toolTip = currentFocusedRoot
                    cell.textField?.toolTip = currentFocusedRoot
                }
            }
            return
        }
        reloadAndRestoreOutline(
            preferredDirectoryPath: selectedPath,
            preserveAllResultsSelection: hasDirectorySection
                && currentFocusedRoot == nil
                && selectedPath == nil
                && isAllResultsItemSelected
        )
    }

    // MARK: - Context Menu Actions

    @objc private func contextFocusDirectory(_ sender: NSMenuItem) {
        guard let path = sender.representedObject as? String else { return }
        navigationDelegate?.sidebarDidRequestFocusDirectory(path: path)
    }

    @objc private func contextInsertInScope(_ sender: NSMenuItem) {
        guard let path = sender.representedObject as? String else { return }
        navigationDelegate?.sidebarDidRequestInsertInScope(path: path)
    }

    @objc private func contextRevealInFinder(_ sender: NSMenuItem) {
        guard let path = sender.representedObject as? String else { return }
        navigationDelegate?.sidebarDidRequestRevealInFinder(path: path)
    }

    // MARK: - Private Helpers

    private var isSelectionInDirectorySection: Bool {
        let row = outlineView.selectedRow
        guard row >= 0, row < outlineView.numberOfRows else { return false }
        let selectedItem = outlineView.item(atRow: row)
        return selectedItem is SidebarAllResultsItem || selectedItem is DirectoryTreeNode
    }

    private var isAllResultsItemSelected: Bool {
        let row = outlineView.selectedRow
        guard row >= 0, row < outlineView.numberOfRows else { return false }
        return outlineView.item(atRow: row) is SidebarAllResultsItem
    }

    private func targetSelectionRow(
        matchingDirectoryPath path: String?,
        preserveAllResultsSelection: Bool
    ) -> Int? {
        if preserveAllResultsSelection && hasDirectorySection {
            let row = outlineView.row(forItem: allResultsItem)
            if row >= 0 { return row }
        }
        return preferredSelectionRow(matchingDirectoryPath: path)
    }

    private func reloadAndRestoreOutline(
        preferredDirectoryPath: String?,
        preserveAllResultsSelection: Bool = false
    ) {
        outlineView.reloadData()

        outlineView.beginUpdates()
        outlineView.expandItem(locationsSectionItem)
        restoreLocationExpansion()
        if let tree = currentTree, !tree.rootNodes.isEmpty {
            outlineView.expandItem(directoriesSectionItem)
            restoreExpansion(for: tree.rootNodes)
        }
        outlineView.endUpdates()

        selectedPath = reconcileSelectedPath(preferredDirectoryPath: preferredDirectoryPath)

        if let targetRow = targetSelectionRow(
            matchingDirectoryPath: selectedPath,
            preserveAllResultsSelection: preserveAllResultsSelection
        ) {
            outlineView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
        }
        syncAnchorAppearance()
    }

    private func reconcileSelectedPath(preferredDirectoryPath: String?) -> String? {
        if let dirPath = preferredDirectoryPath, hasDirectorySection {
            if let focused = currentFocusedRoot,
               dirPath.caseInsensitiveCompare(focused) == .orderedSame {
                return focused
            } else if row(matchingScopePath: dirPath) != nil {
                return dirPath
            } else {
                return currentFocusedRoot
            }
        } else if !hasDirectorySection {
            return preferredDirectoryPath
        } else {
            return currentFocusedRoot
        }
    }

    private func updateVisibleLocationCellsInPlace() {
        for r in 0..<outlineView.numberOfRows {
            guard let locItem = outlineView.item(atRow: r) as? SidebarLocationItem,
                  let cell = outlineView.view(atColumn: 0, row: r, makeIfNecessary: false) as? SidebarTreeCellView else {
                continue
            }
            configureLocationCell(cell, with: locItem)
        }
    }

    private func configureLocationCell(_ cell: SidebarTreeCellView, with locItem: SidebarLocationItem) {
        let countText: String
        if showLocationCounts, let count = locItem.count {
            countText = formatFileCount(count)
        } else {
            countText = ""
        }
        cell.configure(
            title: locItem.title,
            countText: countText,
            icon: Self.cachedSymbol(named: locItem.iconName, description: locItem.title),
            badgeText: locItem.badgeText,
            isOffline: locItem.isOffline,
            isSyncing: locItem.isSyncing,
            isActiveAnchor: isActiveLocationAnchor(for: locItem)
        )
        cell.toolTip = locItem.targetPath
        cell.textField?.toolTip = locItem.targetPath
    }

    private func preferredSelectionRow(matchingDirectoryPath path: String?) -> Int? {
        if hasDirectorySection {
            if let path = path {
                if let focused = currentFocusedRoot,
                   path.caseInsensitiveCompare(focused) == .orderedSame {
                    let row = outlineView.row(forItem: allResultsItem)
                    if row >= 0 { return row }
                }
                if let matchedRow = row(matchingScopePath: path) {
                    return matchedRow
                }
            } else if currentFocusedRoot != nil {
                let row = outlineView.row(forItem: allResultsItem)
                if row >= 0 { return row }
            }
        }

        if let locRow = activeLocationRow() {
            return locRow
        }

        if hasDirectorySection {
            let row = outlineView.row(forItem: allResultsItem)
            return row >= 0 ? row : nil
        }

        return nil
    }

    private func activeLocationRow() -> Int? {
        if activeLocation == .localOnly, let activeRoot = activeLocationDirectoryRoot {
            for item in locationsSnapshot.items where item.kind == .localOnly {
                for child in item.children {
                    if case .localRoot(let path) = child.kind,
                       VolumePath.isSamePath(path, activeRoot) {
                        let row = outlineView.row(forItem: child)
                        if row >= 0 { return row }
                    }
                }
            }
        }

        if let matchingItem = locationsSnapshot.items.first(where: { $0.location == activeLocation }) {
            let row = outlineView.row(forItem: matchingItem)
            if row >= 0 { return row }
        }

        if let firstLocation = locationsSnapshot.items.first {
            let row = outlineView.row(forItem: firstLocation)
            if row >= 0 { return row }
        }

        return nil
    }

    private func restoreLocationExpansion() {
        for item in locationsSnapshot.items where !item.children.isEmpty {
            let shouldAutoExpand = item.location == activeLocation
                && activeLocationDirectoryRoot != nil
                && !collapsedLocationIds.contains(item.id)
            if expandedLocationIds.contains(item.id) || shouldAutoExpand {
                outlineView.expandItem(item)
            }
        }
    }

    private func restoreExpansion(for nodes: [DirectoryTreeNode]) {
        for node in nodes {
            if expandedPathSet.contains(node.fullPath) {
                outlineView.expandItem(node)
                restoreExpansion(for: node.children)
            }
        }
    }

    private func expandAncestors(of targetPath: String, in nodes: [DirectoryTreeNode]) {
        for node in nodes {
            if node.fullPath == targetPath {
                return
            }
            if ResultDirectoryTree.isContained(targetPath, inDirectory: node.fullPath) {
                outlineView.expandItem(node)
                expandedPathSet.insert(node.fullPath)
                expandAncestors(of: targetPath, in: node.children)
            }
        }
    }

    private func row(forPath path: String) -> Int? {
        for r in 0..<outlineView.numberOfRows {
            if let node = outlineView.item(atRow: r) as? DirectoryTreeNode, node.fullPath == path {
                return r
            }
        }
        return nil
    }

    /// 查找精确匹配目录行，或当目标路径落在单链折叠段内时返回承载该折叠段的唯一节点行
    private func row(matchingScopePath path: String) -> Int? {
        if let exact = row(forPath: path) {
            return exact
        }
        var candidates: [Int] = []
        for r in 0..<outlineView.numberOfRows {
            guard let node = outlineView.item(atRow: r) as? DirectoryTreeNode else { continue }
            if ResultDirectoryTree.isContained(node.fullPath, inDirectory: path) {
                let parentContained = node.parent.map {
                    ResultDirectoryTree.isContained($0.fullPath, inDirectory: path)
                } ?? false
                if !parentContained {
                    candidates.append(r)
                }
            }
        }
        return candidates.count == 1 ? candidates[0] : nil
    }

    private func notifySelectionChanged() {
        let row = outlineView.selectedRow
        guard row >= 0, row < outlineView.numberOfRows,
              let item = outlineView.item(atRow: row) else {
            return
        }

        if let locItem = item as? SidebarLocationItem {
            if locItem.needsConfirmationWithoutCache {
                navigationDelegate?.sidebarDidRequestManageIndexRules()
                return
            }
            emitLocationSelectionIfNeeded(for: locItem)
            syncAnchorAppearance()
            return
        }

        if item is SidebarAllResultsItem {
            let targetPath = currentFocusedRoot
            if selectedPath != targetPath {
                selectedPath = targetPath
                directoryDelegate?.sidebarDidSelectDirectory(path: nil)
            }
            syncAnchorAppearance()
            return
        }

        if let node = item as? DirectoryTreeNode {
            if selectedPath != node.fullPath {
                selectedPath = node.fullPath
                directoryDelegate?.sidebarDidSelectDirectory(path: node.fullPath)
            }
            syncAnchorAppearance()
        }
    }

    private func emitLocationSelectionIfNeeded(for item: SidebarLocationItem) {
        let preferredDirectory: String?
        if case .localRoot(let path) = item.kind {
            preferredDirectory = path
        } else {
            preferredDirectory = nil
        }

        let isSameSelection = item.location == activeLocation
            && preferredDirectory == activeLocationDirectoryRoot
            && selectedPath == preferredDirectory
        guard !isSameSelection else { return }

        activeLocation = item.location
        activeLocationDirectoryRoot = preferredDirectory
        selectedPath = preferredDirectory

        let displayName: String? = item.kind == .all ? nil : item.title
        navigationDelegate?.sidebarDidSelectLocation(
            item.location,
            displayName: displayName,
            preferredDirectoryPath: preferredDirectory
        )
    }

    private func syncAnchorAppearance() {
        for r in 0..<outlineView.numberOfRows {
            guard let locItem = outlineView.item(atRow: r) as? SidebarLocationItem,
                  let cell = outlineView.view(atColumn: 0, row: r, makeIfNecessary: false) as? SidebarTreeCellView else {
                continue
            }
            cell.setActiveAnchor(isActiveLocationAnchor(for: locItem))
        }
    }

    private func addDirectoryMenuItems(to menu: NSMenu, path: String, allowFocus: Bool) {
        if allowFocus {
            let focusItem = NSMenuItem(
                title: L("search.sidebar.directoryMenu.focusDirectory"),
                action: #selector(contextFocusDirectory(_:)),
                keyEquivalent: ""
            )
            focusItem.target = self
            focusItem.representedObject = path
            menu.addItem(focusItem)
        }

        let insertInItem = NSMenuItem(
            title: L("search.sidebar.directoryMenu.insertIn"),
            action: #selector(contextInsertInScope(_:)),
            keyEquivalent: ""
        )
        insertInItem.target = self
        insertInItem.representedObject = path
        menu.addItem(insertInItem)

        menu.addItem(.separator())

        let revealItem = NSMenuItem(
            title: L("search.sidebar.locationMenu.revealInFinder"),
            action: #selector(contextRevealInFinder(_:)),
            keyEquivalent: ""
        )
        revealItem.target = self
        revealItem.representedObject = path
        menu.addItem(revealItem)
    }

    private static func normalizedOrNil(_ path: String) -> String? {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let normalized = VolumePath.normalize(trimmed)
        return normalized.isEmpty ? nil : normalized
    }

    private static func displayTitle(forFocusedRoot focusedRoot: String?) -> String {
        guard let focusedRoot = focusedRoot else {
            return L("search.sidebar.allDirectories")
        }
        return SidebarLocationsSnapshot.displayName(forPath: focusedRoot)
    }

    private static func cachedSymbol(named name: String, description: String) -> NSImage? {
        if let existing = symbolCache[name] {
            return existing
        }
        guard let image = NSImage(systemSymbolName: name, accessibilityDescription: description) else {
            return nil
        }
        symbolCache[name] = image
        return image
    }
}

// MARK: - NSMenuDelegate

extension SidebarTreeViewController: NSMenuDelegate {
    func menuNeedsUpdate(_ menu: NSMenu) {
        populateContextMenu(menu, forRow: outlineView.clickedRow)
    }
}

// MARK: - NSOutlineViewDataSource

extension SidebarTreeViewController: NSOutlineViewDataSource {
    func outlineView(_ outlineView: NSOutlineView, numberOfChildrenOfItem item: Any?) -> Int {
        if item == nil {
            return hasDirectorySection ? 2 : 1
        }
        if let header = item as? SidebarSectionHeaderItem {
            switch header.kind {
            case .locations:
                return locationsSnapshot.items.count
            case .directories:
                guard let tree = currentTree, !tree.rootNodes.isEmpty else { return 0 }
                return 1 + tree.rootNodes.count
            }
        }
        if let locItem = item as? SidebarLocationItem {
            return locItem.children.count
        }
        if let node = item as? DirectoryTreeNode {
            return node.children.count
        }
        return 0
    }

    func outlineView(_ outlineView: NSOutlineView, isItemExpandable item: Any) -> Bool {
        if item is SidebarSectionHeaderItem {
            return true
        }
        if let locItem = item as? SidebarLocationItem {
            return !locItem.children.isEmpty
        }
        if let node = item as? DirectoryTreeNode {
            return !node.children.isEmpty
        }
        return false
    }

    func outlineView(_ outlineView: NSOutlineView, child index: Int, ofItem item: Any?) -> Any {
        if item == nil {
            return index == 0 ? locationsSectionItem : directoriesSectionItem
        }
        if let header = item as? SidebarSectionHeaderItem {
            switch header.kind {
            case .locations:
                return locationsSnapshot.items[index]
            case .directories:
                if index == 0 {
                    return allResultsItem
                }
                guard let tree = currentTree, tree.rootNodes.indices.contains(index - 1) else {
                    return DirectoryTreeNode(component: "", fullPath: "")
                }
                return tree.rootNodes[index - 1]
            }
        }
        if let locItem = item as? SidebarLocationItem {
            return locItem.children[index]
        }
        if let node = item as? DirectoryTreeNode {
            guard node.children.indices.contains(index) else {
                return DirectoryTreeNode(component: "", fullPath: "")
            }
            return node.children[index]
        }
        fatalError("未知侧边栏节点类型")
    }
}

// MARK: - NSOutlineViewDelegate

extension SidebarTreeViewController: NSOutlineViewDelegate {
    func outlineView(_ outlineView: NSOutlineView, isGroupItem item: Any) -> Bool {
        item is SidebarSectionHeaderItem
    }

    func outlineView(_ outlineView: NSOutlineView, shouldSelectItem item: Any) -> Bool {
        if item is SidebarSectionHeaderItem {
            return false
        }
        if let locItem = item as? SidebarLocationItem, locItem.needsConfirmationWithoutCache {
            return false
        }
        return true
    }

    func outlineView(_ outlineView: NSOutlineView, shouldShowOutlineCellForItem item: Any) -> Bool {
        !(item is SidebarSectionHeaderItem)
    }

    func outlineView(_ outlineView: NSOutlineView, heightOfRowByItem item: Any) -> CGFloat {
        item is SidebarSectionHeaderItem ? 22 : 24
    }

    func outlineView(_ outlineView: NSOutlineView, viewFor tableColumn: NSTableColumn?, item: Any) -> NSView? {
        if let header = item as? SidebarSectionHeaderItem {
            let cell = outlineView.makeView(withIdentifier: .sidebarSectionHeaderCell, owner: nil)
                as? SidebarSectionHeaderCellView ?? SidebarSectionHeaderCellView()
            cell.identifier = .sidebarSectionHeaderCell
            cell.configure(title: header.title)
            return cell
        }

        let cell = outlineView.makeView(withIdentifier: .sidebarCell, owner: nil)
            as? SidebarTreeCellView ?? SidebarTreeCellView()
        cell.identifier = .sidebarCell

        if let locItem = item as? SidebarLocationItem {
            configureLocationCell(cell, with: locItem)
            return cell
        }

        if let allResults = item as? SidebarAllResultsItem {
            let formatted = formatFileCount(UInt64(max(0, allResults.count)))
            let countText = allResults.hasMore ? "\(formatted)+" : formatted
            cell.configure(
                title: allResultsTitle,
                countText: countText,
                icon: Self.allResultsIcon
            )
            cell.toolTip = currentFocusedRoot
            cell.textField?.toolTip = currentFocusedRoot
            return cell
        }

        if let node = item as? DirectoryTreeNode {
            cell.configure(
                title: node.component,
                countText: formatFileCount(UInt64(max(0, node.recursiveMatchCount))),
                icon: Self.folderIcon
            )
            cell.toolTip = node.fullPath
            cell.textField?.toolTip = node.fullPath
            return cell
        }

        return nil
    }

    func outlineViewSelectionDidChange(_ notification: Notification) {
        guard !isUpdatingTree else { return }
        notifySelectionChanged()
    }

    func outlineViewItemDidExpand(_ notification: Notification) {
        guard !isUpdatingTree else { return }
        if let node = notification.userInfo?["NSObject"] as? DirectoryTreeNode {
            expandedPathSet.insert(node.fullPath)
            return
        }
        if let locItem = notification.userInfo?["NSObject"] as? SidebarLocationItem {
            expandedLocationIds.insert(locItem.id)
            collapsedLocationIds.remove(locItem.id)
            syncAnchorAppearance()
        }
    }

    func outlineViewItemDidCollapse(_ notification: Notification) {
        guard !isUpdatingTree else { return }
        if let locItem = notification.userInfo?["NSObject"] as? SidebarLocationItem {
            expandedLocationIds.remove(locItem.id)
            collapsedLocationIds.insert(locItem.id)
            syncAnchorAppearance()
            return
        }
        if let node = notification.userInfo?["NSObject"] as? DirectoryTreeNode {
            expandedPathSet.remove(node.fullPath)
            // 若当前选中项随着父目录折叠变为不可见，将选区收拢至被折叠的父目录或顶节点（避免落在分组标题行）
            if outlineView.selectedRow < 0 {
                if let parentRow = row(forPath: node.fullPath) {
                    outlineView.selectRowIndexes(IndexSet(integer: parentRow), byExtendingSelection: false)
                } else if let fallbackRow = preferredSelectionRow(matchingDirectoryPath: nil) {
                    outlineView.selectRowIndexes(IndexSet(integer: fallbackRow), byExtendingSelection: false)
                }
            }
        }
    }
}

// MARK: - SidebarOutlineView

/// 原生 AppKit 侧边栏树视图，支持前台即时单次点击响应与披露按钮复用池。
///
/// 在 macOS 27.x 上 AppKit 内部 `_makeOutlineControl` 会向默认通知中心注册强捕获披露按钮的观察者，
/// 若每次 `reloadData()` 或折叠行后丢弃披露按钮，会迫使系统反复新建并永久驻留按钮及其约束/手势开销。
/// 通过拦截 `disclosureButtonIdentifier` 的回收与复用，将披露按钮数量严格封顶在单屏可见可展开行数内。
final class SidebarOutlineView: NSOutlineView {
    /// 故意不设上限淘汰：被系统通知中心强持有的披露按钮丢弃后也无法释放，只会触发新的永久分配。
    private var disclosureButtonPool: [NSView] = []
    private var disclosureButtonPoolIds: Set<ObjectIdentifier> = []
    private(set) var disclosureButtonCreationCount = 0
    private(set) var reloadDataCallCount = 0

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool {
        true
    }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 {
            window?.cancelOperation(nil)
            return
        }
        super.keyDown(with: event)
    }

    override func reloadData() {
        reloadDataCallCount += 1
        reclaimVisibleDisclosureButtons()
        super.reloadData()
    }

    override func didRemove(_ rowView: NSTableRowView, forRow row: Int) {
        super.didRemove(rowView, forRow: row)
        reclaimDisclosureButton(from: rowView)
    }

    override func makeView(withIdentifier identifier: NSUserInterfaceItemIdentifier, owner: Any?) -> NSView? {
        if identifier == NSOutlineView.disclosureButtonIdentifier {
            while let recycled = disclosureButtonPool.popLast() {
                disclosureButtonPoolIds.remove(ObjectIdentifier(recycled))
                if recycled.superview == nil {
                    recycled.isHidden = false
                    recycled.alphaValue = 1.0
                    return recycled
                }
            }
            let created = super.makeView(withIdentifier: identifier, owner: owner)
            if let created {
                if created.identifier == nil {
                    created.identifier = identifier
                }
                disclosureButtonCreationCount += 1
            }
            return created
        }
        return super.makeView(withIdentifier: identifier, owner: owner)
    }

    private func reclaimVisibleDisclosureButtons() {
        enumerateAvailableRowViews { [weak self] rowView, _ in
            self?.reclaimDisclosureButton(from: rowView)
        }
    }

    private func reclaimDisclosureButton(from rowView: NSTableRowView) {
        for subview in Array(rowView.subviews) where subview.identifier == NSOutlineView.disclosureButtonIdentifier {
            subview.removeFromSuperview()
            if disclosureButtonPoolIds.insert(ObjectIdentifier(subview)).inserted {
                disclosureButtonPool.append(subview)
            }
        }
    }
}

// MARK: - SidebarSectionHeaderCellView

/// 侧边栏分组标题行单元格（位置 / 目录分布）
final class SidebarSectionHeaderCellView: NSTableCellView {
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupViews()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setupViews()
    }

    private func setupViews() {
        let label = NSTextField(labelWithString: "")
        label.translatesAutoresizingMaskIntoConstraints = false
        label.font = .systemFont(ofSize: 11, weight: .semibold)
        label.textColor = .secondaryLabelColor
        label.lineBreakMode = .byTruncatingTail
        label.isEditable = false
        label.isBezeled = false
        label.drawsBackground = false
        addSubview(label)
        self.textField = label

        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            label.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -6),
            label.centerYAnchor.constraint(equalTo: centerYAnchor, constant: 1),
        ])
    }

    func configure(title: String) {
        textField?.stringValue = title
    }
}

// MARK: - SidebarTreeCellView

/// 侧边栏通用行单元格，支持图标着色、状态胶囊（离线 / 同步中）、千分位/截断计数与锚点强调态
final class SidebarTreeCellView: NSTableCellView {
    let iconImageView = NSImageView()
    let countBadgeLabel = NSTextField(labelWithString: "")
    let badgePillView = NSView()
    let badgePillLabel = NSTextField(labelWithString: "")

    private let trailingStack = NSStackView()
    private(set) var isOffline = false
    private(set) var isSyncing = false
    private(set) var isActiveAnchor = false

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupViews()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setupViews()
    }

    private func setupViews() {
        iconImageView.translatesAutoresizingMaskIntoConstraints = false
        iconImageView.imageScaling = .scaleProportionallyUpOrDown
        addSubview(iconImageView)
        self.imageView = iconImageView

        let label = NSTextField(labelWithString: "")
        label.translatesAutoresizingMaskIntoConstraints = false
        label.font = .systemFont(ofSize: 13)
        label.lineBreakMode = .byTruncatingTail
        label.maximumNumberOfLines = 1
        label.cell?.wraps = false
        label.cell?.isScrollable = false
        label.isEditable = false
        label.isBezeled = false
        label.drawsBackground = false
        addSubview(label)
        self.textField = label

        badgePillView.translatesAutoresizingMaskIntoConstraints = false
        badgePillView.wantsLayer = true
        badgePillView.layer?.cornerRadius = 7
        badgePillView.setContentHuggingPriority(.required, for: .horizontal)
        badgePillView.setContentCompressionResistancePriority(.required, for: .horizontal)

        badgePillLabel.translatesAutoresizingMaskIntoConstraints = false
        badgePillLabel.font = .systemFont(ofSize: 10, weight: .medium)
        badgePillLabel.alignment = .center
        badgePillLabel.lineBreakMode = .byClipping
        badgePillLabel.setContentHuggingPriority(.required, for: .horizontal)
        badgePillLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        badgePillView.addSubview(badgePillLabel)

        NSLayoutConstraint.activate([
            badgePillLabel.leadingAnchor.constraint(equalTo: badgePillView.leadingAnchor, constant: 5),
            badgePillLabel.trailingAnchor.constraint(equalTo: badgePillView.trailingAnchor, constant: -5),
            badgePillLabel.topAnchor.constraint(equalTo: badgePillView.topAnchor, constant: 1),
            badgePillLabel.bottomAnchor.constraint(equalTo: badgePillView.bottomAnchor, constant: -1),
        ])

        countBadgeLabel.translatesAutoresizingMaskIntoConstraints = false
        countBadgeLabel.font = .monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        countBadgeLabel.alignment = .right
        countBadgeLabel.textColor = .secondaryLabelColor
        countBadgeLabel.setContentHuggingPriority(.required, for: .horizontal)
        countBadgeLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        trailingStack.translatesAutoresizingMaskIntoConstraints = false
        trailingStack.orientation = .horizontal
        trailingStack.alignment = .centerY
        trailingStack.spacing = 5
        trailingStack.addArrangedSubview(badgePillView)
        trailingStack.addArrangedSubview(countBadgeLabel)
        trailingStack.setContentHuggingPriority(.required, for: .horizontal)
        trailingStack.setContentCompressionResistancePriority(.required, for: .horizontal)
        addSubview(trailingStack)

        NSLayoutConstraint.activate([
            iconImageView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            iconImageView.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconImageView.widthAnchor.constraint(equalToConstant: 16),
            iconImageView.heightAnchor.constraint(equalToConstant: 16),

            label.leadingAnchor.constraint(equalTo: iconImageView.trailingAnchor, constant: 6),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
            label.trailingAnchor.constraint(lessThanOrEqualTo: trailingStack.leadingAnchor, constant: -6),

            trailingStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            trailingStack.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    func configure(
        title: String,
        countText: String,
        icon: NSImage?,
        badgeText: String? = nil,
        isOffline: Bool = false,
        isSyncing: Bool = false,
        isActiveAnchor: Bool = false
    ) {
        self.isOffline = isOffline
        self.isSyncing = isSyncing
        self.isActiveAnchor = isActiveAnchor

        textField?.stringValue = title
        countBadgeLabel.stringValue = countText
        countBadgeLabel.isHidden = countText.isEmpty
        imageView?.image = icon

        if let badgeText = badgeText, !badgeText.isEmpty {
            badgePillLabel.stringValue = badgeText
            badgePillView.isHidden = false
        } else {
            badgePillLabel.stringValue = ""
            badgePillView.isHidden = true
        }

        updateAppearance()
    }

    func setActiveAnchor(_ active: Bool) {
        guard isActiveAnchor != active else { return }
        isActiveAnchor = active
        updateAppearance()
    }

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet {
            guard oldValue != backgroundStyle else { return }
            updateAppearance()
        }
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateAppearance()
    }

    private func updateAppearance() {
        let isSelected = backgroundStyle == .emphasized
        let useAnchorStyle = !isSelected && isActiveAnchor

        textField?.font = .systemFont(ofSize: 13, weight: useAnchorStyle ? .semibold : .regular)

        let pillFillColor: NSColor
        if isSelected {
            textField?.textColor = AppearanceTokens.selectedForegroundColor()
            iconImageView.contentTintColor = AppearanceTokens.selectedForegroundColor()
            countBadgeLabel.textColor = AppearanceTokens.selectedForegroundColor(alpha: 0.82)
            badgePillLabel.textColor = AppearanceTokens.selectedForegroundColor(alpha: 0.92)
            pillFillColor = AppearanceTokens.sidebarSelectedBadgeFill()
        } else {
            textField?.textColor = isOffline ? .secondaryLabelColor : .labelColor
            iconImageView.contentTintColor = useAnchorStyle
                ? .controlAccentColor
                : (isOffline ? .tertiaryLabelColor : .secondaryLabelColor)
            countBadgeLabel.textColor = .secondaryLabelColor
            if isSyncing {
                badgePillLabel.textColor = .controlAccentColor
                pillFillColor = AppearanceTokens.dynamic(.controlAccentColor, alpha: 0.14)
            } else {
                badgePillLabel.textColor = .secondaryLabelColor
                pillFillColor = AppearanceTokens.dynamic(.secondaryLabelColor, alpha: 0.14)
            }
        }
        withEffectiveDrawingAppearance { _ in
            badgePillView.layer?.backgroundColor = pillFillColor.cgColor
        }
    }
}

// MARK: - Identifiers

extension NSUserInterfaceItemIdentifier {
    static let sidebarCell = NSUserInterfaceItemIdentifier("SidebarTreeCell")
    static let sidebarSectionHeaderCell = NSUserInterfaceItemIdentifier("SidebarSectionHeaderCell")
    static let sidebarColumn = NSUserInterfaceItemIdentifier("SidebarColumn")
}
