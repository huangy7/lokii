import Cocoa
import UniformTypeIdentifiers
import XCTest
@testable import LokiiAppLib

final class SplitViewControllerTests: XCTestCase {
    private final class MockSplitDelegate: SearchMainSplitViewControllerDelegate {
        var lastSelectedResult: FfiSearchResult?
        var selectCallCount = 0
        var lastDoubleClickedResult: FfiSearchResult?
        var doubleClickCallCount = 0
        var rebuildCallCount = 0
        var focusSearchFieldCallCount = 0
        var trashedPaths: Set<String> = []
        var trashedRemainingCount = 0
        var trashCallCount = 0
        var lastFilteredCount: Int?
        var lastFilteredDirectory: String?
        var scopedDirectoryQueries: [String] = []
        var exitSubdirectoryToBaseCount = 0
        var selectedLocations: [(location: FfiSearchLocation, displayName: String?, preferredDirectoryPath: String?)] = []
        var focusedDirectories: [String] = []
        var insertedInScopePaths: [String] = []
        var revealedInFinderPaths: [String] = []
        var manageIndexRulesCount = 0

        func searchMainSplitViewDidSelect(result: FfiSearchResult?) {
            lastSelectedResult = result
            selectCallCount += 1
        }

        func searchMainSplitViewDidDoubleClick(result: FfiSearchResult) {
            lastDoubleClickedResult = result
            doubleClickCallCount += 1
        }

        func searchMainSplitViewDidRequestRebuild() {
            rebuildCallCount += 1
        }

        func searchMainSplitViewDidRequestFocusSearchField() {
            focusSearchFieldCallCount += 1
        }

        func searchMainSplitViewDidTrashItems(paths: Set<String>, remainingCount: Int) {
            trashedPaths = paths
            trashedRemainingCount = remainingCount
            trashCallCount += 1
        }

        func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?) {
            lastFilteredCount = filteredCount
            lastFilteredDirectory = activeDirectory
        }

        func searchMainSplitViewDidSelectLocation(_ location: FfiSearchLocation, displayName: String?, preferredDirectoryPath: String?) {
            selectedLocations.append((location, displayName, preferredDirectoryPath))
        }

        func searchMainSplitViewDidRequestScopedDirectoryQuery(directory: String) {
            scopedDirectoryQueries.append(directory)
        }

        func searchMainSplitViewDidRequestExitSubdirectoryToBase() {
            exitSubdirectoryToBaseCount += 1
        }

        func searchMainSplitViewDidRequestFocusDirectory(path: String) {
            focusedDirectories.append(path)
        }

        func searchMainSplitViewDidRequestInsertInScope(path: String) {
            insertedInScopePaths.append(path)
        }

        func searchMainSplitViewDidRequestRevealInFinder(path: String) {
            revealedInFinderPaths.append(path)
        }

