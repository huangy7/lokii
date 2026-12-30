import AppKit
import Darwin

extension KeyboardShortcuts.Name {
    static let toggleWindow = Self("toggleWindow", default: .init(.space, modifiers: [.command, .shift]))
}

/// 管理顶部菜单栏图标的按需创建与移除，确保配置切换即时生效且多次同步保持幂等。
final class StatusItemVisibilityController<Item: AnyObject> {
    private(set) var currentItem: Item?
    private let createItem: () -> Item?
    private let removeItem: (Item) -> Void

    init(
        createItem: @escaping () -> Item?,
        removeItem: @escaping (Item) -> Void
    ) {
        self.createItem = createItem
        self.removeItem = removeItem
    }

    func setVisible(_ visible: Bool) {
        if visible {
            guard currentItem == nil else { return }
            currentItem = createItem()
        } else if let existing = currentItem {
            // 先置空引用再销毁系统状态项，避免移除回调重入期间读到已退出的旧实例。
            currentItem = nil
            removeItem(existing)
        }
    }
}

/// 协调后台静默启动后的延迟初始化，将更新器激活与权限引导推迟到首次呈现搜索视窗之后。
final class DeferredBackgroundLaunchCoordinator {
    typealias DelayScheduler = (_ delay: TimeInterval, _ work: @escaping () -> Void) -> () -> Void

    private static let defaultDelayScheduler: DelayScheduler = { delay, work in
        let item = DispatchWorkItem(block: work)
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
        return { item.cancel() }
    }

    private let delay: TimeInterval
    private let scheduleAfter: DelayScheduler
    private let isSearchSurfaceVisible: () -> Bool
    private let onPromptFDA: () -> Void
    private let onStartUpdater: () -> Void

    private(set) var isAwaitingFirstSearch: Bool
    private(set) var hasStartedUpdater = false
    private var cancelPendingFDACheck: (() -> Void)?

    init(
        launchedInBackground: Bool,
        delay: TimeInterval = 0.3,
        scheduleAfter: @escaping DelayScheduler = DeferredBackgroundLaunchCoordinator.defaultDelayScheduler,
        isSearchSurfaceVisible: @escaping () -> Bool,
        onPromptFDA: @escaping () -> Void,
        onStartUpdater: @escaping () -> Void
    ) {
        self.delay = delay
        self.scheduleAfter = scheduleAfter
        self.isSearchSurfaceVisible = isSearchSurfaceVisible
        self.onPromptFDA = onPromptFDA
        self.onStartUpdater = onStartUpdater
        self.isAwaitingFirstSearch = launchedInBackground
    }

    var shouldAllowFDAPrompt: Bool {
        !isAwaitingFirstSearch
    }

    func startImmediatelyForForegroundLaunch() {
        startUpdaterIfNeeded()
        scheduleFDACheck(requireVisibleSearchSurface: false)
    }

    func searchSurfaceWillShow() {
        startUpdaterIfNeeded()
        guard isAwaitingFirstSearch else { return }
        scheduleFDACheck(requireVisibleSearchSurface: true)
    }

    func searchSurfaceDidHide() {
        cancelPendingFDACheck?()
        cancelPendingFDACheck = nil
    }

    func startUpdaterIfNeeded() {
        guard !hasStartedUpdater else { return }
        hasStartedUpdater = true
        onStartUpdater()
    }

