import AppKit
import Darwin

extension KeyboardShortcuts.Name {
    static let toggleWindow = Self("toggleWindow", default: .init(.space, modifiers: [.command, .shift]))
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var mainWindow: SearchWindow?
    private var floatingSearchWindow: FloatingSearchWindowController?
    private let presentationModeStore = WindowPresentationModeStore.shared
    private var presentation: PresentationController?
    private lazy var engine = SearchEngine()
    private var preferencesController: PreferencesWindowController?
    private var toolkitController: ToolkitWindowController?
    private var dockCoordinator: DockVisibilityCoordinator?
    private var rebuildMenuController: IndexRebuildMenuController?
    private var menuCoordinator: AppMenuCoordinator?
    private var pendingDeepLink: LokiiDeepLink?
    private var launchCoordinator: DeferredBackgroundLaunchCoordinator?

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // 仅依据本次启动的 Apple Event 与命令行参数判定静默启动，避免受持久化的开机自启开关影响。
        let launchOptions = LaunchOptions()
        let background = launchOptions.shouldLaunchInBackground(
            event: NSAppleEventManager.shared().currentAppleEvent
        )
        launchCoordinator = DeferredBackgroundLaunchCoordinator(
            launchedInBackground: background,
            isSearchSurfaceVisible: { [weak self] in
                self?.presentation?.hasVisibleSurface == true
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
            self?.menuCoordinator?.updateStatusItemToolTip(tip)
        }
        self.rebuildMenuController = rebuildController

        let menuCoordinator = AppMenuCoordinator(
            rebuildMenuController: rebuildController,
            actions: AppMenuCoordinator.Actions(
                currentMode: { [weak self] in
                    self?.presentationModeStore.currentMode ?? .standardWindow
                },
                onToggleWindowFromStatusItem: { [weak self] anchorRect in
                    self?.presentation?.toggle(anchorRect: anchorRect, source: .statusItem)
                },
                onTogglePresentationMode: { [weak self] in
                    self?.presentation?.togglePresentationMode()
                },
                onOpenPreferences: { [weak self] in
                    self?.openPreferences()
                },
                onOpenToolkit: { [weak self] in
                    self?.openToolkit()
                },
                onCheckForUpdates: { [weak self] in
                    self?.checkForUpdates()
                },
                onShowAboutPanel: { [weak self] in
                    self?.showAboutPanel()
                },
                onResetWindowSize: { [weak self] in
                    self?.resetWindowSize()
                },
                onQuitApp: {
                    NSApp.terminate(nil)
                }
            )
        )
        self.menuCoordinator = menuCoordinator
        menuCoordinator.setStatusItemVisible(config?.general.showMenuBarIcon ?? true)
        menuCoordinator.setupMainMenu()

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
        mainWindow.onWillHide = { [weak self] in
            self?.launchCoordinator?.searchSurfaceWillHide()
        }
        mainWindow.onDidHide = { [weak self] in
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
            self?.launchCoordinator?.searchSurfaceWillHide()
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
                self?.menuCoordinator?.isStatusItemUnderLeftPress() ?? false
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
        launchCoordinator?.searchSurfaceWillHide()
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
        menuCoordinator?.setStatusItemVisible(config?.general.showMenuBarIcon ?? true)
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
        prepareForSecondaryWindowPresentation()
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

    // MARK: - Secondary Windows & Actions

    private func prepareForSecondaryWindowPresentation() {
        launchCoordinator?.startUpdaterIfNeeded()
        dockCoordinator?.prepareForWindowPresentation()
    }

    @objc private func onLanguageChanged() {
        menuCoordinator?.refreshLocalizedTitles()
    }

    @objc private func toggleWindow() {
        presentation?.toggle(source: .hotkey)
    }

    @objc private func onPresentationModeChanged() {
        presentation?.modeStoreDidChange()
    }

    private func showAboutPanel() {
        prepareForSecondaryWindowPresentation()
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
    func openToolkit(section: ToolkitSection = .largeFiles, scopePath: String? = nil) {
        prepareForSecondaryWindowPresentation()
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

    private func resetWindowSize() {
        mainWindow?.resetToDefaultWindowFrame()
        floatingSearchWindow?.resetSavedPosition()
    }

    func openPreferences(tab: PreferencesTab? = nil, diagnosticPath: String? = nil) {
        prepareForSecondaryWindowPresentation()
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
    private func checkForUpdates() {
        launchCoordinator?.startUpdaterIfNeeded()
        AppUpdater.shared.checkForUpdates(isUserInitiated: true) { [weak self] in
            self?.prepareForSecondaryWindowPresentation()
            NSApp.activate(ignoringOtherApps: true)
        }
    }
}

extension AppDelegate: AppNavigation {}

/// 应用启动入口，供可执行包装层调用以保证单实例锁在初始化任何核心服务前生效。
public enum LokiiApplication {
    static let backgroundFlag = LaunchOptions.backgroundFlag

    static func hasBackgroundFlag(in arguments: [String]) -> Bool {
        LaunchOptions(arguments: arguments).hasBackgroundFlag
    }

    static func shouldLaunchInBackground(arguments: [String], event: NSAppleEventDescriptor?) -> Bool {
        LaunchOptions(arguments: arguments).shouldLaunchInBackground(event: event)
    }

    public static func main() {
        if LaunchOptions().isDiskAccessProbe {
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
