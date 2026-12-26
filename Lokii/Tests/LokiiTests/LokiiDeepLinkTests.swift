import Foundation
import XCTest
@testable import LokiiAppLib

final class LokiiDeepLinkTests: XCTestCase {
    func testParsesFullSearchURLWithOrthogonalWindowAndMode() throws {
        let url = try XCTUnwrap(URL(
            string: "lokii://search?q=%E5%BC%80%E5%8F%91%E8%A7%84%E8%8C%83&select=%2FUsers%2Fme%2Fdocs%2F%E5%BC%80%E5%8F%91%E8%A7%84%E8%8C%83.md&window=standard&mode=fuzzy&case=sensitive&match_path=1&sort=size_desc"
        ))
        let parsed = LokiiDeepLink.parse(url)
        XCTAssertEqual(
            parsed,
            .search(
                ExternalSearchRequest(
                    query: "开发规范",
                    selectPath: "/Users/me/docs/开发规范.md",
                    windowMode: .standardWindow,
                    searchMode: .fuzzy,
                    caseSensitivity: .sensitive,
                    matchPath: true,
                    sort: .sizeDesc
                )
            )
        )
    }

    func testWindowAndModeStayStrictlyOrthogonal() throws {
        let url = try XCTUnwrap(URL(string: "lokii://search?q=foo&window=floating&mode=standard"))
        let parsed = LokiiDeepLink.parse(url)
        XCTAssertEqual(
            parsed,
            .search(
                ExternalSearchRequest(
                    query: "foo",
                    selectPath: nil,
                    windowMode: .floatingBar,
                    searchMode: nil,
                    caseSensitivity: nil,
                    matchPath: nil,
                    sort: nil
                )
            )
        )

        let floatingBarAlias = try XCTUnwrap(URL(string: "lokii://search?window=floating_bar"))
        XCTAssertEqual(
            LokiiDeepLink.parse(floatingBarAlias),
            .search(ExternalSearchRequest(windowMode: .floatingBar))
        )
    }

    func testSelectOnlyDerivesQueryFromFileNameAndNormalizesTrailingSlashAndTilde() throws {
        let url = try XCTUnwrap(URL(string: "lokii://search?select=~%2FDocuments%2Freport.pdf%2F"))
        let expectedPath = (("~/Documents/report.pdf" as NSString).expandingTildeInPath)
        XCTAssertEqual(
            LokiiDeepLink.parse(url),
            .search(
                ExternalSearchRequest(
                    query: "report.pdf",
                    selectPath: expectedPath
                )
            )
        )
    }

    func testActivateOnlyAndUnknownParameterValues() throws {
        let bare = try XCTUnwrap(URL(string: "lokii://search"))
        XCTAssertEqual(LokiiDeepLink.parse(bare), .search(ExternalSearchRequest()))

        let trailingSlash = try XCTUnwrap(URL(string: "lokii://search/"))
        XCTAssertEqual(LokiiDeepLink.parse(trailingSlash), .search(ExternalSearchRequest()))

        let unknownValues = try XCTUnwrap(
            URL(string: "lokii://search?q=abc&window=popup&mode=unknown&case=weird&match_path=maybe&sort=magic")
        )
        XCTAssertEqual(
            LokiiDeepLink.parse(unknownValues),
            .search(ExternalSearchRequest(query: "abc"))
        )
    }

    func testRejectsUnsupportedSchemeOrRoute() throws {
        XCTAssertNil(LokiiDeepLink.parse(try XCTUnwrap(URL(string: "https://search?q=foo"))))
        XCTAssertNil(LokiiDeepLink.parse(try XCTUnwrap(URL(string: "lokii://preferences"))))
        XCTAssertNil(LokiiDeepLink.parse(try XCTUnwrap(URL(string: "lokii://search/extra"))))
    }

    func testSanitizesControlCharactersAndCapsLengths() throws {
        let longQuery = String(repeating: "a", count: 1500)
        let longPath = "/tmp/" + String(repeating: "b", count: 5000)
        var comps = URLComponents(string: "lokii://search")!
        comps.queryItems = [
            URLQueryItem(name: "q", value: "hi\n\r\0there" + longQuery),
            URLQueryItem(name: "select", value: "\n" + longPath),
        ]
        let parsed = LokiiDeepLink.parse(try XCTUnwrap(comps.url))
        guard case let .search(req)? = parsed else {
            return XCTFail("Expected parsed search request")
        }
        XCTAssertEqual(req.query?.unicodeScalars.count, LokiiDeepLink.maxQueryScalars)
        XCTAssertTrue(req.query?.hasPrefix("hithere") == true)
        XCTAssertEqual(req.selectPath?.unicodeScalars.count, LokiiDeepLink.maxSelectPathScalars)
        XCTAssertTrue(req.selectPath?.hasPrefix("/tmp/") == true)
    }

    func testMatchingRowIndexHandlesExactTrailingSlashCaseAndUnicodeNormalization() {
        let nfdName = "caf\u{0065}\u{0301}.txt"
        let nfcTarget = "/tmp/Docs/caf\u{00E9}.txt"
        let tildeTarget = "~/Documents/note.md"
        let expandedNote = ("~/Documents/note.md" as NSString).expandingTildeInPath

        let results = [
            TestFixture.searchResult(name: "first.txt", path: "/tmp/Docs/first.txt"),
            TestFixture.searchResult(name: nfdName, path: "/tmp/Docs/\(nfdName)"),
            TestFixture.searchResult(name: "note.md", path: expandedNote),
            TestFixture.searchResult(name: "CaseFile.rs", path: "/Src/CaseFile.rs"),
        ]

        XCTAssertEqual(LokiiDeepLink.matchingRowIndex(forPath: "/tmp/Docs/first.txt", in: results), 0)
        XCTAssertEqual(LokiiDeepLink.matchingRowIndex(forPath: "/tmp/Docs/first.txt/", in: results), 0)
        XCTAssertEqual(LokiiDeepLink.matchingRowIndex(forPath: nfcTarget, in: results), 1)
        XCTAssertEqual(LokiiDeepLink.matchingRowIndex(forPath: tildeTarget, in: results), 2)
        XCTAssertEqual(LokiiDeepLink.matchingRowIndex(forPath: "/src/casefile.rs", in: results), 3)
        XCTAssertNil(LokiiDeepLink.matchingRowIndex(forPath: "/tmp/missing.txt", in: results))
        XCTAssertNil(LokiiDeepLink.matchingRowIndex(forPath: "   ", in: results))
    }

    func testCliIntegrationGuideSampleURLsAndLocalizationKeysAreValid() throws {
        XCTAssertFalse(CliIntegrationGuideContent.sections.isEmpty)
        XCTAssertFalse(CliIntegrationGuideContent.sampleDeepLinkURLs.isEmpty)

        for rawURL in CliIntegrationGuideContent.sampleDeepLinkURLs {
            let url = try XCTUnwrap(URL(string: rawURL), "Invalid guide URL: \(rawURL)")
            let parsed = LokiiDeepLink.parse(url)
            guard case let .search(req)? = parsed else {
                return XCTFail("Expected parsed search request for \(rawURL)")
            }
            XCTAssertTrue(req.query != nil || req.selectPath != nil)
        }

        let zhContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        for key in CliIntegrationGuideContent.allLocalizationKeys {
            XCTAssertTrue(zhContent.contains("\"\(key)\""), "Missing \(key) in zh-Hans Localizable.strings")
            XCTAssertTrue(enContent.contains("\"\(key)\""), "Missing \(key) in en Localizable.strings")
        }
    }
}