    private func scheduleFDACheck(requireVisibleSearchSurface: Bool) {
        cancelPendingFDACheck?()
        cancelPendingFDACheck = scheduleAfter(delay) { [weak self] in
            guard let self else { return }
            self.cancelPendingFDACheck = nil
            if requireVisibleSearchSurface && !self.isSearchSurfaceVisible() {
                return
            }
            self.isAwaitingFirstSearch = false
            self.onPromptFDA()
        }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var mainWindow: SearchWindow?
    private var floatingSearchWindow: FloatingSearchWindowController?
    private let presentationModeStore = WindowPresentationModeStore.shared
    private var presentation: PresentationController?
    private var statusItemController: StatusItemVisibilityController<NSStatusItem>?
    private var statusItem: NSStatusItem? { statusItemController?.currentItem }
    private lazy var engine = SearchEngine()
    private var preferencesController: PreferencesWindowController?
    private var toolkitController: ToolkitWindowController?
    private var dockCoordinator: DockVisibilityCoordinator?
    private var rebuildMenuController: IndexRebuildMenuController?
    private var pendingDeepLink: LokiiDeepLink?
    private var launchCoordinator: DeferredBackgroundLaunchCoordinator?

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // 仅依据本次启动的 Apple Event 与命令行参数判定静默启动，避免受持久化的开机自启开关影响。
        let background = LokiiApplication.shouldLaunchInBackground(
            arguments: CommandLine.arguments, event: NSAppleEventManager.shared().currentAppleEvent
        )
        launchCoordinator = DeferredBackgroundLaunchCoordinator(
            launchedInBackground: background,
            isSearchSurfaceVisible: { [weak self] in
                self?.mainWindow?.window?.isVisible == true
                    || self?.floatingSearchWindow?.window?.isVisible == true
            },
            onPromptFDA: { [weak self] in
                self?.checkAndPromptFDA()
            },
            onStartUpdater: {
                MainActor.assumeIsolated {
                    AppUpdater.shared.start()
                }
            }
        )
        let config = engine.getConfig()

        // 在创建任何 UI 之前加载语言包
        L10n.configure(language: config?.general.language ?? "zh-Hans")

        // 应用存储的外观主题
        ThemeManager.shared.applyCurrentTheme()

        // 初始化程序坞显示策略协调器并同步初始状态
        let dockIconMode = config?.general.dockIconMode ?? .whenOpen
        let coordinator = DockVisibilityCoordinator(initialMode: dockIconMode)
        dockCoordinator = coordinator
        coordinator.syncPolicyNow()

        // 注册应用支持向系统“服务（Services）”导出的数据类型
        NSApp.registerServicesMenuSendTypes(Array(ServicesPasteboard.allTypes), returnTypes: [])

        // engine.initialize() 在后台队列完成 Rust mmap 加载与 query.sock 绑定，所有 UI 回调均经
        // DispatchQueue.main.async 派发，提前启动可与同步 AppKit 窗口装配并行且不会漏掉主线程订阅。
        engine.initialize()

        let rebuildController = IndexRebuildMenuController(engine: engine)
        rebuildController.onBusyFeedback = { [weak self] in
            self?.mainWindow?.notifyBackgroundIndexingActive()
        }
        rebuildController.onStatusToolTipChanged = { [weak self] tip in
            self?.statusItem?.button?.toolTip = tip
        }
        self.rebuildMenuController = rebuildController

        let statusController = StatusItemVisibilityController<NSStatusItem>(
            createItem: { [weak self] in
                self?.makeConfiguredStatusItem()
            },
            removeItem: { item in
                item.menu?.cancelTrackingWithoutAnimation()
                item.menu?.delegate = nil
                item.menu = nil
                NSStatusBar.system.removeStatusItem(item)
            }
        )
        self.statusItemController = statusController
        statusController.setVisible(config?.general.showMenuBarIcon ?? true)
        setupMainMenu()
        NotificationCenter.default.addObserver(self, selector: #selector(onLanguageChanged),
                                               name: L10n.languageChangedNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(onConfigReloaded),
                                               name: SearchEngine.configReloadedNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(onPresentationModeChanged),
                                               name: WindowPresentationModeStore.didChangeNotification, object: nil)
        registerGlobalShortcut()

        let mainWindow = SearchWindow(engine: engine, navigation: self)
        mainWindow.rebuildMenuController = rebuildController
        self.mainWindow = mainWindow
        mainWindow.onWillShow = { [weak self] in
            self?.launchCoordinator?.searchSurfaceWillShow()
            return self?.dockCoordinator?.prepareForWindowPresentation() ?? false
        }
        mainWindow.onDidHide = { [weak self] in
            self?.launchCoordinator?.searchSurfaceDidHide()
            self?.dockCoordinator?.schedulePolicySync()
        }
        mainWindow.onRequestSwitchToFloatingBar = { [weak self] state in
            self?.presentation?.switchMode(to: .floatingBar, handoff: state)
        }

        let floatingSearchWindow = FloatingSearchWindowController(engine: engine, navigation: self)
        self.floatingSearchWindow = floatingSearchWindow
        floatingSearchWindow.onWillShow = { [weak self] panel in
            self?.launchCoordinator?.searchSurfaceWillShow()
            return self?.dockCoordinator?.prepareForFloatingPresentation(for: panel) ?? false
        }
        floatingSearchWindow.onWillHide = { [weak self] in
            self?.launchCoordinator?.searchSurfaceDidHide()
            self?.dockCoordinator?.cancelActiveWindowPreservation()
        }
        floatingSearchWindow.onRequestSwitchToStandardWindow = { [weak self] state in
            self?.presentation?.switchMode(to: .standardWindow, handoff: state)
        }

        let presentation = PresentationController(
            standard: mainWindow,
            floating: floatingSearchWindow,
            modeStore: presentationModeStore,
            isResignHideSuppressed: { [weak self] in
                self?.dockCoordinator?.isPreservingActiveWindow == true || FDAGuideWindowController.isPresenting
            },
            isStatusItemPressed: { [weak self] in
                self?.isStatusItemUnderLeftPress() ?? false
            }
        )
        self.presentation = presentation
        if let pending = pendingDeepLink {
            pendingDeepLink = nil
            handleDeepLink(pending)
        } else {
            presentation.presentInitial(background: background)
        }

        if !background {
            launchCoordinator?.startImmediatelyForForegroundLaunch()
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        launchCoordinator?.searchSurfaceDidHide()
        MainActor.assumeIsolated {
            toolkitController?.cancelActiveOperations()
        }
        dockCoordinator?.beginTermination()
        presentation?.prepareForTermination()
        // 存下索引与回放检查点，下次启动只需回放此后的变更（数百万条约数百毫秒）。
        engine.persistIndex()
    }

    @objc private func onConfigReloaded() {
        let config = engine.getConfig()
        let latestMode = config?.general.dockIconMode ?? .whenOpen
        dockCoordinator?.updateMode(latestMode)
        statusItemController?.setVisible(config?.general.showMenuBarIcon ?? true)
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        presentation?.reopen()
        return true
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        guard let link = urls.compactMap(LokiiDeepLink.parse).last else { return }
        if presentation != nil {
            handleDeepLink(link)
        } else {
            pendingDeepLink = link
        }
    }

    private func handleDeepLink(_ link: LokiiDeepLink) {
        switch link {
        case let .search(request):
            presentation?.presentExternalSearch(request)
        }
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        presentation?.didBecomeActive()
        engine.refreshPermissions()
        clearFDAPromptIfGranted()
        KeyboardShortcuts.refreshDoubleTapMonitorIfNeeded()
    }

    func applicationWillResignActive(_ notification: Notification) {
        presentation?.willResignActive()
    }

    func applicationDidResignActive(_ notification: Notification) {
        presentation?.resignActive()
    }

    // MARK: - Global Shortcut

    private func registerGlobalShortcut() {
        KeyboardShortcuts.onKeyUp(for: .toggleWindow) { [weak self] in
            self?.toggleWindow()
        }
    }

    // MARK: - Status Item (Tray Icon)

    private func makeConfiguredStatusItem() -> NSStatusItem {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = item.button {
            button.image = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: "Lokii")
            button.action = #selector(statusItemClicked)
            button.target = self
            button.toolTip = rebuildMenuController?.currentTrayToolTip ?? "Lokii"
            // Use leftMouseDown (not leftMouseUp) to avoid highlight stuck bug (Pitfall #2)
            button.sendAction(on: [.leftMouseDown, .rightMouseUp])
        }
        // Do NOT set item.menu here — it would block left-click action
        return item
    }

