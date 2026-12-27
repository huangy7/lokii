import Cocoa

// MARK: - SearchMainSplitViewControllerDelegate

/// 主分栏视图中介协调器代理协议
protocol SearchMainSplitViewControllerDelegate: AnyObject {
    /// 检索结果条目单选变更回调（用于联动更新底部路径栏等）
    func searchMainSplitViewDidSelect(result: FfiSearchResult?)
    /// 检索结果条目双击确认回调（用于触发打开文件动作）
    func searchMainSplitViewDidDoubleClick(result: FfiSearchResult)
    /// 索引重建请求回调
    func searchMainSplitViewDidRequestRebuild()
    /// 虚拟列表首行上移回调，用于将焦点交还搜索输入框
    func searchMainSplitViewDidRequestFocusSearchField()
    /// 检索结果条目被移入废纸篓回调（用于联动外部窗口更新命中项计数等）
    func searchMainSplitViewDidTrashItems(paths: Set<String>, remainingCount: Int)
    /// 检索结果条目被有效消费回调（如访达定位、终端唤起、复制、预览、拖拽等），用于归档有效搜索历史
    func searchMainSplitViewDidConsumeResult()
    /// 左侧目录作用域过滤引起主列表可见结果数变化时回调（用于联动更新底栏命中计数）
    func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?)
    /// 用户切换需全量索引重排的列排序方式时回调（大小/修改日期/创建日期）
    func searchMainSplitViewDidChangeServerSort(_ sort: FfiSearchSort)
    /// 用户切换回客户端本地排序列（名称/路径/扩展名）时回调，用于同步清理服务端排序状态
    func searchMainSplitViewDidSwitchToClientSort()
    /// 选中「位置」分组条目（全部位置 / 本机 / 本机多根目录 / 外置或网络卷）
    func searchMainSplitViewDidSelectLocation(_ location: FfiSearchLocation, displayName: String?, preferredDirectoryPath: String?)
    /// 基准结果已截断时，点击下区子目录请求后端定向重查
    func searchMainSplitViewDidRequestScopedDirectoryQuery(directory: String)
    /// 冻结子树退回顶节点且当前排序与基准排序不一致时，请求后端重新拉取基准结果
    func searchMainSplitViewDidRequestExitSubdirectoryToBase()
    /// 请求将指定目录聚焦为下区目录分布的新根节点
    func searchMainSplitViewDidRequestFocusDirectory(path: String)
    /// 请求以 `in:` 条件写入搜索框
    func searchMainSplitViewDidRequestInsertInScope(path: String)
    /// 请求在访达中显示指定路径
    func searchMainSplitViewDidRequestRevealInFinder(path: String)
    /// 点击尚无缓存的待确认卷，请求打开索引规则设置页
    func searchMainSplitViewDidRequestManageIndexRules()
}

extension SearchMainSplitViewControllerDelegate {
    func searchMainSplitViewDidSelect(result: FfiSearchResult?) {}
    func searchMainSplitViewDidDoubleClick(result: FfiSearchResult) {}
    func searchMainSplitViewDidRequestRebuild() {}
    func searchMainSplitViewDidRequestFocusSearchField() {}
    func searchMainSplitViewDidTrashItems(paths: Set<String>, remainingCount: Int) {}
    func searchMainSplitViewDidConsumeResult() {}
    func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?) {}
    func searchMainSplitViewDidChangeServerSort(_ sort: FfiSearchSort) {}
    func searchMainSplitViewDidSwitchToClientSort() {}
    func searchMainSplitViewDidSelectLocation(_ location: FfiSearchLocation, displayName: String?, preferredDirectoryPath: String?) {}
    func searchMainSplitViewDidRequestScopedDirectoryQuery(directory: String) {}
    func searchMainSplitViewDidRequestExitSubdirectoryToBase() {}
    func searchMainSplitViewDidRequestFocusDirectory(path: String) {}
    func searchMainSplitViewDidRequestInsertInScope(path: String) {}
    func searchMainSplitViewDidRequestRevealInFinder(path: String) {}
    func searchMainSplitViewDidRequestManageIndexRules() {}
}

// MARK: - SearchMainSplitViewController

/// 原生 AppKit 双栏分栏容器控制器与单向中介协调器
///
/// 承载左侧目录聚合树（SidebarTreeViewController）与右侧主检索虚拟列表（SearchResultsViewController）的容器组装。
///
/// 作为中介者协调器（Mediator），维护严格的单向数据流与作用域派发：
/// 1. 左栏变更：选中目录前缀时，基于前缀对全量结果集进行范围过滤并推入主列表；
/// 2. 主列表变更：选中文件条目时，通知外部窗口更新路径栏，
///    绝对阻断向左侧目录树的反向过滤或回写，确保数据流向单向无环；
/// 3. 工具栏联动：暴露左栏折叠显隐控制与状态查询接口。
final class SearchMainSplitViewController: NSSplitViewController {
    /// 基准未切片状态的不可变分组快照，保证基准结果、分页状态、目录树与排序来源始终同生共灭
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

