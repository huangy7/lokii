import AppKit
import XCTest
@testable import LokiiAppLib

final class SonomaConvergenceTests: XCTestCase {
    func testSonomaStyleTokens() {
        XCTAssertEqual(SonomaStyle.Radius.control, 5)
        XCTAssertEqual(SonomaStyle.Radius.button, 6)
        XCTAssertEqual(SonomaStyle.Radius.card, 8)
        XCTAssertEqual(SonomaStyle.Radius.hud, 10)
        XCTAssertEqual(SonomaStyle.Radius.panel, 12)
        XCTAssertEqual(SonomaStyle.FontSize.emptyTitle, 17)
        XCTAssertEqual(SonomaStyle.FontSize.body, NSFont.systemFontSize)
        XCTAssertEqual(SonomaStyle.FontSize.callout, 12)
        XCTAssertEqual(SonomaStyle.FontSize.small, NSFont.smallSystemFontSize)
        XCTAssertEqual(SonomaStyle.body().pointSize, 13)
        XCTAssertEqual(SonomaStyle.small(.medium).pointSize, 11)
        XCTAssertEqual(SonomaStyle.selectionTextColor(emphasized: true), .alternateSelectedControlTextColor)
        XCTAssertEqual(SonomaStyle.selectionTextColor(emphasized: false), .labelColor)
        XCTAssertEqual(SonomaStyle.secondarySelectionTextColor(emphasized: false), .secondaryLabelColor)
    }

    func testNoGlassEffectViewReferencesRemain() throws {
        let files = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii")
        for file in files {
            let src = try TestFixture.readRepoFile(file)
            XCTAssertFalse(src.contains("NSGlassEffectView"), "\(file) 仍引用 NSGlassEffectView")
        }
    }
}
