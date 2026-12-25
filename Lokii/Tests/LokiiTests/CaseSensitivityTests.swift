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
        let pillButton = InlinePillButton()
        XCTAssertFalse(pillButton.acceptsFirstResponder)
        XCTAssertFalse(pillButton.canBecomeKeyView)
        XCTAssertFalse(pillButton.needsPanelToBecomeKey)

        let regexButton: InlinePillButton = RegexModeButton()
        XCTAssertFalse(regexButton.acceptsFirstResponder)

        let matchPathButton = MatchPathButton()
        XCTAssertFalse(matchPathButton.acceptsFirstResponder)
        XCTAssertEqual(matchPathButton.buttonText, "/")
        XCTAssertEqual(matchPathButton.tooltipText(for: .inactiveSlashed), L("search.matchPath.pausedInFuzzy"))

        let swSrc = try TestFixture.readRepoFiles([
            "Lokii/Lokii/SearchWindow/SearchWindow.swift",
            "Lokii/Lokii/SearchWindow/SearchWindow+Search.swift",
            "Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift",
        ])
        let fbSrc = try TestFixture.readRepoFiles([
            "Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift",
            "Lokii/Lokii/FloatingBar/FloatingSearchWindowController+Search.swift",
        ])
        let btnSrc = try TestFixture.readRepoFile("Lokii/Lokii/Components/InlinePillButton.swift")
        let zhSrc = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enSrc = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")

        XCTAssertTrue(swSrc.contains("fuzzyModeButton = FuzzyModeButton()"))
        XCTAssertTrue(swSrc.contains("fuzzyModeButtonClicked"))
        XCTAssertTrue(swSrc.contains("updateFuzzyModeButtonState"))
        XCTAssertTrue(swSrc.contains("regexModeButton = RegexModeButton()"))
        XCTAssertTrue(swSrc.contains("regexModeButtonClicked"))
        XCTAssertTrue(swSrc.contains("updateRegexModeButtonState"))
        XCTAssertTrue(swSrc.contains("session.regexIndicator"))
        XCTAssertTrue(swSrc.contains("matchPathButton = MatchPathButton()"))
        XCTAssertTrue(swSrc.contains("matchPathButtonClicked"))
        XCTAssertTrue(swSrc.contains("updateMatchPathButtonState"))
        XCTAssertTrue(swSrc.contains("session.matchPathIndicator"))
        XCTAssertTrue(fbSrc.contains("matchPathButton = MatchPathButton()"))
        XCTAssertTrue(fbSrc.contains("matchPathButtonClicked"))
        XCTAssertTrue(fbSrc.contains("updateMatchPathButtonState"))
        XCTAssertTrue(btnSrc.contains("func pulse()"))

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
            "menu.search",
            "menu.matchPath",
        ] {
            XCTAssertTrue(zhSrc.contains(key), "zh-Hans 缺少 \(key)")
            XCTAssertTrue(enSrc.contains(key), "en 缺少 \(key)")
        }

        // Option+P 快捷键在标准窗口与悬浮搜索条中的等效拦截
        let lokiiWindow = LokiiWindow(
            contentRect: NSRect(x: 0, y: 0, width: 800, height: 600),
            styleMask: [.titled, .closable, .resizable],
            backing: .buffered,
            defer: false
        )
        var stdOptionPCalled = false
        var stdCommandPCalled = false
        lokiiWindow.onOptionP = { stdOptionPCalled = true }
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
        XCTAssertTrue(lokiiWindow.performKeyEquivalent(with: optPEvent))
        XCTAssertTrue(stdOptionPCalled)
        XCTAssertFalse(stdCommandPCalled)

        let floatingPanel = FloatingSearchPanel(contentRect: NSRect(x: 0, y: 0, width: 580, height: 58))
        var panelOptionPCalled = false
        var panelOptionFCalled = false
        floatingPanel.onOptionP = { panelOptionPCalled = true }
        floatingPanel.onOptionF = { panelOptionFCalled = true }
        XCTAssertTrue(floatingPanel.performKeyEquivalent(with: optPEvent))
        XCTAssertTrue(panelOptionPCalled)

        // AppKit routes bare Option+letter via sendEvent to NSTextView instead of performKeyEquivalent.
        let searchField = NSSearchField(frame: NSRect(x: 0, y: 0, width: 200, height: 24))
        lokiiWindow.contentView?.addSubview(searchField)
        lokiiWindow.makeKeyAndOrderFront(nil)
        lokiiWindow.makeFirstResponder(searchField)
        var sendEventOptionPCount = 0
        lokiiWindow.onOptionP = { sendEventOptionPCount += 1 }
        lokiiWindow.sendEvent(optPEvent)
        XCTAssertEqual(sendEventOptionPCount, 1)
        XCTAssertEqual(searchField.stringValue, "")

        let optPRepeat = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: lokiiWindow.windowNumber,
            context: nil,
            characters: "π",
            charactersIgnoringModifiers: "p",
            isARepeat: true,
            keyCode: 35
        ))
        lokiiWindow.sendEvent(optPRepeat)
        XCTAssertEqual(sendEventOptionPCount, 1)
        XCTAssertEqual(searchField.stringValue, "")

        let panelField = NSSearchField(frame: NSRect(x: 0, y: 0, width: 200, height: 24))
        floatingPanel.contentView?.addSubview(panelField)
        floatingPanel.makeKeyAndOrderFront(nil)
        floatingPanel.makeFirstResponder(panelField)
        let optFEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: floatingPanel.windowNumber,
            context: nil,
            characters: "ƒ",
            charactersIgnoringModifiers: "f",
            isARepeat: false,
            keyCode: 3
        ))
        floatingPanel.sendEvent(optFEvent)
        XCTAssertTrue(panelOptionFCalled)
        XCTAssertEqual(panelField.stringValue, "")

        XCTAssertTrue(MatchPathButton().slashReversed)
        XCTAssertNotNil(NSImage(systemSymbolName: "doc.text.magnifyingglass", accessibilityDescription: nil))

        // 主菜单搜索项：⌥P 快捷键、本地化标记与初始勾选状态同步
        let (searchMenuItem, matchPathItem) = AppDelegate.makeSearchMenuItem(
            target: nil,
            action: #selector(AppDelegate.toggleMatchPathFromMenu),
            isMatchPathEnabled: true
        )
        XCTAssertEqual(searchMenuItem.representedObject as? String, "menu.search")
        XCTAssertEqual(matchPathItem.representedObject as? String, "menu.matchPath")
        XCTAssertEqual(matchPathItem.keyEquivalent, "p")
        XCTAssertEqual(matchPathItem.keyEquivalentModifierMask, [.option])
        XCTAssertEqual(matchPathItem.state, .on)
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
