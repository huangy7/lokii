import Cocoa
import XCTest
@testable import LokiiAppLib

final class ResultsModulesTests: XCTestCase {
    private final class MockEmptyStateDelegate: ResultsEmptyStateDelegate {
        var manageRulesCount = 0
        var syntaxExamples: [String] = []
        var selectedRecents: [String] = []
        var removedRecents: [String] = []
        var clearRecentsCount = 0
        var selectedVolumes: [IdleVolumeChipItem] = []
        var browseScopedCount = 0
        var switchAllCount = 0
        var enableMatchPathCount = 0
        var enableFuzzyCount = 0
        var openFilterCount = 0

        func emptyStateDidRequestManageIndexRules() { manageRulesCount += 1 }
        func emptyStateDidSelectSyntaxExample(_ example: String) { syntaxExamples.append(example) }
        func emptyStateDidSelectRecentSearch(_ query: String) { selectedRecents.append(query) }
        func emptyStateDidRemoveRecentSearch(_ query: String) { removedRecents.append(query) }
        func emptyStateDidClearRecentSearches() { clearRecentsCount += 1 }
        func emptyStateDidSelectVolumeScope(_ item: IdleVolumeChipItem) { selectedVolumes.append(item) }
        func emptyStateDidRequestBrowseScopedRecent() { browseScopedCount += 1 }
        func emptyStateDidRequestSwitchToAllLocations() { switchAllCount += 1 }
        func emptyStateDidRequestEnableMatchPath() { enableMatchPathCount += 1 }
        func emptyStateDidRequestEnableFuzzyMode() { enableFuzzyCount += 1 }
        func emptyStateDidRequestOpenFilterPopover() { openFilterCount += 1 }
    }

    private final class FakeActionHost: ResultsActionHost {
        var actionWindow: NSWindow? = nil
        var actionResults: [FfiSearchResult] = []
        var actionSelectedResults: [FfiSearchResult] = []
        var actionSelectedResult: FfiSearchResult? { actionSelectedResults.first }
        var isPathBarOfflineMode: Bool = false

        var consumeCount = 0
        var openedItems: [FfiSearchResult] = []
        var reconnectRequests: [(FfiSearchResult, OfflineReconnectAction)] = []
        var quickLookCount = 0
        var scopeFilterDirs: [String] = []
        var focusDirs: [String] = []
        var excludeDirs: [String] = []
        var findLargeFilesDirs: [String] = []
        var trashedPaths: Set<String> = []
        var blockedMessages: [String?] = []

        func actionDidConsumeResult() { consumeCount += 1 }
        func actionDidOpenItems(_ items: [FfiSearchResult]) { openedItems.append(contentsOf: items) }
        func actionDidRequestOfflineReconnect(item: FfiSearchResult, action: OfflineReconnectAction) {
            reconnectRequests.append((item, action))
        }
        func actionDidRequestQuickLook() { quickLookCount += 1 }
        func actionDidRequestScopeFilter(directory: String) { scopeFilterDirs.append(directory) }
        func actionDidRequestFocusDirectory(directory: String) { focusDirs.append(directory) }
        func actionDidRequestExcludeDirectory(directory: String) { excludeDirs.append(directory) }
        func actionDidRequestFindLargeFiles(directory: String) { findLargeFilesDirs.append(directory) }
        func actionDidTrashPaths(_ paths: Set<String>) { trashedPaths.formUnion(paths) }
        func actionShowBlockedFeedback(_ message: String?) { blockedMessages.append(message) }
    }

    private final class MockScopeAuthority: SearchScopeAuthority {
        private(set) var scope: SearchScope = .all
        var setDirectoryCalls: [String?] = []

        @discardableResult
        func setDirectoryScope(_ path: String?) -> Bool {
            setDirectoryCalls.append(path)
            let normalized = path.map(SearchScope.normalizePath).flatMap { $0.isEmpty ? nil : $0 }
            let next = normalized ?? scope.focusedDirectoryRoot
            guard next != scope.directoryPath else { return false }
            scope.directoryPath = next
            return true
        }
    }

