import AppKit
import Combine

/// 共享的 AppKit 重建索引菜单控制器：负责托盘菜单、App 主菜单与主窗口弹出菜单的构建、就地刷新与动作派发。
final class IndexRebuildMenuController: NSObject, NSMenuItemValidation {
    /// 不存入 String，避免 `LocalizedMenu.refreshLocalizedTitles()` 误覆盖包含实时扫描进度的动态标题。
    private final class MenuActionBox {
        let target: IndexRebuildTarget
        var symbolName: String

        init(target: IndexRebuildTarget, symbolName: String) {
            self.target = target
            self.symbolName = symbolName
        }
    }

    private weak var engine: SearchEngine?
    private let modelProvider: (String) -> IndexRebuildMenuModel
    private let toolTipProvider: () -> String
    private let executeTarget: (IndexRebuildTarget) -> IndexRebuildExecutionResult

    private var cancellables: Set<AnyCancellable> = []
    private var symbolImageCache: [String: NSImage] = [:]

    private weak var mainMenuItem: NSMenuItem?
    private weak var activeTrayItem: NSMenuItem?
    private weak var activePopupMenu: NSMenu?

    var onBusyFeedback: (() -> Void)?
    var onStatusToolTipChanged: ((String) -> Void)?

    convenience init(engine: SearchEngine) {
        self.init(
            engine: engine,
            modelProvider: { [weak engine] baseKey in
                guard let engine else {
                    return IndexRebuildMenuModel.make(
                        indexPhase: .failed,
                        primaryScannedCount: 0,
                        isPrimaryBackgroundScanning: false,
                        volumeStatuses: [],
                        baseTitleKey: baseKey
                    )
                }
                return IndexRebuildMenuModel.make(engine: engine, baseTitleKey: baseKey)
            },
            toolTipProvider: { [weak engine] in
                guard let engine else { return "Lokii" }
                return IndexRebuildMenuModel.trayToolTip(
                    indexPhase: engine.indexStatus.phase,
                    primaryScannedCount: engine.indexStatus.rebuildScannedCount,
                    volumeStatuses: engine.getVolumeStatuses()
                )
            },
            executeTarget: { [weak engine] target in
                guard let engine else { return .unavailable }
                return IndexRebuildCoordinator.execute(target, on: engine)
            }
        )
    }

    init(
        engine: SearchEngine? = nil,
        modelProvider: @escaping (String) -> IndexRebuildMenuModel,
        toolTipProvider: @escaping () -> String = { "Lokii" },
        executeTarget: @escaping (IndexRebuildTarget) -> IndexRebuildExecutionResult,
        notificationCenter: NotificationCenter = .default
    ) {
        self.engine = engine
        self.modelProvider = modelProvider
        self.toolTipProvider = toolTipProvider
        self.executeTarget = executeTarget
        super.init()

        // 语言切换刷新由菜单控制器单一持有，避免上层代理再次调用 refreshAll() 造成重复刷新。
        notificationCenter
            .publisher(for: L10n.languageChangedNotification)
            .sink { [weak self] _ in
                if Thread.isMainThread {
                    self?.refreshAll()
                } else {
                    DispatchQueue.main.async {
                        self?.refreshAll()
                    }
                }
            }
            .store(in: &cancellables)

        if let engine {
            bind(to: engine)
        }
    }

    var currentTrayToolTip: String {
        toolTipProvider()
    }

    func makeTrayMenuItem() -> NSMenuItem {
        let item = NSMenuItem()
        configureContainerItem(
            item,
            model: modelProvider("tray.rebuildIndex"),
            includeIcon: true
        )
        activeTrayItem = item
        return item
    }

    func makeMainMenuItem() -> NSMenuItem {
        let item = NSMenuItem()
        configureContainerItem(
            item,
            model: modelProvider("menu.rebuildIndex"),
            includeIcon: false
        )
        mainMenuItem = item
        return item
    }

    func clearActiveTrayItem() {
        activeTrayItem = nil
    }

    func refreshAll() {
        syncMainMenuItem()
        syncLiveTrayItem()
        syncLivePopupMenu()
        onStatusToolTipChanged?(toolTipProvider())
    }

    /// 供主窗口右下角按钮调用：无挂载外置卷时直接重建本地，有外置卷时在按钮上方弹出同一份选择菜单。
    func triggerFromWindowButton(anchorView: NSView, onBusyFeedback: (() -> Void)? = nil) {
        let model = modelProvider("menu.rebuildIndex")
        let busyHandler = onBusyFeedback ?? self.onBusyFeedback
        guard model.hasMountedVolumes else {
            if executeTarget(.primaryOnly) == .rejectedBusy {
                busyHandler?()
            }
            return
        }
        guard model.isParentEnabled else { return }

        let menu = NSMenu()
        menu.autoenablesItems = false
        populateSubmenu(menu, model: model)

        activePopupMenu = menu
        defer {
            if activePopupMenu === menu {
                activePopupMenu = nil
            }
        }
        menu.popUp(
            positioning: nil,
            at: NSPoint(x: 0, y: anchorView.bounds.height + 4),
            in: anchorView
        )
    }

