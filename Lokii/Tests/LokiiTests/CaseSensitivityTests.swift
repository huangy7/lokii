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

        let swSrc = try TestFixture.readRepoFiles([
            "Lokii/Lokii/SearchWindow/SearchWindow.swift",
            "Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift",
        ])
        let fbSrc = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift")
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
            "search.matchPath.autoActive",
            "search.matchPath.locked",
        ] {
            XCTAssertTrue(zhSrc.contains(key), "zh-Hans 缺少 \(key)")
            XCTAssertTrue(enSrc.contains(key), "en 缺少 \(key)")
        }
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
