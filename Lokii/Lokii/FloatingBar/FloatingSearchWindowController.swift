import AppKit
import Combine
import Quartz
import UniformTypeIdentifiers


/// 无标题栏、空输入自动收折、液态玻璃质感、用完即走的悬浮快速搜索条控制器
final class FloatingSearchWindowController: NSWindowController {
    let engine: SearchEngine
    let positionStore = FloatingBarPositionStore.shared

    var onRequestSwitchToStandardWindow: ((SearchHandoffState) -> Void)?
    var onOpenIndexPreferences: ((String?) -> Void)?
    /// 悬浮搜索条即将显现前的钩子：用于同步回落激活策略并开启失焦保护；返回 `true` 表示本次从 `.regular` 切至 `.accessory`。
    var onWillShow: ((NSWindow) -> Bool)?
    /// 悬浮搜索条主动收起前的钩子：用于及时撤销窗口保活状态。
    var onWillHide: (() -> Void)?
    var isDraggingOut: Bool = false
    var isReconnectingOrConfirming: Bool = false
    var volumeReconnectService: VolumeReconnectService = .shared
    var confirmOfflineReconnectHandler: VolumeReconnectService.ReconnectConfirmHandler = { descriptor, itemName, action, parentWindow, completion in
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                VolumeReconnectService.presentReconnectConfirmation(
                    descriptor: descriptor,
                    itemName: itemName,
                    action: action,
                    parentWindow: parentWindow,
                    completion: completion
                )
            }
        } else {
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    VolumeReconnectService.presentReconnectConfirmation(
                        descriptor: descriptor,
                        itemName: itemName,
                        action: action,
                        parentWindow: parentWindow,
                        completion: completion
                    )
                }
            }
        }
    }

    // MARK: - Search, Position & Mode State
    var results: [FfiSearchResult] = []
    /// 检索意图、防抖与代际淘汰统一由检索会话持有，本悬浮条只负责渲染
    let session: SearchSession
    var hasAppliedFilterSyntaxHighlighting = false
    var isIndexingActive: Bool = false
    var indexStatusCancellable: AnyCancellable?
    var expansionState: FloatingSearchBarLayout.ExpansionState = .collapsed

    var shouldRememberWindowPosition = false
    var isApplyingProgrammaticFrame = false

    var hideAnimationToken: UInt64 = 0
    /// 读取系统「减弱动态效果」无障碍设置；默认查询 NSWorkspace，单测可覆写以稳定覆盖动画与零动画路径。
    var shouldReduceMotion: () -> Bool = {
        NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }
    /// 悬浮条隐藏空闲超过阈值后清空结果缓冲，重新唤起时按需补搜。
    static var idleBufferTrimDelay: TimeInterval = 300
    private var idleTrimWorkItem: DispatchWorkItem?
    var temporaryStatusWorkItem: DispatchWorkItem?
    var isLiveScrolling = false
    var isSnappingScroll = false
    var scrollSnapWorkItem: DispatchWorkItem?

    // MARK: - Glass Surface & Views
    let glassHostView = NSView()
    let contentContainer = NSView()
    let reduceTransparencyBackingView = FloatingBarReduceTransparencyBackingView()
    var glassEffectViewRef: AnyObject?
    var fallbackEffectView: NSVisualEffectView?
    var fallbackSpecularRimView: FloatingBarSpecularRimView?

    let inputBarContainer = NSView()
    let searchIconButton = NSButton()
    let indexingSpinner = NSProgressIndicator()
    let scopePillView = FloatingScopePillView()
    var searchField: NSSearchField!
    var searchFieldLeadingCollapsedConstraint: NSLayoutConstraint!
    var searchFieldLeadingWithPillConstraint: NSLayoutConstraint!
    let selectedPreviewIconButton = NSButton()
    var selectedPreviewPath: String?
    let clearButton = NSButton()
    let caseSensitivityButton = CaseSensitivityButton()
    let fuzzyModeButton = FuzzyModeButton()
    let regexModeButton = RegexModeButton()
    let matchPathButton = MatchPathButton()
    let modeDivider = NSBox()
    let filterButton = FilterTriggerButton()
    let expandWindowButton = NSButton()
    let filterCoordinator = FilterQuerySyncCoordinator()
    let recentSearchDropdownController = RecentSearchDropdownController()
    var isFilterBarExpanded = false
    var needsSearchRefreshOnShow = false

    let topDivider = FloatingBarHairlineDividerView()
    let inlineFilterBar = FloatingInlineFilterBarView()
    let bodyContainer = NSView()
    let tableScrollView = NSScrollView()
    let tableView = FloatingResultsTableView()
    let emptyStateView = FloatingGlassEmptyStateView()
    var emptyStateViewForTesting: FloatingGlassEmptyStateView { emptyStateView }

    var topDividerHeightConstraint: NSLayoutConstraint!
    var inlineFilterBarHeightConstraint: NSLayoutConstraint!
    var bodyTopConstraint: NSLayoutConstraint!
    var bodyBottomConstraint: NSLayoutConstraint!

    let transientToastView = NSView()
    let transientToastLabel = NSTextField(labelWithString: "")

    // MARK: - Icon Cache (shared with main results list)
    let iconResolver = FileIconResolver.shared

    var volumeStatusCancellable: AnyCancellable?

    init(engine: SearchEngine, session: SearchSession? = nil) {
        self.engine = engine
        self.session = session ?? SearchSession(engine: engine)

        let screen = NSScreen.main ?? NSScreen.screens.first
        let initialRect = screen.map {
            FloatingSearchBarLayout.initialFrame(on: ScreenMetrics(screen: $0), state: .collapsed)
        } ?? NSRect(x: 0, y: 0, width: FloatingSearchBarLayout.defaultWidth, height: FloatingSearchBarLayout.inputBarHeight)

        let panel = FloatingSearchPanel(contentRect: initialRect)
        super.init(window: panel)

        panel.delegate = self
        panel.previewPanelHandler = self
        panel.onEscape = { [weak self] in self?.handleEscape() }
        panel.onCommandShiftM = { [weak self] in self?.switchToStandardWindow() }
        panel.onOptionF = { [weak self] in
            self?.toggleFilterBar()
        }
        panel.onCommandF = { [weak self] in self?.focusSearchField() }
        panel.onCommandReturn = { [weak self] in self?.revealSelectedAndDismiss() }
        panel.onCommandShiftC = { [weak self] in self?.copySelectedPathAndDismiss() }
        panel.onCommandT = { [weak self] in self?.openSelectedInTerminalAndDismiss() }
        panel.onQuickLookShortcut = { [weak self] in self?.toggleQuickLook() }

        reloadWindowBehavior()
        setupUI()
        setupContextMenu()
        setupNotifications()
        refreshLocalization()
        isIndexingActive = engine.indexStatus.hasStarted && engine.indexStatus.isBusy
        updateIndexingSpinner()
        applyExpansionState(.collapsed, animate: false)

        // 订阅核心卷状态增量流（已消除冷启动空快照重放及重复广播），在生命周期变更或作用域被复位时刷新列表。
        volumeStatusCancellable = engine.volumeStatusUpdates
            .sink { [weak self] update in
                self?.handleVolumeStatusUpdate(update)
            }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        session.invalidate()
        idleTrimWorkItem?.cancel()
        temporaryStatusWorkItem?.cancel()
        scrollSnapWorkItem?.cancel()
        volumeStatusCancellable?.cancel()
        NotificationCenter.default.removeObserver(self)
        NSWorkspace.shared.notificationCenter.removeObserver(self)
    }

    // MARK: - Show / Hide / Position Memory

    override func showWindow(_ sender: Any?) {
        showWindow(anchorRect: nil, focusBehavior: .selectAll)
    }

    func showWindow(anchorRect: NSRect?, focusBehavior: SearchFieldFocusBehavior = .selectAll) {
        guard let panel = window as? FloatingSearchPanel else { return }
        hideAnimationToken &+= 1
        let showToken = hideAnimationToken
        let droppedToAccessory = onWillShow?(panel) ?? false
        let isFirstAppear = !panel.isVisible
        let reduceMotion = shouldReduceMotion()

        if isFirstAppear {
            let anchorScreen: NSScreen? = anchorRect.flatMap { rect in
                let mid = NSPoint(x: rect.midX, y: rect.midY)
                return NSScreen.screens.first { $0.frame.contains(mid) }
            }
            let mouseLoc = NSEvent.mouseLocation
            let mouseScreen = NSScreen.screens.first { NSMouseInRect(mouseLoc, $0.frame, false) }
            if let targetScreen = anchorScreen ?? mouseScreen ?? panel.screen ?? NSScreen.main ?? NSScreen.screens.first {
                let allMetrics = NSScreen.screens.map(ScreenMetrics.init(screen:))
                let targetFrame = FloatingSearchBarLayout.resolveShowFrame(
                    state: expansionState,
                    rememberPosition: shouldRememberWindowPosition,
                    savedTopLeft: positionStore.savedTopLeft(),
                    anchorRect: anchorRect,
                    targetScreen: ScreenMetrics(screen: targetScreen),
                    allScreens: allMetrics,
                    filterBarExpanded: isFilterBarExpanded
                )
                applyProgrammaticFrame(targetFrame, display: false, animate: false)
            }
            // 在窗口显现前完成首帧布局定型，避免玻璃外框先定格而内部内容区单独缩放弹跳。
            panel.layoutIfNeeded()
            panel.alphaValue = reduceMotion ? 1.0 : 0.0
        }

        super.showWindow(nil)
        idleTrimWorkItem?.cancel()
        idleTrimWorkItem = nil
        if needsSearchRefreshOnShow {
            needsSearchRefreshOnShow = false
            let query = searchField.stringValue
            if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                performSearch(query: query)
            }
        }
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        let shouldSelectAll = focusBehavior == .selectAll && !searchField.stringValue.isEmpty
        focusSearchField(selectAll: shouldSelectAll)
        panel.invalidateShadow()

        if droppedToAccessory {
            // 从 `.regular` 回落至 `.accessory` 时系统可能异步短暂失活当前应用；
            // 补做两次轻量前推以确保悬浮搜索条稳固保持聚焦与可输入态。
            let restoreFocusIfNeeded: () -> Void = { [weak self] in
                guard let self, self.hideAnimationToken == showToken,
                      let panel = self.window, panel.isVisible,
                      (!NSApp.isActive || !panel.isKeyWindow) else { return }
                NSApp.activate(ignoringOtherApps: true)
                panel.makeKeyAndOrderFront(nil)
                self.focusSearchField(selectAll: shouldSelectAll)
            }
            DispatchQueue.main.async(execute: restoreFocusIfNeeded)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.08, execute: restoreFocusIfNeeded)
        }

        if isFirstAppear && !reduceMotion {
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.12
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                panel.animator().alphaValue = 1.0
            }, completionHandler: { [weak self] in
                self?.window?.invalidateShadow()
            })
        } else {
            // 窗口可能正处于淡出收起动画中途（isVisible 仍为 true）；用零时长动画覆盖在途的透明度衰减，
            // 防止旧淡出回调被令牌取消后悬浮条停留在透明态。
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0
                panel.animator().alphaValue = 1.0
            }
            panel.alphaValue = 1.0
        }
    }

    func hideWindow(animated: Bool = false) {
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
        }
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().orderOut(nil)
        }
        guard let panel = window, panel.isVisible else { return }
        onWillHide?()
        if let sheet = panel.attachedSheet {
            panel.endSheet(sheet, returnCode: .cancel)
        }

        hideAnimationToken &+= 1
        let token = hideAnimationToken

        guard animated && !shouldReduceMotion() else {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0
                panel.animator().alphaValue = 1.0
            }
            panel.orderOut(nil)
            panel.alphaValue = 1.0
            scheduleIdleBufferTrim()
            return
        }

        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.10
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            panel.animator().alphaValue = 0.0
        }, completionHandler: { [weak self] in
            guard let self, self.hideAnimationToken == token else { return }
            self.window?.orderOut(nil)
            self.window?.alphaValue = 1.0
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

    func releaseIdleBuffers() {
        idleTrimWorkItem?.cancel()
        idleTrimWorkItem = nil
        guard window?.isVisible != true, !results.isEmpty else { return }
        results = []
        tableView.reloadData()
        needsSearchRefreshOnShow = !searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        MemoryReclaimer.reclaimProcessMemory()
    }

    /// 清除已记忆的悬浮搜索条坐标，若当前可见则平滑复位至屏幕中上位置
    @objc func resetSavedPosition() {
        positionStore.clearTopLeft()
        guard let panel = window, panel.isVisible else { return }
        let targetScreen = panel.screen ?? NSScreen.main ?? NSScreen.screens.first
        guard let targetScreen else { return }
        let frame = FloatingSearchBarLayout.initialFrame(
            on: ScreenMetrics(screen: targetScreen),
            state: expansionState,
            filterBarExpanded: isFilterBarExpanded
        )
        applyProgrammaticFrame(frame, display: true, animate: true)
        panel.invalidateShadow()
    }

    func applyProgrammaticFrame(_ frame: NSRect, display: Bool, animate: Bool) {
        guard let panel = window else { return }
        isApplyingProgrammaticFrame = true
        defer { isApplyingProgrammaticFrame = false }
        let shouldAnimate = animate && !shouldReduceMotion()
        panel.setFrame(frame, display: display, animate: shouldAnimate)
    }

    func reloadWindowBehavior() {
        shouldRememberWindowPosition = engine.getConfig()?.window.rememberPosition ?? false
    }

    /// 用完即走收起：归档有效历史检索词，清空输入框与结果并重置回 58pt 单行收折态
    func dismissAfterAction() {
        recordCurrentSearchQueryIfNeeded()
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().orderOut(nil)
        }
        hideAnimationToken &+= 1
        if window?.isVisible == true {
            onWillHide?()
        }
        window?.orderOut(nil)
        window?.alphaValue = 1.0
        contentContainer.layer?.transform = CATransform3DIdentity
        resetToCollapsedIdleState(animate: false, clearScope: true)
    }

    func resetToCollapsedIdleState(animate: Bool, clearScope: Bool = false) {
        needsSearchRefreshOnShow = false
        session.invalidate()
        scrollSnapWorkItem?.cancel()
        session.adoptQuery("")
        if clearScope {
            session.clearScope()
        }
        hasAppliedFilterSyntaxHighlighting = false
        isFilterBarExpanded = false
        results = []
        searchField.stringValue = ""
        clearButton.isHidden = true
        updateSelectedPreviewBadge(for: nil)
        inlineFilterBar.update(state: FilterState())
        updateFilterButtonState(forQuery: "")
        updateCaseSensitivityButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        updateScopePill()
        tableView.reloadData()
        applyExpansionState(.collapsed, animate: animate)
    }

    // MARK: - Handoff Between Modes

    func currentHandoffState() -> SearchHandoffState {
        session.handoffState(query: searchField?.stringValue ?? "")
    }

    private func applyQueryAndFilterStateToUI(_ targetQuery: String) {
        needsSearchRefreshOnShow = false
        updateScopePill()
        searchField.stringValue = targetQuery
        clearButton.isHidden = targetQuery.isEmpty
        updateCaseSensitivityButtonState()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        updateFilterButtonState(forQuery: targetQuery)
        applyQuerySyntaxHighlighting()

        let trimmed = targetQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        let filterState = FilterQuerySyncCoordinator.deserialize(query: targetQuery).state
        inlineFilterBar.update(state: filterState)
        if trimmed.isEmpty && filterState.isUnconstrained {
            results = []
            updateSelectedPreviewBadge(for: nil)
            tableView.reloadData()
            applyExpansionState(.collapsed, animate: false)
        } else {
            performSearch(query: targetQuery)
        }
    }

    func applyHandoffState(_ state: SearchHandoffState) {
        session.apply(state)
        applyQueryAndFilterStateToUI(state.query)
    }

    /// 接收外部深链接参数，按会话裁决的渲染意图填充或刷新悬浮搜索条状态。
    func applyExternalSearchRequest(_ request: ExternalSearchRequest) {
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
        }

        switch session.applyExternalSearch(request, currentQuery: searchField.stringValue) {
        case let .applyQuery(targetQuery):
            applyQueryAndFilterStateToUI(targetQuery)
        case .refreshCurrentQuery:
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

    @objc func switchToStandardWindow() {
        let state = currentHandoffState()
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().orderOut(nil)
        }
        onRequestSwitchToStandardWindow?(state)
    }

    // MARK: - UI Setup

    func setupUI() {
        guard let panel = window else { return }

        // 使用纯透明、连续圆角裁剪的宿主视图包裹原生玻璃视图，裁除激活态玻璃着色器溢出的四角微弱通道，同时完整保留外层窗口阴影
        glassHostView.frame = panel.contentLayoutRect
        glassHostView.autoresizingMask = [.width, .height]
        glassHostView.wantsLayer = true
        glassHostView.layer?.backgroundColor = NSColor.clear.cgColor
        glassHostView.layer?.cornerCurve = .continuous
        glassHostView.layer?.cornerRadius = FloatingSearchBarLayout.collapsedCornerRadius
        glassHostView.layer?.masksToBounds = true
        panel.contentView = glassHostView

        contentContainer.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.wantsLayer = true
        contentContainer.layer?.backgroundColor = NSColor.clear.cgColor
        contentContainer.layer?.cornerCurve = .continuous
        contentContainer.layer?.cornerRadius = FloatingSearchBarLayout.collapsedCornerRadius
        contentContainer.layer?.masksToBounds = true

        reduceTransparencyBackingView.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.addSubview(reduceTransparencyBackingView)

        if #available(macOS 26.0, *) {
            let glassView = NSGlassEffectView(frame: glassHostView.bounds)
            glassView.autoresizingMask = [.width, .height]
            glassView.style = .regular
            glassView.cornerRadius = FloatingSearchBarLayout.collapsedCornerRadius
            glassView.contentView = contentContainer
            glassHostView.addSubview(glassView)
            glassEffectViewRef = glassView
        } else {
            let visualView = NSVisualEffectView(frame: glassHostView.bounds)
            visualView.autoresizingMask = [.width, .height]
            visualView.material = .hudWindow
            visualView.blendingMode = .behindWindow
            visualView.state = .active
            visualView.wantsLayer = true
            visualView.layer?.backgroundColor = NSColor.clear.cgColor
            visualView.layer?.cornerCurve = .continuous
            visualView.layer?.cornerRadius = FloatingSearchBarLayout.collapsedCornerRadius
            visualView.layer?.masksToBounds = true
            glassHostView.addSubview(visualView)
            fallbackEffectView = visualView

            visualView.addSubview(contentContainer)

            let rimView = FloatingBarSpecularRimView()
            rimView.translatesAutoresizingMaskIntoConstraints = false
            visualView.addSubview(rimView)
            fallbackSpecularRimView = rimView

            NSLayoutConstraint.activate([
                contentContainer.leadingAnchor.constraint(equalTo: visualView.leadingAnchor),
                contentContainer.trailingAnchor.constraint(equalTo: visualView.trailingAnchor),
                contentContainer.topAnchor.constraint(equalTo: visualView.topAnchor),
                contentContainer.bottomAnchor.constraint(equalTo: visualView.bottomAnchor),

                rimView.leadingAnchor.constraint(equalTo: visualView.leadingAnchor),
                rimView.trailingAnchor.constraint(equalTo: visualView.trailingAnchor),
                rimView.topAnchor.constraint(equalTo: visualView.topAnchor),
                rimView.bottomAnchor.constraint(equalTo: visualView.bottomAnchor),
            ])
        }

        NSLayoutConstraint.activate([
            reduceTransparencyBackingView.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor),
            reduceTransparencyBackingView.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor),
            reduceTransparencyBackingView.topAnchor.constraint(equalTo: contentContainer.topAnchor),
            reduceTransparencyBackingView.bottomAnchor.constraint(equalTo: contentContainer.bottomAnchor),
        ])

        setupInputBar()
        setupDividers()
        setupBodyContainer()
        setupTransientToast()
        updateControlVisualOpacity()
    }

    func setupInputBar() {
        inputBarContainer.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.addSubview(inputBarContainer)

        let iconConfig = NSImage.SymbolConfiguration(pointSize: 19, weight: .regular)
        searchIconButton.translatesAutoresizingMaskIntoConstraints = false
        searchIconButton.isBordered = false
        searchIconButton.focusRingType = .none
        searchIconButton.image = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: L("search.history.title"))?
            .withSymbolConfiguration(iconConfig)
        searchIconButton.contentTintColor = .secondaryLabelColor
        searchIconButton.target = self
        searchIconButton.action = #selector(toggleRecentSearchesDropdown(_:))

        indexingSpinner.translatesAutoresizingMaskIntoConstraints = false
        indexingSpinner.style = .spinning
        indexingSpinner.controlSize = .small
        indexingSpinner.isHidden = true

        scopePillView.translatesAutoresizingMaskIntoConstraints = false
        scopePillView.onClearScope = { [weak self] in
            self?.clearScopeFromPill()
        }

        searchField = NSSearchField()
        searchField.translatesAutoresizingMaskIntoConstraints = false
        searchField.isBordered = false
        searchField.isBezeled = false
        searchField.drawsBackground = false
        searchField.focusRingType = .none
        searchField.font = .systemFont(ofSize: 20, weight: .regular)
        searchField.delegate = self
        searchField.sendsSearchStringImmediately = false
        searchField.sendsWholeSearchString = false
        if let cell = searchField.cell as? NSSearchFieldCell {
            cell.searchButtonCell = nil
            cell.cancelButtonCell = nil
            cell.isScrollable = true
            cell.wraps = false
            cell.lineBreakMode = .byClipping
        }

        selectedPreviewIconButton.translatesAutoresizingMaskIntoConstraints = false
        selectedPreviewIconButton.isBordered = false
        selectedPreviewIconButton.focusRingType = .none
        selectedPreviewIconButton.imageScaling = .scaleProportionallyUpOrDown
        selectedPreviewIconButton.wantsLayer = true
        selectedPreviewIconButton.layer?.cornerRadius = 7
        selectedPreviewIconButton.layer?.masksToBounds = true
        selectedPreviewIconButton.target = self
        selectedPreviewIconButton.action = #selector(selectedPreviewClicked)
        selectedPreviewIconButton.isHidden = true

        let clearConfig = NSImage.SymbolConfiguration(pointSize: 14, weight: .regular)
        clearButton.translatesAutoresizingMaskIntoConstraints = false
        clearButton.isBordered = false
        clearButton.focusRingType = .none
        clearButton.image = NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: L("floatingBar.clear"))?
            .withSymbolConfiguration(clearConfig)
        clearButton.contentTintColor = .tertiaryLabelColor
        clearButton.target = self
        clearButton.action = #selector(clearButtonClicked)
        clearButton.isHidden = true

        caseSensitivityButton.translatesAutoresizingMaskIntoConstraints = false
        caseSensitivityButton.target = self
        caseSensitivityButton.action = #selector(caseSensitivityButtonClicked)

        fuzzyModeButton.translatesAutoresizingMaskIntoConstraints = false
        fuzzyModeButton.target = self
        fuzzyModeButton.action = #selector(fuzzyModeButtonClicked)

        regexModeButton.translatesAutoresizingMaskIntoConstraints = false
        regexModeButton.target = self
        regexModeButton.action = #selector(regexModeButtonClicked)

        matchPathButton.translatesAutoresizingMaskIntoConstraints = false
        matchPathButton.target = self
        matchPathButton.action = #selector(matchPathButtonClicked)

        modeDivider.translatesAutoresizingMaskIntoConstraints = false
        modeDivider.boxType = .custom
        modeDivider.borderWidth = 0
        modeDivider.fillColor = NSColor.separatorColor.withAlphaComponent(0.45)

        filterButton.translatesAutoresizingMaskIntoConstraints = false
        filterButton.isBordered = false
        filterButton.focusRingType = .none
        filterButton.target = self
        filterButton.action = #selector(filterButtonClicked)

        let expandConfig = NSImage.SymbolConfiguration(pointSize: 12, weight: .medium)
        expandWindowButton.translatesAutoresizingMaskIntoConstraints = false
        expandWindowButton.isBordered = false
        expandWindowButton.focusRingType = .none
        expandWindowButton.image = NSImage(systemSymbolName: "arrow.up.left.and.arrow.down.right", accessibilityDescription: L("floatingBar.expandToStandard"))?
            .withSymbolConfiguration(expandConfig)
        expandWindowButton.contentTintColor = .secondaryLabelColor
        expandWindowButton.target = self
        expandWindowButton.action = #selector(switchToStandardWindow)

        let controlsStack = NSStackView(views: [
            clearButton,
            caseSensitivityButton,
            fuzzyModeButton,
            regexModeButton,
            matchPathButton,
            modeDivider,
            filterButton,
            expandWindowButton,
            selectedPreviewIconButton,
        ])
        controlsStack.translatesAutoresizingMaskIntoConstraints = false
        controlsStack.orientation = .horizontal
        controlsStack.alignment = .centerY
        controlsStack.spacing = 3
        controlsStack.setHuggingPriority(.required, for: .horizontal)

        inputBarContainer.addSubview(searchIconButton)
        inputBarContainer.addSubview(indexingSpinner)
        inputBarContainer.addSubview(scopePillView)
        inputBarContainer.addSubview(searchField)
        inputBarContainer.addSubview(controlsStack)

        searchFieldLeadingCollapsedConstraint = searchField.leadingAnchor.constraint(
            equalTo: searchIconButton.trailingAnchor,
            constant: 10
        )
        searchFieldLeadingWithPillConstraint = searchField.leadingAnchor.constraint(
            equalTo: scopePillView.trailingAnchor,
            constant: 8
        )

        NSLayoutConstraint.activate([
            inputBarContainer.topAnchor.constraint(equalTo: contentContainer.topAnchor),
            inputBarContainer.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor),
            inputBarContainer.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor),
            inputBarContainer.heightAnchor.constraint(equalToConstant: FloatingSearchBarLayout.inputBarHeight),

            searchIconButton.leadingAnchor.constraint(equalTo: inputBarContainer.leadingAnchor, constant: 18),
            searchIconButton.centerYAnchor.constraint(equalTo: inputBarContainer.centerYAnchor),
            searchIconButton.widthAnchor.constraint(equalToConstant: 24),
            searchIconButton.heightAnchor.constraint(equalToConstant: 24),

            indexingSpinner.centerXAnchor.constraint(equalTo: searchIconButton.centerXAnchor),
            indexingSpinner.centerYAnchor.constraint(equalTo: searchIconButton.centerYAnchor),
            indexingSpinner.widthAnchor.constraint(equalToConstant: 16),
            indexingSpinner.heightAnchor.constraint(equalToConstant: 16),

            scopePillView.leadingAnchor.constraint(equalTo: searchIconButton.trailingAnchor, constant: 8),
            scopePillView.centerYAnchor.constraint(equalTo: inputBarContainer.centerYAnchor),

            searchFieldLeadingCollapsedConstraint,
            searchField.trailingAnchor.constraint(equalTo: controlsStack.leadingAnchor, constant: -8),
            searchField.centerYAnchor.constraint(equalTo: inputBarContainer.centerYAnchor),
            searchField.heightAnchor.constraint(equalToConstant: 30),

            controlsStack.trailingAnchor.constraint(equalTo: inputBarContainer.trailingAnchor, constant: -16),
            controlsStack.centerYAnchor.constraint(equalTo: inputBarContainer.centerYAnchor),

            clearButton.widthAnchor.constraint(equalToConstant: 20),
            clearButton.heightAnchor.constraint(equalToConstant: 20),
            caseSensitivityButton.widthAnchor.constraint(equalToConstant: 24),
            caseSensitivityButton.heightAnchor.constraint(equalToConstant: 20),
            fuzzyModeButton.widthAnchor.constraint(equalToConstant: 24),
            fuzzyModeButton.heightAnchor.constraint(equalToConstant: 20),
            regexModeButton.widthAnchor.constraint(equalToConstant: 24),
            regexModeButton.heightAnchor.constraint(equalToConstant: 20),
            matchPathButton.widthAnchor.constraint(equalToConstant: 24),
            matchPathButton.heightAnchor.constraint(equalToConstant: 20),
            modeDivider.widthAnchor.constraint(equalToConstant: 1),
            modeDivider.heightAnchor.constraint(equalToConstant: 14),
            filterButton.widthAnchor.constraint(equalToConstant: 36),
            filterButton.heightAnchor.constraint(equalToConstant: 22),
            expandWindowButton.widthAnchor.constraint(equalToConstant: 24),
            expandWindowButton.heightAnchor.constraint(equalToConstant: 22),
            selectedPreviewIconButton.widthAnchor.constraint(equalToConstant: 28),
            selectedPreviewIconButton.heightAnchor.constraint(equalToConstant: 28),
        ])

        inlineFilterBar.onStateChanged = { [weak self] newState in
            guard let self else { return }
            self.filterCoordinator.updateQueryFromUI(state: newState, searchField: self.searchField) { [weak self] newQuery in
                guard let self else { return }
                self.session.adoptQuery(newQuery)
                self.clearButton.isHidden = newQuery.isEmpty
                self.updateFilterButton(state: newState)
                self.applyQuerySyntaxHighlighting()
                self.evaluateQueryAndSearch(query: newQuery)
            }
        }
        updateFilterButtonState(forQuery: "")
        updateScopePill()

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
    }

    func setupDividers() {
        topDivider.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.addSubview(topDivider)
    }

    func setupBodyContainer() {
        inlineFilterBar.translatesAutoresizingMaskIntoConstraints = false
        inlineFilterBar.isHidden = true
        contentContainer.addSubview(inlineFilterBar)

        bodyContainer.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.addSubview(bodyContainer)

        tableScrollView.translatesAutoresizingMaskIntoConstraints = false
        tableScrollView.hasVerticalScroller = false
        tableScrollView.hasHorizontalScroller = false
        tableScrollView.autohidesScrollers = true
        tableScrollView.scrollerStyle = .overlay
        tableScrollView.automaticallyAdjustsContentInsets = false
        tableScrollView.contentInsets = NSEdgeInsetsZero
        tableScrollView.borderType = .noBorder
        tableScrollView.drawsBackground = false
        tableScrollView.focusRingType = .none
        tableScrollView.contentView.postsBoundsChangedNotifications = true

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("FloatingResultColumn"))
        column.resizingMask = .autoresizingMask
        tableView.addTableColumn(column)
        tableView.headerView = nil
        tableView.focusRingType = .none
        tableView.rowHeight = FloatingSearchBarLayout.rowHeight
        tableView.intercellSpacing = .zero
        tableView.style = .plain
        tableView.backgroundColor = .clear
        tableView.usesAlternatingRowBackgroundColors = false
        tableView.allowsMultipleSelection = false
        tableView.allowsEmptySelection = false
        tableView.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        tableView.draggingDestinationFeedbackStyle = .none
        tableView.setDraggingSourceOperationMask([.copy, .move], forLocal: false)
        tableView.dataSource = self
        tableView.delegate = self
        tableView.doubleAction = #selector(tableViewDoubleClicked)
        tableView.target = self
        tableView.onQuickLookSpace = { [weak self] in self?.toggleQuickLook() }

        tableScrollView.documentView = tableView
        bodyContainer.addSubview(tableScrollView)

        emptyStateView.translatesAutoresizingMaskIntoConstraints = false
        emptyStateView.isHidden = true
        bodyContainer.addSubview(emptyStateView)

        topDividerHeightConstraint = topDivider.heightAnchor.constraint(equalToConstant: 0)
        inlineFilterBarHeightConstraint = inlineFilterBar.heightAnchor.constraint(equalToConstant: 0)
        bodyTopConstraint = bodyContainer.topAnchor.constraint(equalTo: inlineFilterBar.bottomAnchor, constant: 0)
        bodyBottomConstraint = bodyContainer.bottomAnchor.constraint(equalTo: contentContainer.bottomAnchor, constant: 0)

        NSLayoutConstraint.activate([
            topDivider.topAnchor.constraint(equalTo: inputBarContainer.bottomAnchor),
            topDivider.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor, constant: 16),
            topDivider.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor, constant: -16),
            topDividerHeightConstraint,

            inlineFilterBar.topAnchor.constraint(equalTo: topDivider.bottomAnchor),
            inlineFilterBar.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor),
            inlineFilterBar.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor),
            inlineFilterBarHeightConstraint,

            bodyTopConstraint,
            bodyContainer.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor),
            bodyContainer.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor),
            bodyBottomConstraint,

            tableScrollView.topAnchor.constraint(equalTo: bodyContainer.topAnchor),
            tableScrollView.leadingAnchor.constraint(equalTo: bodyContainer.leadingAnchor),
            tableScrollView.trailingAnchor.constraint(equalTo: bodyContainer.trailingAnchor),
            tableScrollView.bottomAnchor.constraint(equalTo: bodyContainer.bottomAnchor),

            emptyStateView.topAnchor.constraint(equalTo: bodyContainer.topAnchor),
            emptyStateView.leadingAnchor.constraint(equalTo: bodyContainer.leadingAnchor),
            emptyStateView.trailingAnchor.constraint(equalTo: bodyContainer.trailingAnchor),
            emptyStateView.bottomAnchor.constraint(equalTo: bodyContainer.bottomAnchor),
        ])
    }

    func setupTransientToast() {
        transientToastView.translatesAutoresizingMaskIntoConstraints = false
        transientToastView.wantsLayer = true
        transientToastView.layer?.cornerRadius = 11
        transientToastView.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.72).cgColor
        transientToastView.isHidden = true
        transientToastView.alphaValue = 0.0

        transientToastLabel.translatesAutoresizingMaskIntoConstraints = false
        transientToastLabel.font = .systemFont(ofSize: 11.5, weight: .medium)
        transientToastLabel.textColor = .white
        transientToastLabel.alignment = .center
        transientToastLabel.lineBreakMode = .byTruncatingTail

        transientToastView.addSubview(transientToastLabel)
        contentContainer.addSubview(transientToastView)

        NSLayoutConstraint.activate([
            transientToastLabel.leadingAnchor.constraint(equalTo: transientToastView.leadingAnchor, constant: 12),
            transientToastLabel.trailingAnchor.constraint(equalTo: transientToastView.trailingAnchor, constant: -12),
            transientToastLabel.topAnchor.constraint(equalTo: transientToastView.topAnchor, constant: 5),
            transientToastLabel.bottomAnchor.constraint(equalTo: transientToastView.bottomAnchor, constant: -5),

            transientToastView.centerXAnchor.constraint(equalTo: contentContainer.centerXAnchor),
            transientToastView.bottomAnchor.constraint(equalTo: contentContainer.bottomAnchor, constant: -10),
            transientToastView.widthAnchor.constraint(lessThanOrEqualTo: contentContainer.widthAnchor, constant: -40),
        ])
    }

    func updateControlVisualOpacity() {
        caseSensitivityButton.alphaValue = (caseSensitivityButton.visualState == .inactive) ? 0.72 : 1.0
        fuzzyModeButton.alphaValue = (fuzzyModeButton.visualState == .inactive) ? 0.72 : 1.0
        regexModeButton.alphaValue = (regexModeButton.visualState == .inactive) ? 0.72 : 1.0
        matchPathButton.alphaValue = (matchPathButton.visualState == .inactive || matchPathButton.visualState == .inactiveSlashed) ? 0.72 : 1.0
        filterButton.alphaValue = (isFilterBarExpanded || filterButton.activeCount > 0) ? 1.0 : 0.72
        expandWindowButton.alphaValue = 0.72
    }

    func setupContextMenu() {
        let menu = NSMenu()
        menu.autoenablesItems = true
        menu.addItem(makeCtxItem(key: "search.ctx.open", action: #selector(contextOpenItem), keyEquivalent: ""))
        menu.addItem(makeCtxItem(key: "search.ctx.revealInFinder", action: #selector(contextRevealItem), keyEquivalent: ""))
        menu.addItem(makeCtxItem(key: "search.ctx.openInTerminal", action: #selector(contextOpenInTerminal), keyEquivalent: ""))
        menu.addItem(makeCtxItem(key: "search.ctx.quickLook", action: #selector(contextQuickLook), keyEquivalent: ""))
        menu.addItem(NSMenuItem.separator())
        menu.addItem(makeCtxItem(key: "search.ctx.copyPath", action: #selector(contextCopyPath), keyEquivalent: ""))
        menu.addItem(makeCtxItem(key: "search.ctx.copyName", action: #selector(contextCopyName), keyEquivalent: ""))
        menu.addItem(NSMenuItem.separator())
        menu.addItem(makeCtxItem(key: "floatingBar.ctx.openInStandard", action: #selector(switchToStandardWindow), keyEquivalent: ""))
        tableView.rowContextMenu = menu
    }

    func makeCtxItem(key: String, action: Selector, keyEquivalent: String) -> NSMenuItem {
        let item = NSMenuItem(localizedKey: key, action: action, keyEquivalent: keyEquivalent)
        item.target = self
        return item
    }

    // MARK: - Expansion, Glass Morphing & Frame Transitions

    func updateGlassCornerRadius(for state: FloatingSearchBarLayout.ExpansionState) {
        let radius = FloatingSearchBarLayout.cornerRadius(for: state, filterBarExpanded: isFilterBarExpanded)
        glassHostView.layer?.cornerRadius = radius
        contentContainer.layer?.cornerRadius = radius
        reduceTransparencyBackingView.cornerRadius = radius
        if #available(macOS 26.0, *), let glassView = glassEffectViewRef as? NSGlassEffectView {
            glassView.cornerRadius = radius
        }
        fallbackEffectView?.layer?.cornerRadius = radius
        fallbackSpecularRimView?.cornerRadius = radius
    }

    func applyExpansionState(_ newState: FloatingSearchBarLayout.ExpansionState, animate: Bool) {
        expansionState = newState
        let hasBody = (newState != .collapsed)
        let showTopDivider = hasBody || isFilterBarExpanded

        topDivider.isHidden = !showTopDivider
        topDividerHeightConstraint.constant = showTopDivider ? FloatingSearchBarLayout.dividerHeight : 0
        inlineFilterBar.isHidden = !isFilterBarExpanded
        inlineFilterBarHeightConstraint.constant = isFilterBarExpanded ? FloatingSearchBarLayout.filterStripHeight : 0
        bodyContainer.isHidden = !hasBody
        bodyTopConstraint.constant = hasBody ? FloatingSearchBarLayout.bodyTopPadding : 0
        if hasBody {
            bodyBottomConstraint.constant = -FloatingSearchBarLayout.bodyBottomPadding
        } else if isFilterBarExpanded {
            bodyBottomConstraint.constant = -FloatingSearchBarLayout.filterOnlyBottomPadding
        } else {
            bodyBottomConstraint.constant = 0
        }

        updateGlassCornerRadius(for: newState)
        updateControlVisualOpacity()

        switch newState {
        case .collapsed:
            tableScrollView.isHidden = true
            emptyStateView.isHidden = true
            updateSelectedPreviewBadge(for: nil)
        case .results:
            tableScrollView.isHidden = false
            emptyStateView.isHidden = true
        case .message:
            tableScrollView.isHidden = true
            emptyStateView.isHidden = false
            updateSelectedPreviewBadge(for: nil)
        }

        guard let panel = window else { return }
        let screen = panel.screen ?? NSScreen.main ?? NSScreen.screens.first
        let metrics = screen.map { ScreenMetrics(screen: $0) }
            ?? ScreenMetrics(frame: panel.frame, visibleFrame: NSRect(x: 0, y: 0, width: 1440, height: 900))
        if case .results(let count) = newState {
            let visibleRows = FloatingSearchBarLayout.visibleRowCount(
                for: count,
                maxVisibleHeight: metrics.visibleFrame.height,
                filterBarExpanded: isFilterBarExpanded
            )
            tableScrollView.hasVerticalScroller = (count > visibleRows)
        } else {
            tableScrollView.hasVerticalScroller = false
        }

        let targetHeight = FloatingSearchBarLayout.targetHeight(
            for: newState,
            maxVisibleHeight: metrics.visibleFrame.height,
            filterBarExpanded: isFilterBarExpanded
        )
        let targetFrame = FloatingSearchBarLayout.resizedFrame(
            preservingTopOf: panel.frame,
            newHeight: targetHeight,
            on: metrics
        )
        if panel.frame != targetFrame {
            applyProgrammaticFrame(targetFrame, display: true, animate: animate && panel.isVisible)
        }
        panel.invalidateShadow()
        if animate && panel.isVisible {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.14) { [weak panel] in
                panel?.invalidateShadow()
            }
        }
    }

    // MARK: - Scroll Row Snapping

    @objc func onWillStartLiveScroll(_ note: Notification) {
        isLiveScrolling = true
        scrollSnapWorkItem?.cancel()
        scrollSnapWorkItem = nil
    }

    @objc func onDidEndLiveScroll(_ note: Notification) {
        isLiveScrolling = false
        snapScrollToRowBoundary(animated: true)
    }

    @objc func onScrollClipBoundsChanged(_ note: Notification) {
        guard !isLiveScrolling, !isSnappingScroll, results.count > 0 else { return }
        scrollSnapWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            self?.snapScrollToRowBoundary(animated: true)
        }
        scrollSnapWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.12, execute: item)
    }

    func snapScrollToRowBoundary(animated: Bool) {
        scrollSnapWorkItem?.cancel()
        scrollSnapWorkItem = nil
        guard !results.isEmpty, !isSnappingScroll else { return }

        let clipView = tableScrollView.contentView
        let currentY = clipView.bounds.origin.y
        let viewportHeight = clipView.bounds.height
        let contentHeight = tableView.bounds.height
        let targetY = FloatingSearchBarLayout.snappedScrollOffsetY(
            currentY: currentY,
            contentHeight: contentHeight,
            viewportHeight: viewportHeight
        )
        guard abs(targetY - currentY) >= 0.5 else { return }

        isSnappingScroll = true
        let targetOrigin = NSPoint(x: 0, y: targetY)
        if animated && !shouldReduceMotion() {
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.12
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                clipView.animator().setBoundsOrigin(targetOrigin)
            }, completionHandler: { [weak self] in
                guard let self else { return }
                self.tableScrollView.reflectScrolledClipView(self.tableScrollView.contentView)
                self.isSnappingScroll = false
            })
        } else {
            clipView.setBoundsOrigin(targetOrigin)
            tableScrollView.reflectScrolledClipView(clipView)
            isSnappingScroll = false
        }
    }

    // MARK: - Notifications & Localization

    func setupNotifications() {
        let nc = NotificationCenter.default
        nc.addObserver(self, selector: #selector(refreshLocalization), name: L10n.languageChangedNotification, object: nil)
        indexStatusCancellable = engine.indexStatus.effects
            .sink { [weak self] effect in self?.render(effect) }
        nc.addObserver(self, selector: #selector(onConfigReloaded), name: SearchEngine.configReloadedNotification, object: nil)
        nc.addObserver(self, selector: #selector(resetSavedPosition), name: .lokiiResetWindowSize, object: nil)
        nc.addObserver(self, selector: #selector(onMatchPathDidChange(_:)), name: SearchSession.matchPathDidChangeNotification, object: nil)
        updateMatchPathButtonState()
        nc.addObserver(self, selector: #selector(onWillStartLiveScroll(_:)), name: NSScrollView.willStartLiveScrollNotification, object: tableScrollView)
        nc.addObserver(self, selector: #selector(onDidEndLiveScroll(_:)), name: NSScrollView.didEndLiveScrollNotification, object: tableScrollView)
        nc.addObserver(self, selector: #selector(onScrollClipBoundsChanged(_:)), name: NSView.boundsDidChangeNotification, object: tableScrollView.contentView)

        NSWorkspace.shared.notificationCenter.addObserver(
            self,
            selector: #selector(onAccessibilityDisplayOptionsChanged),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil
        )
    }

    @objc func onAccessibilityDisplayOptionsChanged() {
        reduceTransparencyBackingView.needsDisplay = true
    }

    @objc func onConfigReloaded() {
        reloadWindowBehavior()
        if !shouldRememberWindowPosition {
            positionStore.clearTopLeft()
        } else if positionStore.savedTopLeft() == nil, let panel = window, panel.isVisible {
            positionStore.saveTopLeft(NSPoint(x: panel.frame.minX, y: panel.frame.maxY))
        }
        let newDefaultSort = engine.getConfig()?.general.defaultSort ?? .relevance
        if session.updateDefaultSort(newDefaultSort) {
            let query = searchField.stringValue
            if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                if window?.isVisible == true {
                    needsSearchRefreshOnShow = false
                    performSearch(query: query)
                } else {
                    needsSearchRefreshOnShow = true
                }
            }
        }
    }

    @objc func refreshLocalization() {
        FloatingSearchResultCellView.clearLocalizationCaches()
        searchField.placeholderString = L("floatingBar.placeholder")
        searchIconButton.toolTip = L("search.history.title")
        clearButton.toolTip = L("floatingBar.clear")
        expandWindowButton.toolTip = L("floatingBar.expandToStandard")
        caseSensitivityButton.updateTooltipAndAccessibility()
        fuzzyModeButton.updateTooltipAndAccessibility()
        regexModeButton.updateTooltipAndAccessibility()
        matchPathButton.updateTooltipAndAccessibility()
        updateFilterButtonState(forQuery: searchField.stringValue)
        updateScopePill()
        inlineFilterBar.refreshLocalization()
        recentSearchDropdownController.reloadLocalization()
        updateControlVisualOpacity()
        tableView.rowContextMenu?.refreshLocalizedTitles()
        tableView.reloadData()
    }

    /// 悬浮条只以检索图标位的转圈指示后台建库 / 重建，阶段结束后按当前输入刷新结果
    func render(_ effect: IndexStatusEffect) {
        switch effect {
        case .startup, .rebuildStarted:
            isIndexingActive = true
            updateIndexingSpinner()
            if expansionState == .message && !engine.stats.isReady {
                applyIndexingEmptyState()
            }
        case .progress:
            isIndexingActive = true
            updateIndexingSpinner()
        case .finished, .refreshResults:
            isIndexingActive = false
            updateIndexingSpinner()
            let query = searchField.stringValue
            if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                performSearch(query: query)
            }
        case .rebuildFailed, .initializationFailed:
            isIndexingActive = false
            updateIndexingSpinner()
        case .totalChanged:
            break
        }
    }

    @objc func onVolumeStatusesChanged() {
        handleVolumeStatusUpdate(
            SearchEngine.VolumeStatusUpdate(statuses: engine.volumeStatuses, lifecycleChanged: true)
        )
    }

    func handleVolumeStatusUpdate(_ update: SearchEngine.VolumeStatusUpdate) {
        let didResetScope = reconcileActiveVolumeScope(against: update.statuses)
        guard update.lifecycleChanged || didResetScope else { return }
        let query = searchField.stringValue
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        } else {
            tableView.reloadData()
        }
    }

    func refreshVisibleRowsAfterVolumeChange(statuses: [FfiVolumeStatus]? = nil) {
        handleVolumeStatusUpdate(
            SearchEngine.VolumeStatusUpdate(
                statuses: statuses ?? engine.volumeStatuses,
                lifecycleChanged: true
            )
        )
    }

    func updateIndexingSpinner() {
        searchIconButton.isHidden = isIndexingActive
        indexingSpinner.isHidden = !isIndexingActive
        if isIndexingActive {
            indexingSpinner.startAnimation(nil)
        } else {
            indexingSpinner.stopAnimation(nil)
        }
    }

}