    func configureContainerItem(
        _ item: NSMenuItem,
        model: IndexRebuildMenuModel,
        includeIcon: Bool
    ) {
        item.title = model.parentTitle
        item.isEnabled = model.isParentEnabled
        item.image = includeIcon ? symbolImage(named: "arrow.clockwise") : nil

        if !model.hasMountedVolumes {
            item.submenu = nil
            item.target = self
            item.action = #selector(handleMenuItemAction(_:))
            if let box = item.representedObject as? MenuActionBox {
                box.symbolName = "arrow.clockwise"
                if box.target != .primaryOnly {
                    item.representedObject = MenuActionBox(target: .primaryOnly, symbolName: "arrow.clockwise")
                }
            } else {
                item.representedObject = MenuActionBox(target: .primaryOnly, symbolName: "arrow.clockwise")
            }
            item.keyEquivalent = ""
            item.keyEquivalentModifierMask = []
            return
        }

        // AppKit 中带子菜单的父项由内部 `submenuAction:` 驱动展开，须保留现有子菜单的 target/action，
        // 仅在首次挂载子菜单前清掉叶节点绑定，并清除旧的动作负载。
        if item.submenu == nil {
            item.action = nil
            item.target = nil
        }
        item.representedObject = nil
        item.keyEquivalent = ""
        item.keyEquivalentModifierMask = []

        let submenu = item.submenu ?? NSMenu(title: model.parentTitle)
        submenu.title = model.parentTitle
        submenu.autoenablesItems = false
        populateSubmenu(submenu, model: model)
        if item.submenu !== submenu {
            item.submenu = submenu
        }
    }

    func populateSubmenu(
        _ menu: NSMenu,
        model: IndexRebuildMenuModel
    ) {
        menu.autoenablesItems = false

        let desiredSpecs: [IndexRebuildMenuItem?] =
            [model.rebuildAll, nil, model.primary, nil]
            + model.volumes.map { Optional($0) }

        let existingTargets: [IndexRebuildTarget?] = menu.items.map { existing in
            existing.isSeparatorItem ? nil : (existing.representedObject as? MenuActionBox)?.target
        }
        let desiredTargets: [IndexRebuildTarget?] = desiredSpecs.map { $0?.target }

        if existingTargets == desiredTargets {
            // 结构未变时就地刷新标题与启用态，避免扫描计数跳动时重建子菜单造成闪烁
            for (nsItem, spec) in zip(menu.items, desiredSpecs) {
                guard let specItem = spec else { continue }
                apply(specItem, to: nsItem)
            }
            return
        }

        menu.removeAllItems()
        for spec in desiredSpecs {
            guard let specItem = spec else {
                menu.addItem(.separator())
                continue
            }
            let nsItem = NSMenuItem()
            nsItem.target = self
            nsItem.action = #selector(handleMenuItemAction(_:))
            apply(specItem, to: nsItem)
            menu.addItem(nsItem)
        }
    }

    static func target(of item: NSMenuItem) -> IndexRebuildTarget? {
        (item.representedObject as? MenuActionBox)?.target
    }

    // MARK: - NSMenuItemValidation

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        guard let box = menuItem.representedObject as? MenuActionBox else {
            return menuItem.isEnabled
        }
        let model = modelProvider("menu.rebuildIndex")
        switch box.target {
        case .all:
            return model.rebuildAll.isEnabled
        case .primaryOnly:
            return model.primary.isEnabled
        case let .volume(volumeId):
            return model.volumes
                .first(where: { $0.target == .volume(volumeId: volumeId) })?
                .isEnabled ?? false
        }
    }

    // MARK: - Private

    private func bind(to engine: SearchEngine) {
        engine.volumeStatusUpdates
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                self?.refreshAll()
            }
            .store(in: &cancellables)

        engine.indexStatus.$phase
            .removeDuplicates()
            .dropFirst()
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                self?.refreshAll()
            }
            .store(in: &cancellables)

        engine.indexStatus.$rebuildScannedCount
            .removeDuplicates()
            .dropFirst()
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                self?.refreshAll()
            }
            .store(in: &cancellables)
    }

    private func syncMainMenuItem() {
        guard let mainMenuItem else { return }
        configureContainerItem(
            mainMenuItem,
            model: modelProvider("menu.rebuildIndex"),
            includeIcon: false
        )
    }

    private func syncLiveTrayItem() {
        guard let activeTrayItem else { return }
        configureContainerItem(
            activeTrayItem,
            model: modelProvider("tray.rebuildIndex"),
            includeIcon: true
        )
    }

    private func syncLivePopupMenu() {
        guard let activePopupMenu else { return }
        let model = modelProvider("menu.rebuildIndex")
        populateSubmenu(activePopupMenu, model: model)
    }

    private func apply(_ spec: IndexRebuildMenuItem, to item: NSMenuItem) {
        if item.title != spec.title {
            item.title = spec.title
        }
        if item.isEnabled != spec.isEnabled {
            item.isEnabled = spec.isEnabled
        }
        if !item.keyEquivalent.isEmpty {
            item.keyEquivalent = ""
        }
        if !item.keyEquivalentModifierMask.isEmpty {
            item.keyEquivalentModifierMask = []
        }
        if let box = item.representedObject as? MenuActionBox, box.target == spec.target {
            if box.symbolName != spec.symbolName || item.image == nil {
                box.symbolName = spec.symbolName
                item.image = symbolImage(named: spec.symbolName)
            }
        } else {
            item.representedObject = MenuActionBox(target: spec.target, symbolName: spec.symbolName)
            item.image = symbolImage(named: spec.symbolName)
        }
    }

    private func symbolImage(named name: String) -> NSImage? {
        if let cached = symbolImageCache[name] {
            return cached
        }
        let iconConfig = NSImage.SymbolConfiguration(pointSize: 13, weight: .regular)
        guard let image = NSImage(systemSymbolName: name, accessibilityDescription: nil)?
            .withSymbolConfiguration(iconConfig) else {
            return nil
        }
        image.isTemplate = true
        symbolImageCache[name] = image
        return image
    }

    @objc private func handleMenuItemAction(_ sender: NSMenuItem) {
        guard let box = sender.representedObject as? MenuActionBox else { return }
        if executeTarget(box.target) == .rejectedBusy {
            onBusyFeedback?()
        }
    }
}
