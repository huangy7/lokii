import Cocoa
import Quartz

// MARK: - Notification & Split / Surface Delegates

extension Notification.Name {
    static let tableDensityDidChange = Notification.Name("LokiiTableDensityDidChange")
}

/// 分栏协调器专属事件代理（仅包含需要与左侧目录树或分栏状态联动协调的事件）
protocol SearchResultsSplitDelegate: AnyObject {
    func searchResultsDidTrashItems(paths: Set<String>)
    func searchResultsDidRequestScopeFilter(path: String)
    func searchResultsDidChangeServerSort(_ sort: FfiSearchSort)
    func searchResultsDidSwitchToClientSort()
}

extension SearchResultsSplitDelegate {
    func searchResultsDidTrashItems(paths: Set<String>) {}
    func searchResultsDidRequestScopeFilter(path: String) {}
    func searchResultsDidChangeServerSort(_ sort: FfiSearchSort) {}
    func searchResultsDidSwitchToClientSort() {}
}

/// 宿主搜索窗口直连代理（跳过分栏中介层直达拥有窗口）
protocol SearchResultsSurfaceDelegate: AnyObject {
    func searchResultsDidDoubleClick(result: FfiSearchResult)
    func searchResultsDidConsumeResult()
    func searchResultsDidRequestRebuild()
    func searchResultsDidRequestFocusSearchField()
    func searchResultsDidRequestFocusDirectory(path: String)
    func searchResultsDidRequestExcludeDirectory(path: String)
    func searchResultsDidRequestFindLargeFiles(directory: String)
    func searchResultsDidRequestOfflineReconnect(item: FfiSearchResult, action: OfflineReconnectAction)
    func searchResultsDidRequestLoadMore()
    func searchResultsDidRequestOpenFDAGuide()
    func searchResultsDidRequestCancelVolumeScan(_ status: FfiVolumeStatus)
    func searchResultsDidConfirmAllPendingVolumeScans()
    func searchResultsDidRequestConfigureVolumes()
    func searchResultsDidChooseVolumeRescan(volumes: [FfiVolumeStatus], setting: FfiVolumeRescanSetting)
    func searchResultsDidDismissVolumeBanner(_ state: VolumeBannerState)
    func searchResultsDidSelectScopeBarSegment(_ target: SearchScopeBarView.ClickTarget)
    func searchResultsDidRequestExpandScopeSubtree()
    func searchResultsDidRequestConvertScopeToQuery()
    func searchResultsDidRequestClearScope()
}

extension SearchResultsSurfaceDelegate {
    func searchResultsDidDoubleClick(result: FfiSearchResult) {}
    func searchResultsDidConsumeResult() {}
    func searchResultsDidRequestRebuild() {}
    func searchResultsDidRequestFocusSearchField() {}
    func searchResultsDidRequestFocusDirectory(path: String) {}
    func searchResultsDidRequestExcludeDirectory(path: String) {}
    func searchResultsDidRequestFindLargeFiles(directory: String) {}
    func searchResultsDidRequestOfflineReconnect(item: FfiSearchResult, action: OfflineReconnectAction) {}
    func searchResultsDidRequestLoadMore() {}
    func searchResultsDidRequestOpenFDAGuide() {}
    func searchResultsDidRequestCancelVolumeScan(_ status: FfiVolumeStatus) {}
    func searchResultsDidConfirmAllPendingVolumeScans() {}
    func searchResultsDidRequestConfigureVolumes() {}
    func searchResultsDidChooseVolumeRescan(volumes: [FfiVolumeStatus], setting: FfiVolumeRescanSetting) {}
    func searchResultsDidDismissVolumeBanner(_ state: VolumeBannerState) {}
    func searchResultsDidSelectScopeBarSegment(_ target: SearchScopeBarView.ClickTarget) {}
    func searchResultsDidRequestExpandScopeSubtree() {}
    func searchResultsDidRequestConvertScopeToQuery() {}
    func searchResultsDidRequestClearScope() {}
}

// MARK: - SearchResultsViewController

/// 原生 AppKit 高信息密度虚拟列表控制器
///
/// 负责主结果表格、列配置与排序、顶部内嵌卷横幅/范围条以及三个深度子模块
/// （`ResultsEmptyStateController`、`ResultsBottomBarController`、`ResultsActionCoordinator`）的装配协作。
final class SearchResultsViewController: NSViewController {
    typealias EmptyState = ResultsEmptyState