    @MainActor
    func testEmptyStateControllerStatesDirectButtonAndDelegate() throws {
        let controller = ResultsEmptyStateController()
        let delegate = MockEmptyStateDelegate()
        controller.delegate = delegate
        _ = controller.view

        var headerChangedCount = 0
        controller.onHeaderCollapseRequirementChanged = { headerChangedCount += 1 }

        controller.state = .idleEmpty
        XCTAssertTrue(controller.state.collapsesTableHeader)
        XCTAssertEqual(headerChangedCount, 1)
        XCTAssertFalse(controller.syntaxSection.isHidden)
        XCTAssertTrue(controller.noMatchActionsGrid.isHidden)
        XCTAssertTrue(controller.noMatchAllLocationsButton.isHidden)

        controller.state = .scopedReady(scopeName: "NAS", entryCount: 42, isOffline: true)
        XCTAssertTrue(controller.state.isScopedReady)
        XCTAssertTrue(controller.state.collapsesTableHeader)
        XCTAssertFalse(controller.scopedButtonsRow.isHidden)

        controller.updateSearchContext(query: "spec", isFuzzyActive: false, isMatchPathActive: true)
        controller.updateScopeContext(scopeName: "NAS", hasInlineScope: true)
        controller.state = .noMatches
        XCTAssertFalse(controller.state.collapsesTableHeader)
        XCTAssertFalse(controller.noMatchAllLocationsButton.isHidden)
        XCTAssertTrue(controller.containerStack.arrangedSubviews.contains(controller.noMatchAllLocationsButton))
        XCTAssertFalse(controller.noMatchActionCards[0].isCardEnabled)
        XCTAssertTrue(controller.noMatchActionCards[1].isCardEnabled)

        controller.noMatchAllLocationsButton.sendAction(
            controller.noMatchAllLocationsButton.action,
            to: controller.noMatchAllLocationsButton.target
        )
        XCTAssertEqual(delegate.switchAllCount, 1)

        controller.triggerClearRecentSearches()
        XCTAssertEqual(delegate.clearRecentsCount, 1)

        let chips = ResultsEmptyStateController.buildIdleVolumeChips(
            trackedStatuses: [
                TestFixture.volumeStatus(volumeId: "off", configuredPath: "/Volumes/ZetaOffline", displayName: "ZetaOffline", kind: "external", state: .offline, entryCount: 10),
                TestFixture.volumeStatus(volumeId: "on", configuredPath: "/Volumes/AlphaOnline", displayName: "AlphaOnline", kind: "external", state: .online, entryCount: 20),
            ],
            unindexedVolumes: [
                MountedVolumeEntry(path: "/Volumes/BetaUnindexed", displayName: "BetaUnindexed", kind: "external", isDiskImage: false)
            ]
        )
        XCTAssertEqual(chips.map(\.displayName), ["AlphaOnline", "ZetaOffline", "BetaUnindexed"])
    }

    @MainActor
    func testBottomBarControllerOfflinePathPrecedenceAndTemporaryFeedback() {
        let controller = ResultsBottomBarController()
        _ = controller.view

        controller.updateFDAStatus(hasFDA: false)
        controller.updatePath(nil, isDir: false, fileExtension: nil, isOffline: false)
        XCTAssertFalse(controller.fdaHintButton.isHidden)
        XCTAssertTrue(controller.pathBar.isHidden)

        let offlineItem = TestFixture.searchResult(name: "budget.xlsx", path: "/Volumes/Vault/finance/budget.xlsx", extension: "xlsx", isOffline: true)
        controller.updatePath(for: offlineItem, isOffline: true)
        XCTAssertTrue(controller.pathBar.isOfflinePathMode)
        XCTAssertEqual(controller.pathBar.pathItems.map(\.title), ["Vault", "finance", "budget.xlsx"])
        XCTAssertTrue(controller.fdaHintButton.isHidden)
        XCTAssertFalse(controller.pathBar.isHidden)

        let items = [
            TestFixture.searchResult(name: "a.bin", path: "/tmp/a.bin", size: 1024),
            TestFixture.searchResult(name: "b.bin", path: "/tmp/b.bin", size: 2048),
        ]
        controller.updateMultiSelectionSummary(for: items)
        XCTAssertFalse(controller.multiSelectionSummaryLabel.isHidden)
        XCTAssertTrue(controller.pathBar.isHidden)

        controller.updateStatusText("Ready")
        controller.updateLoadMoreState(hasMore: true, nextStepDelta: 1000, cap: 10_000, isLoading: false)
        XCTAssertFalse(controller.loadMoreButton.isHidden)
        controller.showProgressActionFeedback("Reconnecting...", volumeName: "Vault")
        XCTAssertEqual(controller.temporaryStatusKind, .reconnecting(volumeName: "Vault"))
        XCTAssertTrue(controller.loadMoreButton.isHidden)
        controller.cancelTemporaryStatus()
        XCTAssertEqual(controller.temporaryStatusKind, .none)
        XCTAssertEqual(controller.statusLabel.stringValue, "Ready")
        XCTAssertFalse(controller.loadMoreButton.isHidden)
    }

