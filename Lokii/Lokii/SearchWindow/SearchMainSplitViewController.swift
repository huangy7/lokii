import Cocoa

// MARK: - SearchMainSplitViewControllerDelegate

/// 主分栏视图中介协调器代理协议（仅包含真正需要跨左右两栏协调的事件）
protocol SearchMainSplitViewControllerDelegate: AnyObject {
    /// 左侧目录作用域本地切片或静默退回引起主列表可见结果数变化时回调
    func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?)
    /// 基准结果已截断或排序偏离时，点击子目录请求后端定向重查
    func searchMainSplitViewDidRequestScopedDirectoryQuery(directory: String)
    /// 冻结子树退回顶节点且当前排序与基准排序不一致时，请求后端重新拉取基准结果
    func searchMainSplitViewDidRequestExitSubdirectoryToBase()
    /// 检索结果条目被移入废纸篓或删除回调
    func searchMainSplitViewDidTrashItems(paths: Set<String>, remainingCount: Int)
    /// 用户切换需全量索引重排的列排序方式时回调（大小/修改日期/创建日期）
    func searchMainSplitViewDidChangeServerSort(_ sort: FfiSearchSort)
    /// 用户切换回客户端本地排序列（名称/路径/扩展名）时回调
    func searchMainSplitViewDidSwitchToClientSort()
}

extension SearchMainSplitViewControllerDelegate {
    func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?) {}
    func searchMainSplitViewDidRequestScopedDirectoryQuery(directory: String) {}
    func searchMainSplitViewDidRequestExitSubdirectoryToBase() {}
    func searchMainSplitViewDidTrashItems(paths: Set<String>, remainingCount: Int) {}
    func searchMainSplitViewDidChangeServerSort(_ sort: FfiSearchSort) {}
    func searchMainSplitViewDidSwitchToClientSort() {}
}

// MARK: - Standalone Scope Authority

/// 脱离完整 `SearchSession` 单独实例化分栏控制器时使用的内置作用域存储（仅供隔离单测使用）
private final class StandaloneScopeAuthority: SearchScopeAuthority {
    private(set) var scope: SearchScope = .all

    func syncScope(_ scope: SearchScope) {
        self.scope = scope
    }

    @discardableResult
    func setDirectoryScope(_ path: String?) -> Bool {
        let normalized = path.map(SearchScope.normalizePath).flatMap { $0.isEmpty ? nil : $0 }
        let nextDirectory = normalized ?? scope.focusedDirectoryRoot
        guard nextDirectory != scope.directoryPath else { return false }
        scope.directoryPath = nextDirectory
        return true
    }
}

// MARK: - SearchMainSplitViewController

/// 原生 AppKit 双栏分栏容器控制器与单向中介协调器
///
/// 仅承载左侧目录聚合树与右侧结果列表的容器装配、两级基准/冻结子树状态机与本地切片过滤；
/// 位置导航与单条结果动作分别由 `SidebarNavigationDelegate` 和 `SearchResultsSurfaceDelegate` 直达宿主窗口。
final class SearchMainSplitViewController: NSSplitViewController {
    /// 基准未切片状态的不可变分组快照，保证基准结果、分页状态、目录树与排序来源同生共灭
    struct BaseSnapshot {
        var results: [FfiSearchResult] = []
        var hasMore: Bool = false
        var tree: ResultDirectoryTree? = nil
        var sort: FfiSearchSort = .relevance
        /// `results` 实际覆盖的归一化目录路径（与 `activeScope.normalizedFocusedRoot` 同语义）
        var directoryPath: String? = nil
        var treeRootPrefix: String? = nil
    }