    weak var splitDelegate: SearchResultsSplitDelegate?
    weak var surfaceDelegate: SearchResultsSurfaceDelegate?

    let emptyStateController = ResultsEmptyStateController()
    let bottomBarController = ResultsBottomBarController()
    let actionCoordinator = ResultsActionCoordinator()

    let tableView = SearchTableView()
    let tableScrollView = NSScrollView()
    let volumeBannerContainer = VolumeBannerView()
    let scopeBarView = SearchScopeBarView()

    private(set) var results: [FfiSearchResult] = []
    private(set) var currentFontSize: CGFloat = CGFloat(TableDensity.defaultFontSize)
    private(set) var currentIconSize: CGFloat = TableDensity.calculateIconSize(for: CGFloat(TableDensity.defaultFontSize))
    private(set) var savedHeaderView: NSTableHeaderView?
    private(set) var appliedServerSort: FfiSearchSort = .relevance
    private(set) var volumeBannerHeightConstraint: NSLayoutConstraint?
    private(set) var scopeBarHeightConstraint: NSLayoutConstraint?

    /// 偏好设置中的默认全量排序策略，隐藏当前服务端排序列时回落到此策略
    var defaultServerSort: FfiSearchSort = .relevance
    /// 标识当前是否接入了全量索引服务端排序协作者；开启后点击服务端排序列直接等待后端 Top-K 下发
    var handlesServerSortRemotely: Bool = false
    /// 可注入的文件图标查找器，供单测验证在线/离线隔离策略
    var workspaceIconProvider: (String) -> NSImage = { path in
        NSWorkspace.shared.icon(forFile: path)
    }

    var emptyState: ResultsEmptyState {
        get { emptyStateController.state }
        set { emptyStateController.state = newValue }
    }

    var fontCache = TableFontCache(fontSize: CGFloat(TableDensity.defaultFontSize))
    var isApplyingProgrammaticSort: Bool = false
    var dateTextCache: [TimeInterval: String] = [:]
    var sizeTextCache: [UInt64: String] = [:]

    private let iconResolver = FileIconResolver.shared
    private let columnHeaderMenuDelegate = OpenWithMenuDelegate()
    private var lastReportedPath: String?
    private var lastReportedOffline: Bool?
    private var hasAppliedResults = false
    private var hasPerformedInitialColumnRefit = false
    private var currentVolumeBannerState: VolumeBannerState = .hidden

    static let hiddenColumnsDefaultsKey = "LokiiHiddenResultColumns"
    static let defaultHiddenColumnIdentifiers: Set<NSUserInterfaceItemIdentifier> = [
        .columnCreated,
        .columnExtension,
    ]
    static let canonicalColumnDefinitions: [(id: NSUserInterfaceItemIdentifier, titleKey: String, width: CGFloat, sortKey: String)] = [
        (.columnName, "search.col.name", 280, "name"),
        (.columnPath, "search.col.path", 240, "path"),
        (.columnModified, "search.col.dateModified", 160, "modified"),
        (.columnCreated, "search.col.dateCreated", 160, "created"),
        (.columnExtension, "search.col.extension", 80, "extension"),
        (.columnSize, "search.col.size", 80, "size"),
    ]

