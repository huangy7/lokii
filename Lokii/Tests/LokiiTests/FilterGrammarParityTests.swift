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
}
