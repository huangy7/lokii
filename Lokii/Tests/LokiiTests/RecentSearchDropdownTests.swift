import Cocoa
import XCTest
@testable import LokiiAppLib

final class RecentSearchDropdownTests: XCTestCase {
    private func makeDefaults() -> (UserDefaults, String) {
        let suiteName = "com.lokii.tests.recentDropdown.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        return (defaults, suiteName)
    }

    private func makeHostWindow(anchorWidth: CGFloat = 390) -> (NSWindow, NSView) {
        _ = NSApplication.shared
        let window = NSWindow(
            contentRect: NSRect(x: 240, y: 400, width: 620, height: 420),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        let anchorView = NSView(frame: NSRect(x: 110, y: 360, width: anchorWidth, height: 28))
        window.contentView?.addSubview(anchorView)
        window.orderFront(nil)
        return (window, anchorView)
    }

    func testHistoryRemoveAndClear() {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let history = RecentSearchHistory(defaults: defaults)
        for query in ["gamma", "beta", "alpha"] {
            history.record(query, hasResults: true)
        }
        XCTAssertEqual(history.entries, ["alpha", "beta", "gamma"])

        history.remove("BETA")
        XCTAssertEqual(history.entries, ["alpha", "gamma"])
        history.remove("missing")
        XCTAssertEqual(history.entries, ["alpha", "gamma"])

        history.clear()
        XCTAssertTrue(history.entries.isEmpty)
    }

    func testNativeGlassHostsClickableHistoryRows() throws {
        #if compiler(>=6.2)
        guard #available(macOS 26.0, *) else { return }
        let controller = RecentSearchDropdownController(animates: false)
        let (window, anchorView) = makeHostWindow()
        defer {
            controller.close()
            window.orderOut(nil)
            window.close()
        }

        controller.show(relativeTo: anchorView, entries: ["notes.md"])

        let row = try XCTUnwrap(controller.rowViewsForTesting.first)
        let glassView = try XCTUnwrap(
            sequence(first: row as NSView, next: { $0.superview })
                .first { $0 is NSGlassEffectView } as? NSGlassEffectView
        )
        XCTAssertTrue(row.isDescendant(of: try XCTUnwrap(glassView.contentView)))

        let panelRoot = try XCTUnwrap(row.window?.contentView)
        panelRoot.layoutSubtreeIfNeeded()
        let rowCenter = NSPoint(x: row.bounds.midX, y: row.bounds.midY)
        let hit = try XCTUnwrap(panelRoot.hitTest(row.convert(rowCenter, to: panelRoot.superview)))
        XCTAssertTrue(hit.isDescendant(of: row))
        #else
        return
        #endif
    }

    func testDropdownOpensAboveAnchorAtBottomOfScreen() throws {
        let controller = RecentSearchDropdownController(animates: false)
        let (window, anchorView) = makeHostWindow()
        defer {
            controller.close()
            window.close()
        }

        let visibleFrame = try XCTUnwrap(window.screen).visibleFrame
        window.setFrameOrigin(NSPoint(x: visibleFrame.minX + 20, y: visibleFrame.minY + 8))
        anchorView.frame.origin.y = 8
        let anchorScreenFrame = window.convertToScreen(anchorView.convert(anchorView.bounds, to: nil))

        controller.show(relativeTo: anchorView, entries: (1...8).map { "search \($0)" })

        XCTAssertGreaterThanOrEqual(controller.panelFrameForTesting.minY, anchorScreenFrame.maxY)
        XCTAssertTrue(visibleFrame.contains(controller.panelFrameForTesting))
    }

    func testRemovingEarlierHistoryKeepsSelectedQuery() {
        let controller = RecentSearchDropdownController(animates: false)
        let (window, anchorView) = makeHostWindow()
        defer {
            controller.close()
            window.close()
        }

        var selectedQuery: String?
        controller.onSelect = { selectedQuery = $0 }
        controller.show(relativeTo: anchorView, entries: ["one", "two", "three"], selectFirst: true)
        controller.moveSelectionDown()

        controller.update(entries: ["two", "three"])
        controller.confirmSelection()

        XCTAssertEqual(selectedQuery, "two")
    }

    func testClearHistorySitsInHeaderWithCompactBottomPadding() throws {
        let controller = RecentSearchDropdownController(animates: false)
        let (window, anchorView) = makeHostWindow()
        defer {
            controller.close()
            window.orderOut(nil)
            window.close()
        }

        controller.onClear = { [weak controller] in controller?.update(entries: []) }
        controller.show(relativeTo: anchorView, entries: ["one", "two", "three"])
        XCTAssertEqual(controller.panelFrameForTesting.width, 180, accuracy: 0.5)
        XCTAssertEqual(controller.panelFrameForTesting.height, 112, accuracy: 0.5)

        let row = try XCTUnwrap(controller.rowViewsForTesting.last)
        let panelRoot = try XCTUnwrap(row.window?.contentView)
        panelRoot.layoutSubtreeIfNeeded()

        func descendants(of view: NSView) -> [NSView] {
            view.subviews.flatMap { [$0] + descendants(of: $0) }
        }
        let views = descendants(of: panelRoot)
        let header = try XCTUnwrap(views.compactMap { $0 as? NSTextField }.first {
            $0.stringValue == L("search.history.title")
        })
        let clear = try XCTUnwrap(views.compactMap { $0 as? NSButton }.first {
            $0.toolTip == L("search.history.clear")
        })
        XCTAssertEqual(clear.attributedTitle.string, L("search.history.clear.short"))
        let headerFrame = header.convert(header.bounds, to: panelRoot)
        let rowFrame = row.convert(row.bounds, to: panelRoot)
        let clearFrame = clear.convert(clear.bounds, to: panelRoot)
        XCTAssertGreaterThan(clearFrame.minX, headerFrame.maxX)
        XCTAssertEqual(clearFrame.midY, headerFrame.midY, accuracy: 0.5)
        XCTAssertEqual(rowFrame.minY - panelRoot.bounds.minY, 4, accuracy: 0.5)

        clear.performClick(nil)
        XCTAssertTrue(controller.entries.isEmpty)
        XCTAssertTrue(clear.isHiddenOrHasHiddenAncestor)
        XCTAssertEqual(controller.panelFrameForTesting.height, 56, accuracy: 0.5)
        let emptyLabel = try XCTUnwrap(descendants(of: panelRoot).compactMap { $0 as? NSTextField }.first {
            $0.stringValue == L("search.history.empty")
        })
        XCTAssertFalse(emptyLabel.isHiddenOrHasHiddenAncestor)
    }

    func testDropdownWidthMatchesAnchorAndRowHoverRevealsRemove() {
        let controller = RecentSearchDropdownController(animates: false)
        let (window, anchorView) = makeHostWindow(anchorWidth: 412)
        defer {
            controller.close()
            window.orderOut(nil)
            window.close()
        }

        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let history = RecentSearchHistory(defaults: defaults)
        history.record("third.md", hasResults: true)
        history.record("second.swift", hasResults: true)
        history.record("first.pdf", hasResults: true)

        controller.onRemove = { query in
            history.remove(query)
            controller.update(entries: history.entries)
        }

        controller.show(relativeTo: anchorView, entries: history.entries)
        XCTAssertTrue(controller.isShown)
        // 宽度按内容收窄，不再铺满搜索框
        let shortWidth = controller.panelFrameForTesting.width
        XCTAssertLessThan(shortWidth, 412)
        XCTAssertGreaterThanOrEqual(shortWidth, 180)

        controller.update(entries: history.entries + [String(repeating: "x", count: 30)])
        XCTAssertGreaterThan(controller.panelFrameForTesting.width, shortWidth)
        controller.update(entries: history.entries)
        XCTAssertEqual(controller.panelFrameForTesting.width, shortWidth, accuracy: 0.5)

        let secondRow = controller.rowViewsForTesting[1]
        XCTAssertFalse(secondRow.isRemoveIconActive)
        secondRow.setHoveredForTesting(true)
        XCTAssertTrue(secondRow.isRemoveIconActive)
        secondRow.setHoveredForTesting(false)
        XCTAssertFalse(secondRow.isRemoveIconActive)

        let initialHeight = controller.panelFrameForTesting.height
        secondRow.simulateRemove()
        XCTAssertTrue(controller.isShown)
        XCTAssertEqual(controller.entries, ["first.pdf", "third.md"])
        XCTAssertLessThan(controller.panelFrameForTesting.height, initialHeight)
    }

    func testKeyboardNavigationAndDelete() {
        let controller = RecentSearchDropdownController(animates: false)
        let (window, anchorView) = makeHostWindow(anchorWidth: 360)
        defer {
            controller.close()
            window.orderOut(nil)
            window.close()
        }

        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let history = RecentSearchHistory(defaults: defaults)
        history.record("three", hasResults: true)
        history.record("two", hasResults: true)
        history.record("one", hasResults: true)

        var selectedQuery: String?

        controller.onSelect = { selectedQuery = $0 }
        controller.onRemove = { query in
            history.remove(query)
            controller.update(entries: history.entries)
        }
        controller.show(relativeTo: anchorView, entries: history.entries, selectFirst: true)
        XCTAssertEqual(controller.selectedIndex, 0)
        XCTAssertTrue(controller.rowViewsForTesting[0].isRemoveIconActive)

        controller.moveSelectionDown()
        controller.moveSelectionDown()
        XCTAssertEqual(controller.selectedIndex, 2)
        controller.moveSelectionDown()
        XCTAssertEqual(controller.selectedIndex, 2)

        controller.removeSelection()
        XCTAssertEqual(controller.entries, ["one", "two"])
        XCTAssertEqual(controller.selectedIndex, 1)

        controller.moveSelectionUp()
        XCTAssertEqual(controller.selectedIndex, 0)
        controller.confirmSelection()
        XCTAssertEqual(selectedQuery, "one")
        XCTAssertFalse(controller.isShown)

    }
}
