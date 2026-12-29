import AppKit
import Combine
import UniformTypeIdentifiers
import Quartz
import SwiftUI


// MARK: - Toolbar Item Identifiers

extension NSToolbarItem.Identifier {
    static let searchField = NSToolbarItem.Identifier("lokii.toolbar.searchField")
    static let pinWindow = NSToolbarItem.Identifier("lokii.toolbar.pinWindow")
    static let resetWindowSize = NSToolbarItem.Identifier("lokii.toolbar.resetWindowSize")
}

/// 锁定为纯图标模式的主工具栏，屏蔽系统右键“图标和文本”切换，保证通栏检索布局紧凑稳定
final class LokiiToolbar: NSToolbar {
    override var displayMode: NSToolbar.DisplayMode {
        get { .iconOnly }
        set { /* 强制锁定纯图标显示模式 */ }
    }
}

// MARK: - NSToolbarDelegate

extension SearchWindow: NSToolbarDelegate {
    func toolbar(
        _ toolbar: NSToolbar,
        itemForItemIdentifier itemIdentifier: NSToolbarItem.Identifier,
        willBeInsertedIntoToolbar flag: Bool
    ) -> NSToolbarItem? {
        switch itemIdentifier {
        case .toggleSidebar:
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.label = L("search.toggleSidebar")
            item.paletteLabel = L("search.toggleSidebar")
            item.toolTip = L("search.toggleSidebar")
            return item

        case .sidebarTrackingSeparator:
            return NSTrackingSeparatorToolbarItem(
                identifier: itemIdentifier,
                splitView: splitViewController.splitView,
                dividerIndex: 0
            )

        case .searchField:
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = searchContainer
            item.label = L("search.placeholder")
            item.paletteLabel = L("search.placeholder")
            item.isNavigational = true
            return item

        case .pinWindow:
            pinButton.bezelStyle = .toolbar
            pinButton.isBordered = false
            pinButton.target = self
            pinButton.action = #selector(togglePin)
            updatePinButtonState()

            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = pinButton
            item.label = L("search.toolbar.pin")
            item.paletteLabel = L("search.toolbar.pin")
            item.toolTip = L("search.toolbar.pin")
            return item

        case .resetWindowSize:
            let button = NSButton()
            button.image = NSImage(systemSymbolName: "textformat.size", accessibilityDescription: L("window.viewOptions"))
            button.bezelStyle = .toolbar
            button.isBordered = false
            button.toolTip = L("window.viewOptions")
            button.contentTintColor = .secondaryLabelColor
            button.target = self
            button.action = #selector(showViewOptionsMenu(_:))

            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = button
            item.label = L("window.viewOptions")
            item.paletteLabel = L("window.viewOptions")
            item.toolTip = L("window.viewOptions")
            return item

        default:
            return nil
        }
    }

    func toolbarDefaultItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        [.toggleSidebar, .sidebarTrackingSeparator, .searchField, .pinWindow, .resetWindowSize]
    }

    func toolbarAllowedItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        [.toggleSidebar, .sidebarTrackingSeparator, .searchField, .pinWindow, .resetWindowSize]
    }
}

// MARK: - View Options & Density Control

extension SearchWindow: NSMenuItemValidation {
    private var currentTableFontSize: CGFloat {
        get { TableDensity.savedFontSize }
        set {
            TableDensity.savedFontSize = newValue
            NotificationCenter.default.post(
                name: .tableDensityDidChange,
                object: nil,
                userInfo: ["fontSize": newValue]
            )
        }
    }

    @objc private func showViewOptionsMenu(_ sender: NSButton) {
        let menu = buildViewOptionsMenu()
        let location = NSPoint(x: 0, y: sender.bounds.height + 4)
        menu.popUp(positioning: nil, at: location, in: sender)
    }

    func buildViewOptionsMenu() -> NSMenu {
        let menu = NSMenu(title: L("window.viewOptions"))
        menu.autoenablesItems = true

        let zoomInItem = NSMenuItem(
            title: L("menu.zoomIn"),
            action: #selector(zoomInAction(_:)),
            keyEquivalent: "+"
        )
        zoomInItem.target = self
        menu.addItem(zoomInItem)

        let zoomOutItem = NSMenuItem(
            title: L("menu.zoomOut"),
            action: #selector(zoomOutAction(_:)),
            keyEquivalent: "-"
        )
        zoomOutItem.target = self
        menu.addItem(zoomOutItem)

        let actualSizeItem = NSMenuItem(
            title: L("menu.actualSize"),
            action: #selector(zoomActualSizeAction(_:)),
            keyEquivalent: "0"
        )
        actualSizeItem.target = self
        menu.addItem(actualSizeItem)

        menu.addItem(NSMenuItem.separator())

        for density in TableDensity.allCases {
            let item = NSMenuItem(
                title: L(density.titleKey),
                action: #selector(selectDensityAction(_:)),
                keyEquivalent: ""
            )
            item.tag = density.rawValue
            item.target = self
            menu.addItem(item)
        }

        menu.addItem(NSMenuItem.separator())

        let resetWindowItem = NSMenuItem(
            title: L("window.resetSize"),
            action: #selector(resetToDefaultWindowFrame),
            keyEquivalent: "0"
        )
        resetWindowItem.keyEquivalentModifierMask = [.command, .option]
        resetWindowItem.target = self
        menu.addItem(resetWindowItem)

        let floatingBarItem = NSMenuItem(
            title: L("window.switchToFloatingBar"),
            action: #selector(requestSwitchToFloatingBar),
            keyEquivalent: "m"
        )
        floatingBarItem.keyEquivalentModifierMask = [.command, .shift]
        floatingBarItem.target = self
        menu.addItem(floatingBarItem)

        menu.addItem(NSMenuItem.separator())

        let preferencesItem = NSMenuItem(
            title: L("menu.preferences"),
            action: #selector(openPreferencesAction(_:)),
            keyEquivalent: ","
        )
        preferencesItem.target = self
        menu.addItem(preferencesItem)

        return menu
    }

    /// 按步长缩放列表字号，并钳制在可读区间内
    private func adjustFontSize(by delta: CGFloat) {
        let current = currentTableFontSize
        let next = min(
            max(current + delta, CGFloat(TableDensity.minFontSize)),
            CGFloat(TableDensity.maxFontSize)
        )
        if next != current {
            currentTableFontSize = next
        }
    }

    @objc private func zoomInAction(_ sender: Any?) {
        adjustFontSize(by: 2)
    }

    @objc private func zoomOutAction(_ sender: Any?) {
        adjustFontSize(by: -2)
    }

    @objc private func zoomActualSizeAction(_ sender: Any?) {
        currentTableFontSize = CGFloat(TableDensity.defaultFontSize)
    }

    @objc private func selectDensityAction(_ sender: NSMenuItem) {
        if let density = TableDensity(rawValue: sender.tag) {
            currentTableFontSize = density.fontSize
        }
    }

    @objc private func openPreferencesAction(_ sender: Any?) {
        navigation?.openPreferences()
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(zoomInAction(_:)) {
            return currentTableFontSize < CGFloat(TableDensity.maxFontSize)
        }
        if menuItem.action == #selector(zoomOutAction(_:)) {
            return currentTableFontSize > CGFloat(TableDensity.minFontSize)
        }
        if menuItem.action == #selector(zoomActualSizeAction(_:)) {
            return currentTableFontSize != CGFloat(TableDensity.defaultFontSize)
        }
        if menuItem.action == #selector(selectDensityAction(_:)) {
            menuItem.state = (Int(currentTableFontSize) == menuItem.tag) ? .on : .off
            return true
        }
        return true
    }
}