    @objc private func statusItemClicked() {
        guard let event = NSApp.currentEvent else { return }
        if event.type == .rightMouseUp {
            let menu = buildTrayMenu()
            menu.delegate = self
            statusItem?.menu = menu
            statusItem?.button?.performClick(nil)
        } else {
            presentation?.toggle(anchorRect: statusItemScreenFrame(), source: .statusItem)
        }
    }

    /// 托盘图标在屏幕坐标系中的区域，用作悬浮条弹出锚点与按压判定范围
    private func statusItemScreenFrame() -> NSRect? {
        guard let button = statusItem?.button, let buttonWindow = button.window else { return nil }
        return buttonWindow.convertToScreen(button.convert(button.bounds, to: nil))
    }

    /// 左键此刻是否正按在托盘图标上。读取会话级硬件按键状态，失焦通知期间也能拿到按下这一瞬的真实输入
    private func isStatusItemUnderLeftPress() -> Bool {
        guard CGEventSource.buttonState(.combinedSessionState, button: .left),
              let frame = statusItemScreenFrame() else { return false }
        return frame.contains(NSEvent.mouseLocation)
    }

    private func buildTrayMenu() -> NSMenu {
        let menu = NSMenu()
        let iconConfig = NSImage.SymbolConfiguration(pointSize: 13, weight: .regular)

        func makeItem(key: String, symbol: String, action: Selector) -> NSMenuItem {
            let item = NSMenuItem(title: L(key), action: action, keyEquivalent: "")
            item.representedObject = key
            item.target = self
            if let image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)?
                .withSymbolConfiguration(iconConfig) {
                image.isTemplate = true
                item.image = image
            }
            return item
        }

