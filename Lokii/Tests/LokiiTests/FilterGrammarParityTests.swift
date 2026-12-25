import XCTest
@testable import LokiiAppLib

/// 过滤值语法由核心唯一解析：胶囊与浮层判定生效的词元必须与核心检索一致
final class FilterGrammarParityTests: XCTestCase {
    func testSizeUnitsFollowCoreGrammar() {
        // 核心支持 bytes / byte 后缀，旧的前端单位表曾遗漏，导致胶囊不亮而检索已生效
        XCTAssertEqual(FilterQuerySyncCoordinator.parseSizeBytes("300bytes"), 300)
        XCTAssertEqual(FilterQuerySyncCoordinator.parseSizeBytes("1.5gb"), 1_500_000_000)
        let (keyword, state) = FilterQuerySyncCoordinator.deserialize(query: "report size:>300bytes")
        XCTAssertEqual(keyword, "report")
        XCTAssertEqual(state.minSizeBytes, 300)
    }

    func testCategoryAliasesAndModifiedValidationFollowCoreGrammar() {
        XCTAssertEqual(FilterQuerySyncCoordinator.fileType(fromCategory: " PIC "), .image)
        XCTAssertNil(FilterQuerySyncCoordinator.fileType(fromCategory: "spreadsheet"))
        XCTAssertTrue(FilterQuerySyncCoordinator.isValidModifiedTimePayload("2024-02-29"))
        XCTAssertFalse(FilterQuerySyncCoordinator.isValidModifiedTimePayload("2023-02-29"))
        XCTAssertTrue(FilterQuerySyncCoordinator.isValidModifiedTimePayload("<7d"))
    }

    func testAnalyzeQueryUtf16HighlightSpansAndDiagnosticPathCandidate() {
        let query = "中文😀 type:code,doc size:>10m ext:swift mtime:<7d"
        let analysis = analyzeQuery(query: query, mode: .auto)
        XCTAssertEqual(analysis.keyword, "中文😀 ext:swift")
        XCTAssertEqual(analysis.selectedTypes, [.code, .document])
        XCTAssertEqual(analysis.minSizeBytes, 10_000_000)
        XCTAssertEqual(analysis.modifiedPreset, .last7Days)
        XCTAssertEqual(analysis.highlightSpans.count, 4)

        let nsQuery = query as NSString
        let first = analysis.highlightSpans[0]
        let keyRange = NSRange(location: Int(first.keyStartUtf16), length: Int(first.keyLenUtf16))
        let valRange = NSRange(location: Int(first.valueStartUtf16), length: Int(first.valueLenUtf16))
        XCTAssertEqual(nsQuery.substring(with: keyRange), "type")
        XCTAssertEqual(nsQuery.substring(with: valRange), "code,doc")

        let pathCandidate = SearchSession.diagnosticPathCandidate(from: "in:\"~/My Drive/docs\" report")
        XCTAssertEqual(pathCandidate, "~/My Drive/docs")
    }

    func testSizeAndModifiedPayloadParsingHandlesSpacesAndRejectsTrailingTokens() {
        let range = FilterQuerySyncCoordinator.parseSizeToken("10m .. 50m")
        XCTAssertEqual(range?.min, 10_000_000)
        XCTAssertEqual(range?.max, 50_000_000)

        let gt = FilterQuerySyncCoordinator.parseSizeToken("> 10m")
        XCTAssertEqual(gt?.min, 10_000_000)
        XCTAssertNil(gt?.max)

        XCTAssertNil(FilterQuerySyncCoordinator.parseSizeToken(">10m garbage"))
        XCTAssertNil(FilterQuerySyncCoordinator.parseSizeToken(">10m size:<50m"))
        XCTAssertNil(FilterQuerySyncCoordinator.parseSizeToken("10m...50m"))
        XCTAssertNil(FilterQuerySyncCoordinator.parseSizeToken("...50m"))
        XCTAssertEqual(FilterQuerySyncCoordinator.parseSizeToken("\n>10m\n")?.min, 10_000_000)

        XCTAssertEqual(FilterQuerySyncCoordinator.modifiedTimePreset(forPayload: "<7d"), .last7Days)
        XCTAssertEqual(FilterQuerySyncCoordinator.modifiedTimePreset(forPayload: "\n<7d\n"), .last7Days)
        XCTAssertNil(FilterQuerySyncCoordinator.modifiedTimePreset(forPayload: "<7d extra"))
    }
}
