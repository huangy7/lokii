import Cocoa
import XCTest
@testable import LokiiAppLib

final class SidebarTreeViewControllerTests: XCTestCase {
    private final class MockSidebarDelegate: SidebarDirectorySelectionDelegate, SidebarNavigationDelegate {
        struct LocationEvent: Equatable {
            let location: FfiSearchLocation
            let displayName: String?
            let preferredDirectoryPath: String?
        }

        var locationEvents: [LocationEvent] = []
        var selectedPath: String?
        var directoryCallbackCount = 0
        var focusedPaths: [String] = []
        var insertedInPaths: [String] = []
        var revealedPaths: [String] = []
        var manageIndexRulesCallCount = 0

        func sidebarDidSelectLocation(
            _ location: FfiSearchLocation,
            displayName: String?,
            preferredDirectoryPath: String?
        ) {
            locationEvents.append(
                LocationEvent(
                    location: location,
                    displayName: displayName,
                    preferredDirectoryPath: preferredDirectoryPath
                )
            )
        }

        func sidebarDidSelectDirectory(path: String?) {
            selectedPath = path
            directoryCallbackCount += 1
        }

        func sidebarDidRequestFocusDirectory(path: String) {
            focusedPaths.append(path)
        }

        func sidebarDidRequestInsertInScope(path: String) {
            insertedInPaths.append(path)
        }

        func sidebarDidRequestRevealInFinder(path: String) {
            revealedPaths.append(path)
        }

        func sidebarDidRequestManageIndexRules() {
            manageIndexRulesCallCount += 1
        }
    }

    // MARK: - SidebarLocationsSnapshot.build

    func testSnapshotSingleLocalRootCollapsesLocalChildren() {
        let stats = FfiIndexStats(totalCount: 561_658, primaryCount: 412_300, isReady: true)
        let snapshot = SidebarLocationsSnapshot.build(
            stats: stats,
            localIndexPaths: ["~"],
            volumeStatuses: []
        )

        XCTAssertEqual(snapshot.items.count, 2)
        let allItem = snapshot.items[0]
        XCTAssertEqual(allItem.kind, .all)
        XCTAssertEqual(allItem.title, L("search.sidebar.location.all"))
        XCTAssertEqual(allItem.iconName, "square.stack.3d.up")
        XCTAssertEqual(allItem.count, 561_658)
        XCTAssertEqual(allItem.location, .all)
        XCTAssertTrue(allItem.children.isEmpty)

        let localItem = snapshot.items[1]
        XCTAssertEqual(localItem.kind, .localOnly)
        XCTAssertEqual(localItem.title, L("search.sidebar.location.local"))
        XCTAssertEqual(localItem.iconName, "laptopcomputer")
        XCTAssertEqual(localItem.count, 412_300)
        XCTAssertEqual(localItem.location, .localOnly)
        XCTAssertTrue(localItem.children.isEmpty)
        XCTAssertEqual(snapshot.localRoots, [SettingsPathStatusResolver.normalizePath("~")])
    }

    func testSnapshotMultipleLocalRootsExcludesVolumeRootsAndSortsChildren() {
        let homeDocs = SettingsPathStatusResolver.normalizePath("~/Documents")
        let stats = FfiIndexStats(totalCount: 1000, primaryCount: 600, isReady: true)
        let home2 = TestFixture.volumeStatus(
            volumeId: "vol-home2",
            configuredPath: "/Volumes/Home2",
            activePath: "/Volumes/Home2-1",
            displayName: "Home2",
            kind: "network",
            state: .online,
            entryCount: 400
        )

        let snapshot = SidebarLocationsSnapshot.build(
            stats: stats,
            localIndexPaths: ["/opt/work/", "~/Documents/", "/Volumes/Home2", "/Volumes/Home2-1/sub"],
            volumeStatuses: [home2]
        )

        XCTAssertEqual(snapshot.localRoots, [homeDocs, "/opt/work"])
        let localItem = snapshot.items[1]
        XCTAssertEqual(localItem.kind, .localOnly)
        XCTAssertEqual(localItem.children.count, 2)
        XCTAssertEqual(localItem.children[0].kind, .localRoot(path: homeDocs))
        XCTAssertEqual(localItem.children[0].title, "Documents")
        XCTAssertEqual(localItem.children[0].location, .localOnly)
        XCTAssertEqual(localItem.children[0].targetPath, homeDocs)
        XCTAssertEqual(localItem.children[1].kind, .localRoot(path: "/opt/work"))
        XCTAssertEqual(localItem.children[1].title, "work")
        XCTAssertEqual(localItem.children[1].location, .localOnly)
        XCTAssertEqual(localItem.children[1].targetPath, "/opt/work")
    }

