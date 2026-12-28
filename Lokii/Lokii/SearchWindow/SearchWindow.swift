import AppKit
import Combine
import UniformTypeIdentifiers
import Quartz
import SwiftUI

/// Container view that intercepts clicks outside interactiveCardView while routing clicks inside to the card.
private final class OverlayContainerView: NSView {
    weak var interactiveCardView: NSView?

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func hitTest(_ point: NSPoint) -> NSView? {
        if let card = interactiveCardView {
            let pointInCard = card.convert(point, from: self)
            if card.bounds.contains(pointInCard), let hitView = card.hitTest(pointInCard) {
                return hitView
            }
        }
        return self
    }

    override func mouseDown(with event: NSEvent) {}
    override func mouseUp(with event: NSEvent) {}
    override func keyDown(with event: NSEvent) {}
    override func keyUp(with event: NSEvent) {}
}

final class SearchWindow: NSWindowController {
    let engine: SearchEngine
    var defaultWindowFrame: NSRect {
        Self.calculateDefaultWindowFrame()
    }

    /// 基于指定或当前主屏幕可用工作区几何尺寸，按黄金视觉比例自适应计算默认尺寸与居中位置
    static func calculateDefaultWindowFrame(on targetScreen: NSScreen? = nil) -> NSRect {
        guard let screen = targetScreen ?? NSScreen.main ?? NSScreen.screens.first else {
            return NSRect(x: 0, y: 0, width: 960, height: 640)
        }
        return WindowFrameManager.defaultFrame(on: ScreenMetrics(screen: screen))
    }

    /// 在目标屏幕可见工作区内保留既有窗口宽高并黄金居中，避免跨屏唤醒重置用户自定义窗口尺寸
    static func calculateCenteredFrame(preservingSize size: NSSize, on screen: NSScreen) -> NSRect {
        WindowFrameManager.centeredFrame(preservingSize: size, on: ScreenMetrics(screen: screen))
    }

    let frameManager = WindowFrameManager()
    /// 程序主动调整窗口几何期间置 true，阻断 `windowDidResize` / `windowDidMove` 将自动适配写回用户偏好
    var isApplyingProgrammaticFrame = false
    /// 跨屏拖拽彻底松手静止后的安全溢出保护状态（仅当窗口宽高真实大于目标屏可见工作区时才温和收缩）
    var pendingScreenOverflowCheck = false
    var screenOverflowDebounceWorkItem: DispatchWorkItem?
    var screenOverflowButtonPollTimer: Timer?
    static let screenOverflowSettleDelay: TimeInterval = 0.16
    /// 进入空搜索隐藏态期间的重入守卫，防止同步派发空结果回调再次触发 `loadDefaultResults()`
    var isApplyingIdleEmptyState = false
    /// 是否处于受限位置下的「浏览最近修改文件」列表态（开启后即使输入为空也展示该位置结果与目录树）
    var isBrowsingScopedRecent = false
    /// 渐进式「加载更多」请求在途标记，防止重复连击并同步底栏按钮加载态
    var isLoadingMore = false
    /// 最近一次活跃检索中是否包含未引号、未否定的行内 `in:` 作用域条件
    var lastHasInlineScope = false
    let splitViewController = SearchMainSplitViewController()
    var searchResultsViewController: SearchResultsViewController { splitViewController.searchResultsViewController }
    var sidebarTreeViewController: SidebarTreeViewController { splitViewController.sidebarTreeViewController }

    var lastSearchError: String? = nil
    /// 最近一次空结果检索命中的排除规则；索引状态变化后重算空态时沿用它，避免退回普通无结果
    var lastExclusionHint: String?
    var hasAppliedFilterSyntaxHighlighting: Bool = false

    // MARK: - Pin State & Window Level
    private(set) var isPinned: Bool = false
    /// 失焦自动隐藏开关以磁盘配置为准，每次失焦时实时读取
    var hideOnBlurEnabled: Bool { engine.getConfig()?.window.hideOnBlur ?? true }
    let pinButton = NSButton()
    /// 窗口即将显示前的钩子（用于同步升格应用激活策略）；返回 true 表示本次刚从 `.accessory` 切至 `.regular`。
    var onWillShow: (() -> Bool)?
    /// 窗口完成 `orderOut` 收起后的通知钩子，用于驱动动态程序坞图标策略重算。
    var onDidHide: (() -> Void)?
    /// 请求切换至悬浮搜索条形态时回调，并携带当前查询上下文。
    var onRequestSwitchToFloatingBar: ((SearchHandoffState) -> Void)?
    /// 请求在指定目录查看大文件排行时回调。
    var onFindLargeFilesInDirectory: ((String) -> Void)?
    /// 淡出隐藏动画世代令牌：快速重新唤起时递增，取消尚未落地的旧淡出回调防止误收起。
    var hideAnimationToken: UInt64 = 0
    /// 读取系统「减弱动态效果」无障碍设置；默认查询 NSWorkspace，单测可覆写以稳定覆盖动画与零动画路径。
    var shouldReduceMotion: () -> Bool = {
        NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }
    /// 查询底层索引是否就绪；默认读取引擎统计，单测可覆写以覆盖卷状态变更触发的刷新路径。
    var isIndexReady: () -> Bool = { false }
    /// 视窗隐藏空闲超过阈值后回收结果缓冲，重新唤起时按需补搜恢复。
    static var idleBufferTrimDelay: TimeInterval = 300
    /// 窗口可见时对高频 `.totalChanged` 做的尾沿合并节流间隔。
    static var totalChangedCoalesceInterval: TimeInterval = 0.5
    private var idleTrimWorkItem: DispatchWorkItem?
    /// 缓存已配置的本地索引路径，避免每次侧边栏刷新都跨 UniFFI 反序列化完整配置。
    var cachedLocalIndexPaths: [String]?
    private var lastRenderedTotalCount: UInt64?
    private var pendingDeferredTotalCount: UInt64?
    private var totalChangedCoalesceWorkItem: DispatchWorkItem?
    private var needsSidebarLocationsRefreshOnShow = false
    private(set) var didTrimResultsWhileHidden = false
    private var unindexedVolumeMonitor: UnindexedVolumeMonitor?
    let offlineActionCoordinator = OfflineResultActionCoordinator()
    var isReconnectingOrConfirming: Bool {
        get { offlineActionCoordinator.isReconnectingOrConfirming }
        set { offlineActionCoordinator.isReconnectingOrConfirming = newValue }
    }
    var volumeReconnectService: VolumeReconnectService {
        get { offlineActionCoordinator.volumeReconnectService }
        set { offlineActionCoordinator.volumeReconnectService = newValue }
    }
    var confirmOfflineReconnectHandler: VolumeReconnectService.ReconnectConfirmHandler {
        get { offlineActionCoordinator.confirmHandler }
        set { offlineActionCoordinator.confirmHandler = newValue }
    }

    @objc func togglePin() {
        isPinned.toggle()
        guard let window = window else { return }
        window.level = isPinned ? .floating : .normal
        updatePinButtonState()
    }

