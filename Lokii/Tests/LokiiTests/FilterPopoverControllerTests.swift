import Cocoa
import SwiftUI
import XCTest
@testable import LokiiAppLib

final class FilterPopoverControllerTests: XCTestCase {
    func testPopoverLifecycleAndQuerySync() {
        _ = NSApplication.shared

        let initial = FilterPopoverController()
        XCTAssertFalse(initial.isShown)
        XCTAssertEqual(initial.currentState.activeCount, 0)
        XCTAssertTrue(initial.currentState.isUnconstrained)

        let controller = FilterPopoverController(animates: false)
        let searchField = NSSearchField()
        searchField.stringValue = "query type:code size:>10m"
        controller.attachFocusRestoreTarget(searchField)

        let initialState = FilterQuerySyncCoordinator.deserialize(query: searchField.stringValue).state

        let window = NSWindow(
            contentRect: NSRect(x: 300, y: 500, width: 600, height: 500),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        defer {
            controller.close()
            window.orderOut(nil)
            window.close()
        }
        let anchorButton = NSButton()
        anchorButton.frame = NSRect(x: 480, y: 440, width: 38, height: 22)
        window.contentView?.addSubview(anchorButton)
        window.orderFront(nil)

        controller.show(relativeTo: anchorButton, initialState: initialState)
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        XCTAssertTrue(controller.isShown)
        let btnScreen = window.convertToScreen(anchorButton.convert(anchorButton.bounds, to: nil))
        if let popWin = NSApp.windows.first(where: { $0 !== window && $0.isVisible && String(describing: type(of: $0)).contains("Popover") }) {
            XCTAssertLessThanOrEqual(abs(popWin.frame.maxY - btnScreen.minY), 2.0)
        }

        let currentState = controller.currentState
        XCTAssertTrue(currentState.selectedTypes.contains(.code))
        XCTAssertEqual(currentState.minSizeBytes, 10_000_000)
        XCTAssertEqual(currentState.activeCount, 2)

        controller.close()
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.1))
        XCTAssertFalse(controller.isShown)

        controller.toggle(relativeTo: anchorButton, initialState: initialState)
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        XCTAssertTrue(controller.isShown)
        controller.toggle(relativeTo: anchorButton)
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.1))
        XCTAssertFalse(controller.isShown)

        let detachedButton = NSButton()
        let unattachedController = FilterPopoverController(animates: false)
        unattachedController.show(relativeTo: detachedButton)
        XCTAssertFalse(unattachedController.isShown)

        window.contentView?.addSubview(searchField)
        window.makeKeyAndOrderFront(nil)
        controller.show(relativeTo: anchorButton)
        XCTAssertTrue(controller.isShown)
        controller.close()
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.1))
        XCTAssertFalse(controller.isShown)
        XCTAssertTrue(window.firstResponder === searchField || window.firstResponder === searchField.currentEditor())
    }

    func testExternalQuerySyncAndOptionFRouting() {
        let controller = FilterPopoverController()
        let parsed = FilterQuerySyncCoordinator.deserialize(query: "document ext:pdf type:doc,img size:1m..50m").state
        controller.updateDisplayedFilterState(parsed)
        XCTAssertEqual(controller.currentFilterState.selectedTypes.contains(.document), true)
        XCTAssertEqual(controller.currentFilterState.selectedTypes.contains(.image), true)
        XCTAssertEqual(controller.currentFilterState.minSizeBytes, 1_000_000)
        XCTAssertEqual(controller.currentFilterState.maxSizeBytes, 50_000_000)
        XCTAssertEqual(controller.currentFilterState.activeCount, 2)

        let window = LokiiWindow(
            contentRect: NSRect(x: 100, y: 100, width: 800, height: 600),
            styleMask: [.titled, .closable, .resizable],
            backing: .buffered,
            defer: false
        )

        let suiteName = "FilterPopoverControllerTests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let shortcutStore = SearchShortcutStore(defaults: defaults, notificationCenter: NotificationCenter())

        var optionFCalled = false
        var commandFCalled = false
        window.searchShortcutStore = shortcutStore
        window.onSearchShortcut = { action in
            if action == .toggleFilterPanel { optionFCalled = true }
        }
        window.onCommandF = { commandFCalled = true }

        let optionFEvent = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "ƒ",
            charactersIgnoringModifiers: "f",
            isARepeat: false,
            keyCode: 3
        )!
        XCTAssertTrue(window.performKeyEquivalent(with: optionFEvent))
        XCTAssertTrue(optionFCalled)

        optionFCalled = false
        let cmdOptionFEvent = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.command, .option],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "ƒ",
            charactersIgnoringModifiers: "f",
            isARepeat: false,
            keyCode: 3
        )!
        XCTAssertFalse(window.performKeyEquivalent(with: cmdOptionFEvent))
        XCTAssertFalse(optionFCalled)

        let cmdFEvent = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.command],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "f",
            charactersIgnoringModifiers: "f",
            isARepeat: false,
            keyCode: 3
        )!
        window.keyDown(with: cmdFEvent)
        XCTAssertTrue(commandFCalled)
    }

    func testSearchWindowIntegrationAndLocalizationInvariants() throws {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { true }
        searchWindow.filterPopoverController.animates = false
        let window = try XCTUnwrap(searchWindow.window as? LokiiWindow)
        defer {
            searchWindow.searchInput.closeTransientPopovers()
            window.orderOut(nil)
        }

        searchWindow.showWindow(nil)
        window.layoutIfNeeded()
        XCTAssertFalse(searchWindow.searchInput.controlsView.filterButton.isBordered)
        XCTAssertTrue(searchWindow.filterPopoverController.dismissesBeforeRecentDropdown)
        XCTAssertTrue(searchWindow.filterPopoverController.dismissesOnWindowHide)

        let optFEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "ƒ",
            charactersIgnoringModifiers: "f",
            isARepeat: false,
            keyCode: 3
        ))
        XCTAssertTrue(window.performKeyEquivalent(with: optFEvent))
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        XCTAssertTrue(searchWindow.filterPopoverController.isShown)

        // 展开最近搜索下拉应自动收起过滤气泡
        searchWindow.searchInput.showRecentSearchesDropdown(selectFirst: false)
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        XCTAssertFalse(searchWindow.filterPopoverController.isShown)
        XCTAssertTrue(searchWindow.searchInput.recentSearchDropdownController.isShown)
        searchWindow.searchInput.closeTransientPopovers()

        // 编辑过滤状态回写搜索框并更新角标
        var codeState = FilterState()
        codeState.selectedTypes = [.code]
        searchWindow.filterPopoverController.onFilterStateEdited?(codeState)
        XCTAssertEqual(searchWindow.searchField.stringValue, "type:code ")
        XCTAssertEqual(searchWindow.searchInput.controlsView.filterButton.activeCount, 1)

        let zhContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        XCTAssertTrue(zhContent.contains("\"filter.button.tooltip\""))
        XCTAssertTrue(enContent.contains("\"filter.button.tooltip\""))
        XCTAssertTrue(zhContent.contains("\"filter.button.tooltip.active\""))
        XCTAssertTrue(enContent.contains("\"filter.button.tooltip.active\""))
    }
}