    func testSnapshotVolumeFilteringSortingIconsAndBadges() {
        let stats = FfiIndexStats(totalCount: 5000, primaryCount: 1000, isReady: true)
        let missingEmpty = TestFixture.volumeStatus(
            volumeId: "vol-missing",
            configuredPath: "/Volumes/Ghost",
            displayName: "Ghost",
            kind: "external",
            state: .missing,
            entryCount: 0
        )
        let offlineAlpha = TestFixture.volumeStatus(
            volumeId: "vol-off-a",
            configuredPath: "/Volumes/ArchiveA",
            displayName: "ArchiveA",
            kind: "external",
            state: .offline,
            entryCount: 320
        )
        let onlineZeta = TestFixture.volumeStatus(
            volumeId: "vol-on-z",
            configuredPath: "/Volumes/Zeta",
            displayName: "Zeta",
            kind: "external",
            state: .online,
            entryCount: 150
        )
        let syncingBeta = TestFixture.volumeStatus(
            volumeId: "vol-sync-b",
            configuredPath: "/Volumes/Beta",
            displayName: "Beta",
            kind: "network",
            state: .syncing,
            entryCount: 0,
            scannedCount: 77
        )
        let cachedConfirm = TestFixture.volumeStatus(
            volumeId: "vol-confirm-c",
            configuredPath: "/Volumes/Gamma",
            displayName: "Gamma",
            kind: "network",
            state: .needsConfirmation,
            entryCount: 99
        )
        let uncachedConfirm = TestFixture.volumeStatus(
            volumeId: "vol-confirm-empty",
            configuredPath: "/Volumes/Delta",
            displayName: "Delta",
            kind: "external",
            state: .needsConfirmation,
            entryCount: 0
        )

        let snapshot = SidebarLocationsSnapshot.build(
            stats: stats,
            localIndexPaths: ["~"],
            volumeStatuses: [missingEmpty, offlineAlpha, onlineZeta, syncingBeta, cachedConfirm, uncachedConfirm]
        )

        // Expected order: All, Local, Beta(syncing), Gamma(cached confirm), Zeta(online), ArchiveA(offline), Delta(uncached confirm)
        XCTAssertEqual(snapshot.items.count, 7)
        XCTAssertEqual(snapshot.items.map(\.title), [
            L("search.sidebar.location.all"),
            L("search.sidebar.location.local"),
            "Beta",
            "Gamma",
            "Zeta",
            "ArchiveA",
            "Delta",
        ])

        let beta = snapshot.items[2]
        XCTAssertEqual(beta.iconName, "externaldrive.connected.to.line.below")
        XCTAssertTrue(beta.isSyncing)
        XCTAssertFalse(beta.isOffline)
        XCTAssertEqual(beta.count, 77)
        XCTAssertEqual(beta.badgeText, L("search.sidebar.location.syncing"))

        let gamma = snapshot.items[3]
        XCTAssertEqual(gamma.iconName, "externaldrive.connected.to.line.below")
        XCTAssertFalse(gamma.needsConfirmationWithoutCache)
        XCTAssertEqual(gamma.count, 99)

        let zeta = snapshot.items[4]
        XCTAssertEqual(zeta.iconName, "externaldrive")
        XCTAssertEqual(zeta.count, 150)
        XCTAssertNil(zeta.badgeText)

        let archive = snapshot.items[5]
        XCTAssertTrue(archive.isOffline)
        XCTAssertEqual(archive.count, 320)
        XCTAssertEqual(archive.badgeText, L("search.sidebar.location.offlineBadge"))

        let delta = snapshot.items[6]
        XCTAssertTrue(delta.needsConfirmationWithoutCache)
        XCTAssertFalse(delta.isOffline)
    }

    // MARK: - Dual-Section Sidebar Behavior

    func testIdleStateKeepsScrollViewVisibleAndSectionHeadersNonSelectable() {
        let controller = SidebarTreeViewController()
        _ = controller.view

        XCTAssertTrue(controller.view.subviews.contains(controller.scrollView))
        XCTAssertFalse(controller.scrollView.isHidden)
        XCTAssertEqual(controller.outlineView.style, .sourceList)
        XCTAssertEqual(controller.outlineView.numberOfColumns, 1)
        XCTAssertFalse(controller.outlineView.allowsMultipleSelection)

        let stats = FfiIndexStats(totalCount: 100, primaryCount: 100, isReady: true)
        let snapshot = SidebarLocationsSnapshot.build(stats: stats, localIndexPaths: ["~"], volumeStatuses: [])
        controller.updateLocations(snapshot, activeScope: .all, showCounts: true)

        XCTAssertFalse(controller.scrollView.isHidden)
        XCTAssertEqual(controller.outlineView(controller.outlineView, numberOfChildrenOfItem: nil), 1)
        let headerItem = controller.outlineView(controller.outlineView, child: 0, ofItem: nil) as? SidebarSectionHeaderItem
        XCTAssertNotNil(headerItem)
        XCTAssertEqual(headerItem?.kind, .locations)
        XCTAssertEqual(headerItem?.title, L("search.sidebar.section.locations"))
        XCTAssertEqual(controller.outlineView(controller.outlineView, isGroupItem: headerItem!), true)
        XCTAssertEqual(controller.outlineView(controller.outlineView, shouldSelectItem: headerItem!), false)
        XCTAssertEqual(controller.outlineView(controller.outlineView, shouldShowOutlineCellForItem: headerItem!), false)
    }

