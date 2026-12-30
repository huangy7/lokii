import Foundation
import XCTest
@testable import LokiiAppLib

final class CaseSensitivityTests: XCTestCase {
    func testSmartCaseHasEffectiveUppercase() {
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "report"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "Report"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "in:/Users/Downloads report"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "ext:PNG report"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "ext:png Report"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "type:pdf /path/to/File"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "type:pdf /path/to/file"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: ".git report"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: ".GIT Report"))

        // 引号保护、否定词忽略与正则转义兼容断言
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "!Test"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "!\"Test\""))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "\"Test\""))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "main !Test"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "Main !Test"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "\"type:PDF\""))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "\"in:Dir\""))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "\"foo/Bar\""))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "regex:\\D+ !Skip"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "regex:^Main !skip"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "/[A-Z]+/i"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "/[A-Z]+/"))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "foo | Bar"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "foo | bar"))
        XCTAssertFalse(SearchSession.hasEffectiveUppercase(query: "\\D+\\S+", mode: .regex))
        XCTAssertTrue(SearchSession.hasEffectiveUppercase(query: "Main\\d+", mode: .regex))
    }

    func testRegexSugarDetection() {
        XCTAssertFalse(SearchSession.hasRegexSugar(query: ""))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "/"))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "//"))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "  /pattern/  "))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "/pattern/i"))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "/[a-z]+/"))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "/[a-z]+/i"))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "/[a-z]+/I"))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "regex:foo"))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "\"regex:foo\""))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "  /[a-z]+/  "))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "/foo\\/bar/"))
        XCTAssertTrue(SearchSession.hasRegexSugar(query: "in:src /^test_.*\\.rs/"))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "/unclosed"))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "/escaped\\/"))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "/usr/local/bin/"))
        XCTAssertFalse(SearchSession.hasRegexSugar(query: "plain text"))
    }

    func testModePillButtonsAndLocalizationInvariants() throws {
        _ = NSApplication.shared
        let pillButton = InlinePillButton(kind: .caseSensitivity)
        XCTAssertFalse(pillButton.acceptsFirstResponder)
        XCTAssertFalse(pillButton.canBecomeKeyView)
        XCTAssertFalse(pillButton.needsPanelToBecomeKey)

        let regexButton = InlinePillButton(kind: .regex)
        XCTAssertFalse(regexButton.acceptsFirstResponder)
        XCTAssertEqual(regexButton.buttonText, ".*")

        let matchPathButton = InlinePillButton(kind: .matchPath)
        XCTAssertFalse(matchPathButton.acceptsFirstResponder)
        XCTAssertEqual(matchPathButton.buttonText, "/")
        XCTAssertTrue(matchPathButton.slashReversed)
        XCTAssertEqual(matchPathButton.tooltipText(for: .inactiveSlashed), L("search.matchPath.pausedInFuzzy"))

        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { true }
        defer { searchWindow.window?.orderOut(nil) }
        XCTAssertTrue(searchWindow.searchField.delegate === searchWindow.searchInput)
        searchWindow.searchInput.controlsView.fuzzyModeButton.performClick(nil)
        XCTAssertEqual(searchWindow.session.mode, .fuzzy)
        XCTAssertEqual(searchWindow.searchInput.controlsView.fuzzyModeButton.visualState, .locked)
        searchWindow.searchInput.controlsView.regexModeButton.performClick(nil)
        XCTAssertEqual(searchWindow.session.mode, .regex)
        XCTAssertEqual(searchWindow.searchInput.controlsView.regexModeButton.visualState, .locked)
        searchWindow.searchInput.controlsView.regexModeButton.performClick(nil)
        XCTAssertEqual(searchWindow.session.mode, .auto)

        let initialMatchPath = searchWindow.session.matchPath
        searchWindow.searchInput.controlsView.matchPathButton.performClick(nil)
        XCTAssertEqual(searchWindow.session.matchPath, !initialMatchPath)
        searchWindow.searchInput.controlsView.matchPathButton.performClick(nil)
        XCTAssertEqual(searchWindow.session.matchPath, initialMatchPath)

        let floating = FloatingSearchWindowController(engine: SearchEngine())
        floating.shouldReduceMotion = { true }
        defer { floating.window?.orderOut(nil) }
        XCTAssertTrue(floating.searchField.delegate === floating.searchInput)
        let floatingInitialMatchPath = floating.session.matchPath
        floating.searchInput.controlsView.matchPathButton.performClick(nil)
        XCTAssertEqual(floating.session.matchPath, !floatingInitialMatchPath)
        floating.searchInput.controlsView.matchPathButton.performClick(nil)
        XCTAssertEqual(floating.session.matchPath, floatingInitialMatchPath)

        let zhSrc = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enSrc = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")

        for key in [
            "search.fuzzy.inactive",
            "search.fuzzy.locked",
            "search.regex.inactive",
            "search.regex.autoActive",
            "search.regex.locked",
            "search.matchPath.inactive",
            "search.matchPath.pausedInFuzzy",
            "search.matchPath.autoActive",
            "search.matchPath.locked",
            "search.empty.action.tryMatchPath.title",
            "search.empty.action.tryMatchPath.subtitle",
            "search.empty.action.tryMatchPath.activeSubtitle",
        ] {
            XCTAssertTrue(zhSrc.contains(key), "zh-Hans 缺少 \(key)")
            XCTAssertTrue(enSrc.contains(key), "en 缺少 \(key)")
        }

        // 已移除 ⌥P 快捷键与独立搜索菜单/托盘项：Option+P 不再被拦截，Option+F 保持有效
        let appDelegateSrc = try TestFixture.readRepoFile("Lokii/Lokii/App/AppDelegate.swift")
        XCTAssertFalse(appDelegateSrc.contains("trayMatchPathItem"))
        XCTAssertFalse(appDelegateSrc.contains("makeSearchMenuItem"))
        XCTAssertFalse(zhSrc.contains("\"menu.search\""))
        XCTAssertFalse(enSrc.contains("\"menu.search\""))
        XCTAssertFalse(zhSrc.contains("⌥P"))
        XCTAssertFalse(enSrc.contains("⌥P"))

        let suiteName = "CaseSensitivityTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let shortcutStore = SearchShortcutStore(defaults: defaults, notificationCenter: NotificationCenter())

        let lokiiWindow = LokiiWindow(
            contentRect: NSRect(x: 0, y: 0, width: 800, height: 600),
            styleMask: [.titled, .closable, .resizable],
            backing: .buffered,
            defer: false
        )
        var stdOptionFCalled = false
        var stdCommandPCalled = false
        lokiiWindow.searchShortcutStore = shortcutStore
        lokiiWindow.onSearchShortcut = { action in
            if action == .toggleFilterPanel { stdOptionFCalled = true }
        }
        lokiiWindow.onCommandP = { stdCommandPCalled = true }

        let optPEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: lokiiWindow.windowNumber,
            context: nil,
            characters: "π",
            charactersIgnoringModifiers: "p",
            isARepeat: false,
            keyCode: 35
        ))
        XCTAssertFalse(lokiiWindow.performKeyEquivalent(with: optPEvent))
        XCTAssertFalse(stdCommandPCalled)

        let floatingPanel = FloatingSearchPanel(contentRect: NSRect(x: 0, y: 0, width: 580, height: 58))
        var panelOptionFCalled = false
        floatingPanel.searchShortcutStore = shortcutStore
        floatingPanel.onSearchShortcut = { action in
            if action == .toggleFilterPanel { panelOptionFCalled = true }
        }
        XCTAssertFalse(floatingPanel.performKeyEquivalent(with: optPEvent))

        let optFEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: lokiiWindow.windowNumber,
            context: nil,
            characters: "ƒ",
            charactersIgnoringModifiers: "f",
            isARepeat: false,
            keyCode: 3
        ))
        XCTAssertTrue(lokiiWindow.performKeyEquivalent(with: optFEvent))
        XCTAssertTrue(stdOptionFCalled)

        let panelField = NSSearchField(frame: NSRect(x: 0, y: 0, width: 200, height: 24))
        floatingPanel.contentView?.addSubview(panelField)
        floatingPanel.makeKeyAndOrderFront(nil)
        floatingPanel.makeFirstResponder(panelField)
        floatingPanel.sendEvent(optFEvent)
        XCTAssertTrue(panelOptionFCalled)
        XCTAssertEqual(panelField.stringValue, "")

        XCTAssertNotNil(NSImage(systemSymbolName: "doc.text.magnifyingglass", accessibilityDescription: nil))
    }

    func testPathSyntaxDetection() {
        XCTAssertFalse(SearchSession.hasPathSyntax(query: ""))
        XCTAssertFalse(SearchSession.hasPathSyntax(query: "report"))
        XCTAssertTrue(SearchSession.hasPathSyntax(query: "src/main"))
        XCTAssertTrue(SearchSession.hasPathSyntax(query: "in:docs report"))
        XCTAssertFalse(SearchSession.hasPathSyntax(query: "/src\\/main/"))
        XCTAssertTrue(SearchSession.hasPathSyntax(query: "foo | src/main"))
    }
}