    func updatePinButtonState() {
        let symbolName = isPinned ? "pin.fill" : "pin"
        let config = NSImage.SymbolConfiguration(pointSize: 13, weight: isPinned ? .semibold : .regular)
        pinButton.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: L("search.toolbar.pin"))?
            .withSymbolConfiguration(config)
        pinButton.contentTintColor = isPinned ? .controlAccentColor : .secondaryLabelColor
        pinButton.toolTip = L("search.toolbar.pin")
    }

    var searchField: NSSearchField!
    let searchContainer = NSView()
    let searchDivider = NSBox()
    let caseSensitivityButton = CaseSensitivityButton()
    let fuzzyModeButton = FuzzyModeButton()
    let regexModeButton = RegexModeButton()
    let matchPathButton = MatchPathButton()
    let filterButton = FilterTriggerButton()
    let filterPopoverController = FilterPopoverController()
    let recentSearchDropdownController = RecentSearchDropdownController()
    /// 检索意图、防抖与代际淘汰统一由检索会话持有，本视窗只负责渲染
    let session: SearchSession
    var needsSearchRefreshOnShow = false
    var statusText: LocalizedText = .key("search.indexing") {
        didSet { updateStatusLabel() }
    }
    /// 外置卷/网络卷后台扫描摘要；本地索引重建期间让位给重建进度
    var volumeScanText: String? {
        didSet {
            guard volumeScanText != oldValue else { return }
            updateStatusLabel()
            syncInlineProgress()
        }
    }
    var searchMatchText: LocalizedText? = nil {
        didSet { updateStatusLabel() }
    }

    // Loading overlay
    var loadingOverlay: NSView?
    var overlayState: IndexingOverlayState?
    var overlayShownAt: Date?
    var isInlineProgressActive: Bool = false
    var originalSearchPlaceholder: String { L("search.placeholder") }

    var isOverlayVisible: Bool {
        loadingOverlay != nil
    }

    /// 索引阶段由引擎的共享索引状态统一裁决（并发 initialize / rebuild 事件不会误结束对方阶段），本视窗只渲染
    var indexingState: IndexPhase { engine.indexStatus.phase }
    var indexStatusCancellables: Set<AnyCancellable> = []
    var volumeStatusCancellable: AnyCancellable?
    weak var rebuildMenuController: IndexRebuildMenuController?
    /// 本次运行中用户收起的横幅记录；有新卷进入对应状态或重启后自动重新展示。
    var bannerDismissals = VolumeBannerDismissals()

    init(engine: SearchEngine, session: SearchSession? = nil) {
        self.engine = engine
        self.session = session ?? SearchSession(engine: engine)
        self.isIndexReady = { [weak engine] in engine?.stats.isReady ?? false }

        let window = LokiiWindow(
            contentRect: Self.calculateDefaultWindowFrame(),
            styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        // 不启用 titlebarAppearsTransparent：统一工具栏（.unified）与分栏控制器已原生承载无界顶栏，
        // 透明标题栏会开启点击穿透并诱发客户端与 WindowServer 服务端双重拖拽冲突。
        window.titleVisibility = .hidden
        window.title = "Lokii"
        window.toolbarStyle = .unified
        window.minSize = NSSize(width: 780, height: 420)
        window.isReleasedWhenClosed = false

        super.init(window: window)

        self.session.onHistoryDidChange = { [weak self] in
            self?.syncRecentSearchesUI()
        }

        splitViewController.delegate = self
        window.contentViewController = splitViewController

        window.onEscape = { [weak self] in
            self?.handleEscape()
        }
        window.onReturn = { [weak self] in
            self?.openSelected()
        }
        window.onCommandF = { [weak self] in
            self?.focusSearchField()
        }
        window.onOptionF = { [weak self] in
            guard let self = self else { return }
            if self.recentSearchDropdownController.isShown {
                self.recentSearchDropdownController.close()
            }
            self.filterPopoverController.toggle(relativeTo: self.filterButton)
        }
        window.onCommandP = { [weak self] in
            self?.togglePin()
        }
        window.onCommandShiftM = { [weak self] in
            self?.requestSwitchToFloatingBar()
        }

        setupUI()
        reloadWindowBehavior()
        applyInitialWindowFrame()
        window.delegate = self
        window.contentView?.wantsLayer = true
        configureRecentSearchTrigger()
        syncRecentSearchesUI()
        setupNotifications()
        onLanguageChanged()
        updateEmptyState()
        unindexedVolumeMonitor = UnindexedVolumeMonitor(engine: engine) { [weak self] volumes in
            self?.searchResultsViewController.updateUnindexedExternalVolumes(volumes)
        }

        searchResultsViewController.onManageIndexRules = { [weak self] in
            let pathHint: String?
            if let self, self.lastExclusionHint != nil {
                pathHint = SearchSession.diagnosticPathCandidate(from: self.searchField?.stringValue ?? "")
            } else {
                pathHint = nil
            }
            (NSApp.delegate as? AppDelegate)?.openIndexPreferences(diagnosticPath: pathHint)
        }
        searchResultsViewController.onVolumeBannerConfirmAll = { [weak engine] in
            engine?.confirmAllPendingVolumeScans()
        }
        searchResultsViewController.onCancelVolumeScan = { [weak engine] status in
            engine?.cancelVolumeScan(pathOrId: status.volumeId)
        }
        searchResultsViewController.onVolumeBannerChooseRescan = { [weak engine] volumes, setting in
            guard let engine else { return }
            for status in volumes {
                engine.setVolumeRescan(configuredPath: status.configuredPath, setting: setting)
            }
        }
        searchResultsViewController.onVolumeBannerDismiss = { [weak self, weak engine] state in
            guard let self, let engine else { return }
            self.bannerDismissals.dismiss(state)
            _ = self.refreshVolumeBanner(with: engine.volumeStatuses)
        }
        searchResultsViewController.onVolumeBannerConfigure = {
            (NSApp.delegate as? AppDelegate)?.openIndexPreferences()
        }
        // 订阅核心卷状态增量流（已消除冷启动空快照重放及重复广播），避免移交期间误重置 .volume 作用域。
        volumeStatusCancellable = engine.volumeStatusUpdates
            .sink { [weak self] update in
                self?.handleVolumeStatusUpdate(update)
            }
        _ = refreshVolumeBanner(with: engine.volumeStatuses)
        searchResultsViewController.canReconnectOfflinePathHandler = { [weak engine] path in
            engine?.offlineReconnectDescriptor(forPath: path)?.canAutoReconnect == true
        }
        searchResultsViewController.onRequestReconnectOfflineAction = { [weak self] item, action in
            self?.handleOfflineResultAction(item, action: action)
        }
        searchResultsViewController.onSelectVolumeScope = { [weak self] item in
            guard let self else { return }
            if let volumeId = item.volumeId {
                self.selectSidebarLocation(.volume(volumeId: volumeId), displayName: item.displayName)
                self.focusSearchField()
            } else {
                (NSApp.delegate as? AppDelegate)?.openIndexPreferences()
            }
        }
        searchResultsViewController.onRequestLoadMore = { [weak self] in
            self?.performLoadMore()
        }
        searchResultsViewController.onBrowseScopedRecent = { [weak self] in
            self?.browseScopedRecent()
        }
        searchResultsViewController.onSwitchToAllLocations = { [weak self] in
            self?.clearScopeAndRefresh()
        }
        searchResultsViewController.scopeBarView.onSelectSegment = { [weak self] target in
            guard let self else { return }
            switch target {
            case .locationRoot:
                self.exitDirectoryFocusAndRefresh()
            case .focusedRoot:
                self.returnToFocusedRootAndRefresh()
            }
        }
        searchResultsViewController.scopeBarView.onExpandSubtree = { [weak self] in
            guard let self, let path = self.session.scope.activePathForInsertIn else { return }
            self.focusDirectoryAndRefresh(path)
        }
        searchResultsViewController.scopeBarView.onConvertToQuery = { [weak self] in
            guard let self, let path = self.resolvedPathForInsertIn() else { return }
            self.insertScopeInQuery(path)
        }
        searchResultsViewController.scopeBarView.onClearScope = { [weak self] in
            self?.clearScopeAndRefresh()
        }
        searchResultsViewController.onSelectSyntaxExample = { [weak self] example in
            self?.applySyntaxExample(example)
        }
        searchResultsViewController.onSelectRecentSearch = { [weak self] query in
            self?.applySyntaxExample(query)
        }
        searchResultsViewController.onRemoveRecentSearch = { [weak self] query in
            self?.removeRecentSearch(query)
        }
        searchResultsViewController.onClearRecentSearches = { [weak self] in
            self?.clearRecentSearches()
        }
        searchResultsViewController.onEnableMatchPath = { [weak self] in
            self?.enableMatchPathFromEmptyState()
        }
        searchResultsViewController.onEnableFuzzyMode = { [weak self] in
            guard let self, self.session.mode != .fuzzy else { return }
            self.toggleMode(.fuzzy)
        }
        searchResultsViewController.onOpenFilterPopover = { [weak self] in
            guard let self else { return }
            if self.recentSearchDropdownController.isShown {
                self.recentSearchDropdownController.close()
            }
            self.filterPopoverController.toggle(relativeTo: self.filterButton)
        }
        searchResultsViewController.onOpenFDAGuide = {
            FDAGuideWindowController.show()
        }
        searchResultsViewController.isPathOfflineHandler = { [weak engine] path in
            engine?.isPathOffline(path) ?? false
        }
        searchResultsViewController.onExcludeDirectory = { [weak self, weak engine] dirPath in
            guard let self = self, let engine = engine else { return }
            guard var config = engine.getConfig() else { return }
            if !config.index.excludePaths.contains(dirPath) {
                config.index.excludePaths.append(dirPath)
                _ = engine.updateConfig(config)
                let currentQuery = self.searchField.stringValue
                if currentQuery.isEmpty {
                    self.loadDefaultResults()
                } else {
                    self.performSearch(query: currentQuery)
                }
            }
        }
        searchResultsViewController.onFindLargeFilesInDirectory = { [weak self] dirPath in
            self?.onFindLargeFilesInDirectory?(dirPath)
        }
        // 终端唤起按当前配置派发，闭包在装配点注入而非依赖进程级全局状态
        searchResultsViewController.openInTerminalHandler = { [weak engine] urls in
            TerminalLauncher.openBatch(
                at: urls,
                preferredIdentifier: engine?.getConfig()?.general.terminalBundleId
            )
        }
        searchResultsViewController.updateFDAStatus(hasFDA: engine.hasFullDiskAccess)
        if engine.stats.isReady {
            loadDefaultResults()
        }
    }

    /// 一键恢复自适应默认窗口尺寸并清除全部按屏尺寸与持久化位置
    @objc func resetToDefaultWindowFrame() {
        guard let window else { return }
        frameManager.clearAllCustomSizesAndOrigin()
        NotificationCenter.default.post(name: .lokiiWindowSizesDidChange, object: nil)
        let targetScreen = window.screen ?? NSScreen.main ?? NSScreen.screens.first
        let targetFrame = Self.calculateDefaultWindowFrame(on: targetScreen)
        applyProgrammaticFrame(targetFrame, display: true, animate: true)
    }

    func currentHandoffState() -> SearchHandoffState {
        session.handoffState(query: searchField?.stringValue ?? "")
    }

    private func applyQueryAndScopeToUI(
        _ query: String,
        clearDirectoryFilter: Bool,
        browsingScopedRecent: Bool
    ) {
        didTrimResultsWhileHidden = false
        needsSearchRefreshOnShow = false
        applyScopeTransition(
            browsingScopedRecent: browsingScopedRecent,
            clearDirectoryFilter: clearDirectoryFilter,
            clearInlineScope: true,
            syncUI: false,
            refreshResults: false
        )
        searchField.stringValue = query
        updateCaseSensitivityButtonState()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        updateFilterButtonState(forQuery: query)
        applyQuerySyntaxHighlighting()
        refreshSidebarLocations()
        syncScopeAndLoadMoreUI(hasMore: false)
        updateEmptyState()
        refreshCurrentResults()
    }

    func applyHandoffState(_ state: SearchHandoffState) {
        session.apply(state)
        applyQueryAndScopeToUI(
            state.query,
            clearDirectoryFilter: false,
            browsingScopedRecent: state.scope.normalizedFocusedRoot != nil
        )
    }

    /// 接收外部深链接参数：按会话裁决的渲染意图填充或刷新窗口状态。
    func applyExternalSearchRequest(_ request: ExternalSearchRequest) {
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
        }
        if filterPopoverController.isShown {
            filterPopoverController.close()
        }

        switch session.applyExternalSearch(request, currentQuery: searchField.stringValue) {
        case let .applyQuery(targetQuery):
            applyQueryAndScopeToUI(
                targetQuery,
                clearDirectoryFilter: true,
                browsingScopedRecent: false
            )
        case .refreshCurrentQuery:
            didTrimResultsWhileHidden = false
            needsSearchRefreshOnShow = false
            updateCaseSensitivityButtonState()
            updateFuzzyModeButtonState()
            updateRegexModeButtonState()
            updateMatchPathButtonState()
            performSearch(query: searchField.stringValue)
        case .activateOnly:
            updateCaseSensitivityButtonState()
            updateFuzzyModeButtonState()
            updateRegexModeButtonState()
            updateMatchPathButtonState()
        }
    }

    @objc func requestSwitchToFloatingBar() {
        onRequestSwitchToFloatingBar?(currentHandoffState())
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        volumeStatusCancellable?.cancel()
        idleTrimWorkItem?.cancel()
        idleTrimWorkItem = nil
        totalChangedCoalesceWorkItem?.cancel()
        totalChangedCoalesceWorkItem = nil
        cancelPendingScreenOverflowCheck()
        NotificationCenter.default.removeObserver(self)
    }

    @discardableResult
    func refreshVolumeBanner(with statuses: [FfiVolumeStatus]) -> Bool {
        // 卷离开对应状态（如确认扫描完成、拔出后重新插入）即从收起记录清理，确保后续再次进入时正常弹出。
        bannerDismissals.prune(against: statuses)
        let bannerState = VolumeBannerResolver.resolve(
            statuses: statuses,
            dismissals: bannerDismissals
        )
        searchResultsViewController.updateVolumeBanner(state: bannerState)
        searchResultsViewController.updateTrackedVolumeStatuses(statuses)

        // 卷扫描进度与本地重建同在底栏右侧呈现，顶部提示条只留给需要用户决定的事
        let syncing = VolumeScanProgress.syncingVolumes(in: statuses)
        searchResultsViewController.updateVolumeScanProgress(syncing)
        volumeScanText = VolumeScanProgress.summary(for: syncing)
        syncRebuildButtonState(using: statuses)

        let didResetScope = validateActiveVolumeScope(against: statuses)
        refreshSidebarLocations(statuses: statuses)
        syncScopeAndLoadMoreUI(hasMore: splitViewController.currentHasMore, statuses: statuses)
        return didResetScope
    }

    override func showWindow(_ sender: Any?) {
        showWindow(sender, focusBehavior: .selectAll)
    }

    func showWindow(_ sender: Any?, focusBehavior: SearchFieldFocusBehavior) {
        guard let window = window else { return }

        hideAnimationToken &+= 1
        let showToken = hideAnimationToken
        let upgradedToRegular = onWillShow?() ?? false
        let reduceMotion = shouldReduceMotion()

        if window.isMiniaturized {
            window.deminiaturize(nil)
        }

        // 若窗口当前可见但停留在其他桌面空间（Space），先静默移出再于当前活跃空间就地呈现；
        // 避免常驻 .moveToActiveSpace 在「显示器具有单独的空间」模式下于跨屏交界处干扰拖拽。
        if window.isVisible && !window.isOnActiveSpace {
            window.orderOut(nil)
        }

        idleTrimWorkItem?.cancel()
        idleTrimWorkItem = nil
        syncRecentSearchesUI()
        flushPendingTotalChangedIfNeeded()

        let isFirstAppear = !window.isVisible
        if isFirstAppear {
            let mouseLoc = NSEvent.mouseLocation
            let mouseScreen = NSScreen.screens.first { NSMouseInRect(mouseLoc, $0.frame, false) }
            if let targetScreen = mouseScreen ?? window.screen ?? NSScreen.main ?? NSScreen.screens.first {
                let allMetrics = NSScreen.screens.map { ScreenMetrics(screen: $0) }
                let newFrame = frameManager.frameOnShow(
                    currentFrame: window.frame,
                    targetScreen: ScreenMetrics(screen: targetScreen),
                    allScreens: allMetrics,
                    rememberPosition: shouldRememberWindowPosition
                )
                applyProgrammaticFrame(newFrame, display: false, animate: false)
            }

            // 在窗口显现前完成首帧布局定型，并跳过仅作用于 contentView 的缩放动画，
            // 避免外框/统一工具栏先以 100% 出现而内部列表区二次弹跳。
            window.layoutIfNeeded()
            window.alphaValue = reduceMotion ? 1.0 : 0.0
        }

        super.showWindow(sender)
        if didTrimResultsWhileHidden {
            didTrimResultsWhileHidden = false
            needsSearchRefreshOnShow = false
            refreshCurrentResults()
        } else if needsSearchRefreshOnShow {
            needsSearchRefreshOnShow = false
            if let query = searchField?.stringValue,
               !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                performSearch(query: query)
            }
        }
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        if focusBehavior == .cursorAtEnd {
            focusSearchField()
        } else {
            window.makeFirstResponder(searchField)
            if let editor = searchField.currentEditor() {
                editor.selectAll(nil)
            }
        }

        // 从 `.accessory` 升格到 `.regular` 时，若系统异步完成进程类型变换导致首帧未夺回焦点，
        // 在下一轮主线程 tick 做一次受令牌保护的补激活，避免搜索框无法直接键入。
        if upgradedToRegular {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.hideAnimationToken == showToken,
                      let window = self.window, window.isVisible, !NSApp.isActive else { return }
                NSApp.activate(ignoringOtherApps: true)
                window.makeKeyAndOrderFront(nil)
                if focusBehavior == .cursorAtEnd {
                    self.focusSearchField()
                } else {
                    window.makeFirstResponder(self.searchField)
                }
            }
        }

        if isFirstAppear && !reduceMotion {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.12
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                window.animator().alphaValue = 1.0
            }
        } else {
            // 窗口可能正处于淡出收起动画中途（isVisible 仍为 true）；用零时长动画覆盖在途的透明度衰减，
            // 防止旧淡出回调被令牌取消后窗口停留在全透明状态。
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0
                window.animator().alphaValue = 1.0
            }
            window.alphaValue = 1.0
        }
    }

    /// 统一窗口收起入口：成对关闭过滤浮层与快速查看面板，避免失焦隐藏或全局快捷键收起残留浮窗
    func hideWindow(animated: Bool = true, endReason: SearchSession.ViewingEndReason = .dismissed) {
        cancelPendingScreenOverflowCheck()
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
        }
        if filterPopoverController.isShown {
            filterPopoverController.close()
        }
        if QLPreviewPanel.sharedPreviewPanelExists() {
            let panel = QLPreviewPanel.shared()
            // 仅在面板由搜索结果控制器或本窗口持有时收起，避免误关工具箱的快速查看面板
            let ownsPanel = (panel?.currentController as AnyObject?) === searchResultsViewController
                || (panel?.currentController as? NSView)?.window === self.window
            if panel?.isVisible == true && ownsPanel {
                panel?.orderOut(nil)
            }
        }
        guard let window = window, window.isVisible else { return }
        // 收起期间仅更新持久化队列，不重建空态胶囊视图；下次 showWindow 时会统一同步 UI，保持淡出零卡顿。
        session.endViewing(reason: endReason)
        if let sheet = window.attachedSheet {
            window.endSheet(sheet, returnCode: .cancel)
        }

        hideAnimationToken &+= 1
        let hideToken = hideAnimationToken

        guard animated && !shouldReduceMotion() else {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0
                window.animator().alphaValue = 1.0
            }
            window.orderOut(nil)
            window.alphaValue = 1.0
            onDidHide?()
            scheduleIdleBufferTrim()
            return
        }

        // Remove scale pop on close for cleaner exit
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.15
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            window.animator().alphaValue = 0.0
        }, completionHandler: { [weak self] in
            guard let self, self.hideAnimationToken == hideToken else { return }
            self.window?.orderOut(nil)
            self.window?.alphaValue = 1.0
            self.onDidHide?()
            self.scheduleIdleBufferTrim()
        })
    }

    private func scheduleIdleBufferTrim() {
        idleTrimWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            self?.releaseIdleBuffers()
        }
        idleTrimWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.idleBufferTrimDelay, execute: work)
    }

    /// 隐藏态空闲后释放结果数组，保留搜索框关键词与作用域以便下次唤起时无缝补搜。
    func releaseIdleBuffers() {
        idleTrimWorkItem?.cancel()
        idleTrimWorkItem = nil
        guard window?.isVisible != true, !splitViewController.rawResults.isEmpty else { return }
        splitViewController.applyResults(
            [],
            kind: .clear(scope: session.scope, deferTreeBuild: true)
        )
        didTrimResultsWhileHidden = true
        MemoryReclaimer.reclaimProcessMemory()
    }

    @objc func hideWindowWithAnimation() {
        hideWindow(animated: true)
    }

    // MARK: - UI Setup

    func setupUI() {
        // ── Toolbar with standard sidebar toggle, tracking separator, and search field ──
        searchContainer.translatesAutoresizingMaskIntoConstraints = false

        searchField = NSSearchField()
        searchField.translatesAutoresizingMaskIntoConstraints = false
        searchField.placeholderString = L("search.placeholder")
        searchField.font = .systemFont(ofSize: 14)
        // 启用单行文本原生水平滚动，确保输入与粘贴超长路径时光标始终在末尾可视区
        searchField.cell?.isScrollable = true
        searchField.cell?.wraps = false
        searchField.cell?.lineBreakMode = .byClipping
        // 禁用内层独立外焦点环，由外层工具栏胶囊统一承载边缘轮廓，消除双重线框嵌套
        searchField.focusRingType = .none
        searchField.delegate = self
        searchField.sendsSearchStringImmediately = false
        searchField.sendsWholeSearchString = false

        searchDivider.translatesAutoresizingMaskIntoConstraints = false
        searchDivider.boxType = .custom
        searchDivider.borderWidth = 0
        searchDivider.fillColor = .separatorColor

        caseSensitivityButton.translatesAutoresizingMaskIntoConstraints = false
        caseSensitivityButton.target = self
        caseSensitivityButton.action = #selector(caseSensitivityButtonClicked(_:))
        caseSensitivityButton.setContentHuggingPriority(.required, for: .horizontal)
        caseSensitivityButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        fuzzyModeButton.translatesAutoresizingMaskIntoConstraints = false
        fuzzyModeButton.target = self
        fuzzyModeButton.action = #selector(fuzzyModeButtonClicked(_:))
        fuzzyModeButton.setContentHuggingPriority(.required, for: .horizontal)
        fuzzyModeButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        regexModeButton.translatesAutoresizingMaskIntoConstraints = false
        regexModeButton.target = self
        regexModeButton.action = #selector(regexModeButtonClicked(_:))
        regexModeButton.setContentHuggingPriority(.required, for: .horizontal)
        regexModeButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        matchPathButton.translatesAutoresizingMaskIntoConstraints = false
        matchPathButton.target = self
        matchPathButton.action = #selector(matchPathButtonClicked(_:))
        matchPathButton.setContentHuggingPriority(.required, for: .horizontal)
        matchPathButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        filterButton.translatesAutoresizingMaskIntoConstraints = false
        filterButton.isBordered = false
        filterButton.focusRingType = .none
        filterButton.imagePosition = .imageLeading
        filterButton.font = .systemFont(ofSize: 11, weight: .semibold)
        filterButton.target = self
        filterButton.action = #selector(filterButtonClicked(_:))
        filterButton.setContentHuggingPriority(.required, for: .horizontal)
        filterButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        searchContainer.addSubview(searchField)
        searchContainer.addSubview(caseSensitivityButton)
        searchContainer.addSubview(fuzzyModeButton)
        searchContainer.addSubview(regexModeButton)
        searchContainer.addSubview(matchPathButton)
        searchContainer.addSubview(searchDivider)
        searchContainer.addSubview(filterButton)

        NSLayoutConstraint.activate([
            searchContainer.heightAnchor.constraint(equalToConstant: 28),
            searchContainer.widthAnchor.constraint(greaterThanOrEqualToConstant: 360),

            searchField.widthAnchor.constraint(greaterThanOrEqualToConstant: 240),
            searchField.leadingAnchor.constraint(equalTo: searchContainer.leadingAnchor),
            searchField.trailingAnchor.constraint(equalTo: caseSensitivityButton.leadingAnchor, constant: -6),
            searchField.centerYAnchor.constraint(equalTo: searchContainer.centerYAnchor),
            searchField.heightAnchor.constraint(equalToConstant: 28),

            caseSensitivityButton.trailingAnchor.constraint(equalTo: fuzzyModeButton.leadingAnchor, constant: -4),
            caseSensitivityButton.centerYAnchor.constraint(equalTo: searchContainer.centerYAnchor),
            caseSensitivityButton.widthAnchor.constraint(equalToConstant: 28),
            caseSensitivityButton.heightAnchor.constraint(equalToConstant: 20),

            fuzzyModeButton.trailingAnchor.constraint(equalTo: regexModeButton.leadingAnchor, constant: -4),
            fuzzyModeButton.centerYAnchor.constraint(equalTo: searchContainer.centerYAnchor),
            fuzzyModeButton.widthAnchor.constraint(equalToConstant: 28),
            fuzzyModeButton.heightAnchor.constraint(equalToConstant: 20),

            regexModeButton.trailingAnchor.constraint(equalTo: matchPathButton.leadingAnchor, constant: -4),
            regexModeButton.centerYAnchor.constraint(equalTo: searchContainer.centerYAnchor),
            regexModeButton.widthAnchor.constraint(equalToConstant: 28),
            regexModeButton.heightAnchor.constraint(equalToConstant: 20),

            matchPathButton.trailingAnchor.constraint(equalTo: searchDivider.leadingAnchor, constant: -5),
            matchPathButton.centerYAnchor.constraint(equalTo: searchContainer.centerYAnchor),
            matchPathButton.widthAnchor.constraint(equalToConstant: 28),
            matchPathButton.heightAnchor.constraint(equalToConstant: 20),

            searchDivider.trailingAnchor.constraint(equalTo: filterButton.leadingAnchor, constant: -5),
            searchDivider.centerYAnchor.constraint(equalTo: searchContainer.centerYAnchor),
            searchDivider.widthAnchor.constraint(equalToConstant: 1),
            searchDivider.heightAnchor.constraint(equalToConstant: 14),

            filterButton.trailingAnchor.constraint(equalTo: searchContainer.trailingAnchor, constant: -4),
            filterButton.centerYAnchor.constraint(equalTo: searchContainer.centerYAnchor),
            filterButton.widthAnchor.constraint(equalToConstant: 32),
            filterButton.heightAnchor.constraint(equalToConstant: 22),
        ])

        filterPopoverController.configure(
            searchField: searchField,
            onSearch: { [weak self] query in
                guard let self = self else { return }
                self.session.adoptQuery(query)
                if query.isEmpty {
                    self.searchResultsViewController.updateBottomPath(for: nil)
                    self.loadDefaultResults()
                } else {
                    self.performSearch(query: query)
                }
            },
            onFilterStateChanged: { [weak self] state in
                self?.updateFilterButton(state: state)
            }
        )
        updateFilterButtonState(forQuery: searchField.stringValue)

        recentSearchDropdownController.onSelect = { [weak self] query in
            self?.selectRecentSearch(query)
        }
        recentSearchDropdownController.onRemove = { [weak self] query in
            self?.removeRecentSearch(query)
        }
        recentSearchDropdownController.onClear = { [weak self] in
            self?.clearRecentSearches()
        }
        recentSearchDropdownController.onClose = { [weak self] in
            guard let self, self.window?.isVisible == true, NSApp.isActive,
                  self.window?.firstResponder === self.window else { return }
            self.focusSearchField()
        }

        let toolbar = LokiiToolbar(identifier: "LokiiMainToolbar")
        toolbar.delegate = self
        toolbar.displayMode = .iconOnly
        toolbar.allowsUserCustomization = false
        if #available(macOS 15.0, *) {
            toolbar.allowsDisplayModeCustomization = false
        }
        window?.toolbar = toolbar
    }

    // MARK: - Recent Searches Dropdown (attached under the search bar)

    /// 记录当前检索词，队列变化由 `session.onHistoryDidChange` 统一同步至 UI
    func recordCurrentSearchQueryIfNeeded() {
        session.noteResultConsumed()
    }

    func selectRecentSearch(_ query: String) {
        session.adoptQuery(query)
        searchField.stringValue = query
        syncInputChrome(for: query)
        focusSearchField()
        performSearch(query: query)
    }

    func removeRecentSearch(_ query: String) {
        session.removeHistoryEntry(query)
    }

    func clearRecentSearches() {
        session.clearHistory()
    }

    @objc func toggleRecentSearchesDropdown(_ sender: Any?) {
        if filterPopoverController.isShown {
            filterPopoverController.close()
        }
        recentSearchDropdownController.toggle(
            relativeTo: searchContainer,
            entries: session.history.entries
        )
    }

    func configureRecentSearchTrigger() {
        let historyTitle = L("search.history.title")
        if let searchCell = searchField?.cell as? NSSearchFieldCell {
            searchCell.searchMenuTemplate = nil
            if let searchButtonCell = searchCell.searchButtonCell {
                let config = NSImage.SymbolConfiguration(pointSize: 14, weight: .regular)
                if let image = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: historyTitle)?.withSymbolConfiguration(config) {
                    image.isTemplate = true
                    searchButtonCell.image = image
                }
                searchButtonCell.target = self
                searchButtonCell.action = #selector(toggleRecentSearchesDropdown(_:))
            }
        }
        searchField?.toolTip = historyTitle
        searchField?.needsDisplay = true
    }

    func syncRecentSearchesUI() {
        let history = session.history.entries
        searchResultsViewController.updateRecentSearches(history)
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.update(entries: history)
        }
    }

    // MARK: - Notifications

    func setupNotifications() {
        let nc = NotificationCenter.default
        nc.addObserver(self, selector: #selector(onLanguageChanged),
                       name: L10n.languageChangedNotification, object: nil)
        engine.indexStatus.effects
            .sink { [weak self] effect in self?.render(effect) }
            .store(in: &indexStatusCancellables)
        engine.indexStatus.$phase
            .removeDuplicates()
            .dropFirst()
            .sink { [weak self] _ in
                // @Published 在赋值前发出，推迟到本轮结束后按新阶段刷新空态
                DispatchQueue.main.async { self?.updateEmptyState() }
            }
            .store(in: &indexStatusCancellables)
        nc.addObserver(self, selector: #selector(onConfigReloaded(_:)),
                       name: SearchEngine.configReloadedNotification, object: nil)
        nc.addObserver(self, selector: #selector(onAppDidBecomeActive),
                       name: NSApplication.didBecomeActiveNotification, object: nil)
        nc.addObserver(self, selector: #selector(resetToDefaultWindowFrame),
                       name: .lokiiResetWindowSize, object: nil)
        nc.addObserver(self, selector: #selector(onMatchPathDidChange(_:)),
                       name: SearchSession.matchPathDidChangeNotification, object: nil)
        updateMatchPathButtonState()
    }

    @objc func onAppDidBecomeActive() {
        let hasFDA = engine.hasFullDiskAccess
        searchResultsViewController.updateFDAStatus(hasFDA: hasFDA)
        guard let state = overlayState else { return }
        state.syncDismissedState()
        if hasFDA {
            state.markFDAGranted()
        }
    }

    @objc func onLanguageChanged() {
        searchField.placeholderString = L(isInlineProgressActive ? "search.indexingIncomplete" : "search.placeholder")
        if let toolbar = window?.toolbar {
            for item in toolbar.items {
                if item.itemIdentifier == .toggleSidebar {
                    item.label = L("search.toggleSidebar")
                    item.paletteLabel = L("search.toggleSidebar")
                    item.toolTip = L("search.toggleSidebar")
                } else if item.itemIdentifier == .searchField {
                    item.label = L("search.placeholder")
                    item.paletteLabel = L("search.placeholder")
                } else if item.itemIdentifier == .pinWindow {
                    item.label = L("search.toolbar.pin")
                    item.paletteLabel = L("search.toolbar.pin")
                    item.toolTip = L("search.toolbar.pin")
                    updatePinButtonState()
                } else if item.itemIdentifier == .resetWindowSize {
                    item.label = L("window.viewOptions")
                    item.paletteLabel = L("window.viewOptions")
                    item.toolTip = L("window.viewOptions")
                    if let button = item.view as? NSButton {
                        button.toolTip = L("window.viewOptions")
                        button.menu = buildViewOptionsMenu()
                    }
                }
            }
        }
        let statuses = engine.volumeStatuses
        splitViewController.onLanguageChanged()
        refreshSidebarLocations(statuses: statuses)
        if case .scopedReady = searchResultsViewController.emptyState {
            let info = scopeDisplayInfo(for: session.scope, statuses: statuses)
            searchResultsViewController.emptyState = .scopedReady(
                scopeName: info.name,
                entryCount: info.entryCount,
                isOffline: info.isOffline
            )
        }
        syncScopeAndLoadMoreUI(hasMore: splitViewController.currentHasMore, statuses: statuses)
        recentSearchDropdownController.reloadLocalization()
        configureRecentSearchTrigger()
        syncRecentSearchesUI()
        updateStatusLabel()
        updateFilterButtonState(forQuery: searchField.stringValue)
        caseSensitivityButton.updateTooltipAndAccessibility()
        fuzzyModeButton.updateTooltipAndAccessibility()
        regexModeButton.updateTooltipAndAccessibility()
        matchPathButton.updateTooltipAndAccessibility()
        overlayState?.headingText = L("search.buildingIndex")
        overlayState?.statusText = L("search.scanningFiles")
    }

    func updateStatusLabel() {
        let base = (isInlineProgressActive ? nil : volumeScanText) ?? statusText.string
        let formatted: String
        if let match = searchMatchText, !match.string.isEmpty {
            let template = L("search.statusWithMatches")
            formatted = template == "search.statusWithMatches"
                ? "\(match.string) | \(base)"
                : String(format: template, match.string, base)
        } else {
            formatted = base
        }
        searchResultsViewController.updateStatusText(formatted)
    }

    /// 渲染索引状态副作用：冷启动以全窗遮罩呈现进度，热启动与重建以内联指示器呈现
    func render(_ effect: IndexStatusEffect) {
        switch effect {
        case let .startup(isColdStart):
            if isColdStart {
                showLoadingOverlay(heading: L("search.buildingIndex"))
            } else {
                statusText = .key("search.loadingIndex")
            }
            updateEmptyState()

        case .rebuildStarted:
            syncRebuildButtonState()
            searchResultsViewController.setRebuildSpinning(true)
            statusText = .key("search.indexing")
            showInlineProgress()

        case let .progress(scanned, isColdStartScan):
            statusText = .formatted("search.indexingCount", formatFileCount(scanned))
            if isColdStartScan {
                overlayState?.scannedCount = scanned
            }

        case let .totalChanged(total):
            if total == lastRenderedTotalCount && pendingDeferredTotalCount == nil {
                return
            }
            if pendingDeferredTotalCount == total {
                return
            }
            if overlayState != nil {
                overlayState?.scannedCount = total
            }
            pendingDeferredTotalCount = total
            if window?.isVisible != true {
                // 窗口不可见时仅登记最新总数并延后到 showWindow 一次性补刷，避免后台 FSEvents 持续触发 AppKit 布局。
                needsSidebarLocationsRefreshOnShow = true
                totalChangedCoalesceWorkItem?.cancel()
                totalChangedCoalesceWorkItem = nil
                return
            }
            if Self.totalChangedCoalesceInterval <= 0 {
                flushPendingTotalChangedIfNeeded()
                return
            }
            if totalChangedCoalesceWorkItem == nil {
                let work = DispatchWorkItem { [weak self] in
                    self?.flushPendingTotalChangedIfNeeded()
                }
                totalChangedCoalesceWorkItem = work
                DispatchQueue.main.asyncAfter(deadline: .now() + Self.totalChangedCoalesceInterval, execute: work)
            }

        case let .finished(fromColdStart):
            let hadDeferredTotal = pendingDeferredTotalCount != nil || needsSidebarLocationsRefreshOnShow
            cancelTotalChangedCoalescing()
            let total = engine.stats.totalCount
            lastRenderedTotalCount = total
            if hadDeferredTotal {
                statusText = .formatted("search.indexedCount", formatFileCount(total))
            }
            if fromColdStart {
                hideLoadingOverlay()
            } else {
                hideInlineProgress()
            }
            searchResultsViewController.setRebuildSpinning(false)
            syncRebuildButtonState()
            searchResultsViewController.updateFDAStatus(hasFDA: engine.hasFullDiskAccess)
            refreshSidebarLocations()
            refreshCurrentResults()

        case .refreshResults:
            let hadDeferredTotal = pendingDeferredTotalCount != nil || needsSidebarLocationsRefreshOnShow
            cancelTotalChangedCoalescing()
            let total = engine.stats.totalCount
            lastRenderedTotalCount = total
            if hadDeferredTotal {
                statusText = .formatted("search.indexedCount", formatFileCount(total))
            }
            searchResultsViewController.updateFDAStatus(hasFDA: engine.hasFullDiskAccess)
            refreshSidebarLocations()
            refreshCurrentResults()

        case .rebuildFailed:
            hideInlineProgress()
            searchResultsViewController.setRebuildSpinning(false)
            syncRebuildButtonState()
            statusText = .formatted("search.indexedCount", formatFileCount(engine.stats.totalCount))

        case let .initializationFailed(message):
            session.invalidate()
            loadingOverlay?.removeFromSuperview()
            loadingOverlay = nil
            overlayState = nil
            hideInlineProgress()
            searchField.isEnabled = false
            syncRebuildButtonState()
            searchResultsViewController.setRebuildSpinning(false)
            statusText = .key("search.initializationFailed")

            let alert = NSAlert()
            alert.alertStyle = .critical
            alert.messageText = L("search.initializationFailed")
            alert.informativeText = L("search.initializationFailedHelp") + "\n\n" + message
            alert.addButton(withTitle: L("ok"))
            if let window {
                alert.beginSheetModal(for: window)
            }
        }
    }

    func refreshCurrentResults(
        isSubdirectoryFill: Bool = false,
        preserveScrollOrigin: Bool = false,
        autoSelectFirstRow: Bool = true
    ) {
        let currentText = searchField.stringValue
        if currentText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            loadDefaultResults(
                isSubdirectoryFill: isSubdirectoryFill,
                preserveScrollOrigin: preserveScrollOrigin
            )
        } else {
            performSearch(
                query: currentText,
                autoSelectFirstRow: autoSelectFirstRow,
                debounce: false,
                isSubdirectoryFill: isSubdirectoryFill,
                preserveScrollOrigin: preserveScrollOrigin
            )
        }
    }

    @objc func onConfigReloaded(_ note: Notification) {
        reloadWindowBehavior()
        applyWindowBehaviorFromConfig()
        refreshSidebarLocations()
        refreshCurrentResults()
    }

    // MARK: - Window Behavior

    func applyProgrammaticFrame(_ frame: NSRect, display: Bool, animate: Bool = false) {
        guard let window else { return }
        isApplyingProgrammaticFrame = true
        defer { isApplyingProgrammaticFrame = false }
        let shouldAnimate = animate && !shouldReduceMotion()
        window.setFrame(frame, display: display, animate: shouldAnimate)
    }

    func applyInitialWindowFrame() {
        guard window != nil else { return }
        let primaryScreen = NSScreen.main ?? NSScreen.screens.first
        let primaryMetrics = primaryScreen.map { ScreenMetrics(screen: $0) }
        let allMetrics = NSScreen.screens.map { ScreenMetrics(screen: $0) }
        frameManager.migrateLegacyFrameIfNeeded(
            allScreens: allMetrics,
            currentScreen: primaryMetrics,
            rememberPosition: shouldRememberWindowPosition
        )
        guard let primaryMetrics else {
            applyProgrammaticFrame(defaultWindowFrame, display: false, animate: false)
            return
        }
        let initial = frameManager.initialFrame(
            on: primaryMetrics,
            allScreens: allMetrics,
            rememberPosition: shouldRememberWindowPosition
        )
        applyProgrammaticFrame(initial, display: false, animate: false)
    }

    func applyWindowBehaviorFromConfig() {
        guard let window else { return }
        if shouldRememberWindowPosition {
            if frameManager.savedOrigin() == nil {
                frameManager.saveOrigin(window.frame.origin)
            }
        } else {
            frameManager.clearSavedOrigin()
        }
    }

    /// 窗口位置记忆开关与空搜索隐藏列表开关的本地缓存，随配置重载刷新。
    /// 拖动与缩放回调按显示刷新率触发，若每次实时跨 FFI 解码整份配置将产生大量冗余开销。
    var shouldRememberWindowPosition = false
    var hideResultsWhenEmpty = true

    var isFilterEffectivelyUnconstrained: Bool {
        let queryFilterState = FilterQuerySyncCoordinator.deserialize(query: searchField.stringValue).state
        return queryFilterState.isUnconstrained
            && (!filterPopoverController.isShown || filterPopoverController.currentState.isUnconstrained)
    }

    var shouldShowIdleEmptyState: Bool {
        guard session.scope.isUnconstrained else { return false }
        return SearchResultsViewController.shouldShowIdleEmptyState(
            hideWhenEmpty: hideResultsWhenEmpty,
            query: searchField.stringValue,
            isFilterUnconstrained: isFilterEffectivelyUnconstrained,
            hasActiveDirectory: splitViewController.sidebarTreeViewController.selectedPath != nil,
            isIndexingIdle: indexingState == .idle
        )
    }

    var shouldShowScopedReadyState: Bool {
        guard !session.scope.isUnconstrained else { return false }
        return SearchResultsViewController.shouldShowScopedReadyState(
            hideWhenEmpty: hideResultsWhenEmpty,
            query: searchField.stringValue,
            isFilterUnconstrained: isFilterEffectivelyUnconstrained,
            hasActiveDirectory: session.scope.hasUnfocusedSubdirectory,
            isBrowsingScopedRecent: isBrowsingScopedRecent,
            isIndexingIdle: indexingState == .idle
        )
    }

    private func cancelTotalChangedCoalescing() {
        totalChangedCoalesceWorkItem?.cancel()
        totalChangedCoalesceWorkItem = nil
        pendingDeferredTotalCount = nil
        needsSidebarLocationsRefreshOnShow = false
    }

    func flushPendingTotalChangedIfNeeded() {
        totalChangedCoalesceWorkItem?.cancel()
        totalChangedCoalesceWorkItem = nil
        if let pending = pendingDeferredTotalCount {
            pendingDeferredTotalCount = nil
            needsSidebarLocationsRefreshOnShow = false
            if lastRenderedTotalCount != pending {
                lastRenderedTotalCount = pending
                statusText = .formatted("search.indexedCount", formatFileCount(pending))
                overlayState?.scannedCount = pending
                refreshSidebarLocations()
            }
        } else if needsSidebarLocationsRefreshOnShow {
            needsSidebarLocationsRefreshOnShow = false
            refreshSidebarLocations()
        }
    }

    func reloadWindowBehavior() {
        let cfg = engine.getConfig()
        cachedLocalIndexPaths = cfg?.index.indexPaths ?? []
        shouldRememberWindowPosition = cfg?.window.rememberPosition ?? false
        hideResultsWhenEmpty = cfg?.general.hideResultsWhenEmpty ?? true
        let newDefaultSort = cfg?.general.defaultSort ?? .relevance
        _ = session.updateDefaultSort(newDefaultSort)
        searchResultsViewController.defaultServerSort = newDefaultSort
    }

    func saveWindowSizeIfNeeded() {
        guard !isApplyingProgrammaticFrame, let window, window.isVisible, let screen = window.screen else { return }
        frameManager.saveSize(window.frame.size, for: ScreenMetrics(screen: screen))
        NotificationCenter.default.post(name: .lokiiWindowSizesDidChange, object: nil)
    }

    func saveWindowOriginIfNeeded() {
        guard !isApplyingProgrammaticFrame, shouldRememberWindowPosition, let window, window.isVisible else { return }
        frameManager.saveOrigin(window.frame.origin)
    }

    static func isSystemLeftMouseButtonDown() -> Bool {
        CGEventSource.buttonState(.combinedSessionState, button: .left)
    }

    func cancelPendingScreenOverflowCheck() {
        pendingScreenOverflowCheck = false
        screenOverflowDebounceWorkItem?.cancel()
        screenOverflowDebounceWorkItem = nil
        screenOverflowButtonPollTimer?.invalidate()
        screenOverflowButtonPollTimer = nil
    }

    func scheduleScreenOverflowCheck() {
        guard !isApplyingProgrammaticFrame, let window, window.isVisible else { return }
        pendingScreenOverflowCheck = true
        resetScreenOverflowDebounce()
    }

    func resetScreenOverflowDebounce() {
        screenOverflowDebounceWorkItem?.cancel()
        screenOverflowButtonPollTimer?.invalidate()
        screenOverflowButtonPollTimer = nil

        let workItem = DispatchWorkItem { [weak self] in
            self?.handleScreenOverflowDebounceFired()
        }
        screenOverflowDebounceWorkItem = workItem
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.screenOverflowSettleDelay, execute: workItem)
    }

    func handleScreenOverflowDebounceFired() {
        guard pendingScreenOverflowCheck else { return }
        if WindowFrameManager.shouldDeferOverflowClamp(isLeftMouseButtonDown: Self.isSystemLeftMouseButtonDown()) {
            // 用户在跨屏拖拽中途停顿但手指仍未抬起（含触控板三指拖移），轮询底层系统事件源直到真实松手
            startPollingForLeftButtonRelease()
            return
        }
        cancelPendingScreenOverflowCheck()
        performScreenOverflowClampIfNeeded()
    }

    func startPollingForLeftButtonRelease() {
        guard screenOverflowButtonPollTimer == nil else { return }
        let timer = Timer(timeInterval: 0.05, repeats: true) { [weak self] _ in
            guard let self else { return }
            guard self.pendingScreenOverflowCheck else {
                self.cancelPendingScreenOverflowCheck()
                return
            }
            if !WindowFrameManager.shouldDeferOverflowClamp(isLeftMouseButtonDown: Self.isSystemLeftMouseButtonDown()) {
                self.cancelPendingScreenOverflowCheck()
                self.performScreenOverflowClampIfNeeded()
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        screenOverflowButtonPollTimer = timer
    }

    func performScreenOverflowClampIfNeeded() {
        guard !isApplyingProgrammaticFrame,
              !WindowFrameManager.shouldDeferOverflowClamp(isLeftMouseButtonDown: Self.isSystemLeftMouseButtonDown()),
              let window = self.window,
              window.isVisible,
              !window.inLiveResize,
              !window.isZoomed,
              !window.styleMask.contains(.fullScreen),
              let screen = window.screen else { return }
        guard let clamped = frameManager.clampedFrameForScreenOverflow(
            currentFrame: window.frame,
            newScreen: ScreenMetrics(screen: screen),
            anchorX: NSEvent.mouseLocation.x
        ) else { return }
        applyProgrammaticFrame(clamped, display: true, animate: true)
        if shouldRememberWindowPosition {
            frameManager.saveOrigin(clamped.origin)
        }
    }

    // MARK: - Loading Overlay

    func showLoadingOverlay(heading: String) {
        searchField.isEnabled = false
        guard loadingOverlay == nil else {
            overlayState?.headingText = heading
            return
        }
        overlayShownAt = Date()
        guard let contentView = window?.contentView else { return }

        let state = IndexingOverlayState(
            hasFDA: engine.hasFullDiskAccess,
            promptDismissed: FDAGuideWindowController.isPromptDismissed,
            heading: heading
        )
        self.overlayState = state

        // Full-window overlay container with selective hit-testing
        let overlay = OverlayContainerView(frame: contentView.bounds)
        overlay.autoresizingMask = [.width, .height]
        overlay.wantsLayer = true
        overlay.alphaValue = 0
        contentView.addSubview(overlay)
        loadingOverlay = overlay

        // Fullscreen indexing overlay with center animation & bottom-trailing pill
        let cardView = IndexingFullScreenOverlayView(state: state)
        let hostingView = NSHostingView(rootView: cardView)
        hostingView.translatesAutoresizingMaskIntoConstraints = false
        hostingView.wantsLayer = true
        overlay.addSubview(hostingView)
        overlay.interactiveCardView = hostingView

        NSLayoutConstraint.activate([
            hostingView.leadingAnchor.constraint(equalTo: overlay.leadingAnchor),
            hostingView.trailingAnchor.constraint(equalTo: overlay.trailingAnchor),
            hostingView.topAnchor.constraint(equalTo: overlay.topAnchor),
            hostingView.bottomAnchor.constraint(equalTo: overlay.bottomAnchor),
        ])

        // Fade in
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.3
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            overlay.animator().alphaValue = 1.0
        }

        NSAccessibility.post(element: overlay, notification: .layoutChanged)
    }

    func hideLoadingOverlay() {
        guard let overlay = loadingOverlay else { return }

        // Enforce minimum display time so overlay doesn't flash and disappear
        let minDisplayTime: TimeInterval = 1.0
        let elapsed = Date().timeIntervalSince(overlayShownAt ?? .distantPast)
        if elapsed < minDisplayTime {
            DispatchQueue.main.asyncAfter(deadline: .now() + (minDisplayTime - elapsed)) { [weak self] in
                self?.hideLoadingOverlay()
            }
            return
        }

        searchField.isEnabled = true

        // Accessibility: announce index ready
        if let mainWindow = NSApp.mainWindow {
            NSAccessibility.post(element: mainWindow as Any, notification: .announcementRequested,
                                 userInfo: [NSAccessibility.NotificationUserInfoKey.announcement: L("search.indexReady")])
        }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.3
            ctx.timingFunction = CAMediaTimingFunction(name: .easeIn)
            overlay.animator().alphaValue = 0.0
        }, completionHandler: { [weak self] in
            overlay.removeFromSuperview()
            self?.loadingOverlay = nil
            self?.overlayState = nil
            // 遮罩已彻底收起，此时再弹出权限引导，避免引导浮窗被建库遮罩覆盖
            (NSApp.delegate as? AppDelegate)?.checkAndPromptFDA()
        })
    }

    // MARK: - Inline Progress (Hot Start / Rebuild)

    func showInlineProgress() {
        isInlineProgressActive = true
        syncInlineProgress()
        updateStatusLabel()
        searchField.placeholderString = L("search.indexingIncomplete")
    }

    func hideInlineProgress() {
        isInlineProgressActive = false
        syncInlineProgress()
        updateStatusLabel()
        searchField.placeholderString = originalSearchPlaceholder
    }

    /// 本地重建与卷扫描共用底栏转圈：任一进行中即显示
    func syncInlineProgress() {
        searchResultsViewController.setInlineProgressVisible(isInlineProgressActive || volumeScanText != nil)
    }

    // MARK: - Rebuild Action

    func notifyBackgroundIndexingActive() {
        searchResultsViewController.notifyBackgroundIndexingActive()
    }

    func syncRebuildButtonState(using statuses: [FfiVolumeStatus]? = nil) {
        let currentStatuses = statuses ?? engine.volumeStatuses
        let hasMountedVolumes = !IndexRebuildMenuModel.mountedVolumes(in: currentStatuses).isEmpty
        switch indexingState {
        case .initializing, .failed:
            searchResultsViewController.setRebuildEnabled(false)
        case .rebuilding:
            searchResultsViewController.setRebuildEnabled(hasMountedVolumes)
        case .idle:
            searchResultsViewController.setRebuildEnabled(true)
        }
    }

    @objc func rebuildIndexClicked() {
        let controller = rebuildMenuController ?? IndexRebuildMenuController(engine: engine)
        controller.triggerFromWindowButton(anchorView: searchResultsViewController.rebuildContainer) { [weak self] in
            self?.searchResultsViewController.notifyBackgroundIndexingActive()
        }
    }

}