    func testLocationClicksForLocalChildUncachedConfirmAndOfflineVolume() {
        let controller = SidebarTreeViewController()
        _ = controller.view
        let delegate = MockSidebarDelegate()
        controller.directoryDelegate = delegate
        controller.navigationDelegate = delegate

        let docsPath = SettingsPathStatusResolver.normalizePath("~/Documents")
        let offlineVol = TestFixture.volumeStatus(
            volumeId: "vol-offline",
            configuredPath: "/Volumes/Backup",
            displayName: "Backup",
            kind: "external",
            state: .offline,
            entryCount: 50
        )
        let cachedConfirm = TestFixture.volumeStatus(
            volumeId: "vol-cached-confirm",
            configuredPath: "/Volumes/Cached",
            displayName: "Cached",
            kind: "external",
            state: .needsConfirmation,
            entryCount: 12
        )
        let uncachedConfirm = TestFixture.volumeStatus(
            volumeId: "vol-uncached-confirm",
            configuredPath: "/Volumes/NewDisk",
            displayName: "NewDisk",
            kind: "external",
            state: .needsConfirmation,
            entryCount: 0
        )
        let snapshot = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 500, primaryCount: 438, isReady: true),
            localIndexPaths: [docsPath, "/opt/work"],
            volumeStatuses: [offlineVol, cachedConfirm, uncachedConfirm]
        )

        controller.updateLocations(snapshot, activeScope: .all, showCounts: true)

        let localItem = snapshot.items[1]
        controller.outlineView.expandItem(localItem)
        let localChild = localItem.children[0]
        let childRow = controller.outlineView.row(forItem: localChild)
        XCTAssertGreaterThanOrEqual(childRow, 0)
        controller.handleClickedRow(childRow)
        XCTAssertEqual(delegate.locationEvents.last, .init(
            location: .localOnly,
            displayName: localChild.title,
            preferredDirectoryPath: docsPath
        ))

        let cachedItem = snapshot.items.first { $0.id == "volume:vol-cached-confirm" }!
        let cachedRow = controller.outlineView.row(forItem: cachedItem)
        controller.handleClickedRow(cachedRow)
        XCTAssertEqual(delegate.locationEvents.last, .init(
            location: .volume(volumeId: "vol-cached-confirm"),
            displayName: "Cached",
            preferredDirectoryPath: nil
        ))

        let offlineItem = snapshot.items.first { $0.id == "volume:vol-offline" }!
        let offlineRow = controller.outlineView.row(forItem: offlineItem)
        controller.handleClickedRow(offlineRow)
        XCTAssertEqual(delegate.locationEvents.last, .init(
            location: .volume(volumeId: "vol-offline"),
            displayName: "Backup",
            preferredDirectoryPath: nil
        ))

        let uncachedItem = snapshot.items.first { $0.id == "volume:vol-uncached-confirm" }!
        XCTAssertEqual(controller.outlineView(controller.outlineView, shouldSelectItem: uncachedItem), false)
        let uncachedRow = controller.outlineView.row(forItem: uncachedItem)
        controller.handleClickedRow(uncachedRow)
        XCTAssertEqual(delegate.manageIndexRulesCallCount, 1)
    }

    func testDirectoryTreeUpdateHasMoreFocusedRootIdempotencyAndClearDirectoryTree() {
        let controller = SidebarTreeViewController()
        _ = controller.view
        let delegate = MockSidebarDelegate()
        controller.directoryDelegate = delegate
        controller.navigationDelegate = delegate

        let home2 = TestFixture.volumeStatus(
            volumeId: "vol-home2",
            configuredPath: "/Volumes/Home2",
            displayName: "Home2",
            kind: "network",
            state: .online,
            entryCount: 1000
        )
        let snapshot = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 1500, primaryCount: 500, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: [home2]
        )
        controller.updateLocations(
            snapshot,
            activeScope: SearchScope(location: .volume(volumeId: "vol-home2"), directoryPath: nil, locationDisplayName: "Home2", focusedDirectoryRoot: nil),
            showCounts: false
        )

        let column = controller.outlineView.tableColumns[0]
        let home2Item = snapshot.items.first { $0.id == "volume:vol-home2" }!
        let hiddenCountCell = controller.outlineView(controller.outlineView, viewFor: column, item: home2Item) as? SidebarTreeCellView
        XCTAssertEqual(hiddenCountCell?.countBadgeLabel.stringValue, "")
        XCTAssertTrue(hiddenCountCell?.countBadgeLabel.isHidden ?? false)

        let coreChild = DirectoryTreeNode(
            component: "core",
            fullPath: "/Volumes/Home2/src/core",
            directMatchCount: 3,
            recursiveMatchCount: 3,
            children: []
        )
        let srcNode = DirectoryTreeNode(
            component: "src",
            fullPath: "/Volumes/Home2/src",
            directMatchCount: 2,
            recursiveMatchCount: 5,
            children: [coreChild]
        )
        coreChild.parent = srcNode

        let tree = ResultDirectoryTree(rootNodes: [srcNode], totalMatchCount: 500)
        controller.updateDirectoryTree(tree, hasMore: true, focusedRoot: nil, activeDirectoryPath: nil)

        XCTAssertEqual(controller.outlineView(controller.outlineView, numberOfChildrenOfItem: nil), 2)
        let dirHeader = controller.outlineView(controller.outlineView, child: 1, ofItem: nil) as? SidebarSectionHeaderItem
        XCTAssertEqual(dirHeader?.kind, .directories)
        XCTAssertEqual(dirHeader?.title, L("search.sidebar.section.directories"))
        XCTAssertEqual(controller.outlineView(controller.outlineView, shouldSelectItem: dirHeader!), false)
        XCTAssertEqual(controller.outlineView(controller.outlineView, shouldShowOutlineCellForItem: dirHeader!), false)

        let allDirCell = controller.outlineView(controller.outlineView, viewFor: column, item: controller.allResultsItem) as? SidebarTreeCellView
        XCTAssertEqual(allDirCell?.textField?.stringValue, L("search.sidebar.allDirectories"))
        XCTAssertEqual(allDirCell?.countBadgeLabel.stringValue, "500+")

        // Selecting a directory marks the active location cell as anchor
        controller.selectDirectory(path: "/Volumes/Home2/src")
        XCTAssertEqual(controller.selectedPath, "/Volumes/Home2/src")
        XCTAssertEqual(delegate.directoryCallbackCount, 1)
        let anchorCell = controller.outlineView(controller.outlineView, viewFor: column, item: home2Item) as? SidebarTreeCellView
        XCTAssertTrue(anchorCell?.isActiveAnchor ?? false)
        XCTAssertEqual(anchorCell?.iconImageView.contentTintColor, .controlAccentColor)

        // Idempotent repeat selection does not emit duplicate delegate callbacks
        controller.selectDirectory(path: "/Volumes/Home2/src")
        XCTAssertEqual(delegate.directoryCallbackCount, 1)

        // Focused root replaces "All Folders" label with focused folder lastPathComponent
        controller.updateDirectoryTree(tree, hasMore: false, focusedRoot: "/Volumes/Home2/video", activeDirectoryPath: "/Volumes/Home2/video")
        let focusedRootCell = controller.outlineView(controller.outlineView, viewFor: column, item: controller.allResultsItem) as? SidebarTreeCellView
        XCTAssertEqual(focusedRootCell?.textField?.stringValue, "video")
        XCTAssertEqual(focusedRootCell?.countBadgeLabel.stringValue, "500")

        // Clearing directory tree hides only Directories section while keeping Locations interactive
        controller.clearDirectoryTree()
        XCTAssertFalse(controller.scrollView.isHidden)
        XCTAssertEqual(controller.outlineView(controller.outlineView, numberOfChildrenOfItem: nil), 1)
        XCTAssertNil(controller.currentTree)
    }

    func testDirectoryContextMenuActionsAndNoCustomDoubleAction() {
        let controller = SidebarTreeViewController()
        _ = controller.view
        let delegate = MockSidebarDelegate()
        controller.directoryDelegate = delegate
        controller.navigationDelegate = delegate

        // 未显式绑定自定义双击动作时，AppKit doubleAction 回落到单选 action
        XCTAssertEqual(controller.outlineView.doubleAction, controller.outlineView.action)

        let srcNode = DirectoryTreeNode(
            component: "src",
            fullPath: "/workspace/src",
            directMatchCount: 2,
            recursiveMatchCount: 2,
            children: []
        )
        controller.updateDirectoryTree(
            ResultDirectoryTree(rootNodes: [srcNode], totalMatchCount: 2),
            hasMore: false,
            focusedRoot: nil,
            activeDirectoryPath: nil
        )

        let srcRow = controller.outlineView.row(forItem: srcNode)
        XCTAssertGreaterThanOrEqual(srcRow, 0)

        controller.selectDirectory(path: "/workspace/src")
        let selectCallsAfterFirstClick = delegate.directoryCallbackCount
        // 再次触发同一行的默认双击动作不会聚焦目录或产生冗余选中回调
        controller.handleClickedRow(srcRow)
        XCTAssertEqual(delegate.directoryCallbackCount, selectCallsAfterFirstClick)
        XCTAssertTrue(delegate.focusedPaths.isEmpty)

        let menu = NSMenu()
        controller.populateContextMenu(menu, forRow: srcRow)
        let titles = menu.items.filter { !$0.isSeparatorItem }.map(\.title)
        XCTAssertEqual(titles, [
            L("search.sidebar.directoryMenu.focusDirectory"),
            L("search.sidebar.directoryMenu.insertIn"),
            L("search.sidebar.locationMenu.revealInFinder"),
        ])

        for item in menu.items where !item.isSeparatorItem {
            _ = item.target?.perform(item.action, with: item)
        }
        XCTAssertEqual(delegate.focusedPaths, ["/workspace/src"])
        XCTAssertEqual(delegate.insertedInPaths, ["/workspace/src"])
        XCTAssertEqual(delegate.revealedPaths, ["/workspace/src"])
    }

    func testBadgePillRenderingAndLocalRootAnchorFallback() {
        let controller = SidebarTreeViewController()
        _ = controller.view

        let docsPath = SettingsPathStatusResolver.normalizePath("~/Documents")
        let offlineVol = TestFixture.volumeStatus(
            volumeId: "vol-off",
            configuredPath: "/Volumes/Off",
            displayName: "Off",
            kind: "external",
            state: .offline,
            entryCount: 42
        )
        let syncingVol = TestFixture.volumeStatus(
            volumeId: "vol-sync",
            configuredPath: "/Volumes/Sync",
            displayName: "Sync",
            kind: "network",
            state: .syncing,
            entryCount: 0,
            scannedCount: 15
        )
        let snapshot = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 200, primaryCount: 158, isReady: true),
            localIndexPaths: [docsPath, "/opt/work"],
            volumeStatuses: [offlineVol, syncingVol]
        )

        let scopedLocalRoot = SearchScope(
            location: .localOnly,
            directoryPath: "\(docsPath)/sub",
            locationDisplayName: "Documents",
            focusedDirectoryRoot: docsPath
        )
        controller.updateLocations(snapshot, activeScope: scopedLocalRoot, showCounts: true)

        let column = controller.outlineView.tableColumns[0]
        let offlineItem = snapshot.items.first { $0.id == "volume:vol-off" }!
        let offlineCell = controller.outlineView(controller.outlineView, viewFor: column, item: offlineItem) as? SidebarTreeCellView
        XCTAssertEqual(offlineCell?.badgePillLabel.stringValue, L("search.sidebar.location.offlineBadge"))
        XCTAssertFalse(offlineCell?.badgePillView.isHidden ?? true)
        XCTAssertEqual(offlineCell?.countBadgeLabel.stringValue, "42")

        let syncingItem = snapshot.items.first { $0.id == "volume:vol-sync" }!
        let syncingCell = controller.outlineView(controller.outlineView, viewFor: column, item: syncingItem) as? SidebarTreeCellView
        XCTAssertEqual(syncingCell?.badgePillLabel.stringValue, L("search.sidebar.location.syncing"))
        XCTAssertFalse(syncingCell?.badgePillView.isHidden ?? true)
        XCTAssertEqual(syncingCell?.countBadgeLabel.stringValue, "15")

        // 当多根「本机」已展开且下区目录被选中时，锚点落在匹配的本地根目录子节点上
        let subNode = DirectoryTreeNode(component: "sub", fullPath: "\(docsPath)/sub", directMatchCount: 1, recursiveMatchCount: 1, children: [])
        controller.updateDirectoryTree(
            ResultDirectoryTree(rootNodes: [subNode], totalMatchCount: 1),
            hasMore: false,
            focusedRoot: docsPath,
            activeDirectoryPath: "\(docsPath)/sub"
        )
        let localItem = snapshot.items[1]
        let docsChild = localItem.children[0]
        XCTAssertTrue(controller.outlineView.isItemExpanded(localItem))
        XCTAssertTrue(controller.isActiveLocationAnchor(for: docsChild))
        XCTAssertFalse(controller.isActiveLocationAnchor(for: localItem))

        // 折叠「本机」后锚点退回到父级「本机」行
        controller.outlineView.collapseItem(localItem)
        XCTAssertTrue(controller.isActiveLocationAnchor(for: localItem))

        // 在线卷右键仅提供「以 in: 插入搜索框」与「在访达中显示」；离线卷不提供菜单
        let offlineRow = controller.outlineView.row(forItem: offlineItem)
        let offlineMenu = NSMenu()
        controller.populateContextMenu(offlineMenu, forRow: offlineRow)
        XCTAssertTrue(offlineMenu.items.isEmpty)

        let syncingRow = controller.outlineView.row(forItem: syncingItem)
        let syncingMenu = NSMenu()
        controller.populateContextMenu(syncingMenu, forRow: syncingRow)
        XCTAssertEqual(syncingMenu.items.filter { !$0.isSeparatorItem }.map(\.title), [
            L("search.sidebar.directoryMenu.insertIn"),
            L("search.sidebar.locationMenu.revealInFinder"),
        ])
    }

    func testCompatibilityUpdateTreeAndExpansionMemory() {
        let controller = SidebarTreeViewController()
        _ = controller.view

        let coreChild = DirectoryTreeNode(
            component: "core",
            fullPath: "/workspace/src/core",
            directMatchCount: 3,
            recursiveMatchCount: 3,
            children: []
        )
        let srcNode = DirectoryTreeNode(
            component: "src",
            fullPath: "/workspace/src",
            directMatchCount: 2,
            recursiveMatchCount: 5,
            children: [coreChild]
        )
        coreChild.parent = srcNode

        controller.updateDirectoryTree(
            ResultDirectoryTree(rootNodes: [srcNode], totalMatchCount: 5),
            hasMore: false,
            focusedRoot: nil,
            activeDirectoryPath: controller.selectedPath
        )
        XCTAssertFalse(controller.scrollView.isHidden)
        XCTAssertEqual(controller.allResultsItem.count, 5)

        controller.outlineView.expandItem(srcNode)
        XCTAssertTrue(controller.expandedPathSet.contains("/workspace/src"))

        let updatedCore = DirectoryTreeNode(
            component: "core",
            fullPath: "/workspace/src/core",
            directMatchCount: 4,
            recursiveMatchCount: 4,
            children: []
        )
        let updatedSrc = DirectoryTreeNode(
            component: "src",
            fullPath: "/workspace/src",
            directMatchCount: 2,
            recursiveMatchCount: 6,
            children: [updatedCore]
        )
        updatedCore.parent = updatedSrc

        controller.updateDirectoryTree(
            ResultDirectoryTree(rootNodes: [updatedSrc], totalMatchCount: 6),
            hasMore: false,
            focusedRoot: nil,
            activeDirectoryPath: controller.selectedPath
        )
        XCTAssertTrue(controller.outlineView.isItemExpanded(updatedSrc))

        controller.outlineView.collapseItem(updatedSrc)
        controller.clearDirectoryTree()
        XCTAssertNil(controller.currentTree)
        XCTAssertNil(controller.selectedPath)
        XCTAssertTrue(controller.expandedPathSet.isEmpty)
        XCTAssertFalse(controller.scrollView.isHidden)
    }

    func testEmptyDirectoryTreePreservesActiveDirectoryPathAndAllowsLocationResetClick() {
        let controller = SidebarTreeViewController()
        _ = controller.view
        let delegate = MockSidebarDelegate()
        controller.directoryDelegate = delegate
        controller.navigationDelegate = delegate

        let home2 = TestFixture.volumeStatus(
            volumeId: "vol-home2",
            configuredPath: "/Volumes/Home2",
            displayName: "Home2",
            kind: "network",
            state: .online,
            entryCount: 1000
        )
        let snapshot = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 1500, primaryCount: 500, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: [home2]
        )
        let scopedDir = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        controller.updateLocations(snapshot, activeScope: scopedDir, showCounts: false)

        // 空结果树仍携带当前生效的目录过滤路径时，必须保留 selectedPath 以便点击位置行清除过滤
        controller.updateDirectoryTree(
            nil,
            hasMore: false,
            focusedRoot: nil,
            activeDirectoryPath: "/Volumes/Home2/video"
        )
        XCTAssertEqual(controller.selectedPath, "/Volumes/Home2/video")
        XCTAssertEqual(controller.outlineView(controller.outlineView, numberOfChildrenOfItem: nil), 1)

        let home2Item = snapshot.items.first { $0.id == "volume:vol-home2" }!
        let home2Row = controller.outlineView.row(forItem: home2Item)
        XCTAssertGreaterThanOrEqual(home2Row, 0)
        controller.handleClickedRow(home2Row)

        XCTAssertEqual(delegate.locationEvents, [
            .init(
                location: .volume(volumeId: "vol-home2"),
                displayName: "Home2",
                preferredDirectoryPath: nil
            ),
        ])
        XCTAssertNil(controller.selectedPath)
    }

    func testSectionHeaderHashRemainsStableAcrossTitleMutation() {
        let header = SidebarSectionHeaderItem(kind: .locations, title: "Locations")
        let initialHash = header.hash
        header.title = "位置"
        XCTAssertEqual(header.hash, initialHash)

        let sameKindDifferentTitle = SidebarSectionHeaderItem(kind: .locations, title: "Locations")
        XCTAssertEqual(sameKindDifferentTitle.hash, header.hash)
        XCTAssertNotEqual(sameKindDifferentTitle, header)

        let sameKindSameTitle = SidebarSectionHeaderItem(kind: .locations, title: "位置")
        XCTAssertEqual(sameKindSameTitle, header)
        XCTAssertEqual(sameKindSameTitle.hash, header.hash)

        let controller = SidebarTreeViewController()
        _ = controller.view
        let locationsHeaderHash = controller.locationsSectionItem.hash
        let directoriesHeaderHash = controller.directoriesSectionItem.hash
        controller.locationsSectionItem.title = "Updated Locations"
        controller.directoriesSectionItem.title = "Updated Directories"
        NotificationCenter.default.post(name: L10n.languageChangedNotification, object: nil)
        XCTAssertEqual(controller.locationsSectionItem.hash, locationsHeaderHash)
        XCTAssertEqual(controller.directoriesSectionItem.hash, directoriesHeaderHash)
        XCTAssertTrue(controller.outlineView.isItemExpanded(controller.locationsSectionItem))
    }

    func testSidebarScopeAndLoadMoreLocalizationParity() throws {
        let zhURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/en.lproj/Localizable.strings")

        let zhDict = try XCTUnwrap(NSDictionary(contentsOf: zhURL) as? [String: String])
        let enDict = try XCTUnwrap(NSDictionary(contentsOf: enURL) as? [String: String])

        XCTAssertEqual(Set(zhDict.keys), Set(enDict.keys), "zh-Hans and en Localizable.strings must have identical key sets")

        let requiredKeys = [
            "search.sidebar.section.locations",
            "search.sidebar.section.directories",
            "search.sidebar.location.all",
            "search.sidebar.location.local",
            "search.sidebar.location.offlineBadge",
            "search.sidebar.location.syncing",
            "search.sidebar.allDirectories",
            "search.sidebar.directoryMenu.focusDirectory",
            "search.sidebar.directoryMenu.insertIn",
            "search.sidebar.locationMenu.revealInFinder",
            "search.ctx.focusDirectory",
            "search.scopeBar.prefix",
            "search.scopeBar.offlineCache",
            "search.scopeBar.expandSubtree",
            "search.scopeBar.convertToQuery",
            "search.scopeBar.clear",
            "search.matchedCountPlus",
            "search.loadMore.title",
            "search.loadMore.tooltip",
            "search.loadMore.capReached",
            "search.loadMore.capReached.tooltip",
            "search.empty.scopedReady.title",
            "search.empty.scopedReady.subtitle",
            "search.empty.scopedReady.subtitleOffline",
            "search.empty.scopedReady.browseRecent",
            "search.empty.scopedReady.allLocations",
            "search.empty.subtitleWithScope",
            "search.empty.subtitleWithScopeAndInlineIn",
            "search.empty.searchAllLocations",
            "floatingBar.noMatches",
            "floatingBar.noMatches.genericHint",
            "floatingBar.clearFilters",
        ]

        let specifierRegex = try NSRegularExpression(pattern: #"%(?:\d+\$)?(?:@|d|i|u|lld|llu|f|\.\d+f)"#)
        func normalizedSpecifiers(in value: String) -> [String] {
            let range = NSRange(value.startIndex..<value.endIndex, in: value)
            let matches = specifierRegex.matches(in: value, range: range)
            return matches.enumerated().compactMap { index, match in
                guard let swiftRange = Range(match.range, in: value) else { return nil }
                let token = String(value[swiftRange])
                if token.contains("$") {
                    return token
                }
                return "%\(index + 1)$\(token.dropFirst())"
            }.sorted()
        }

        for key in requiredKeys {
            let zhValue = try XCTUnwrap(zhDict[key], "Missing key \(key) in zh-Hans Localizable.strings")
            let enValue = try XCTUnwrap(enDict[key], "Missing key \(key) in en Localizable.strings")
            XCTAssertFalse(
                zhValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                "Empty zh-Hans value for \(key)"
            )
            XCTAssertFalse(
                enValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                "Empty en value for \(key)"
            )
            XCTAssertEqual(
                normalizedSpecifiers(in: zhValue),
                normalizedSpecifiers(in: enValue),
                "Format specifiers mismatch for \(key)"
            )
        }
    }

    func testDisclosureButtonRecyclingBoundsCreationAcrossRepeatedReloads() {
        let controller = SidebarTreeViewController()
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 260, height: 400),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.contentViewController = controller
        _ = controller.view
        window.setContentSize(NSSize(width: 260, height: 400))
        controller.view.frame = NSRect(x: 0, y: 0, width: 260, height: 400)
        window.layoutIfNeeded()
        controller.outlineView.layoutSubtreeIfNeeded()
        defer {
            window.orderOut(nil)
            window.contentViewController = nil
        }

        let docsPath = SettingsPathStatusResolver.normalizePath("~/Documents")
        let snapshot = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 500, primaryCount: 500, isReady: true),
            localIndexPaths: [docsPath, "/opt/work"],
            volumeStatuses: []
        )
        controller.updateLocations(snapshot, activeScope: .all, showCounts: true)

        func makeTree(prefix: String) -> ResultDirectoryTree {
            let leafA = DirectoryTreeNode(component: "alpha", fullPath: "\(prefix)/a/alpha", directMatchCount: 2, recursiveMatchCount: 2, children: [])
            let leafB = DirectoryTreeNode(component: "beta", fullPath: "\(prefix)/b/beta", directMatchCount: 3, recursiveMatchCount: 3, children: [])
            let dirA = DirectoryTreeNode(component: "a", fullPath: "\(prefix)/a", directMatchCount: 1, recursiveMatchCount: 3, children: [leafA])
            let dirB = DirectoryTreeNode(component: "b", fullPath: "\(prefix)/b", directMatchCount: 1, recursiveMatchCount: 4, children: [leafB])
            return ResultDirectoryTree(rootNodes: [dirA, dirB], totalMatchCount: 7)
        }

        let tree1 = makeTree(prefix: "/workspace/one")
        let tree2 = makeTree(prefix: "/workspace/two")
        controller.updateDirectoryTree(tree1, hasMore: false, focusedRoot: nil, activeDirectoryPath: nil)
        window.layoutIfNeeded()
        controller.outlineView.layoutSubtreeIfNeeded()

        let startReloads = controller.outlineView.reloadDataCallCount
        for iteration in 0..<200 {
            let tree = iteration.isMultiple(of: 2) ? tree2 : tree1
            controller.updateDirectoryTree(tree, hasMore: false, focusedRoot: nil, activeDirectoryPath: nil)
            if iteration % 25 == 0 {
                controller.outlineView.expandItem(snapshot.items[1])
                controller.outlineView.collapseItem(snapshot.items[1])
            }
            window.layoutIfNeeded()
            controller.outlineView.layoutSubtreeIfNeeded()
        }

        let performedReloads = controller.outlineView.reloadDataCallCount - startReloads
        XCTAssertGreaterThanOrEqual(performedReloads, 200)
        XCTAssertGreaterThan(
            controller.outlineView.disclosureButtonCreationCount,
            0,
            "Expected outline view to materialize at least one disclosure button in test window"
        )
        XCTAssertLessThanOrEqual(
            controller.outlineView.disclosureButtonCreationCount,
            16,
            "Expected disclosure buttons to be recycled instead of recreated on every reloadData()"
        )

        // Confirm visible expandable directory rows retain valid disclosure button subviews after recycling.
        var foundDisclosureButton = false
        for row in 0..<controller.outlineView.numberOfRows {
            guard let item = controller.outlineView.item(atRow: row),
                  controller.outlineView.isExpandable(item),
                  !(item is SidebarSectionHeaderItem),
                  let rowView = controller.outlineView.rowView(atRow: row, makeIfNecessary: false) else {
                continue
            }
            if rowView.subviews.contains(where: { $0.identifier == NSOutlineView.disclosureButtonIdentifier }) {
                foundDisclosureButton = true
                break
            }
        }
        XCTAssertTrue(foundDisclosureButton)
    }

    func testUpdateLocationsNoOpAndInPlaceUpdateAvoidReloadData() {
        let controller = SidebarTreeViewController()
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 260, height: 400),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.contentViewController = controller
        _ = controller.view
        window.setContentSize(NSSize(width: 260, height: 400))
        controller.view.frame = NSRect(x: 0, y: 0, width: 260, height: 400)
        window.layoutIfNeeded()
        controller.outlineView.layoutSubtreeIfNeeded()
        defer {
            window.orderOut(nil)
            window.contentViewController = nil
        }

        let vol1 = TestFixture.volumeStatus(
            volumeId: "vol-1",
            configuredPath: "/Volumes/Disk1",
            displayName: "Disk1",
            kind: "external",
            state: .online,
            entryCount: 10
        )
        let snapshot1 = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 100, primaryCount: 90, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: [vol1]
        )
        controller.updateLocations(snapshot1, activeScope: .all, showCounts: true)
        window.layoutIfNeeded()
        controller.outlineView.layoutSubtreeIfNeeded()
        let initialReloads = controller.outlineView.reloadDataCallCount

        // Identical snapshot, scope, and count visibility should short-circuit without reloadData().
        let identicalSnapshot = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 100, primaryCount: 90, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: [vol1]
        )
        controller.updateLocations(identicalSnapshot, activeScope: .all, showCounts: true)
        XCTAssertEqual(controller.outlineView.reloadDataCallCount, initialReloads)

        // Changing counts and badge state with identical structure updates cells in-place without reloadData().
        let vol1Syncing = TestFixture.volumeStatus(
            volumeId: "vol-1",
            configuredPath: "/Volumes/Disk1",
            displayName: "Disk1",
            kind: "external",
            state: .syncing,
            entryCount: 25,
            scannedCount: 25
        )
        let snapshot2 = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 250, primaryCount: 225, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: [vol1Syncing]
        )
        controller.updateLocations(snapshot2, activeScope: .all, showCounts: true)
        XCTAssertEqual(controller.outlineView.reloadDataCallCount, initialReloads)

        let allRow = controller.outlineView.row(forItem: snapshot2.items[0])
        XCTAssertGreaterThanOrEqual(allRow, 0)
        let allCell = controller.outlineView.view(atColumn: 0, row: allRow, makeIfNecessary: false) as? SidebarTreeCellView
        XCTAssertEqual(allCell?.countBadgeLabel.stringValue, "250")

        let volRow = controller.outlineView.row(forItem: snapshot2.items[2])
        XCTAssertGreaterThanOrEqual(volRow, 0)
        let volCell = controller.outlineView.view(atColumn: 0, row: volRow, makeIfNecessary: false) as? SidebarTreeCellView
        XCTAssertEqual(volCell?.countBadgeLabel.stringValue, "25")
        XCTAssertEqual(volCell?.badgePillLabel.stringValue, L("search.sidebar.location.syncing"))

        // Structural change (new volume added) triggers a single reloadData().
        let vol2 = TestFixture.volumeStatus(
            volumeId: "vol-2",
            configuredPath: "/Volumes/Disk2",
            displayName: "Disk2",
            kind: "external",
            state: .online,
            entryCount: 50
        )
        let snapshot3 = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 300, primaryCount: 225, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: [vol1Syncing, vol2]
        )
        controller.updateLocations(snapshot3, activeScope: .all, showCounts: true)
        XCTAssertEqual(controller.outlineView.reloadDataCallCount, initialReloads + 1)
        XCTAssertGreaterThanOrEqual(controller.outlineView.row(forItem: snapshot3.items[3]), 0)
    }

    func testUpdateLocationsPreservesAllResultsSelectionAcrossInPlaceAndStructuralRefreshes() {
        let controller = SidebarTreeViewController()
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 260, height: 400),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.contentViewController = controller
        _ = controller.view
        window.setContentSize(NSSize(width: 260, height: 400))
        controller.view.frame = NSRect(x: 0, y: 0, width: 260, height: 400)
        window.layoutIfNeeded()
        controller.outlineView.layoutSubtreeIfNeeded()
        defer {
            window.orderOut(nil)
            window.contentViewController = nil
        }

        let snapshot1 = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 100, primaryCount: 100, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: []
        )
        controller.updateLocations(snapshot1, activeScope: .all, showCounts: false)

        let child = DirectoryTreeNode(
            component: "docs",
            fullPath: "/workspace/docs",
            directMatchCount: 5,
            recursiveMatchCount: 5,
            children: []
        )
        controller.updateDirectoryTree(
            ResultDirectoryTree(rootNodes: [child], totalMatchCount: 5),
            hasMore: false,
            focusedRoot: nil,
            activeDirectoryPath: nil
        )
        window.layoutIfNeeded()
        controller.outlineView.layoutSubtreeIfNeeded()

        controller.selectAllResults()
        XCTAssertTrue(controller.outlineView.item(atRow: controller.outlineView.selectedRow) is SidebarAllResultsItem)

        let reloadsBeforePassiveUpdate = controller.outlineView.reloadDataCallCount
        let snapshot2 = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 105, primaryCount: 105, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: []
        )
        controller.updateLocations(snapshot2, activeScope: .all, showCounts: false)
        XCTAssertEqual(controller.outlineView.reloadDataCallCount, reloadsBeforePassiveUpdate)
        XCTAssertTrue(controller.outlineView.item(atRow: controller.outlineView.selectedRow) is SidebarAllResultsItem)

        let vol = TestFixture.volumeStatus(
            volumeId: "vol-new",
            configuredPath: "/Volumes/NewDisk",
            displayName: "NewDisk",
            kind: "external",
            state: .online,
            entryCount: 10
        )
        let snapshot3 = SidebarLocationsSnapshot.build(
            stats: FfiIndexStats(totalCount: 115, primaryCount: 105, isReady: true),
            localIndexPaths: ["~"],
            volumeStatuses: [vol]
        )
        controller.updateLocations(snapshot3, activeScope: .all, showCounts: false)
        XCTAssertTrue(controller.outlineView.item(atRow: controller.outlineView.selectedRow) is SidebarAllResultsItem)

        // Switching scope explicitly should move selection to the new active location.
        let localScope = SearchScope(location: .localOnly, directoryPath: nil, locationDisplayName: "On This Mac", focusedDirectoryRoot: nil)
        controller.updateLocations(snapshot3, activeScope: localScope, showCounts: false)
        let selectedLocation = controller.outlineView.item(atRow: controller.outlineView.selectedRow) as? SidebarLocationItem
        XCTAssertEqual(selectedLocation?.location, .localOnly)
    }
}