    static let dateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateFormat = "yyyy/M/d, HH:mm"
        return formatter
    }()

    init() {
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    override func viewDidLayout() {
        super.viewDidLayout()
        // 仅在首次布局或钳制超限固定列宽后触发一次列宽自适应，避免常规缩放帧冗余重排
        let clamped = clampFixedColumnWidths()
        if tableScrollView.contentSize.width > 0,
           !tableView.tableColumns.isEmpty,
           clamped || !hasPerformedInitialColumnRefit {
            hasPerformedInitialColumnRefit = true
            refitColumnsToViewport()
        }
    }

    // MARK: - Lifecycle

    override func loadView() {
        let containerView = NSView()
        containerView.wantsLayer = true

        addChild(emptyStateController)
        addChild(bottomBarController)

        actionCoordinator.host = self
        bottomBarController.delegate = self
        bottomBarController.isPathOffline = { [weak self] path in
            self?.actionCoordinator.isPathOffline(path) ?? false
        }
        emptyStateController.onHeaderCollapseRequirementChanged = { [weak self] in
            self?.syncEmptyStatePresentation()
        }

        tableScrollView.translatesAutoresizingMaskIntoConstraints = false
        tableScrollView.documentView = tableView
        tableScrollView.hasVerticalScroller = true
        tableScrollView.hasHorizontalScroller = false
        tableScrollView.autohidesScrollers = true
        tableScrollView.borderType = .noBorder
        tableScrollView.drawsBackground = true
        // 显式禁用自动内容边距推导，由 safeAreaLayoutGuide 约束精确控制视口边界
        tableScrollView.automaticallyAdjustsContentInsets = false
        tableScrollView.contentInsets = NSEdgeInsetsZero
        containerView.addSubview(tableScrollView)

        let bottomBarView = bottomBarController.view
        bottomBarView.translatesAutoresizingMaskIntoConstraints = false
        containerView.addSubview(bottomBarView)

        let emptyStateView = emptyStateController.view
        emptyStateView.translatesAutoresizingMaskIntoConstraints = false
        containerView.addSubview(emptyStateView)

        setupVolumeBanner(in: containerView)
        let bannerHeight = volumeBannerContainer.heightAnchor.constraint(equalToConstant: 0)
        volumeBannerHeightConstraint = bannerHeight

        setupScopeBar(in: containerView)
        let scopeHeight = scopeBarView.heightAnchor.constraint(equalToConstant: 0)
        scopeBarHeightConstraint = scopeHeight

        NSLayoutConstraint.activate([
            volumeBannerContainer.topAnchor.constraint(equalTo: containerView.safeAreaLayoutGuide.topAnchor),
            volumeBannerContainer.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            volumeBannerContainer.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            bannerHeight,

            scopeBarView.topAnchor.constraint(equalTo: volumeBannerContainer.bottomAnchor),
            scopeBarView.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            scopeBarView.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            scopeHeight,

            tableScrollView.topAnchor.constraint(equalTo: scopeBarView.bottomAnchor),
            tableScrollView.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            tableScrollView.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            tableScrollView.bottomAnchor.constraint(equalTo: bottomBarView.topAnchor),

            bottomBarView.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            bottomBarView.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            bottomBarView.bottomAnchor.constraint(equalTo: containerView.bottomAnchor),

            emptyStateView.topAnchor.constraint(equalTo: tableScrollView.topAnchor),
            emptyStateView.leadingAnchor.constraint(equalTo: tableScrollView.leadingAnchor),
            emptyStateView.trailingAnchor.constraint(equalTo: tableScrollView.trailingAnchor),
            emptyStateView.bottomAnchor.constraint(equalTo: tableScrollView.bottomAnchor),
        ])

        self.view = containerView
        syncEmptyStatePresentation()
        renderVolumeBanner(animated: false)
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        setupTableView()
        addTableColumns()
        tableView.menu = actionCoordinator.makeTableContextMenu()

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(onTableDensityChanged(_:)),
            name: .tableDensityDidChange,
            object: nil
        )
    }

    // MARK: - Top Chrome (Volume Banner & Scope Bar)

    private func setupVolumeBanner(in containerView: NSView) {
        volumeBannerContainer.translatesAutoresizingMaskIntoConstraints = false
        volumeBannerContainer.isHidden = true
        volumeBannerContainer.onPrimary = { [weak self] in self?.volumeBannerPrimaryClicked() }
        volumeBannerContainer.onSecondary = { [weak self] in self?.volumeBannerSecondaryClicked() }
        volumeBannerContainer.onClose = { [weak self] in
            guard let self else { return }
            self.surfaceDelegate?.searchResultsDidDismissVolumeBanner(self.currentVolumeBannerState)
        }
        containerView.addSubview(volumeBannerContainer)
    }

    private func setupScopeBar(in containerView: NSView) {
        scopeBarView.translatesAutoresizingMaskIntoConstraints = false
        scopeBarView.isHidden = true
        scopeBarView.onSelectSegment = { [weak self] target in
            self?.surfaceDelegate?.searchResultsDidSelectScopeBarSegment(target)
        }
        scopeBarView.onExpandSubtree = { [weak self] in
            self?.surfaceDelegate?.searchResultsDidRequestExpandScopeSubtree()
        }
        scopeBarView.onConvertToQuery = { [weak self] in
            self?.surfaceDelegate?.searchResultsDidRequestConvertScopeToQuery()
        }
        scopeBarView.onClearScope = { [weak self] in
            self?.surfaceDelegate?.searchResultsDidRequestClearScope()
        }
        containerView.addSubview(scopeBarView)
    }

    func updateVolumeBanner(state: VolumeBannerState) {
        let visibilityChanged = (currentVolumeBannerState == .hidden) != (state == .hidden)
        currentVolumeBannerState = state
        renderVolumeBanner(animated: visibilityChanged)
    }

    func renderVolumeBanner(animated: Bool) {
        let isVisible = currentVolumeBannerState != .hidden
        if isVisible {
            volumeBannerContainer.render(currentVolumeBannerState)
            volumeBannerContainer.isHidden = false
        }
        let targetHeight = isVisible ? VolumeBannerView.barHeight : 0

        let shouldAnimate = animated && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion && view.window != nil
        guard shouldAnimate else {
            volumeBannerHeightConstraint?.constant = targetHeight
            volumeBannerContainer.isHidden = !isVisible
            view.needsLayout = true
            return
        }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.18
            ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            self.volumeBannerHeightConstraint?.animator().constant = targetHeight
            self.view.layoutSubtreeIfNeeded()
        }, completionHandler: { [weak self] in
            guard let self, self.currentVolumeBannerState == .hidden else { return }
            self.volumeBannerContainer.isHidden = true
        })
    }

    func updateScopeBar(
        scope: SearchScope,
        isOffline: Bool,
        canExpandSubtree: Bool,
        animated: Bool = false
    ) {
        let wasVisible = scopeBarView.isScopeVisible
        scopeBarView.update(scope: scope, isOffline: isOffline, canExpandSubtree: canExpandSubtree)
        let isVisible = scopeBarView.isScopeVisible
        if isVisible {
            scopeBarView.isHidden = false
        }
        let targetHeight = isVisible ? SearchScopeBarView.barHeight : 0
        let shouldAnimate = animated
            && wasVisible != isVisible
            && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
            && view.window != nil

        guard shouldAnimate else {
            scopeBarHeightConstraint?.constant = targetHeight
            scopeBarView.isHidden = !isVisible
            view.needsLayout = true
            return
        }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.16
            ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            self.scopeBarHeightConstraint?.animator().constant = targetHeight
            self.view.layoutSubtreeIfNeeded()
        }, completionHandler: { [weak self] in
            guard let self, !self.scopeBarView.isScopeVisible else { return }
            self.scopeBarView.isHidden = true
        })
    }

    private func volumeBannerPrimaryClicked() {
        switch currentVolumeBannerState {
        case .needsConfirmation:
            surfaceDelegate?.searchResultsDidConfirmAllPendingVolumeScans()
        case .manualUpdate:
            surfaceDelegate?.searchResultsDidRequestConfigureVolumes()
        case .hidden:
            break
        }
    }

    private func volumeBannerSecondaryClicked() {
        if case let .manualUpdate(volumes) = currentVolumeBannerState {
            surfaceDelegate?.searchResultsDidChooseVolumeRescan(volumes: volumes, setting: .off)
        }
    }

    // MARK: - Selection & Bottom Bar Coordination

    var selectedResult: FfiSearchResult? {
        let row = tableView.selectedRow
        guard row >= 0, row < results.count else { return nil }
        return results[row]
    }

    var selectedResults: [FfiSearchResult] {
        let indices = tableView.selectedRowIndexes.filter { $0 >= 0 && $0 < results.count }
        return indices.map { results[$0] }
    }

    func updateBottomPath(for result: FfiSearchResult?) {
        let offline = result.map { actionCoordinator.isResultOffline($0) } ?? false
        bottomBarController.updatePath(for: result, isOffline: offline)
    }

    func updateBottomPath(with path: String?) {
        guard let path else {
            bottomBarController.updatePath(nil, isDir: false, fileExtension: nil, isOffline: false)
            return
        }
        let matched = results.first(where: { $0.path == path })
        let isOffline = matched.map { actionCoordinator.isResultOffline($0) } ?? actionCoordinator.isPathOffline(path)
        bottomBarController.updatePath(
            path,
            isDir: matched?.isDir ?? false,
            fileExtension: matched?.extension,
            isOffline: isOffline
        )
    }

    func notifySelectionChanged() {
        let selected = selectedResults
        bottomBarController.updateMultiSelectionSummary(for: selected)
        let current = selectedResult
        let currentPath = current?.path
        let currentOffline = current.map { actionCoordinator.isResultOffline($0) }
        if currentPath != lastReportedPath || currentOffline != lastReportedOffline {
            lastReportedPath = currentPath
            lastReportedOffline = currentOffline
            bottomBarController.updatePath(for: current, isOffline: currentOffline ?? false)
        }
    }

    @objc func tableDoubleClicked() {
        let row = tableView.clickedRow
        guard row >= 0, row < results.count else { return }
        surfaceDelegate?.searchResultsDidDoubleClick(result: results[row])
    }

    // MARK: - Results Display & Icon Loading

    func refreshOfflineStates() {
        let selected = tableView.selectedRowIndexes
        tableView.reloadData()
        if !selected.isEmpty {
            let valid = IndexSet(selected.filter { $0 >= 0 && $0 < results.count })
            if !valid.isEmpty {
                tableView.selectRowIndexes(valid, byExtendingSelection: false)
            }
        }
        bottomBarController.invalidatePathCache()
        updateBottomPath(for: selectedResult)
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().reloadData()
        }
    }

    func displayResults(
        _ results: [FfiSearchResult],
        preserveSelection: Bool,
        autoSelectFirstRow: Bool = false,
        preserveSortDescriptors: Bool = false,
        skipLocalSort: Bool = false,
        activeServerSort: FfiSearchSort? = nil,
        preferredSelectionPath: String? = nil,
        preserveScrollOrigin: Bool = false
    ) {
        let shouldKeepScroll = preserveSelection && preserveScrollOrigin
        let savedOrigin = shouldKeepScroll ? tableScrollView.contentView.bounds.origin : .zero
        let previousPath = preserveSelection ? selectedResult?.path : nil
        self.results = results
        hasAppliedResults = true
        dateTextCache.removeAll()
        sizeTextCache.removeAll()

        if let activeServerSort {
            applyProgrammaticSort(activeServerSort)
        } else if !preserveSelection && !preserveSortDescriptors {
            appliedServerSort = .relevance
            clearSortDescriptorsProgrammatically()
        } else if let descriptor = tableView.sortDescriptors.first, let key = descriptor.key {
            let activeIsServerSort = Self.serverSort(forKey: key, ascending: descriptor.ascending) != nil
            if !(skipLocalSort && activeIsServerSort) {
                sortResults(by: key, ascending: descriptor.ascending)
            }
        }

        tableView.reloadData()

        if let preferredSelectionPath,
           let matchIndex = LokiiDeepLink.matchingRowIndex(forPath: preferredSelectionPath, in: self.results) {
            tableView.selectRowIndexes(IndexSet(integer: matchIndex), byExtendingSelection: false)
            scrollRowToCenterIfNeeded(matchIndex)
        } else if let previousPath,
                  let matchIndex = self.results.firstIndex(where: { $0.path == previousPath }) {
            tableView.selectRowIndexes(IndexSet(integer: matchIndex), byExtendingSelection: false)
            if !shouldKeepScroll {
                tableView.scrollRowToVisible(matchIndex)
            }
        } else if !preserveSelection && autoSelectFirstRow && !self.results.isEmpty {
            tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
            tableView.scrollRowToVisible(0)
        } else {
            tableView.deselectAll(nil)
        }

        if shouldKeepScroll {
            tableView.tile()
            tableView.layoutSubtreeIfNeeded()
            let clipView = tableScrollView.contentView
            let viewportHeight = clipView.bounds.height
            let contentHeight = tableView.bounds.height
            let maxScrollY = max(0, contentHeight - viewportHeight)
            let clampedY = max(0, min(savedOrigin.y, maxScrollY))
            clipView.setBoundsOrigin(NSPoint(x: 0, y: clampedY))
            tableScrollView.reflectScrolledClipView(clipView)
        }

        syncEmptyStatePresentation()
        notifySelectionChanged()
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().reloadData()
        }
    }

    func applyTrashedItems(_ trashedPaths: Set<String>) {
        let selectedRow = tableView.selectedRow
        let indexSet = NSMutableIndexSet()
        for (idx, item) in results.enumerated() {
            if trashedPaths.contains(item.path) {
                indexSet.add(idx)
            }
        }

        results.removeAll { trashedPaths.contains($0.path) }

        if indexSet.count > 0 {
            tableView.beginUpdates()
            tableView.removeRows(at: indexSet as IndexSet, withAnimation: [.slideUp, .effectFade])
            tableView.endUpdates()
        }

        if !results.isEmpty {
            let nextRow = min(max(0, selectedRow), results.count - 1)
            tableView.selectRowIndexes(IndexSet(integer: nextRow), byExtendingSelection: false)
            tableView.scrollRowToVisible(nextRow)
        } else {
            tableView.deselectAll(nil)
        }

        syncEmptyStatePresentation()
        notifySelectionChanged()
        splitDelegate?.searchResultsDidTrashItems(paths: trashedPaths)
    }

    func syncEmptyStatePresentation() {
        let shouldCollapseHeader = results.isEmpty && emptyStateController.state.collapsesTableHeader
        if shouldCollapseHeader {
            if tableView.headerView != nil {
                tableView.headerView = nil
            }
        } else if let savedHeader = savedHeaderView, tableView.headerView !== savedHeader {
            tableView.headerView = savedHeader
        }
        let showEmpty = results.isEmpty && !(emptyStateController.state == .noMatches && !hasAppliedResults)
        emptyStateController.setVisible(showEmpty)
    }

    func selectFirstRow() {
        guard !results.isEmpty else { return }
        tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        tableView.scrollRowToVisible(0)
        notifySelectionChanged()
    }

    @discardableResult
    func focusResults(row: Int? = nil) -> Bool {
        guard !results.isEmpty else { return false }
        let targetRow: Int
        if let row, row >= 0 && row < results.count {
            targetRow = row
        } else if tableView.selectedRow >= 0 && tableView.selectedRow < results.count {
            targetRow = tableView.selectedRow
        } else {
            targetRow = 0
        }
        tableView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
        tableView.scrollRowToVisible(targetRow)
        notifySelectionChanged()
        view.window?.makeFirstResponder(tableView)
        return true
    }

    func iconForFile(at path: String, isDir: Bool = false, isOffline: Bool = false, fileExtension: String? = nil) -> NSImage {
        iconResolver.iconForFile(
            at: path,
            isDir: isDir,
            isOffline: isOffline,
            isPathOffline: actionCoordinator.isPathOffline(path),
            fileExtension: fileExtension
        )
    }

    func loadCustomBundleIconIfNeeded(for result: FfiSearchResult, isOffline: Bool, into cell: SearchNameTableCellView) {
        let path = result.path
        cell.representedPath = path
        iconResolver.loadCustomBundleIconIfNeeded(
            for: path,
            isOffline: isOffline,
            isPathOffline: actionCoordinator.isPathOffline(path),
            provider: workspaceIconProvider
        ) { [weak cell] finalIcon in
            if let cell, cell.representedPath == path {
                cell.imageView?.image = finalIcon
            }
        }
    }

    func setAppliedServerSort(_ sort: FfiSearchSort) {
        appliedServerSort = sort
    }

    func displaySortedBuffer(_ sorted: [FfiSearchResult]) {
        results = sorted
    }

    func setSavedHeaderView(_ headerView: NSTableHeaderView?) {
        savedHeaderView = headerView
    }

    func setFontMetrics(fontSize: CGFloat, iconSize: CGFloat) {
        currentFontSize = fontSize
        currentIconSize = iconSize
    }

    func getColumnHeaderMenuDelegate() -> OpenWithMenuDelegate {
        columnHeaderMenuDelegate
    }

    private func scrollRowToCenterIfNeeded(_ row: Int) {
        guard row >= 0, row < results.count else { return }
        tableView.layoutSubtreeIfNeeded()
        let clipView = tableScrollView.contentView
        let viewportHeight = clipView.bounds.height
        let contentHeight = tableView.bounds.height
        guard viewportHeight > 0, contentHeight > viewportHeight else {
            tableView.scrollRowToVisible(row)
            return
        }
        let rowRect = tableView.rect(ofRow: row)
        guard !rowRect.isEmpty else {
            tableView.scrollRowToVisible(row)
            return
        }
        if clipView.bounds.contains(rowRect) {
            return
        }
        let maxScrollY = max(0, contentHeight - viewportHeight)
        let targetY = max(0, min(rowRect.midY - viewportHeight / 2.0, maxScrollY))
        clipView.setBoundsOrigin(NSPoint(x: clipView.bounds.origin.x, y: targetY))
        tableScrollView.reflectScrolledClipView(clipView)
    }

    // MARK: - Localization

    @objc func onLanguageChanged() {
        for def in Self.canonicalColumnDefinitions {
            tableView.tableColumn(withIdentifier: def.id)?.title = L(def.titleKey)
        }
        tableView.headerView?.needsDisplay = true
        tableView.menu?.refreshLocalizedTitles()
        dateTextCache.removeAll()
        sizeTextCache.removeAll()
        actionCoordinator.invalidateLocalizationCaches()
        tableView.reloadData()
        emptyStateController.refreshLocalization()
        scopeBarView.refreshLocalization()
        bottomBarController.refreshLocalization()
        bottomBarController.updateMultiSelectionSummary(for: selectedResults)
        syncEmptyStatePresentation()
        renderVolumeBanner(animated: false)
    }
}