        func searchMainSplitViewDidRequestManageIndexRules() {
            manageIndexRulesCount += 1
        }
    }

    private final class IdleEmptyRecursionGuardDelegate: SearchMainSplitViewControllerDelegate {
        weak var splitVC: SearchMainSplitViewController?
        var observedUpdatingFlags: [Bool] = []
        var enterIdleCallCount = 0

        func enterIdleEmpty() {
            enterIdleCallCount += 1
            XCTAssertLessThanOrEqual(enterIdleCallCount, 2, "禁止在 applyResults 同步回调中无限递归重入 enterIdleEmpty")
            guard let splitVC else { return }
            splitVC.searchResultsViewController.emptyState = .idleEmpty
            splitVC.applyResults([], kind: .clear(scope: .all))
        }

        func searchMainSplitViewDidSelect(result: FfiSearchResult?) {}
        func searchMainSplitViewDidDoubleClick(result: FfiSearchResult) {}
        func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?) {
            guard let splitVC else { return }
            observedUpdatingFlags.append(splitVC.isUpdatingSearchResults)
            if !splitVC.isUpdatingSearchResults && activeDirectory == nil {
                enterIdleEmpty()
            }
        }
    }

    func testSplitViewItemsAndSidebarToggle() {
        let splitVC = SearchMainSplitViewController()
        _ = splitVC.view

        XCTAssertEqual(splitVC.splitViewItems.count, 2)

        let sidebarItem = splitVC.sidebarSplitViewItem
        XCTAssertEqual(sidebarItem.behavior, .sidebar)
        XCTAssertEqual(sidebarItem.minimumThickness, 180)
        XCTAssertEqual(sidebarItem.maximumThickness, 320)
        XCTAssertEqual(sidebarItem.holdingPriority.rawValue, 260)
        XCTAssertTrue(sidebarItem.canCollapse)
        XCTAssertTrue(sidebarItem.isCollapsed)

        let contentItem = splitVC.contentSplitViewItem
        XCTAssertEqual(contentItem.behavior, .contentList)
        XCTAssertEqual(contentItem.minimumThickness, 460)
        XCTAssertEqual(contentItem.holdingPriority.rawValue, 200)
        XCTAssertFalse(contentItem.canCollapse)

        XCTAssertTrue(splitVC.isSidebarCollapsed)
        splitVC.toggleSidebar()
        XCTAssertFalse(splitVC.isSidebarCollapsed)
        XCTAssertFalse(sidebarItem.isCollapsed)

        splitVC.toggleSidebar(nil)
        XCTAssertTrue(splitVC.isSidebarCollapsed)
        XCTAssertTrue(sidebarItem.isCollapsed)

        splitVC.toggleSidebar(NSObject())
        XCTAssertFalse(splitVC.isSidebarCollapsed)
        XCTAssertFalse(sidebarItem.isCollapsed)

        splitVC.toggleSidebar(nil)
        XCTAssertTrue(splitVC.isSidebarCollapsed)
        XCTAssertTrue(sidebarItem.isCollapsed)
    }

    func testCoordinatorFilteringDelegateForwardingAndLazyTreeBuild() {
        let splitVC = SearchMainSplitViewController()
        _ = splitVC.view

        let itemA = TestFixture.searchResult(name: "main.rs", path: "/workspace/src/main.rs", extension: "rs", size: 1024, created: 1000, modified: 2000)
        let itemB = TestFixture.searchResult(name: "lib.rs", path: "/workspace/src/lib.rs", extension: "rs", size: 2048, created: 1000, modified: 2100)
        let itemC = TestFixture.searchResult(name: "readme.md", path: "/workspace/docs/readme.md", extension: "md", size: 512, created: 1000, modified: 2200)
        let testRawResults = [itemA, itemB, itemC]
        let testTree = ResultDirectoryTree.build(from: testRawResults)

        splitVC.applyResults(testRawResults, kind: .base(scope: .all, tree: testTree, treeRootPrefix: nil))
        XCTAssertEqual(splitVC.rawResults.count, 3)
        XCTAssertEqual(splitVC.sidebarTreeViewController.currentTree?.totalMatchCount, 3)
        XCTAssertEqual(splitVC.searchResultsViewController.results.count, 3)

        splitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        XCTAssertEqual(splitVC.searchResultsViewController.results.count, 2)
        for res in splitVC.searchResultsViewController.results {
            XCTAssertTrue(res.path.hasPrefix("/workspace/src"))
        }

        splitVC.sidebarDidSelectDirectory(path: nil)
        XCTAssertEqual(splitVC.searchResultsViewController.results.count, 3)

        let mockDelegate = MockSplitDelegate()
        splitVC.delegate = mockDelegate

        splitVC.searchResultsDidSelect(result: itemA)
        XCTAssertEqual(mockDelegate.lastSelectedResult, itemA)
        XCTAssertEqual(mockDelegate.selectCallCount, 1)
        XCTAssertNil(splitVC.sidebarTreeViewController.selectedPath)

        splitVC.searchResultsViewController.selectFirstRow()
        XCTAssertEqual(splitVC.searchResultsViewController.selectedResult, itemA)

        splitVC.searchResultsDidDoubleClick(result: itemA)
        XCTAssertEqual(mockDelegate.lastDoubleClickedResult, itemA)
        XCTAssertEqual(mockDelegate.doubleClickCallCount, 1)

        splitVC.searchResultsDidRequestRebuild()
        XCTAssertEqual(mockDelegate.rebuildCallCount, 1)

        splitVC.searchResultsDidRequestFocusSearchField()
        XCTAssertEqual(mockDelegate.focusSearchFieldCallCount, 1)

        splitVC.searchResultsDidTrashItems(paths: [itemA.path])
        XCTAssertEqual(splitVC.rawResults.count, 2)
        XCTAssertFalse(splitVC.rawResults.contains(itemA))
        XCTAssertTrue(splitVC.rawResults.contains(itemB))
        XCTAssertTrue(splitVC.rawResults.contains(itemC))
        XCTAssertEqual(mockDelegate.trashCallCount, 1)
        XCTAssertEqual(mockDelegate.trashedRemainingCount, 2)
        XCTAssertTrue(mockDelegate.trashedPaths.contains(itemA.path))

        splitVC.applyResults([], kind: .clear(scope: .all))
        XCTAssertTrue(splitVC.rawResults.isEmpty)
        XCTAssertNil(splitVC.sidebarTreeViewController.currentTree)
        XCTAssertTrue(splitVC.searchResultsViewController.results.isEmpty)
        splitVC.onLanguageChanged()

        // 侧边栏折叠时的惰性目录树构建、展开补建与自动首行预选
        let lazySplitVC = SearchMainSplitViewController()
        _ = lazySplitVC.view
        let lazyDelegate = MockSplitDelegate()
        lazySplitVC.delegate = lazyDelegate

        XCTAssertTrue(lazySplitVC.isSidebarCollapsed)
        XCTAssertFalse(lazySplitVC.needsDirectoryTree)

        lazySplitVC.applyResults(
            testRawResults,
            kind: .base(
                scope: .all,
                tree: nil,
                treeRootPrefix: nil,
                deferTreeBuild: true,
                autoSelectFirstRow: true
            )
        )
        XCTAssertNil(lazySplitVC.sidebarTreeViewController.currentTree)
        XCTAssertEqual(lazySplitVC.searchResultsViewController.selectedResult, itemA)
        XCTAssertEqual(lazyDelegate.lastFilteredCount, 3)

        lazySplitVC.toggleSidebar()
        XCTAssertFalse(lazySplitVC.isSidebarCollapsed)
        XCTAssertEqual(lazySplitVC.sidebarTreeViewController.currentTree?.totalMatchCount, 3)
    }

    func testUpdatingSearchResultsRecursionGuard() {
        let itemA = TestFixture.searchResult(name: "main.rs", path: "/workspace/src/main.rs", extension: "rs", size: 1024, created: 1000, modified: 2000)
        let itemB = TestFixture.searchResult(name: "lib.rs", path: "/workspace/src/lib.rs", extension: "rs", size: 2048, created: 1000, modified: 2100)
        let itemC = TestFixture.searchResult(name: "readme.md", path: "/workspace/docs/readme.md", extension: "md", size: 512, created: 1000, modified: 2200)
        let testRawResults = [itemA, itemB, itemC]
        let testTree = ResultDirectoryTree.build(from: testRawResults)

        let recursionSplitVC = SearchMainSplitViewController()
        _ = recursionSplitVC.view
        let recursionDelegate = IdleEmptyRecursionGuardDelegate()
        recursionDelegate.splitVC = recursionSplitVC
        recursionSplitVC.delegate = recursionDelegate

        recursionDelegate.enterIdleEmpty()
        XCTAssertEqual(recursionDelegate.enterIdleCallCount, 1)
        XCTAssertEqual(recursionDelegate.observedUpdatingFlags, [true])
        XCTAssertEqual(recursionSplitVC.searchResultsViewController.emptyState, .idleEmpty)

        recursionSplitVC.applyResults(testRawResults, kind: .base(scope: .all, tree: testTree, treeRootPrefix: nil))
        recursionSplitVC.searchResultsViewController.emptyState = .noMatches
        recursionSplitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        recursionDelegate.enterIdleCallCount = 0
        recursionDelegate.observedUpdatingFlags.removeAll()
        recursionSplitVC.sidebarDidSelectDirectory(path: nil)
        XCTAssertEqual(recursionDelegate.enterIdleCallCount, 1)
        XCTAssertEqual(recursionDelegate.observedUpdatingFlags, [false, true])
        XCTAssertEqual(recursionSplitVC.searchResultsViewController.emptyState, .idleEmpty)
    }

    func testClearDirectoryFilterAllowsPreferredExternalSelectionAcrossFullResults() {
        let splitVC = SearchMainSplitViewController()
        _ = splitVC.view

        let itemA = TestFixture.searchResult(name: "report.pdf", path: "/workspace/src/report.pdf")
        let itemB = TestFixture.searchResult(name: "report.pdf", path: "/workspace/docs/report.pdf")
        let initial = [itemA, itemB]
        splitVC.applyResults(initial, kind: .base(scope: .all, tree: ResultDirectoryTree.build(from: initial), treeRootPrefix: nil))

        // 先按 /workspace/src 过滤
        splitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        XCTAssertEqual(splitVC.searchResultsViewController.results, [itemA])

        // 外部跳转前清除目录过滤并更新结果：/workspace/docs/report.pdf 不应被旧目录筛选吞掉
        splitVC.clearDirectoryFilter()
        splitVC.applyResults(
            initial,
            kind: .base(
                scope: .all,
                tree: ResultDirectoryTree.build(from: initial),
                treeRootPrefix: nil,
                autoSelectFirstRow: true,
                preferredSelectionPath: itemB.path
            )
        )
        XCTAssertNil(splitVC.sidebarTreeViewController.selectedPath)
        XCTAssertEqual(splitVC.searchResultsViewController.results, initial)
        XCTAssertEqual(splitVC.searchResultsViewController.selectedResult, itemB)
    }

    func testTwoTierDirectoryDrillingUnboundedVsFrozenTruncatedTree() {
        let splitVC = SearchMainSplitViewController()
        _ = splitVC.view
        let delegate = MockSplitDelegate()
        splitVC.delegate = delegate

        let itemSrcA = TestFixture.searchResult(name: "main.rs", path: "/workspace/src/main.rs", extension: "rs")
        let itemSrcB = TestFixture.searchResult(name: "lib.rs", path: "/workspace/src/lib.rs", extension: "rs")
        let itemDocs = TestFixture.searchResult(name: "readme.md", path: "/workspace/docs/readme.md", extension: "md")
        let baseItems = [itemSrcA, itemSrcB, itemDocs]
        let baseTree = ResultDirectoryTree.build(from: baseItems)

        // 未截断基准结果：点击子目录纯前端直切，零后端请求且保留完整树
        splitVC.applyResults(
            baseItems,
            hasMore: false,
            kind: .base(scope: .all, tree: baseTree, treeRootPrefix: nil)
        )
        XCTAssertFalse(splitVC.baseHasMore)
        XCTAssertFalse(splitVC.isTreeFrozen)

        splitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        XCTAssertEqual(delegate.scopedDirectoryQueries, [])
        XCTAssertFalse(splitVC.isTreeFrozen)
        XCTAssertEqual(splitVC.searchResultsViewController.results, [itemSrcA, itemSrcB])
        XCTAssertEqual(splitVC.sidebarTreeViewController.currentTree?.totalMatchCount, 3)

        splitVC.sidebarDidSelectDirectory(path: nil)
        XCTAssertEqual(splitVC.searchResultsViewController.results, baseItems)

        // 已截断基准结果：点击子目录冻结邻居树并请求后端定向重查
        splitVC.applyResults(
            baseItems,
            hasMore: true,
            kind: .base(scope: .all, tree: baseTree, treeRootPrefix: nil)
        )
        XCTAssertTrue(splitVC.baseHasMore)
        XCTAssertFalse(splitVC.isTreeFrozen)

        splitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        XCTAssertTrue(splitVC.isTreeFrozen)
        XCTAssertEqual(delegate.scopedDirectoryQueries, ["/workspace/src"])
        XCTAssertEqual(splitVC.sidebarTreeViewController.currentTree?.totalMatchCount, 3)
        let rootNamesAfterFreeze = splitVC.sidebarTreeViewController.currentTree?.rootNodes.flatMap { [$0.component] + $0.children.map(\.component) } ?? []
        XCTAssertTrue(rootNamesAfterFreeze.contains("docs"))
        XCTAssertTrue(rootNamesAfterFreeze.contains("src"))

        // 后端子目录补全结果写入时保留 baseTree 与 baseResults 不被清空
        let deepSrc1 = TestFixture.searchResult(name: "deep1.rs", path: "/workspace/src/sub/deep1.rs", extension: "rs")
        let deepSrc2 = TestFixture.searchResult(name: "deep2.rs", path: "/workspace/src/sub/deep2.rs", extension: "rs")
        let subScope = SearchScope(location: .all, directoryPath: "/workspace/src", locationDisplayName: nil, focusedDirectoryRoot: nil)
        splitVC.applyResults(
            [deepSrc1, deepSrc2],
            hasMore: false,
            kind: .subdirectoryFill(scope: subScope)
        )
        XCTAssertTrue(splitVC.isTreeFrozen)
        XCTAssertEqual(splitVC.searchResultsViewController.results, [deepSrc1, deepSrc2])
        XCTAssertEqual(splitVC.baseResults, baseItems)
        XCTAssertEqual(splitVC.sidebarTreeViewController.currentTree?.totalMatchCount, 3)

        // 点击顶节点时排序一致则毫秒级恢复 baseResults，不额外发后端退出请求
        splitVC.sidebarDidSelectDirectory(path: nil)
        XCTAssertFalse(splitVC.isTreeFrozen)
        XCTAssertEqual(splitVC.searchResultsViewController.results, baseItems)
        XCTAssertEqual(delegate.exitSubdirectoryToBaseCount, 0)

        // 若冻结子目录期间切换了不同服务端排序，退回顶节点时委托后端重查基准
        splitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        splitVC.applyResults(
            [deepSrc2, deepSrc1],
            hasMore: false,
            kind: .subdirectoryFill(scope: subScope, activeServerSort: .sizeDesc)
        )
        splitVC.sidebarDidSelectDirectory(path: nil)
        XCTAssertFalse(splitVC.isTreeFrozen)
        XCTAssertEqual(delegate.exitSubdirectoryToBaseCount, 1)
    }

    func testVolumeRootPrefixStrippingAndFocusedSubtree() {
        let splitVC = SearchMainSplitViewController()
        _ = splitVC.view

        let videoClip = TestFixture.searchResult(name: "a.mp4", path: "/Volumes/Home2/video/clips/a.mp4", extension: "mp4")
        let bookPdf = TestFixture.searchResult(name: "b.pdf", path: "/Volumes/Home2/books/b.pdf", extension: "pdf")
        let items = [videoClip, bookPdf]
        let volumeScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: nil,
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )

        // 折叠态延迟建树后展开，应使用 treeRootPrefix 剥离 /Volumes/Home2
        splitVC.applyResults(
            items,
            hasMore: false,
            kind: .base(scope: volumeScope, tree: nil, treeRootPrefix: "/Volumes/Home2", deferTreeBuild: true)
        )
        XCTAssertNil(splitVC.sidebarTreeViewController.currentTree)
        splitVC.toggleSidebar()
        let rootComponents = splitVC.sidebarTreeViewController.currentTree?.rootNodes.map(\.component) ?? []
        XCTAssertEqual(rootComponents, ["books", "video/clips"])
        XCTAssertFalse(rootComponents.contains(where: { $0.contains("Volumes") || $0.contains("Home2") }))

        // 聚焦 /Volumes/Home2/video 后子树根重算至 clips
        let focusedScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: "/Volumes/Home2/video"
        )
        let focusedTree = ResultDirectoryTree.build(from: [videoClip], rootPrefix: "/Volumes/Home2/video")
        splitVC.applyResults(
            [videoClip],
            hasMore: false,
            kind: .base(scope: focusedScope, tree: focusedTree, treeRootPrefix: "/Volumes/Home2/video")
        )
        XCTAssertEqual(splitVC.sidebarTreeViewController.currentFocusedRoot, "/Volumes/Home2/video")
        XCTAssertEqual(splitVC.sidebarTreeViewController.currentTree?.rootNodes.map(\.component), ["clips"])
    }

    func testChangingLocationOrQueryClearsFrozenTreeAndPagination() {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { true }

        let itemA = TestFixture.searchResult(name: "a.pdf", path: "/Volumes/Home2/video/a.pdf", extension: "pdf")
        let itemB = TestFixture.searchResult(name: "b.pdf", path: "/Volumes/Home2/docs/b.pdf", extension: "pdf")
        let baseTree = ResultDirectoryTree.build(from: [itemA, itemB], rootPrefix: "/Volumes/Home2")
        let home2Scope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: nil,
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        searchWindow.session.setLocation(.volume(volumeId: "vol-home2"), displayName: "Home2")
        searchWindow.splitViewController.applyResults(
            [itemA, itemB],
            hasMore: true,
            kind: .base(scope: home2Scope, tree: baseTree, treeRootPrefix: "/Volumes/Home2")
        )
        searchWindow.splitViewController.sidebarDidSelectDirectory(path: "/Volumes/Home2/video")
        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertNotNil(searchWindow.session.advancePagination())
        XCTAssertNotNil(searchWindow.session.resultLimitOverride)

        // 切换位置立即同步解除冻结状态并清空分页上限
        searchWindow.selectSidebarLocation(.localOnly, displayName: "On This Mac")
        XCTAssertEqual(searchWindow.session.scope.location, .localOnly)
        XCTAssertFalse(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertNil(searchWindow.session.resultLimitOverride)

        // 聚焦目录立即同步解除冻结状态，同时保留 session.scope
        searchWindow.splitViewController.applyResults(
            [itemA, itemB],
            hasMore: true,
            kind: .base(scope: searchWindow.session.scope, tree: baseTree, treeRootPrefix: nil)
        )
        searchWindow.splitViewController.sidebarDidSelectDirectory(path: "/Volumes/Home2/video")
        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        searchWindow.focusDirectoryAndRefresh("/Volumes/Home2/video")
        XCTAssertFalse(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertEqual(searchWindow.session.scope.focusedDirectoryRoot, "/Volumes/Home2/video")
        XCTAssertEqual(searchWindow.session.scope.directoryPath, "/Volumes/Home2/video")

        // 退出目录聚焦立即同步解除冻结状态并清空聚焦根与子目录
        let itemClip = TestFixture.searchResult(name: "clip.mov", path: "/Volumes/Home2/video/clips/clip.mov", extension: "mov")
        let focusedTree = ResultDirectoryTree.build(from: [itemA, itemClip], rootPrefix: "/Volumes/Home2/video")
        searchWindow.splitViewController.applyResults(
            [itemA, itemClip],
            hasMore: true,
            kind: .base(scope: searchWindow.session.scope, tree: focusedTree, treeRootPrefix: "/Volumes/Home2/video")
        )
        searchWindow.splitViewController.sidebarDidSelectDirectory(path: "/Volumes/Home2/video/clips")
        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        searchWindow.exitDirectoryFocusAndRefresh()
        XCTAssertFalse(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertNil(searchWindow.session.scope.focusedDirectoryRoot)
        XCTAssertNil(searchWindow.session.scope.directoryPath)

        // 非子目录补全的新结果写入后 isTreeFrozen 复位为 false
        searchWindow.splitViewController.applyResults(
            [itemA, itemB],
            hasMore: true,
            kind: .base(scope: searchWindow.session.scope, tree: baseTree, treeRootPrefix: nil)
        )
        searchWindow.splitViewController.sidebarDidSelectDirectory(path: "/Volumes/Home2/video")
        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertNotNil(searchWindow.session.advancePagination())

        searchWindow.searchField.stringValue = "report"
        searchWindow.searchChanged()
        XCTAssertNil(searchWindow.session.resultLimitOverride)

        searchWindow.splitViewController.applyResults(
            [itemA],
            hasMore: false,
            kind: .base(scope: searchWindow.session.scope, tree: ResultDirectoryTree.build(from: [itemA]), treeRootPrefix: nil)
        )
        XCTAssertFalse(searchWindow.splitViewController.isTreeFrozen)
        searchWindow.session.invalidate()
    }

    func testServerSortInUnboundedSubdirectoryPreservesBaseTreeAndRestoresFullList() {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { true }
        defer { searchWindow.session.invalidate() }

        let itemSrcSmall = TestFixture.searchResult(name: "main.rs", path: "/workspace/src/main.rs", extension: "rs", size: 10)
        let itemSrcLarge = TestFixture.searchResult(name: "lib.rs", path: "/workspace/src/lib.rs", extension: "rs", size: 200)
        let itemDocs = TestFixture.searchResult(name: "readme.md", path: "/workspace/docs/readme.md", extension: "md", size: 50)
        let baseItems = [itemSrcSmall, itemSrcLarge, itemDocs]
        let baseTree = ResultDirectoryTree.build(from: baseItems)

        // 展开侧栏以便同步验证兄弟目录节点未被覆盖
        searchWindow.splitViewController.toggleSidebar()
        searchWindow.splitViewController.applyResults(
            baseItems,
            hasMore: false,
            kind: .base(scope: .all, tree: baseTree, treeRootPrefix: nil)
        )
        searchWindow.splitViewController.sidebarDidSelectDirectory(path: "/workspace/src")
        XCTAssertEqual(searchWindow.session.scope.directoryPath, "/workspace/src")
        XCTAssertNil(searchWindow.session.scope.focusedDirectoryRoot)
        XCTAssertFalse(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertEqual(searchWindow.splitViewController.searchResultsViewController.results, [itemSrcSmall, itemSrcLarge])

        // 在未截断子目录本地切片上触发服务端重排，必须走子目录补全路径保留 baseResults 与兄弟目录树
        searchWindow.searchMainSplitViewDidChangeServerSort(.sizeDesc)
        let sortDelivered = expectation(description: "server sort response delivered")
        let deadline = Date().addingTimeInterval(2.0)
        func pollSortDelivery() {
            if searchWindow.splitViewController.currentSort == .sizeDesc {
                sortDelivered.fulfill()
            } else if Date() < deadline {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.005, execute: pollSortDelivery)
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.005, execute: pollSortDelivery)
        wait(for: [sortDelivered], timeout: 2.5)

        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertEqual(searchWindow.splitViewController.baseResults, baseItems)
        XCTAssertEqual(searchWindow.splitViewController.baseSort, .relevance)
        XCTAssertEqual(searchWindow.splitViewController.sidebarTreeViewController.currentTree?.totalMatchCount, 3)
        let nodeNames = searchWindow.splitViewController.sidebarTreeViewController.currentTree?.rootNodes.flatMap {
            [$0.component] + $0.children.map(\.component)
        } ?? []
        XCTAssertTrue(nodeNames.contains("docs"))
        XCTAssertTrue(nodeNames.contains("src"))

        // 退回顶节点时因 currentSort != baseSort，应退出子目录并保持新排序触发全量重查
        searchWindow.splitViewController.sidebarDidSelectDirectory(path: nil)
        XCTAssertFalse(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertNil(searchWindow.session.scope.directoryPath)
        XCTAssertEqual(searchWindow.session.sort, .sizeDesc)
        searchWindow.session.invalidate()

        // 验证排序后的全量基准结果回填后完整恢复三项及兄弟目录
        let fullSorted = [itemSrcLarge, itemDocs, itemSrcSmall]
        searchWindow.splitViewController.applyResults(
            fullSorted,
            hasMore: false,
            kind: .base(
                scope: .all,
                tree: ResultDirectoryTree.build(from: fullSorted),
                treeRootPrefix: nil,
                activeServerSort: .sizeDesc
            )
        )
        XCTAssertEqual(searchWindow.splitViewController.searchResultsViewController.results, fullSorted)
        XCTAssertEqual(searchWindow.splitViewController.baseResults, fullSorted)
        XCTAssertEqual(searchWindow.splitViewController.baseSort, .sizeDesc)
        XCTAssertEqual(searchWindow.splitViewController.sidebarTreeViewController.currentTree?.totalMatchCount, 3)
    }

    func testSiblingClickAfterUnboundedSubdirectoryServerSortStaysFrozenAndRequeries() {
        let splitVC = SearchMainSplitViewController()
        _ = splitVC.view
        let delegate = MockSplitDelegate()
        splitVC.delegate = delegate

        let itemSrcSmall = TestFixture.searchResult(name: "main.rs", path: "/workspace/src/main.rs", extension: "rs", size: 10)
        let itemSrcLarge = TestFixture.searchResult(name: "lib.rs", path: "/workspace/src/lib.rs", extension: "rs", size: 200)
        let itemDocs = TestFixture.searchResult(name: "readme.md", path: "/workspace/docs/readme.md", extension: "md", size: 50)
        let baseItems = [itemSrcSmall, itemSrcLarge, itemDocs]
        let baseTree = ResultDirectoryTree.build(from: baseItems)

        splitVC.applyResults(
            baseItems,
            hasMore: false,
            kind: .base(scope: .all, tree: baseTree, treeRootPrefix: nil)
        )
        splitVC.sidebarDidSelectDirectory(path: "/workspace/src")
        XCTAssertFalse(splitVC.baseHasMore)
        XCTAssertFalse(splitVC.isTreeFrozen)

        // 模拟在未截断子目录切片内切换服务端排序（isSubdirectoryFill: true, currentSort != baseSort）
        let srcScope = SearchScope(location: .all, directoryPath: "/workspace/src", locationDisplayName: nil, focusedDirectoryRoot: nil)
        splitVC.applyResults(
            [itemSrcLarge, itemSrcSmall],
            hasMore: false,
            kind: .subdirectoryFill(scope: srcScope, activeServerSort: .sizeDesc)
        )
        XCTAssertFalse(splitVC.baseHasMore)
        XCTAssertTrue(splitVC.isTreeFrozen)
        XCTAssertEqual(splitVC.baseSort, .relevance)
        XCTAssertEqual(splitVC.currentSort, .sizeDesc)

        // 在回到顶节点前直接点击兄弟目录，必须保持冻结态并发出后端定向重查，避免回退到旧排序的 baseResults
        splitVC.sidebarDidSelectDirectory(path: "/workspace/docs")
        XCTAssertTrue(splitVC.isTreeFrozen)
        XCTAssertEqual(delegate.scopedDirectoryQueries, ["/workspace/docs"])
        XCTAssertEqual(splitVC.baseResults, baseItems)

        // 兄弟目录后端结果回填后，再返回顶节点仍应触发全量基准重查
        let docsScope = SearchScope(location: .all, directoryPath: "/workspace/docs", locationDisplayName: nil, focusedDirectoryRoot: nil)
        splitVC.applyResults(
            [itemDocs],
            hasMore: false,
            kind: .subdirectoryFill(scope: docsScope, activeServerSort: .sizeDesc)
        )
        XCTAssertTrue(splitVC.isTreeFrozen)

        splitVC.sidebarDidSelectDirectory(path: nil)
        XCTAssertFalse(splitVC.isTreeFrozen)
        XCTAssertEqual(delegate.exitSubdirectoryToBaseCount, 1)
    }

    func testLocalOnlyScopeLanguageRefreshAndIdempotency() {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { true }
        defer { searchWindow.session.invalidate() }

        let expectedLocalTitle = L("search.sidebar.location.local")
        let expectedAllTitle = L("search.sidebar.location.all")

        // 选中 .localOnly（及本地根目录）时不得缓存本地化显示名，且重复选中不同语言标签保持幂等
        searchWindow.selectSidebarLocation(.localOnly, displayName: "本机")
        XCTAssertNil(searchWindow.session.scope.locationDisplayName)
        searchWindow.isBrowsingScopedRecent = true
        searchWindow.selectSidebarLocation(.localOnly, displayName: "On This Mac")
        XCTAssertNil(searchWindow.session.scope.locationDisplayName)
        XCTAssertTrue(searchWindow.isBrowsingScopedRecent)
        XCTAssertFalse(searchWindow.session.setLocation(.localOnly, displayName: nil))

        searchWindow.selectSidebarLocation(
            .localOnly,
            displayName: "本机",
            preferredDirectoryPath: "/Users/alice/Documents"
        )
        XCTAssertNil(searchWindow.session.scope.locationDisplayName)
        searchWindow.isBrowsingScopedRecent = true
        searchWindow.selectSidebarLocation(
            .localOnly,
            displayName: "On This Mac",
            preferredDirectoryPath: "/Users/alice/Documents"
        )
        XCTAssertNil(searchWindow.session.scope.locationDisplayName)
        XCTAssertTrue(searchWindow.isBrowsingScopedRecent)

        // 即使 scope 中残留旧语言 displayName，onLanguageChanged 后范围条与空态仍动态解析最新文案
        searchWindow.session.setLocation(.localOnly, displayName: "本机")
        searchWindow.searchResultsViewController.updateScopeBar(
            scope: searchWindow.session.scope,
            isOffline: false,
            canExpandSubtree: false
        )
        searchWindow.searchResultsViewController.emptyState = .scopedReady(
            scopeName: "本机",
            entryCount: 12,
            isOffline: false
        )
        searchWindow.onLanguageChanged()

        XCTAssertEqual(searchWindow.scopeDisplayInfo(for: searchWindow.session.scope, statuses: []).name, expectedLocalTitle)
        XCTAssertEqual(searchWindow.searchResultsViewController.scopeBarView.segmentButtons.first?.button.title, expectedLocalTitle)
        XCTAssertNotEqual(searchWindow.searchResultsViewController.scopeBarView.segmentButtons.first?.button.title, "本机")
        XCTAssertEqual(
            searchWindow.searchResultsViewController.emptyState,
            .scopedReady(scopeName: expectedLocalTitle, entryCount: 0, isOffline: false)
        )
        XCTAssertEqual(
            searchWindow.searchResultsViewController.emptyTitleLabel.stringValue,
            String(format: L("search.empty.scopedReady.title"), expectedLocalTitle)
        )

        searchWindow.searchField.stringValue = "report"
        searchWindow.searchResultsViewController.emptyState = .noMatches
        searchWindow.onLanguageChanged()
        XCTAssertEqual(searchWindow.searchResultsViewController.emptyScopeName, expectedLocalTitle)
        XCTAssertNotEqual(searchWindow.searchResultsViewController.emptyScopeName, "本机")

        let staleAllScope = SearchScope(
            location: .all,
            directoryPath: "/workspace/src",
            locationDisplayName: "全部位置",
            focusedDirectoryRoot: nil
        )
        XCTAssertEqual(searchWindow.scopeDisplayInfo(for: staleAllScope, statuses: []).name, expectedAllTitle)
        searchWindow.searchResultsViewController.updateScopeBar(
            scope: staleAllScope,
            isOffline: false,
            canExpandSubtree: false
        )
        XCTAssertEqual(searchWindow.searchResultsViewController.scopeBarView.segmentButtons.first?.button.title, expectedAllTitle)
    }

    func testRemovedVolumeFallbackResetsScopeToAll() {
        let offlineVol = TestFixture.volumeStatus(
            volumeId: "vol-offline",
            configuredPath: "/Volumes/OfflineDisk",
            displayName: "OfflineDisk",
            kind: "external",
            state: .offline,
            entryCount: 42,
            hasCache: true
        )
        let removedVol = TestFixture.volumeStatus(
            volumeId: "vol-removed",
            configuredPath: "/Volumes/RemovedDisk",
            displayName: "RemovedDisk",
            kind: "external",
            state: .online,
            entryCount: 100,
            hasCache: true
        )
        let missingEmptyVol = TestFixture.volumeStatus(
            volumeId: "vol-missing-empty",
            configuredPath: "/Volumes/GhostDisk",
            displayName: "GhostDisk",
            kind: "external",
            state: .missing,
            entryCount: 0,
            hasCache: false
        )
        let needsConfirmEmptyVol = TestFixture.volumeStatus(
            volumeId: "vol-confirm-empty",
            configuredPath: "/Volumes/NewDisk",
            displayName: "NewDisk",
            kind: "external",
            state: .needsConfirmation,
            entryCount: 0,
            hasCache: false
        )
        let needsConfirmCachedVol = TestFixture.volumeStatus(
            volumeId: "vol-confirm-cached",
            configuredPath: "/Volumes/CachedNewDisk",
            displayName: "CachedNewDisk",
            kind: "external",
            state: .needsConfirmation,
            entryCount: 12,
            hasCache: true
        )

        let offlineScope = SearchScope(location: .volume(volumeId: "vol-offline"), directoryPath: nil, locationDisplayName: "OfflineDisk", focusedDirectoryRoot: nil)
        XCTAssertEqual(offlineScope.reconciled(againstVolumeStatuses: [offlineVol]), offlineScope)

        let removedScope = SearchScope(location: .volume(volumeId: "vol-removed"), directoryPath: nil, locationDisplayName: "RemovedDisk", focusedDirectoryRoot: nil)
        XCTAssertEqual(removedScope.reconciled(againstVolumeStatuses: [offlineVol]), .all)

        let missingScope = SearchScope(location: .volume(volumeId: "vol-missing-empty"), directoryPath: nil, locationDisplayName: "GhostDisk", focusedDirectoryRoot: nil)
        XCTAssertEqual(missingScope.reconciled(againstVolumeStatuses: [missingEmptyVol]), .all)

        let confirmEmptyScope = SearchScope(location: .volume(volumeId: "vol-confirm-empty"), directoryPath: nil, locationDisplayName: "NewDisk", focusedDirectoryRoot: nil)
        XCTAssertEqual(confirmEmptyScope.reconciled(againstVolumeStatuses: [needsConfirmEmptyVol]), .all)

        let confirmCachedScope = SearchScope(location: .volume(volumeId: "vol-confirm-cached"), directoryPath: nil, locationDisplayName: "CachedNewDisk", focusedDirectoryRoot: nil)
        XCTAssertEqual(confirmCachedScope.reconciled(againstVolumeStatuses: [needsConfirmCachedVol]), confirmCachedScope)

        // SearchWindow 集成：保留离线卷选区，移除已清空卷回退 .all
        _ = NSApplication.shared
        let engine = SearchEngine()
        engine.setVolumeStatusesForTesting([removedVol, offlineVol])
        let searchWindow = SearchWindow(engine: engine)
        searchWindow.shouldReduceMotion = { true }

        searchWindow.selectSidebarLocation(.volume(volumeId: "vol-offline"), displayName: "OfflineDisk")
        engine.setVolumeStatusesForTesting([offlineVol])
        searchWindow.onVolumeStatusesChanged()
        XCTAssertEqual(searchWindow.session.scope.location, .volume(volumeId: "vol-offline"))

        engine.setVolumeStatusesForTesting([removedVol, offlineVol])
        searchWindow.selectSidebarLocation(.volume(volumeId: "vol-removed"), displayName: "RemovedDisk")
        XCTAssertEqual(searchWindow.session.scope.location, .volume(volumeId: "vol-removed"))

        engine.setVolumeStatusesForTesting([offlineVol])
        searchWindow.onVolumeStatusesChanged()
        XCTAssertEqual(searchWindow.session.scope, .all)
    }

    func testSearchWindowInitialVolumeStatusesReplayDoesNotClearHandedOffVolumeScope() {
        _ = NSApplication.shared
        let engine = SearchEngine()
        XCTAssertTrue(engine.volumeStatuses.isEmpty)

        let searchWindow = SearchWindow(engine: engine)
        searchWindow.shouldReduceMotion = { true }
        defer { searchWindow.session.invalidate() }

        let volumeScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        searchWindow.applyHandoffState(
            SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto, scope: volumeScope)
        )

        // 推进主 RunLoop，确保初始化订阅时排队的异步初始快照重放已执行完毕
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))

        XCTAssertEqual(searchWindow.session.scope, volumeScope)
        XCTAssertFalse(searchWindow.searchResultsViewController.scopeBarView.isHidden)

        // 后续真实发布的卷状态移除事件仍应正常触发回落
        engine.setVolumeStatusesForTesting([])
        let deadline = Date().addingTimeInterval(1.0)
        while searchWindow.session.scope != .all && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        XCTAssertEqual(searchWindow.session.scope, .all)
        XCTAssertTrue(searchWindow.searchResultsViewController.scopeBarView.isHidden)
    }

    func testLoadMorePreservesClientSideAndServerSideSort() {
        _ = NSApplication.shared
        let syncScheduler = SearchSession.Scheduler(
            background: { $0() },
            main: { $0() },
            mainAfter: { _, item in item.perform() }
        )
        let page1 = [
            TestFixture.searchResult(name: "zeta.txt", path: "/root/zeta.txt", size: 300, modified: 10),
            TestFixture.searchResult(name: "alpha.txt", path: "/root/alpha.txt", size: 100, modified: 30),
            TestFixture.searchResult(name: "mu.txt", path: "/root/mu.txt", size: 200, modified: 20)
        ]
        let page2 = page1 + [
            TestFixture.searchResult(name: "beta.txt", path: "/root/beta.txt", size: 400, modified: 5),
            TestFixture.searchResult(name: "delta.txt", path: "/root/delta.txt", size: 50, modified: 40)
        ]
        let serverOrderSize = [
            TestFixture.searchResult(name: "mid.txt", path: "/root/mid.txt", size: 200, modified: 20),
            TestFixture.searchResult(name: "big.txt", path: "/root/big.txt", size: 400, modified: 5),
            TestFixture.searchResult(name: "small.txt", path: "/root/small.txt", size: 50, modified: 40),
            TestFixture.searchResult(name: "tiny.txt", path: "/root/tiny.txt", size: 10, modified: 1)
        ]

        var recordedRequests: [SearchSession.Request] = []
        let mockSession = SearchSession(
            search: { req in
                recordedRequests.append(req)
                if req.sort == .sizeDesc {
                    if req.limitOverride == nil {
                        return FfiSearchResponse(
                            results: Array(serverOrderSize.prefix(3)),
                            error: nil,
                            isCaseSensitive: false,
                            effectiveMode: .auto,
                            hint: nil,
                            hasMore: true
                        )
                    }
                    return FfiSearchResponse(
                        results: serverOrderSize,
                        error: nil,
                        isCaseSensitive: false,
                        effectiveMode: .auto,
                        hint: nil,
                        hasMore: false
                    )
                }
                if req.limitOverride == nil {
                    return FfiSearchResponse(
                        results: page1,
                        error: nil,
                        isCaseSensitive: false,
                        effectiveMode: .auto,
                        hint: nil,
                        hasMore: true
                    )
                }
                return FfiSearchResponse(
                    results: page2,
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: false
                )
            },
            scheduler: syncScheduler,
            baseLimitProvider: { 3 }
        )

        let engine = SearchEngine()
        let searchWindow = SearchWindow(engine: engine, session: mockSession)
        searchWindow.shouldReduceMotion = { true }
        defer { searchWindow.session.invalidate() }
        _ = searchWindow.searchResultsViewController.view

        // 1. 活跃查询下切换至客户端排序列（name 升序）后点击「加载更多」
        searchWindow.searchField.stringValue = "txt"
        searchWindow.session.adoptQuery("txt")
        searchWindow.performSearch(query: "txt")
        let nameAsc = NSSortDescriptor(key: "name", ascending: true)
        searchWindow.searchResultsViewController.tableView.sortDescriptors = [nameAsc]
        searchWindow.searchResultsViewController.tableView(
            searchWindow.searchResultsViewController.tableView,
            sortDescriptorsDidChange: []
        )
        XCTAssertEqual(searchWindow.searchResultsViewController.tableView.sortDescriptors, [nameAsc])
        XCTAssertEqual(searchWindow.searchResultsViewController.results.map(\.name), ["alpha.txt", "mu.txt", "zeta.txt"])

        searchWindow.performLoadMore()
        XCTAssertEqual(searchWindow.searchResultsViewController.results.count, 5)
        XCTAssertEqual(searchWindow.searchResultsViewController.tableView.sortDescriptors, [nameAsc])
        XCTAssertEqual(
            searchWindow.searchResultsViewController.results.map(\.name),
            ["alpha.txt", "beta.txt", "delta.txt", "mu.txt", "zeta.txt"]
        )

        // currentHasMore 已为 false 时再次调用 performLoadMore() 不得发出新请求或推进分页
        let countBeforeNoOp = recordedRequests.count
        searchWindow.performLoadMore()
        XCTAssertEqual(recordedRequests.count, countBeforeNoOp)

        // 2. 空查询默认列表下客户端排序（name 升序）后点击「加载更多」
        searchWindow.searchField.stringValue = ""
        searchWindow.session.adoptQuery("")
        searchWindow.loadDefaultResults()
        searchWindow.searchResultsViewController.tableView.sortDescriptors = [nameAsc]
        searchWindow.searchResultsViewController.tableView(
            searchWindow.searchResultsViewController.tableView,
            sortDescriptorsDidChange: []
        )
        searchWindow.performLoadMore()
        XCTAssertEqual(searchWindow.searchResultsViewController.results.count, 5)
        XCTAssertEqual(searchWindow.searchResultsViewController.tableView.sortDescriptors, [nameAsc])
        XCTAssertEqual(
            searchWindow.searchResultsViewController.results.map(\.name),
            ["alpha.txt", "beta.txt", "delta.txt", "mu.txt", "zeta.txt"]
        )

        // 3. 服务端排序（size 降序）下点击「加载更多」保留表头箭头、currentSort/baseSort 与后端顺序
        searchWindow.searchField.stringValue = "txt"
        searchWindow.session.adoptQuery("txt")
        searchWindow.performSearch(query: "txt")
        let sizeDesc = NSSortDescriptor(key: "size", ascending: false)
        searchWindow.searchResultsViewController.tableView.sortDescriptors = [sizeDesc]
        searchWindow.searchResultsViewController.tableView(
            searchWindow.searchResultsViewController.tableView,
            sortDescriptorsDidChange: []
        )
        XCTAssertEqual(searchWindow.splitViewController.currentSort, .sizeDesc)
        XCTAssertEqual(searchWindow.splitViewController.baseSort, .sizeDesc)

        searchWindow.performLoadMore()
        XCTAssertEqual(searchWindow.searchResultsViewController.tableView.sortDescriptors, [sizeDesc])
        XCTAssertEqual(searchWindow.splitViewController.currentSort, .sizeDesc)
        XCTAssertEqual(searchWindow.splitViewController.baseSort, .sizeDesc)
        XCTAssertEqual(
            searchWindow.searchResultsViewController.results.map(\.name),
            ["mid.txt", "big.txt", "small.txt", "tiny.txt"]
        )
    }

    func testQueryInUnfocusedSubdirectoryThenAllFoldersRequeriesFullRoot() {
        _ = NSApplication.shared
        let syncScheduler = SearchSession.Scheduler(
            background: { $0() },
            main: { $0() },
            mainAfter: { _, item in item.perform() }
        )
        let alpha = TestFixture.searchResult(name: "alpha.txt", path: "/root/subA/alpha.txt", modified: 20)
        let beta = TestFixture.searchResult(name: "beta.txt", path: "/root/subB/beta.txt", modified: 10)
        var recordedScopeDirs: [String?] = []
        let mockSession = SearchSession(
            search: { req in
                recordedScopeDirs.append(req.scopeDir)
                let items = req.scopeDir == "/root/subA" ? [alpha] : [alpha, beta]
                return FfiSearchResponse(
                    results: items,
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: false
                )
            },
            scheduler: syncScheduler
        )

        let engine = SearchEngine()
        let searchWindow = SearchWindow(engine: engine, session: mockSession)
        searchWindow.shouldReduceMotion = { true }
        defer { searchWindow.session.invalidate() }
        _ = searchWindow.searchResultsViewController.view

        // 先加载全根基准结果
        searchWindow.loadDefaultResults()
        XCTAssertEqual(searchWindow.searchResultsViewController.results.map(\.name), ["alpha.txt", "beta.txt"])

        // 选中未聚焦子目录并输入新查询，导致 baseResults 被重写为子目录切片
        searchWindow.session.setDirectoryScope("/root/subA")
        searchWindow.searchField.stringValue = "a"
        searchWindow.searchChanged()
        XCTAssertEqual(recordedScopeDirs.last ?? nil, "/root/subA")
        XCTAssertEqual(searchWindow.splitViewController.baseDirectoryPath, "/root/subA")
        XCTAssertEqual(searchWindow.searchResultsViewController.results.map(\.name), ["alpha.txt"])

        // 点击「全部文件夹」后必须向后端重查全根，而不是直接渲染陈旧子目录 baseResults
        let countBeforeAll = recordedScopeDirs.count
        searchWindow.splitViewController.sidebarDidSelectDirectory(path: nil)
        XCTAssertEqual(recordedScopeDirs.count, countBeforeAll + 1)
        XCTAssertNil(recordedScopeDirs.last ?? nil)
        XCTAssertNil(searchWindow.splitViewController.baseDirectoryPath)
        XCTAssertEqual(
            Set(searchWindow.searchResultsViewController.results.map(\.name)),
            Set(["alpha.txt", "beta.txt"])
        )
    }

    func testVolumeStatusesChangedPreservesFrozenSubdirectoryTree() {
        _ = NSApplication.shared
        let syncScheduler = SearchSession.Scheduler(
            background: { $0() },
            main: { $0() },
            mainAfter: { _, item in item.perform() }
        )
        let volA = TestFixture.volumeStatus(
            volumeId: "vol-a",
            configuredPath: "/Volumes/VolA",
            activePath: "/Volumes/VolA",
            displayName: "VolA",
            kind: "external",
            state: .online,
            entryCount: 10,
            hasCache: true
        )
        let volB = TestFixture.volumeStatus(
            volumeId: "vol-b",
            configuredPath: "/Volumes/VolB",
            activePath: "/Volumes/VolB",
            displayName: "VolB",
            kind: "external",
            state: .online,
            entryCount: 5,
            hasCache: true
        )
        let itemA = TestFixture.searchResult(name: "a.txt", path: "/Volumes/VolA/subA/a.txt", modified: 20)
        let itemB = TestFixture.searchResult(name: "b.txt", path: "/Volumes/VolA/subB/b.txt", modified: 10)
        var recordedRequests: [SearchSession.Request] = []
        let mockSession = SearchSession(
            search: { req in
                recordedRequests.append(req)
                if req.scopeDir == "/Volumes/VolA/subA" {
                    return FfiSearchResponse(
                        results: [itemA],
                        error: nil,
                        isCaseSensitive: false,
                        effectiveMode: .auto,
                        hint: nil,
                        hasMore: false
                    )
                }
                return FfiSearchResponse(
                    results: [itemA, itemB],
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: true
                )
            },
            scheduler: syncScheduler
        )

        let engine = SearchEngine()
        engine.setVolumeStatusesForTesting([volA])
        let searchWindow = SearchWindow(engine: engine, session: mockSession)
        searchWindow.shouldReduceMotion = { true }
        searchWindow.isIndexReady = { true }
        defer { searchWindow.session.invalidate() }
        _ = searchWindow.searchResultsViewController.view

        searchWindow.selectSidebarLocation(.volume(volumeId: "vol-a"), displayName: "VolA")
        XCTAssertEqual(searchWindow.splitViewController.baseResults.count, 2)
        XCTAssertTrue(searchWindow.splitViewController.baseHasMore)

        searchWindow.splitViewController.sidebarDidSelectDirectory(path: "/Volumes/VolA/subA")
        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertEqual(searchWindow.searchResultsViewController.results.map(\.name), ["a.txt"])

        // 仅含空白字符的输入框在无关卷变更时应走默认空查询路径，且保持冻结树不被塌缩
        searchWindow.searchField.stringValue = "   "
        engine.setVolumeStatusesForTesting([volA, volB])
        searchWindow.onVolumeStatusesChanged()
        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertEqual(searchWindow.splitViewController.baseResults.count, 2)
        XCTAssertEqual(searchWindow.searchResultsViewController.results.map(\.name), ["a.txt"])
        XCTAssertEqual(recordedRequests.last?.query, "*")
        XCTAssertEqual(recordedRequests.last?.mode, .wildcard)
        XCTAssertEqual(recordedRequests.last?.scopeDir, "/Volumes/VolA/subA")

        // 非空查询在无关卷变更时同样保持冻结树不被塌缩
        searchWindow.searchField.stringValue = "report"
        searchWindow.onVolumeStatusesChanged()
        XCTAssertTrue(searchWindow.splitViewController.isTreeFrozen)
        XCTAssertEqual(searchWindow.splitViewController.baseResults.count, 2)
        XCTAssertEqual(searchWindow.searchResultsViewController.results.map(\.name), ["a.txt"])
        XCTAssertEqual(recordedRequests.last?.query, "report")
        XCTAssertEqual(recordedRequests.last?.scopeDir, "/Volumes/VolA/subA")
    }

    func testVolumeStatusLifecycleDispatchRunsSingleSearchPerChange() {
        _ = NSApplication.shared
        let syncScheduler = SearchSession.Scheduler(
            background: { $0() },
            main: { $0() },
            mainAfter: { _, item in item.perform() }
        )
        let volA = TestFixture.volumeStatus(
            volumeId: "vol-a",
            configuredPath: "/Volumes/VolA",
            activePath: "/Volumes/VolA",
            displayName: "VolA",
            kind: "external",
            state: .online,
            entryCount: 10,
            hasCache: true
        )
        var searchCallCount = 0
        let mockSession = SearchSession(
            search: { _ in
                searchCallCount += 1
                return FfiSearchResponse(
                    results: [],
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: false
                )
            },
            scheduler: syncScheduler
        )
        let engine = SearchEngine()
        engine.setVolumeStatusesForTesting([volA])

        let searchWindow = SearchWindow(engine: engine, session: mockSession)
        searchWindow.shouldReduceMotion = { true }
        searchWindow.isIndexReady = { true }
        searchWindow.searchField.stringValue = "notes"
        defer { searchWindow.session.invalidate() }

        // 仅扫描计数变化（lifecycleChanged == false）不应触发额外重搜；生命周期变化（offline）只触发一次
        searchCallCount = 0
        engine.setVolumeStatusesForTesting([volA], lifecycleChanged: false)
        XCTAssertEqual(searchCallCount, 0)

        var volAOffline = volA
        volAOffline.state = .offline
        engine.setVolumeStatusesForTesting([volAOffline], lifecycleChanged: true)
        XCTAssertEqual(searchCallCount, 1)

        // 悬浮搜索条同样只触发单次重搜，无 NotificationCenter + Combine 双重触发
        let floatingEngine = SearchEngine()
        floatingEngine.setVolumeStatusesForTesting([volAOffline])
        var floatingSearchCount = 0
        let floatingSession = SearchSession(
            search: { _ in
                floatingSearchCount += 1
                return FfiSearchResponse(
                    results: [],
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: false
                )
            },
            scheduler: syncScheduler
        )
        let floatingController = FloatingSearchWindowController(engine: floatingEngine, session: floatingSession)
        floatingController.shouldReduceMotion = { true }
        floatingController.searchField.stringValue = "notes"
        defer {
            floatingController.session.invalidate()
            floatingController.window?.orderOut(nil)
        }

        floatingSearchCount = 0
        floatingEngine.setVolumeStatusesForTesting([volAOffline], lifecycleChanged: false)
        XCTAssertEqual(floatingSearchCount, 0)

        floatingEngine.setVolumeStatusesForTesting([volA], lifecycleChanged: true)
        XCTAssertEqual(floatingSearchCount, 1)
    }

    func testTotalChangedDeduplicatesDefersWhileHiddenAndFlushesOnShow() {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { true }
        let originalCoalesce = SearchWindow.totalChangedCoalesceInterval
        SearchWindow.totalChangedCoalesceInterval = 0
        defer {
            SearchWindow.totalChangedCoalesceInterval = originalCoalesce
            searchWindow.session.invalidate()
        }

        searchWindow.window?.orderOut(nil)
        XCTAssertNotEqual(searchWindow.window?.isVisible, true)
        let initialReloads = searchWindow.sidebarTreeViewController.outlineView.reloadDataCallCount
        let initialStatus = searchWindow.statusText.string

        // Sending repeated and changing totals while hidden must not reload the sidebar or reformat statusText.
        for step in 0..<20 {
            let total = UInt64(1_000 + (step / 2))
            searchWindow.render(.totalChanged(total))
        }
        XCTAssertEqual(searchWindow.sidebarTreeViewController.outlineView.reloadDataCallCount, initialReloads)
        XCTAssertEqual(searchWindow.statusText.string, initialStatus)

        // Flushing pending updates applies the latest total once.
        searchWindow.flushPendingTotalChangedIfNeeded()
        XCTAssertEqual(searchWindow.statusText.string, String(format: L("search.indexedCount"), formatFileCount(1_009)))

        // Sending the exact same total again is a no-op.
        let reloadsAfterFlush = searchWindow.sidebarTreeViewController.outlineView.reloadDataCallCount
        searchWindow.render(.totalChanged(1_009))
        searchWindow.flushPendingTotalChangedIfNeeded()
        XCTAssertEqual(searchWindow.sidebarTreeViewController.outlineView.reloadDataCallCount, reloadsAfterFlush)
    }

    @MainActor
    func testMenuItemShortcutObserverDoesNotRetainMenuItem() {
        weak var weakItem: NSMenuItem?
        autoreleasepool {
            let item = NSMenuItem(title: "Test", action: nil, keyEquivalent: "")
            item.setShortcut(for: .toggleWindow)
            weakItem = item
            XCTAssertNotNil(weakItem)
        }
        XCTAssertNil(weakItem, "NSMenuItem shortcut observer must not retain the menu item")
    }

    func testSearchWindowRecordsViewedQueryOnHideEscapeAndClearWithoutConsumingResult() throws {
        _ = NSApplication.shared
        let suiteName = "SearchWindowHistoryTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let syncScheduler = SearchSession.Scheduler(
            background: { $0() },
            main: { $0() },
            mainAfter: { _, work in work.perform() }
        )
        var nextResults: [FfiSearchResult] = []
        let session = SearchSession(
            search: { _ in
                FfiSearchResponse(
                    results: nextResults,
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: false
                )
            },
            history: RecentSearchHistory(defaults: defaults),
            scheduler: syncScheduler,
            defaults: defaults
        )
        let searchWindow = SearchWindow(engine: SearchEngine(), session: session)
        searchWindow.shouldReduceMotion = { true }
        let window = try XCTUnwrap(searchWindow.window)
        defer {
            session.invalidate()
            window.orderOut(nil)
        }

        // 1. 按 Esc 清空输入框时归档最近有结果查询并即时同步空态胶囊
        nextResults = [TestFixture.searchResult(name: "sdn.pdf", path: "/tmp/sdn.pdf")]
        searchWindow.searchField.stringValue = "*.pdf"
        _ = session.noteQuery("*.pdf")
        searchWindow.performSearch(query: "*.pdf")
        searchWindow.handleEscape()
        XCTAssertEqual(session.history.entries, ["*.pdf"])
        XCTAssertEqual(searchWindow.searchResultsViewController.recentSearchQueries, ["*.pdf"])

        // 2. 通过清空文本并触发 searchChanged（覆盖原生 × 按钮与 Cmd+A 删除）归档
        searchWindow.searchField.stringValue = "strongSwan"
        _ = session.noteQuery("strongSwan")
        searchWindow.performSearch(query: "strongSwan")
        searchWindow.searchField.stringValue = ""
        searchWindow.searchChanged()
        XCTAssertEqual(session.history.entries, ["strongSwan", "*.pdf"])
        XCTAssertEqual(searchWindow.searchResultsViewController.recentSearchQueries, ["strongSwan", "*.pdf"])

        // 3. 窗口可见时收起（红叉/失焦/快捷键）归档
        window.orderFront(nil)
        searchWindow.searchField.stringValue = "nginx.conf"
        _ = session.noteQuery("nginx.conf")
        searchWindow.performSearch(query: "nginx.conf")
        searchWindow.hideWindow(animated: false)
        XCTAssertEqual(session.history.entries, ["nginx.conf", "strongSwan", "*.pdf"])

        // 4. 模式切换收起（endReason: .modeHandoff）不归档并丢弃候选
        window.orderFront(nil)
        searchWindow.searchField.stringValue = "handoff_only"
        _ = session.noteQuery("handoff_only")
        searchWindow.performSearch(query: "handoff_only")
        searchWindow.hideWindow(animated: false, endReason: .modeHandoff)
        XCTAssertEqual(session.history.entries, ["nginx.conf", "strongSwan", "*.pdf"])
        XCTAssertNil(session.pendingHistoryQuery)

        // 5. 零结果查询关窗/清空均不污染历史
        nextResults = []
        window.orderFront(nil)
        searchWindow.searchField.stringValue = "missing_query_999"
        _ = session.noteQuery("missing_query_999")
        searchWindow.performSearch(query: "missing_query_999")
        searchWindow.hideWindow(animated: false)
        XCTAssertEqual(session.history.entries, ["nginx.conf", "strongSwan", "*.pdf"])

        // 6. 过滤气泡清空（adoptQuery("")）同样归档纯过滤查询并立即同步空态胶囊
        nextResults = [TestFixture.searchResult(name: "main.swift", path: "/tmp/main.swift")]
        searchWindow.searchField.stringValue = "type:code"
        session.adoptQuery("type:code")
        searchWindow.performSearch(query: "type:code")
        session.adoptQuery("")
        XCTAssertEqual(session.history.entries.first, "type:code")
        XCTAssertEqual(searchWindow.searchResultsViewController.recentSearchQueries.first, "type:code")
    }
}