    /// 互斥的结果更新语义类型，杜绝调用方通过零散布尔组合构造非法状态跃迁
    enum ResultUpdateKind {
        case clear(
            scope: SearchScope,
            treeRootPrefix: String? = nil,
            activeServerSort: FfiSearchSort = .relevance,
            deferTreeBuild: Bool = false
        )
        case base(
            scope: SearchScope,
            tree: ResultDirectoryTree?,
            treeRootPrefix: String?,
            deferTreeBuild: Bool = false,
            resultsAlreadyScoped: Bool = false,
            autoSelectFirstRow: Bool = false,
            activeServerSort: FfiSearchSort = .relevance,
            preferredSelectionPath: String? = nil
        )
        case basePagination(
            scope: SearchScope,
            tree: ResultDirectoryTree?,
            treeRootPrefix: String?,
            deferTreeBuild: Bool = false,
            resultsAlreadyScoped: Bool = false
        )
        case subdirectoryFill(
            scope: SearchScope,
            autoSelectFirstRow: Bool = false,
            activeServerSort: FfiSearchSort = .relevance,
            preferredSelectionPath: String? = nil
        )
        case subdirectoryPagination(
            scope: SearchScope
        )
    }

    weak var delegate: SearchMainSplitViewControllerDelegate?

    let sidebarTreeViewController: SidebarTreeViewController
    let searchResultsViewController: SearchResultsViewController

    let sidebarSplitViewItem: NSSplitViewItem
    let contentSplitViewItem: NSSplitViewItem

    private let scopeAuthority: SearchScopeAuthority
    private let standaloneScopeAuthority: StandaloneScopeAuthority?

    private(set) var rawResults: [FfiSearchResult] = []
    private var baseSnapshot = BaseSnapshot()
    var baseResults: [FfiSearchResult] { baseSnapshot.results }
    var baseHasMore: Bool { baseSnapshot.hasMore }
    var baseTree: ResultDirectoryTree? { baseSnapshot.tree }
    var baseSort: FfiSearchSort { baseSnapshot.sort }
    var baseDirectoryPath: String? { baseSnapshot.directoryPath }
    var currentTreeRootPrefix: String? { baseSnapshot.treeRootPrefix }
    var activeScope: SearchScope { scopeAuthority.scope }
    private(set) var isTreeFrozen: Bool = false
    private(set) var currentHasMore: Bool = false
    private(set) var currentSort: FfiSearchSort = .relevance
    private var isUpdatingSearchResults = false
    private var isDirectoryTreeDirty = false
    private var autoSelectFirstResult = false
    private var usesServerSortOrder = false

    /// 当前是否需要立即维护左侧目录聚合树（仅在侧边栏展开或存在生效目录过滤时为 true）
    var needsDirectoryTree: Bool {
        !isSidebarCollapsed || activeScope.directoryPath != nil
    }

    /// 冻结态退回顶节点时，是否可以直接复用 `baseResults` 而无需重新请求后端
    var canRestoreBaseSilently: Bool {
        isTreeFrozen
            && currentSort == baseSort
            && baseDirectoryPath == activeScope.normalizedFocusedRoot
    }

    private func withSuppressedCallbacks(_ body: () -> Void) {
        let wasUpdating = isUpdatingSearchResults
        isUpdatingSearchResults = true
        defer { isUpdatingSearchResults = wasUpdating }
        body()
    }

    // MARK: - Initialization