    private(set) var rawResults: [FfiSearchResult] = []
    private var baseSnapshot = BaseSnapshot()
    var baseResults: [FfiSearchResult] { baseSnapshot.results }
    var baseHasMore: Bool { baseSnapshot.hasMore }
    var baseTree: ResultDirectoryTree? { baseSnapshot.tree }
    var baseSort: FfiSearchSort { baseSnapshot.sort }
    var baseDirectoryPath: String? { baseSnapshot.directoryPath }
    var currentTreeRootPrefix: String? { baseSnapshot.treeRootPrefix }
    private(set) var activeScope: SearchScope = .all
    private(set) var isTreeFrozen: Bool = false
    private(set) var currentHasMore: Bool = false
    private(set) var currentSort: FfiSearchSort = .relevance
    private(set) var isUpdatingSearchResults = false
    /// 侧边栏折叠期间推迟了目录树构建的脏标记，待用户展开侧边栏或触发目录过滤时即时补建
    private var isDirectoryTreeDirty = false
    /// 当前结果集是否应自动预选首行（活跃检索为 true，默认空查询列表为 false）
    private var autoSelectFirstResult = false
    /// 当前结果集是否已按后端全量排序就绪（侧边栏切换目录前缀时沿用该状态避免客户端重排破坏全局 Top-K 顺序）
    private var usesServerSortOrder = false

    /// 当前是否需要立即维护左侧目录聚合树（仅在侧边栏展开或存在生效目录过滤时为 true）
    var needsDirectoryTree: Bool {
        !isSidebarCollapsed || sidebarTreeViewController.selectedPath != nil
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
        searchResultsViewController: SearchResultsViewController = SearchResultsViewController()
    ) {
        self.sidebarTreeViewController = sidebarTreeViewController
        self.searchResultsViewController = searchResultsViewController

        // 左栏：目录聚合树，.sidebar 风格，宽度 180~320 pt，可折叠，默认折叠收起
        let sidebarItem = NSSplitViewItem(sidebarWithViewController: sidebarTreeViewController)
        sidebarItem.minimumThickness = 180
        sidebarItem.maximumThickness = 320
        sidebarItem.holdingPriority = NSLayoutConstraint.Priority(260)
        sidebarItem.canCollapse = true
        sidebarItem.isCollapsed = true
        self.sidebarSplitViewItem = sidebarItem

        // 右栏：主检索虚拟列表，.contentList 风格，最小 460 pt，低持有优先级（吸收主视窗横向拉伸），不可折叠以防止塌陷
        let contentItem = NSSplitViewItem(contentListWithViewController: searchResultsViewController)
        contentItem.minimumThickness = 460
        contentItem.holdingPriority = NSLayoutConstraint.Priority(200)
        contentItem.canCollapse = false
        self.contentSplitViewItem = contentItem

        super.init(nibName: nil, bundle: nil)

        addSplitViewItem(sidebarItem)
        addSplitViewItem(contentItem)

        sidebarTreeViewController.delegate = self
        searchResultsViewController.delegate = self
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

    /// 左侧目录聚合树是否处于折叠隐藏状态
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

    /// 切换左侧目录聚合树展开与折叠状态（无参调用入口）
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

    /// 侧边栏由折叠转为展开时，若存在挂起未建的目录聚合树，基于当前基准结果与根前缀即时补建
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
            self.activeScope = activeScope
            sidebarTreeViewController.updateLocations(
                snapshot,
                activeScope: activeScope,
                showCounts: showCounts
            )
        }
    }

    /// 派发并同步最新的检索结果集、截断状态、聚合树与作用域状态。
    /// 调用方通过互斥的 `ResultUpdateKind` 明确表达基准、分页、子目录补全或清空意图，
    /// 由中介者内部统一强制保持两级结果与冻结子树不变量。
    func applyResults(
        _ results: [FfiSearchResult],
        hasMore: Bool = false,
        kind: ResultUpdateKind
    ) {
        withSuppressedCallbacks {
            switch kind {
            case let .clear(scope, treeRootPrefix, activeServerSort, deferTreeBuild):
                let serverSorted = (activeServerSort != .relevance)
                self.activeScope = scope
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
                let activePrefix = scope.directoryPath ?? sidebarTreeViewController.selectedPath
                renderResultsList(
                    [],
                    activeDirectory: activePrefix,
                    preserveSelection: false,
                    autoSelectFirstRow: false,
                    preserveSortDescriptors: serverSorted,
                    skipLocalSort: serverSorted,
                    activeServerSort: activeServerSort
                )

            case let .subdirectoryFill(scope, autoSelectFirstRow, activeServerSort, preferredSelectionPath):
                let serverSorted = (activeServerSort != .relevance)
                self.activeScope = scope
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
                    preserveScrollOrigin: false
                )

            case let .subdirectoryPagination(scope):
                self.activeScope = scope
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
                    preserveScrollOrigin: true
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
                self.activeScope = scope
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
                let activePrefix = scope.directoryPath ?? sidebarTreeViewController.selectedPath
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
                    preserveScrollOrigin: false
                )

            case let .basePagination(scope, tree, treeRootPrefix, deferTreeBuild, resultsAlreadyScoped):
                self.activeScope = scope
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
                let activePrefix = scope.directoryPath ?? sidebarTreeViewController.selectedPath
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
                    preserveScrollOrigin: true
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
        activeScope.directoryPath = activeScope.focusedDirectoryRoot
        isTreeFrozen = false
        sidebarTreeViewController.clearDirectoryFilterSilently()
    }

    /// 将给定结果集合推入右侧主列表并向代理同步当前可见条目数
    private func renderResultsList(
        _ items: [FfiSearchResult],
        activeDirectory: String?,
        preserveSelection: Bool = false,
        autoSelectFirstRow: Bool? = nil,
        preserveSortDescriptors: Bool = false,
        skipLocalSort: Bool = false,
        activeServerSort: FfiSearchSort? = nil,
        preferredSelectionPath: String? = nil,
        preserveScrollOrigin: Bool = false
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
        delegate?.searchMainSplitViewDidFilterResults(
            filteredCount: items.count,
            totalCount: baseSnapshot.results.count,
            activeDirectory: activeDirectory
        )
    }

    /// 基于指定目录路径过滤检索结果，并联动更新侧边栏选中状态
    ///
    /// - Parameter path: 目标过滤目录路径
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
        activeScope.directoryPath = normalizedPath
        // 基准结果已截断，或冻结态下当前排序已偏离 baseSort 时，维持冻结并走后端定向重查，
        // 避免切到兄弟目录时切片旧排序的 baseResults 并跳过本地排序导致列头与顺序不一致。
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
            skipLocalSort: usesServerSortOrder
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
        activeScope.directoryPath = activeScope.focusedDirectoryRoot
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
                    skipLocalSort: usesServerSortOrder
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
            skipLocalSort: usesServerSortOrder
        )
    }

    // MARK: - Notifications & Localization

    /// 语言切换由本中介统一下发至各子栏，子栏不再各自订阅同一通知
    @objc func onLanguageChanged() {
        searchResultsViewController.onLanguageChanged()
    }
}