    @MainActor
    func testActionCoordinatorOfflineGuardMenuValidationAndServices() {
        let host = FakeActionHost()
        let coordinator = ResultsActionCoordinator()
        coordinator.host = host

        let offlineItem = TestFixture.searchResult(name: "clip.mov", path: "/Volumes/Media/clips/clip.mov", isOffline: true)
        host.actionResults = [offlineItem]
        host.actionSelectedResults = [offlineItem]

        XCTAssertTrue(coordinator.isPathOffline("/Volumes/Media/other/file.txt"))
        XCTAssertFalse(coordinator.isPathOffline("/Volumes"))
        XCTAssertFalse(coordinator.isPathOffline("/"))

        let openItem = NSMenuItem(title: "Open", action: #selector(ResultsActionCoordinator.openSelected(_:)), keyEquivalent: "")
        coordinator.environment.canReconnectOfflinePath = { _ in true }
        XCTAssertTrue(coordinator.validateMenuItem(openItem))
        XCTAssertEqual(openItem.title, L("search.ctx.reconnectAndOpen"))

        coordinator.openSelected()
        XCTAssertEqual(host.reconnectRequests.count, 1)
        XCTAssertEqual(host.reconnectRequests.first?.1, .open)

        // Services: offline target allows plain path string only, blocks file URLs
        XCTAssertTrue(coordinator.canHandleService(sendType: .string, returnType: nil))
        XCTAssertFalse(coordinator.canHandleService(sendType: .fileURL, returnType: nil))

        let menu = coordinator.makeTableContextMenu()
        for item in menu.items where !item.isSeparatorItem && item.action != nil {
            XCTAssertTrue((item.target as AnyObject?) === coordinator)
        }
    }

    @MainActor
    func testActionCoordinatorAppleScriptOutcomes() throws {
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("LokiiActionTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let fileURL = tempDir.appendingPathComponent("sample.txt")
        try "hello".write(to: fileURL, atomically: true, encoding: .utf8)

        let host = FakeActionHost()
        let coordinator = ResultsActionCoordinator()
        coordinator.host = host

        let deniedExp = expectation(description: "automation denied")
        coordinator.environment.appleScriptExecutor = { _ in
            ResultsActionCoordinator.AppleScriptOutcome(succeeded: false, errorNumber: -1743, errorMessage: "Not authorized")
        }
        coordinator.environment.automationPermissionDenied = { deniedExp.fulfill() }
        coordinator.openFinderInfoWindow(for: [fileURL.path])
        wait(for: [deniedExp], timeout: 2.0)
        XCTAssertEqual(host.blockedMessages.last ?? nil, L("search.getInfo.automationDenied.title"))

        let cancelExp = expectation(description: "user cancelled")
        coordinator.environment.appleScriptExecutor = { _ in
            cancelExp.fulfill()
            return ResultsActionCoordinator.AppleScriptOutcome(succeeded: false, errorNumber: -128, errorMessage: "Cancelled")
        }
        let blockedBeforeCancel = host.blockedMessages.count
        coordinator.openFinderInfoWindow(for: [fileURL.path])
        wait(for: [cancelExp], timeout: 2.0)
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertEqual(host.blockedMessages.count, blockedBeforeCancel)
    }

    @MainActor
    func testSplitViewUsesInjectedScopeAuthorityAndUpdatesBottomBarDirectly() {
        let authority = MockScopeAuthority()
        let splitVC = SearchMainSplitViewController(scopeAuthority: authority)
        _ = splitVC.view

        let itemA = TestFixture.searchResult(name: "alpha.swift", path: "/workspace/src/alpha.swift")
        let itemB = TestFixture.searchResult(name: "beta.md", path: "/workspace/docs/beta.md")
        splitVC.applyResults(
            [itemA, itemB],
            kind: .base(scope: .all, tree: ResultDirectoryTree.build(from: [itemA, itemB]), treeRootPrefix: nil)
        )

        // Selection updates bottom bar directly without requiring any SearchWindow delegate bounce
        splitVC.searchResultsViewController.selectFirstRow()
        XCTAssertEqual(splitVC.searchResultsViewController.bottomBarController.pathBar.url?.path, itemA.path)

        splitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        XCTAssertEqual(authority.scope.directoryPath, "/workspace/src")
        XCTAssertEqual(splitVC.activeScope.directoryPath, "/workspace/src")
        XCTAssertEqual(splitVC.searchResultsViewController.results, [itemA])

        splitVC.clearDirectoryFilter()
        XCTAssertNil(authority.scope.directoryPath)
        XCTAssertNil(splitVC.activeScope.directoryPath)
    }

    func testCandidate02ArchitectureInvariants() throws {
        let splitSource = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SearchMainSplitViewController.swift")
        for removedPassThrough in [
            "searchMainSplitViewDidSelect(",
            "searchMainSplitViewDidDoubleClick(",
            "searchMainSplitViewDidRequestRebuild(",
            "searchMainSplitViewDidRequestFocusSearchField(",
            "searchMainSplitViewDidConsumeResult(",
            "searchMainSplitViewDidSelectLocation(",
            "searchMainSplitViewDidRequestFocusDirectory(",
            "searchMainSplitViewDidRequestInsertInScope(",
            "searchMainSplitViewDidRequestRevealInFinder(",
            "searchMainSplitViewDidRequestManageIndexRules(",
        ] {
            XCTAssertFalse(splitSource.contains(removedPassThrough), "SearchMainSplitViewController 不应保留透传方法 \(removedPassThrough)")
        }

        let searchWindowSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii/SearchWindow")
        XCTAssertFalse(searchWindowSource.contains("isApplyingIdleEmptyState"))

        let tableSource = try TestFixture.readRepoFile("Lokii/Lokii/Results/SearchResultsTableViews.swift")
        XCTAssertFalse(tableSource.contains("as? SearchResultsViewController"))

        let resultsSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii/Results")
        XCTAssertFalse(resultsSource.contains("normalizeOfflineCheckPath"))
        XCTAssertFalse(resultsSource.contains("offlineVolumeMountRoot"))
        XCTAssertFalse(resultsSource.contains("emptyNoMatchScopeRow"))
    }
}
