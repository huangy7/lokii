import XCTest
@testable import LokiiAppLib

final class IndexSettingsTests: XCTestCase {
    func testAppliedKeepsNonEditableFieldsAndRoundTrips() {
        var base = LokiiConfig.defaultConfig.index
        base.sensitiveNames = ["secret"]
        base.maxResults = 42
        base.serialScanPaths = ["/Volumes/NAS"]

        var settings = IndexSettings(base)
        settings.indexPaths = ["/tmp/a"]
        settings.includeHidden.toggle()
        settings.networkLiveWatch.toggle()
        settings.networkRescanMinutes = 7

        let applied = settings.applied(to: base)
        XCTAssertEqual(applied.sensitiveNames, ["secret"], "设置页不编辑的字段原样写回")
        XCTAssertEqual(applied.maxResults, 42)
        XCTAssertEqual(applied.serialScanPaths, ["/Volumes/NAS"])
        XCTAssertEqual(IndexSettings(applied), settings)
        XCTAssertNotEqual(settings, IndexSettings(base))
    }

    func testViewModelDirtyDiscardAndRestoreGoThroughOneValue() {
        let vm = PreferencesViewModel(engine: SearchEngine.makeInMemoryForTesting())
        XCTAssertFalse(vm.isIndexDirty)

        vm.indexDraft.networkRescanMinutes = vm.savedIndex.networkRescanMinutes + 1
        XCTAssertTrue(vm.isIndexDirty)
        vm.discardIndexChanges()
        XCTAssertEqual(vm.indexDraft, vm.savedIndex)

        vm.indexDraft.networkLiveWatch = !vm.savedIndex.networkLiveWatch
        XCTAssertTrue(vm.isIndexDirty)
        vm.discardIndexChanges()
        XCTAssertEqual(vm.indexDraft, vm.savedIndex)

        vm.restoreIndexDefaults()
        XCTAssertEqual(vm.indexDraft, IndexSettings.defaults)
        vm.discardIndexChanges()
        XCTAssertFalse(vm.isIndexDirty)
    }
}
