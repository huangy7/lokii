import AppKit

extension NSMenuItem {
    convenience init(localizedKey: String, action: Selector?, keyEquivalent: String) {
        self.init(title: L(localizedKey), action: action, keyEquivalent: keyEquivalent)
        representedObject = localizedKey
    }
}

extension NSMenu {
    @discardableResult
    func addLocalizedItem(_ key: String, action: Selector?, keyEquivalent: String) -> NSMenuItem {
        let item = NSMenuItem(localizedKey: key, action: action, keyEquivalent: keyEquivalent)
        addItem(item)
        return item
    }

    func refreshLocalizedTitles() {
        for item in items {
            if let key = item.representedObject as? String {
                item.title = L(key)
                item.submenu?.title = item.title
            }
            item.submenu?.refreshLocalizedTitles()
        }
    }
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

/// 统一管理应用主菜单栏、顶部状态栏托盘项、托盘弹出菜单及动态语言标题刷新，
/// 将菜单构造、点击锚点计算与菜单验证职责从 `AppDelegate` 中收敛剥离。
final class AppMenuCoordinator: NSObject, NSMenuDelegate, NSMenuItemValidation {
    struct Actions {
        let currentMode: () -> WindowPresentationMode
        let onToggleWindowFromStatusItem: (_ anchorRect: NSRect?) -> Void
        let onTogglePresentationMode: () -> Void
        let onOpenPreferences: () -> Void
        let onOpenToolkit: @MainActor () -> Void
        let onCheckForUpdates: @MainActor () -> Void
        let onShowAboutPanel: () -> Void
        let onResetWindowSize: () -> Void
        let onQuitApp: () -> Void
    }

    private let actions: Actions
    private weak var rebuildMenuController: IndexRebuildMenuController?
    private var statusItemController: StatusItemVisibilityController<NSStatusItem>?

    var statusItem: NSStatusItem? {
        statusItemController?.currentItem
    }