// MARK: - SidebarTreeViewControllerDelegate

extension SearchMainSplitViewController: SidebarTreeViewControllerDelegate {
    func sidebarDidSelectLocation(
        _ location: FfiSearchLocation,
        displayName: String?,
        preferredDirectoryPath: String?
    ) {
        guard !isUpdatingSearchResults else { return }
        delegate?.searchMainSplitViewDidSelectLocation(
            location,
            displayName: displayName,
            preferredDirectoryPath: preferredDirectoryPath
        )
    }

    func sidebarDidSelectDirectory(path: String?) {
        guard !isUpdatingSearchResults else { return }
        let normalizedFocused = activeScope.focusedDirectoryRoot.map(SearchScope.normalizePath).flatMap { $0.isEmpty ? nil : $0 }
        let normalizedPath = path.map(SearchScope.normalizePath).flatMap { $0.isEmpty ? nil : $0 }

        if normalizedPath == nil || (normalizedFocused != nil && normalizedPath == normalizedFocused) {
            handleSelectTopDirectory()
            return
        }

        guard let targetDir = normalizedPath else { return }
        applySubdirectorySelection(targetDir)
    }

    func sidebarDidRequestFocusDirectory(path: String) {
        delegate?.searchMainSplitViewDidRequestFocusDirectory(path: path)
    }

    func sidebarDidRequestInsertInScope(path: String) {
        delegate?.searchMainSplitViewDidRequestInsertInScope(path: path)
    }

    func sidebarDidRequestRevealInFinder(path: String) {
        delegate?.searchMainSplitViewDidRequestRevealInFinder(path: path)
    }

    func sidebarDidRequestManageIndexRules() {
        delegate?.searchMainSplitViewDidRequestManageIndexRules()
    }
}

// MARK: - SearchResultsViewControllerDelegate

extension SearchMainSplitViewController: SearchResultsViewControllerDelegate {
    func searchResultsDidSelect(result: FfiSearchResult?) {
        // 单向流动：主列表单选变更通知外部窗口，绝不反向改动左侧目录树
        delegate?.searchMainSplitViewDidSelect(result: result)
    }

    func searchResultsDidDoubleClick(result: FfiSearchResult) {
        delegate?.searchMainSplitViewDidDoubleClick(result: result)
    }

    func searchResultsDidRequestRebuild() {
        delegate?.searchMainSplitViewDidRequestRebuild()
    }

    func searchResultsDidRequestFocusSearchField() {
        delegate?.searchMainSplitViewDidRequestFocusSearchField()
    }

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

    func searchResultsDidRequestFocusDirectory(path: String) {
        delegate?.searchMainSplitViewDidRequestFocusDirectory(path: path)
    }

    func searchResultsDidConsumeResult() {
        delegate?.searchMainSplitViewDidConsumeResult()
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