    init(
        sidebarTreeViewController: SidebarTreeViewController = SidebarTreeViewController(),
        searchResultsViewController: SearchResultsViewController = SearchResultsViewController(),
        scopeAuthority: SearchScopeAuthority? = nil
    ) {
        self.sidebarTreeViewController = sidebarTreeViewController
        self.searchResultsViewController = searchResultsViewController
        if let scopeAuthority {
            self.scopeAuthority = scopeAuthority
            self.standaloneScopeAuthority = nil
        } else {
            let standalone = StandaloneScopeAuthority()
            self.scopeAuthority = standalone
            self.standaloneScopeAuthority = standalone
        }

        let sidebarItem = NSSplitViewItem(sidebarWithViewController: sidebarTreeViewController)
        sidebarItem.minimumThickness = 180
        sidebarItem.maximumThickness = 320
        sidebarItem.holdingPriority = NSLayoutConstraint.Priority(260)
        sidebarItem.canCollapse = true
        sidebarItem.isCollapsed = true
        self.sidebarSplitViewItem = sidebarItem

        let contentItem = NSSplitViewItem(contentListWithViewController: searchResultsViewController)
        contentItem.minimumThickness = 460
        contentItem.holdingPriority = NSLayoutConstraint.Priority(200)
        contentItem.canCollapse = false
        self.contentSplitViewItem = contentItem

        super.init(nibName: nil, bundle: nil)

        addSplitViewItem(sidebarItem)
        addSplitViewItem(contentItem)

        sidebarTreeViewController.directoryDelegate = self
        searchResultsViewController.splitDelegate = self
        searchResultsViewController.handlesServerSortRemotely = true
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    // MARK: - Lifecycle

    override func viewDidLoad() {
        super.viewDidLoad()
        splitView.isVertical = true
        splitView.dividerStyle = .thin
    }

    // MARK: - Panel Collapse & Visibility Control

    var isSidebarCollapsed: Bool {
        get {
            sidebarSplitViewItem.isCollapsed
        }
        set {
            sidebarSplitViewItem.animator().isCollapsed = newValue
            if !newValue {
                ensureDirectoryTreeBuiltIfNeeded()
            }
        }
    }

    func toggleSidebar() {
        toggleSidebar(nil)
    }

    override func toggleSidebar(_ sender: Any?) {
        super.toggleSidebar(sender)
        if !isSidebarCollapsed {
            ensureDirectoryTreeBuiltIfNeeded()
        }
    }

    override func splitViewDidResizeSubviews(_ notification: Notification) {
        super.splitViewDidResizeSubviews(notification)
        if !isSidebarCollapsed {
            ensureDirectoryTreeBuiltIfNeeded()
        }
    }

    private func ensureDirectoryTreeBuiltIfNeeded() {
        guard isDirectoryTreeDirty else { return }
        isDirectoryTreeDirty = false
        let tree: ResultDirectoryTree? = baseSnapshot.results.isEmpty
            ? nil
            : ResultDirectoryTree.build(from: baseSnapshot.results, rootPrefix: baseSnapshot.treeRootPrefix)
        baseSnapshot.tree = tree
        withSuppressedCallbacks {
            sidebarTreeViewController.updateDirectoryTree(
                tree,
                hasMore: baseSnapshot.hasMore,
                focusedRoot: activeScope.focusedDirectoryRoot,
                activeDirectoryPath: activeScope.directoryPath
            )
        }
    }

    // MARK: - Mediator Public API

    /// 更新左侧上区「位置」分组快照与激活作用域锚点，不触发代理回调
    func updateLocations(
        _ snapshot: SidebarLocationsSnapshot,
        activeScope: SearchScope,
        showCounts: Bool
    ) {
        withSuppressedCallbacks {
            standaloneScopeAuthority?.syncScope(activeScope)
            sidebarTreeViewController.updateLocations(
                snapshot,
                activeScope: activeScope,
                showCounts: showCounts
            )
        }
    }

    /// 派发并同步最新的检索结果集、截断状态、聚合树与作用域状态。
    /// 本入口严格不回吐 `searchMainSplitViewDidFilterResults`，杜绝同步重入回声。
    func applyResults(
        _ results: [FfiSearchResult],
        hasMore: Bool = false,
        kind: ResultUpdateKind
    ) {
        withSuppressedCallbacks {
            switch kind {
            case let .clear(scope, treeRootPrefix, activeServerSort, deferTreeBuild):
                let serverSorted = (activeServerSort != .relevance)
                standaloneScopeAuthority?.syncScope(scope)
                self.rawResults = []
                self.currentHasMore = false
                self.currentSort = activeServerSort
                self.autoSelectFirstResult = false
                self.usesServerSortOrder = serverSorted
                self.baseSnapshot = BaseSnapshot(
                    results: [],
                    hasMore: false,
                    tree: nil,
                    sort: activeServerSort,
                    directoryPath: scope.normalizedFocusedRoot,
                    treeRootPrefix: treeRootPrefix
                )
                self.isTreeFrozen = false
                syncBaseTree(
                    nil,
                    hasMore: false,
                    scope: scope,
                    deferTreeBuild: deferTreeBuild
                )
                renderResultsList(
                    [],
                    activeDirectory: scope.directoryPath,
                    preserveSelection: false,
                    autoSelectFirstRow: false,
                    preserveSortDescriptors: serverSorted,
                    skipLocalSort: serverSorted,
                    activeServerSort: activeServerSort,
                    notifyFilterChanged: false
                )

            case let .subdirectoryFill(scope, autoSelectFirstRow, activeServerSort, preferredSelectionPath):
                let serverSorted = (activeServerSort != .relevance)
                standaloneScopeAuthority?.syncScope(scope)
                self.rawResults = results
                self.currentHasMore = hasMore
                self.currentSort = activeServerSort
                self.autoSelectFirstResult = autoSelectFirstRow
                self.usesServerSortOrder = serverSorted
                self.isTreeFrozen = true
                renderResultsList(
                    results,
                    activeDirectory: scope.directoryPath,
                    preserveSelection: false,
                    autoSelectFirstRow: autoSelectFirstRow,
                    preserveSortDescriptors: serverSorted,
                    skipLocalSort: serverSorted,
                    activeServerSort: activeServerSort,
                    preferredSelectionPath: preferredSelectionPath,
                    preserveScrollOrigin: false,
                    notifyFilterChanged: false
                )

            case let .subdirectoryPagination(scope):
                standaloneScopeAuthority?.syncScope(scope)
                self.rawResults = results
                self.currentHasMore = hasMore
                self.autoSelectFirstResult = false
                self.isTreeFrozen = true
                renderResultsList(
                    results,
                    activeDirectory: scope.directoryPath,
                    preserveSelection: true,
                    autoSelectFirstRow: false,
                    preserveSortDescriptors: true,
                    skipLocalSort: usesServerSortOrder,
                    activeServerSort: nil,
                    preferredSelectionPath: nil,
                    preserveScrollOrigin: true,
                    notifyFilterChanged: false
                )

            case let .base(
                scope,
                tree,
                treeRootPrefix,
                deferTreeBuild,
                resultsAlreadyScoped,
                autoSelectFirstRow,
                activeServerSort,
                preferredSelectionPath
            ):
                let serverSorted = (activeServerSort != .relevance)
                standaloneScopeAuthority?.syncScope(scope)
                self.rawResults = results
                self.currentHasMore = hasMore
                self.currentSort = activeServerSort
                self.autoSelectFirstResult = autoSelectFirstRow
                self.usesServerSortOrder = serverSorted
                let coveredDir = resultsAlreadyScoped ? scope.normalizedDirectoryPath : scope.normalizedFocusedRoot
                self.isTreeFrozen = false
                let effectiveTree = syncBaseTree(
                    tree,
                    hasMore: hasMore,
                    scope: scope,
                    deferTreeBuild: deferTreeBuild
                )
                self.baseSnapshot = BaseSnapshot(
                    results: results,
                    hasMore: hasMore,
                    tree: effectiveTree,
                    sort: activeServerSort,
                    directoryPath: coveredDir,
                    treeRootPrefix: treeRootPrefix
                )
                let activePrefix = scope.directoryPath
                let itemsToDisplay = resultsAlreadyScoped
                    ? results
                    : ResultDirectoryTree.filter(results: results, byDirectoryPrefix: activePrefix)
                renderResultsList(
                    itemsToDisplay,
                    activeDirectory: activePrefix,
                    preserveSelection: false,
                    autoSelectFirstRow: autoSelectFirstRow,
                    preserveSortDescriptors: serverSorted,
                    skipLocalSort: serverSorted,
                    activeServerSort: activeServerSort,
                    preferredSelectionPath: preferredSelectionPath,
                    preserveScrollOrigin: false,
                    notifyFilterChanged: false
                )

            case let .basePagination(scope, tree, treeRootPrefix, deferTreeBuild, resultsAlreadyScoped):
                standaloneScopeAuthority?.syncScope(scope)
                self.rawResults = results
                self.currentHasMore = hasMore
                self.autoSelectFirstResult = false
                let coveredDir = resultsAlreadyScoped ? scope.normalizedDirectoryPath : scope.normalizedFocusedRoot
                self.isTreeFrozen = false
                let effectiveTree = syncBaseTree(
                    tree,
                    hasMore: hasMore,
                    scope: scope,
                    deferTreeBuild: deferTreeBuild
                )
                self.baseSnapshot = BaseSnapshot(
                    results: results,
                    hasMore: hasMore,
                    tree: effectiveTree,
                    sort: baseSnapshot.sort,
                    directoryPath: coveredDir,
                    treeRootPrefix: treeRootPrefix
                )
                let activePrefix = scope.directoryPath
                let itemsToDisplay = resultsAlreadyScoped
                    ? results
                    : ResultDirectoryTree.filter(results: results, byDirectoryPrefix: activePrefix)
                renderResultsList(
                    itemsToDisplay,
                    activeDirectory: activePrefix,
                    preserveSelection: true,
                    autoSelectFirstRow: false,
                    preserveSortDescriptors: true,
                    skipLocalSort: usesServerSortOrder,
                    activeServerSort: nil,
                    preferredSelectionPath: nil,
                    preserveScrollOrigin: true,
                    notifyFilterChanged: false
                )
            }
        }
    }

    @discardableResult
    private func syncBaseTree(
        _ tree: ResultDirectoryTree?,
        hasMore: Bool,
        scope: SearchScope,
        deferTreeBuild: Bool
    ) -> ResultDirectoryTree? {
        if deferTreeBuild && !needsDirectoryTree {
            isDirectoryTreeDirty = true
            return nil
        }
        isDirectoryTreeDirty = false
        sidebarTreeViewController.updateDirectoryTree(
            tree,
            hasMore: hasMore,
            focusedRoot: scope.focusedDirectoryRoot,
            activeDirectoryPath: scope.directoryPath
        )
        return tree
    }

    /// 清除左侧目录树残留的目录过滤，使外部跳转带入的目标文件不会被旧作用域滤掉。
    func clearDirectoryFilter() {
        scopeAuthority.setDirectoryScope(nil)
        isTreeFrozen = false
        sidebarTreeViewController.clearDirectoryFilterSilently()
    }

    private func renderResultsList(
        _ items: [FfiSearchResult],
        activeDirectory: String?,
        preserveSelection: Bool = false,
        autoSelectFirstRow: Bool? = nil,
        preserveSortDescriptors: Bool = false,
        skipLocalSort: Bool = false,
        activeServerSort: FfiSearchSort? = nil,
        preferredSelectionPath: String? = nil,
        preserveScrollOrigin: Bool = false,
        notifyFilterChanged: Bool
    ) {
        searchResultsViewController.displayResults(
            items,
            preserveSelection: preserveSelection,
            autoSelectFirstRow: autoSelectFirstRow ?? autoSelectFirstResult,
            preserveSortDescriptors: preserveSortDescriptors,
            skipLocalSort: skipLocalSort,
            activeServerSort: activeServerSort,
            preferredSelectionPath: preferredSelectionPath,
            preserveScrollOrigin: preserveScrollOrigin
        )
        if notifyFilterChanged {
            delegate?.searchMainSplitViewDidFilterResults(
                filteredCount: items.count,
                totalCount: baseSnapshot.results.count,
                activeDirectory: activeDirectory
            )
        }
    }

    /// 基于指定目录路径过滤检索结果，并联动更新侧边栏选中状态
    func filterByDirectory(path: String) {
        let normalized = SearchScope.normalizePath(path)
        guard !normalized.isEmpty else { return }

        if isSidebarCollapsed {
            isSidebarCollapsed = false
        }
        ensureDirectoryTreeBuiltIfNeeded()

        withSuppressedCallbacks {
            sidebarTreeViewController.selectDirectory(path: normalized)
        }

        applySubdirectorySelection(normalized)
    }

    private func applySubdirectorySelection(_ normalizedPath: String) {
        scopeAuthority.setDirectoryScope(normalizedPath)
        // 基准结果已截断，或冻结态下当前排序已偏离 baseSort 时，维持冻结并走后端定向重查
        if baseHasMore || (isTreeFrozen && currentSort != baseSort) {
            isTreeFrozen = true
            delegate?.searchMainSplitViewDidRequestScopedDirectoryQuery(directory: normalizedPath)
            return
        }
        isTreeFrozen = false
        rawResults = baseResults
        currentHasMore = baseHasMore
        let filtered = ResultDirectoryTree.filter(results: baseResults, byDirectoryPrefix: normalizedPath)
        renderResultsList(
            filtered,
            activeDirectory: normalizedPath,
            preserveSortDescriptors: true,
            skipLocalSort: usesServerSortOrder,
            notifyFilterChanged: true
        )
    }

    /// 供键盘退栈或范围条片段点击复用：退出子目录精筛，排序一致时瞬间恢复基准结果
    func exitSubdirectoryToBaseSilently() {
        withSuppressedCallbacks {
            sidebarTreeViewController.clearDirectoryFilterSilently()
        }
        handleSelectTopDirectory()
    }

    private func handleSelectTopDirectory() {
        let normalizedFocused = activeScope.normalizedFocusedRoot
        scopeAuthority.setDirectoryScope(nil)
        if isTreeFrozen {
            if canRestoreBaseSilently {
                isTreeFrozen = false
                rawResults = baseResults
                currentHasMore = baseHasMore
                usesServerSortOrder = (baseSort != .relevance)
                renderResultsList(
                    baseResults,
                    activeDirectory: activeScope.directoryPath,
                    preserveSortDescriptors: true,
                    skipLocalSort: usesServerSortOrder,
                    notifyFilterChanged: true
                )
            } else {
                isTreeFrozen = false
                delegate?.searchMainSplitViewDidRequestExitSubdirectoryToBase()
            }
            return
        }

        if baseDirectoryPath != normalizedFocused {
            delegate?.searchMainSplitViewDidRequestExitSubdirectoryToBase()
            return
        }

        rawResults = baseResults
        currentHasMore = baseHasMore
        let items = baseHasMore
            ? baseResults
            : ResultDirectoryTree.filter(results: baseResults, byDirectoryPrefix: activeScope.focusedDirectoryRoot)
        renderResultsList(
            items,
            activeDirectory: activeScope.directoryPath,
            preserveSortDescriptors: true,
            skipLocalSort: usesServerSortOrder,
            notifyFilterChanged: true
        )
    }

    // MARK: - Localization

    @objc func onLanguageChanged() {
        searchResultsViewController.onLanguageChanged()
    }
}

// MARK: - SidebarDirectorySelectionDelegate

extension SearchMainSplitViewController: SidebarDirectorySelectionDelegate {
    func sidebarDidSelectDirectory(path: String?) {
        guard !isUpdatingSearchResults else { return }
        let normalizedFocused = activeScope.normalizedFocusedRoot
        let normalizedPath = path.map(SearchScope.normalizePath).flatMap { $0.isEmpty ? nil : $0 }

        if normalizedPath == nil || (normalizedFocused != nil && normalizedPath == normalizedFocused) {
            handleSelectTopDirectory()
            return
        }

        guard let targetDir = normalizedPath else { return }
        applySubdirectorySelection(targetDir)
    }
}

// MARK: - SearchResultsSplitDelegate

extension SearchMainSplitViewController: SearchResultsSplitDelegate {
    func searchResultsDidTrashItems(paths: Set<String>) {
        rawResults.removeAll { paths.contains($0.path) }
        baseSnapshot.results.removeAll { paths.contains($0.path) }
        if needsDirectoryTree {
            isDirectoryTreeDirty = false
            let tree: ResultDirectoryTree? = baseSnapshot.results.isEmpty
                ? nil
                : ResultDirectoryTree.build(from: baseSnapshot.results, rootPrefix: currentTreeRootPrefix)
            baseSnapshot.tree = tree
            withSuppressedCallbacks {
                sidebarTreeViewController.updateDirectoryTree(
                    tree,
                    hasMore: baseSnapshot.hasMore,
                    focusedRoot: activeScope.focusedDirectoryRoot,
                    activeDirectoryPath: activeScope.directoryPath
                )
            }
        } else {
            isDirectoryTreeDirty = true
        }
        delegate?.searchMainSplitViewDidTrashItems(paths: paths, remainingCount: rawResults.count)
    }

    func searchResultsDidRequestScopeFilter(path: String) {
        filterByDirectory(path: path)
    }

    func searchResultsDidChangeServerSort(_ sort: FfiSearchSort) {
        currentSort = sort
        delegate?.searchMainSplitViewDidChangeServerSort(sort)
    }

    func searchResultsDidSwitchToClientSort() {
        usesServerSortOrder = false
        currentSort = .relevance
        delegate?.searchMainSplitViewDidSwitchToClientSort()
    }
}