        let isFloating = presentationModeStore.currentMode == .floatingBar
        let modeKey = isFloating ? "tray.switchToStandardWindow" : "tray.switchToFloatingBar"
        let modeSymbol = isFloating ? "macwindow" : "rectangle.topthird.inset.filled"
        menu.addItem(makeItem(key: modeKey, symbol: modeSymbol, action: #selector(togglePresentationMode)))

        menu.addItem(NSMenuItem.separator())

        menu.addItem(makeItem(key: "tray.preferences", symbol: "gearshape", action: #selector(openPreferences)))

        if let trayRebuildItem = rebuildMenuController?.makeTrayMenuItem() {
            menu.addItem(trayRebuildItem)
        }

        menu.addItem(makeItem(key: "tray.toolkit", symbol: "cube.box", action: #selector(openToolkitMenuAction)))

        menu.addItem(makeItem(key: "tray.checkUpdates", symbol: "arrow.down.circle", action: #selector(checkForUpdates)))

        menu.addItem(NSMenuItem.separator())

        menu.addItem(makeItem(key: "tray.quit", symbol: "power", action: #selector(quitApp)))
        return menu
    }

    // MARK: - Full Disk Access

    func checkAndPromptFDA() {
        guard launchCoordinator?.shouldAllowFDAPrompt ?? true, !clearFDAPromptIfGranted() else { return }
        guard !FDAGuideWindowController.isPromptDismissed else { return }
        // 若主窗口处于冷启动全屏建库遮罩状态，暂不弹出，待索引就绪遮罩收起后再弹出
        if mainWindow?.isOverlayVisible == true {
            return
        }
        showFDAGuide()
    }

    func showFDAGuide() {
        dockCoordinator?.prepareForWindowPresentation()
        FDAGuideWindowController.show()
    }

    /// 权限已授予时清除“不再提示”标记并收起引导窗；返回当前是否已具备完整磁盘访问权限
    @discardableResult
    private func clearFDAPromptIfGranted() -> Bool {
        guard engine.hasFullDiskAccess else { return false }
        FDAGuideWindowController.clearPromptDismissed()
        FDAGuideWindowController.closeIfOpen()
        return true
    }

    // MARK: - Main Menu

    @objc private func onLanguageChanged() {
        NSApp.mainMenu?.refreshLocalizedTitles()
        statusItem?.menu?.refreshLocalizedTitles()
    }

    private func setupMainMenu() {
        let mainMenu = NSMenu()

        // App menu
        let appMenuItem = NSMenuItem()
        let appMenu = NSMenu()

        // About Lokii — custom About panel with version, copyright, description
        let aboutItem = NSMenuItem(localizedKey: "menu.about", action: #selector(showAboutPanel), keyEquivalent: "")
        aboutItem.target = self
        appMenu.addItem(aboutItem)

        let checkUpdatesItem = NSMenuItem(localizedKey: "menu.checkUpdates", action: #selector(checkForUpdates), keyEquivalent: "")
        checkUpdatesItem.target = self
        appMenu.addItem(checkUpdatesItem)

        appMenu.addItem(NSMenuItem.separator())

        // Preferences... with Cmd+,
        let prefsItem = NSMenuItem(localizedKey: "menu.preferences", action: #selector(openPreferences), keyEquivalent: ",")
        prefsItem.target = self
        appMenu.addItem(prefsItem)

        // Rebuild Index
        if let rebuildItem = rebuildMenuController?.makeMainMenuItem() {
            appMenu.addItem(rebuildItem)
        }

        let toolkitItem = NSMenuItem(localizedKey: "menu.toolkit", action: #selector(openToolkitMenuAction), keyEquivalent: "")
        toolkitItem.target = self
        appMenu.addItem(toolkitItem)

        appMenu.addItem(NSMenuItem.separator())

        // Services menu
        let servicesMenuItem = NSMenuItem(localizedKey: "menu.services", action: nil, keyEquivalent: "")
        let servicesMenu = NSMenu(title: L("menu.services"))
        servicesMenuItem.submenu = servicesMenu
        appMenu.addItem(servicesMenuItem)
        NSApp.servicesMenu = servicesMenu

        appMenu.addItem(NSMenuItem.separator())

        // Quit Lokii with Cmd+Q
        appMenu.addLocalizedItem("menu.quit", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")

        appMenuItem.submenu = appMenu
        mainMenu.addItem(appMenuItem)

        // Edit menu (for copy/paste in search field)
        let editMenuItem = NSMenuItem()
        editMenuItem.representedObject = "menu.edit"
        editMenuItem.title = L("menu.edit")
        let editMenu = NSMenu(title: L("menu.edit"))
        editMenu.addLocalizedItem("menu.cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addLocalizedItem("menu.copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addLocalizedItem("menu.paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addLocalizedItem("menu.selectAll", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editMenuItem.submenu = editMenu
        mainMenu.addItem(editMenuItem)

        // Window menu
        let windowMenuItem = NSMenuItem()
        windowMenuItem.representedObject = "menu.window"
        windowMenuItem.title = L("menu.window")
        let windowMenu = NSMenu(title: L("menu.window"))
        windowMenu.addLocalizedItem("menu.close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowMenu.addLocalizedItem("menu.minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowMenu.addItem(NSMenuItem.separator())
        let modeTitleKey = presentationModeStore.currentMode == .floatingBar
            ? "menu.switchToStandardWindow"
            : "menu.switchToFloatingBar"
        let toggleModeItem = NSMenuItem(localizedKey: modeTitleKey, action: #selector(togglePresentationMode), keyEquivalent: "m")
        toggleModeItem.keyEquivalentModifierMask = [.command, .shift]
        toggleModeItem.target = self
        windowMenu.addItem(toggleModeItem)
        let resetSizeItem = NSMenuItem(localizedKey: "menu.resetWindowSize", action: #selector(resetWindowSize), keyEquivalent: "")
        resetSizeItem.target = self
        windowMenu.addItem(resetSizeItem)
        windowMenuItem.submenu = windowMenu
        mainMenu.addItem(windowMenuItem)

        NSApp.mainMenu = mainMenu
    }

    // MARK: - Actions

    @objc private func toggleWindow() {
        presentation?.toggle(source: .hotkey)
    }

    @objc private func togglePresentationMode() {
        presentation?.togglePresentationMode()
    }

    @objc private func onPresentationModeChanged() {
        presentation?.modeStoreDidChange()
    }

    @objc private func showAboutPanel() {
        launchCoordinator?.startUpdaterIfNeeded()
        dockCoordinator?.prepareForWindowPresentation()
        NSApp.activate(ignoringOtherApps: true)
        let options: [NSApplication.AboutPanelOptionKey: Any] = [
            .applicationIcon: NSApp.applicationIconImage as Any,
            .applicationName: "Lokii",
            .applicationVersion: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "",
            .version: Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "",
            NSApplication.AboutPanelOptionKey(rawValue: "Copyright"): "\u{00A9} 2026 Lokii",
            .credits: NSAttributedString(
                string: L("about.tagline"),
                attributes: [.font: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize)]
            )
        ]
        NSApp.orderFrontStandardAboutPanel(options: options)
    }

    @objc func openPreferences() {
        openPreferences(tab: nil, diagnosticPath: nil)
    }

    @MainActor
    @objc func openToolkitMenuAction() {
        openToolkit()
    }

    @MainActor
    func openToolkit(section: ToolkitSection = .largeFiles, scopePath: String? = nil) {
        launchCoordinator?.startUpdaterIfNeeded()
        dockCoordinator?.prepareForWindowPresentation()
        if toolkitController == nil {
            let controller = ToolkitWindowController(engine: engine, navigation: self)
            controller.onClosed = { [weak self, weak controller] in
                guard let self, self.toolkitController === controller else { return }
                self.toolkitController = nil
                MemoryReclaimer.reclaimProcessMemory()
            }
            toolkitController = controller
        }
        toolkitController?.open(section: section, scopePath: scopePath)
        NSApp.activate(ignoringOtherApps: true)
    }

    @objc private func resetWindowSize() {
        mainWindow?.resetToDefaultWindowFrame()
        floatingSearchWindow?.resetSavedPosition()
    }

    func openPreferences(tab: PreferencesTab? = nil, diagnosticPath: String? = nil) {
        launchCoordinator?.startUpdaterIfNeeded()
        dockCoordinator?.prepareForWindowPresentation()
        if preferencesController == nil {
            let controller = PreferencesWindowController(engine: engine, navigation: self)
            controller.onClosed = { [weak self, weak controller] in
                guard let self, self.preferencesController === controller else { return }
                self.preferencesController = nil
                MemoryReclaimer.reclaimProcessMemory()
            }
            preferencesController = controller
        }
        preferencesController?.open(tab: tab, diagnosticPath: diagnosticPath)
        NSApp.activate(ignoringOtherApps: true)
    }

    @MainActor
    @objc private func checkForUpdates() {
        AppUpdater.shared.checkForUpdates(isUserInitiated: true) { [weak self] in
            self?.dockCoordinator?.prepareForWindowPresentation()
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    @objc private func quitApp() {
        NSApp.terminate(nil)
    }
}

extension AppDelegate: AppNavigation {}

extension AppDelegate: NSMenuItemValidation {
    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(togglePresentationMode) {
            let key = presentationModeStore.currentMode == .floatingBar
                ? "menu.switchToStandardWindow"
                : "menu.switchToFloatingBar"
            menuItem.title = L(key)
            menuItem.representedObject = key
            return true
        }
        return true
    }
}

// MARK: - NSMenuDelegate

extension AppDelegate: NSMenuDelegate {
    func menuDidClose(_ menu: NSMenu) {
        rebuildMenuController?.clearActiveTrayItem()
        statusItem?.menu = nil  // Re-enable button action for next left-click
        statusItem?.button?.highlight(false)  // Fix highlight stuck bug (Pitfall #2)
    }
}

/// 应用启动入口，供可执行包装层调用以保证单实例锁在初始化任何核心服务前生效。
public enum LokiiApplication {
    static let backgroundFlag = "--background"

    static func hasBackgroundFlag(in arguments: [String]) -> Bool {
        arguments.dropFirst().contains(backgroundFlag)
    }

    static func shouldLaunchInBackground(arguments: [String], event: NSAppleEventDescriptor?) -> Bool {
        if hasBackgroundFlag(in: arguments) { return true }
        guard let event, event.eventClass == kCoreEventClass, event.eventID == kAEOpenApplication else { return false }
        return event.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue == keyAELaunchedAsLogInItem
    }

    public static func main() {
        if CommandLine.arguments.contains("--check-disk-access") {
            TCCFolderAccessRequester.runPreflightProbeAndExit()
        }
        setenv("LOKII_SUPPORTS_TCC_PROBE", "1", 1)

        SingleInstanceGuard.acquireOrActivateExistingAndExit()

        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.run()
    }
}