    init(
        rebuildMenuController: IndexRebuildMenuController?,
        actions: Actions
    ) {
        self.rebuildMenuController = rebuildMenuController
        self.actions = actions
        super.init()

        self.statusItemController = StatusItemVisibilityController<NSStatusItem>(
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
    }

    func setStatusItemVisible(_ visible: Bool) {
        statusItemController?.setVisible(visible)
    }

    func updateStatusItemToolTip(_ tip: String) {
        statusItem?.button?.toolTip = tip
    }

    func refreshLocalizedTitles() {
        NSApp.mainMenu?.refreshLocalizedTitles()
        statusItem?.menu?.refreshLocalizedTitles()
    }

    /// 托盘图标在屏幕坐标系中的区域，用作悬浮条弹出锚点与按压判定范围。
    func statusItemScreenFrame() -> NSRect? {
        guard let button = statusItem?.button, let buttonWindow = button.window else { return nil }
        return buttonWindow.convertToScreen(button.convert(button.bounds, to: nil))
    }

    /// 左键此刻是否正按在托盘图标上。读取会话级硬件按键状态，失焦通知期间也能拿到按下这一瞬的真实输入。
    func isStatusItemUnderLeftPress() -> Bool {
        guard CGEventSource.buttonState(.combinedSessionState, button: .left),
              let frame = statusItemScreenFrame() else { return false }
        return frame.contains(NSEvent.mouseLocation)
    }

    func setupMainMenu() {
        let mainMenu = NSMenu()

        // App menu
        let appMenuItem = NSMenuItem()
        let appMenu = NSMenu()

        let aboutItem = NSMenuItem(localizedKey: "menu.about", action: #selector(handleShowAboutPanel), keyEquivalent: "")
        aboutItem.target = self
        appMenu.addItem(aboutItem)

        let checkUpdatesItem = NSMenuItem(localizedKey: "menu.checkUpdates", action: #selector(handleCheckForUpdates), keyEquivalent: "")
        checkUpdatesItem.target = self
        appMenu.addItem(checkUpdatesItem)

        appMenu.addItem(NSMenuItem.separator())

        let prefsItem = NSMenuItem(localizedKey: "menu.preferences", action: #selector(handleOpenPreferences), keyEquivalent: ",")
        prefsItem.target = self
        appMenu.addItem(prefsItem)

        if let rebuildItem = rebuildMenuController?.makeMainMenuItem() {
            appMenu.addItem(rebuildItem)
        }

        let toolkitItem = NSMenuItem(localizedKey: "menu.toolkit", action: #selector(handleOpenToolkit), keyEquivalent: "")
        toolkitItem.target = self
        appMenu.addItem(toolkitItem)

        appMenu.addItem(NSMenuItem.separator())

        let servicesMenuItem = NSMenuItem(localizedKey: "menu.services", action: nil, keyEquivalent: "")
        let servicesMenu = NSMenu(title: L("menu.services"))
        servicesMenuItem.submenu = servicesMenu
        appMenu.addItem(servicesMenuItem)
        NSApp.servicesMenu = servicesMenu

        appMenu.addItem(NSMenuItem.separator())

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
        let modeTitleKey = actions.currentMode() == .floatingBar
            ? "menu.switchToStandardWindow"
            : "menu.switchToFloatingBar"
        let toggleModeItem = NSMenuItem(localizedKey: modeTitleKey, action: #selector(handleTogglePresentationMode), keyEquivalent: "m")
        toggleModeItem.keyEquivalentModifierMask = [.command, .shift]
        toggleModeItem.target = self
        windowMenu.addItem(toggleModeItem)
        let resetSizeItem = NSMenuItem(localizedKey: "menu.resetWindowSize", action: #selector(handleResetWindowSize), keyEquivalent: "")
        resetSizeItem.target = self
        windowMenu.addItem(resetSizeItem)
        windowMenuItem.submenu = windowMenu
        mainMenu.addItem(windowMenuItem)

        NSApp.mainMenu = mainMenu
    }

    // MARK: - Private Status Item & Menus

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
            actions.onToggleWindowFromStatusItem(statusItemScreenFrame())
        }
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

        let isFloating = actions.currentMode() == .floatingBar
        let modeKey = isFloating ? "tray.switchToStandardWindow" : "tray.switchToFloatingBar"
        let modeSymbol = isFloating ? "macwindow" : "rectangle.topthird.inset.filled"
        menu.addItem(makeItem(key: modeKey, symbol: modeSymbol, action: #selector(handleTogglePresentationMode)))

        menu.addItem(NSMenuItem.separator())

        menu.addItem(makeItem(key: "tray.preferences", symbol: "gearshape", action: #selector(handleOpenPreferences)))

        if let trayRebuildItem = rebuildMenuController?.makeTrayMenuItem() {
            menu.addItem(trayRebuildItem)
        }

        menu.addItem(makeItem(key: "tray.toolkit", symbol: "cube.box", action: #selector(handleOpenToolkit)))

        menu.addItem(makeItem(key: "tray.checkUpdates", symbol: "arrow.down.circle", action: #selector(handleCheckForUpdates)))

        menu.addItem(NSMenuItem.separator())

        menu.addItem(makeItem(key: "tray.quit", symbol: "power", action: #selector(handleQuitApp)))
        return menu
    }

    // MARK: - NSMenuItemValidation & NSMenuDelegate

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(handleTogglePresentationMode) {
            let key = actions.currentMode() == .floatingBar
                ? "menu.switchToStandardWindow"
                : "menu.switchToFloatingBar"
            menuItem.title = L(key)
            menuItem.representedObject = key
            return true
        }
        return true
    }

    func menuDidClose(_ menu: NSMenu) {
        rebuildMenuController?.clearActiveTrayItem()
        statusItem?.menu = nil  // Re-enable button action for next left-click
        statusItem?.button?.highlight(false)  // Fix highlight stuck bug (Pitfall #2)
    }

    // MARK: - Selectors

    @objc private func handleTogglePresentationMode() {
        actions.onTogglePresentationMode()
    }

    @objc private func handleOpenPreferences() {
        actions.onOpenPreferences()
    }

    @objc private func handleOpenToolkit() {
        MainActor.assumeIsolated {
            actions.onOpenToolkit()
        }
    }

    @objc private func handleCheckForUpdates() {
        MainActor.assumeIsolated {
            actions.onCheckForUpdates()
        }
    }

    @objc private func handleShowAboutPanel() {
        actions.onShowAboutPanel()
    }

    @objc private func handleResetWindowSize() {
        actions.onResetWindowSize()
    }

    @objc private func handleQuitApp() {
        actions.onQuitApp()
    }
}
