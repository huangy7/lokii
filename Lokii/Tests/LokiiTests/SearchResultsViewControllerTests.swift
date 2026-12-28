import Cocoa
import Quartz
import UniformTypeIdentifiers
import XCTest
@testable import LokiiAppLib

final class SearchResultsViewControllerTests: XCTestCase {
    private final class MockDelegate: SearchResultsViewControllerDelegate {
        var selectedResult: FfiSearchResult?
        var selectCallCount = 0
        var doubleClickedResult: FfiSearchResult?
        var doubleClickCallCount = 0
        var rebuildCallCount = 0
        var focusSearchFieldCallCount = 0
        var trashedPaths: Set<String> = []
        var trashCallCount = 0
        var serverSortCalls: [FfiSearchSort] = []
        var clientSortSwitchCount = 0
        var focusedDirectoryPaths: [String] = []

        func searchResultsDidSelect(result: FfiSearchResult?) {
            selectedResult = result
            selectCallCount += 1
        }

        func searchResultsDidDoubleClick(result: FfiSearchResult) {
            doubleClickedResult = result
            doubleClickCallCount += 1
        }

        func searchResultsDidRequestRebuild() {
            rebuildCallCount += 1
        }

        func searchResultsDidRequestFocusSearchField() {
            focusSearchFieldCallCount += 1
        }

        func searchResultsDidTrashItems(paths: Set<String>) {
            trashedPaths = paths
            trashCallCount += 1
        }

        func searchResultsDidChangeServerSort(_ sort: FfiSearchSort) {
            serverSortCalls.append(sort)
        }

        func searchResultsDidSwitchToClientSort() {
            clientSortSwitchCount += 1
        }

        func searchResultsDidRequestFocusDirectory(path: String) {
            focusedDirectoryPaths.append(path)
        }
    }

    override func setUp() {
        super.setUp()
        UserDefaults.standard.removeObject(forKey: "NSTableView Columns SearchResultsTable")
        UserDefaults.standard.removeObject(forKey: SearchResultsViewController.hiddenColumnsDefaultsKey)
    }

    override func tearDown() {
        UserDefaults.standard.removeObject(forKey: "NSTableView Columns SearchResultsTable")
        UserDefaults.standard.removeObject(forKey: SearchResultsViewController.hiddenColumnsDefaultsKey)
        super.tearDown()
    }

    private final class LockedList<Element: Sendable>: @unchecked Sendable {
        private let lock = NSLock()
        private var storage: [Element] = []

        func append(_ element: Element) {
            lock.lock()
            storage.append(element)
            lock.unlock()
        }

        var items: [Element] {
            lock.lock()
            defer { lock.unlock() }
            return storage
        }
    }

    private final class LockedCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var count = 0

        func increment() {
            lock.lock()
            count += 1
            lock.unlock()
        }

        var value: Int {
            lock.lock()
            defer { lock.unlock() }
            return count
        }
    }

    private func waitMainUntil(timeout: TimeInterval = 2.0, _ predicate: () -> Bool) {
        let deadline = Date().addingTimeInterval(timeout)
        while !predicate() && Date() < deadline {
            CFRunLoopRunInMode(.defaultMode, 0.02, true)
        }
    }

    @MainActor
    func testEmptyStatesHierarchyRenderingSortingSelectionAndClipboard() throws {
        let controller = SearchResultsViewController()
        _ = controller.view

        XCTAssertTrue(controller.emptyStateContainer.isHidden)
        controller.displayResults([], preserveSelection: false)
        XCTAssertFalse(controller.emptyStateContainer.isHidden)
        XCTAssertEqual(controller.emptyTitleLabel.stringValue, L("search.empty.title"))
        XCTAssertEqual(controller.emptySubtitleLabel.stringValue, L("search.empty.subtitle"))
        XCTAssertTrue(controller.emptyRuleRow.isHidden)

        controller.emptyState = .excluded(rule: "Contents")
        XCTAssertEqual(controller.emptyTitleLabel.stringValue, L("search.empty.excluded.title"))
        XCTAssertEqual(controller.emptyRuleNameLabel.stringValue, "Contents")
        XCTAssertFalse(controller.emptyRuleRow.isHidden)
        let manageRulesButton = try XCTUnwrap(controller.emptyStateContainer.arrangedSubviews.compactMap { $0 as? NSButton }.first)
        XCTAssertFalse(manageRulesButton.isHidden)
        var manageRulesCallCount = 0
        controller.onManageIndexRules = { manageRulesCallCount += 1 }
        manageRulesButton.sendAction(manageRulesButton.action!, to: manageRulesButton.target)
        XCTAssertEqual(manageRulesCallCount, 1)
        controller.emptyTitleLabel.stringValue = "旧语言标题"
        controller.onLanguageChanged()
        XCTAssertEqual(controller.emptyTitleLabel.stringValue, L("search.empty.excluded.title"))
        XCTAssertEqual(controller.emptyRuleNameLabel.stringValue, "Contents")

        controller.emptyState = .loading
        XCTAssertEqual(controller.emptyTitleLabel.stringValue, L("search.empty.loading.title"))
        XCTAssertEqual(controller.emptySubtitleLabel.stringValue, L("search.empty.loading.subtitle"))
        XCTAssertTrue(controller.emptyRuleRow.isHidden && manageRulesButton.isHidden)

        controller.emptyState = .indexing
        XCTAssertEqual(controller.emptyTitleLabel.stringValue, L("search.empty.indexing.title"))
        XCTAssertEqual(controller.emptySubtitleLabel.stringValue, L("search.empty.indexing.subtitle"))
        XCTAssertTrue(controller.emptyRuleRow.isHidden && manageRulesButton.isHidden)
        controller.emptyState = .noMatches

        XCTAssertTrue(controller.view.subviews.contains(controller.volumeBannerContainer))
        XCTAssertTrue(controller.view.subviews.contains(controller.scopeBarView))
        XCTAssertTrue(controller.view.subviews.contains(controller.tableScrollView))
        XCTAssertTrue(controller.view.subviews.contains(controller.separator))
        XCTAssertTrue(controller.view.subviews.contains(controller.bottomBar))
        XCTAssertFalse(controller.tableScrollView.automaticallyAdjustsContentInsets)
        XCTAssertEqual(controller.tableScrollView.contentInsets.top, 0)
        XCTAssertEqual(controller.tableScrollView.contentInsets.bottom, 0)
        // 提示条与范围条依次嵌在安全区顶缘与结果列表之间：展开时下推列表，默认均零占位
        let bannerTopConstraint = controller.view.constraints.first {
            $0.firstItem as? NSView === controller.volumeBannerContainer && $0.firstAttribute == .top
        }
        XCTAssertTrue(bannerTopConstraint?.secondItem is NSLayoutGuide)
        let scopeTop = controller.view.constraints.first {
            $0.firstItem as? NSView === controller.scopeBarView && $0.firstAttribute == .top
        }
        XCTAssertTrue(scopeTop?.secondItem as? NSView === controller.volumeBannerContainer)
        XCTAssertEqual(scopeTop?.secondAttribute, .bottom)
        XCTAssertEqual(controller.scopeBarHeightConstraint?.constant, 0)
        XCTAssertFalse(controller.scopeBarView.isScopeVisible)
        let tableTop = controller.view.constraints.first {
            $0.firstItem as? NSScrollView === controller.tableScrollView && $0.firstAttribute == .top
        }
        XCTAssertTrue(tableTop?.secondItem as? NSView === controller.scopeBarView)
        XCTAssertEqual(tableTop?.secondAttribute, .bottom)
        XCTAssertEqual(controller.volumeBannerHeightConstraint?.constant, 0)
        XCTAssertTrue(controller.volumeBannerContainer.isHidden)

        let pendingVol = TestFixture.volumeStatus(
            volumeId: "vol-banner",
            configuredPath: "/Volumes/BannerDisk",
            activePath: "/Volumes/BannerDisk",
            displayName: "BannerDisk",
            kind: "local_external",
            state: .needsConfirmation,
            confirmReason: .filterWidened
        )
        controller.updateVolumeBanner(state: .needsConfirmation(volumes: [pendingVol]))
        XCTAssertEqual(controller.volumeBannerHeightConstraint?.constant, VolumeBannerView.barHeight)
        XCTAssertFalse(controller.volumeBannerContainer.isHidden)
        XCTAssertFalse(controller.volumeBannerContainer.messageLabel.stringValue.isEmpty)
        XCTAssertTrue(controller.volumeBannerContainer.secondaryButton.isHidden, "待确认只有一个主按钮")
        let manualVol = TestFixture.volumeStatus(
            volumeId: "vol-manual",
            configuredPath: "/Volumes/NAS",
            displayName: "NAS",
            kind: "network",
            state: .online,
            updateMode: .manual(reason: .networkShare, explicit: false)
        )
        controller.updateVolumeBanner(state: .manualUpdate(volumes: [manualVol]))
        XCTAssertFalse(controller.volumeBannerContainer.secondaryButton.isHidden)
        XCTAssertFalse(controller.volumeBannerContainer.messageLabel.stringValue.isEmpty)
        controller.updateVolumeBanner(state: .hidden)
        XCTAssertEqual(controller.volumeBannerHeightConstraint?.constant, 0)
        XCTAssertTrue(controller.volumeBannerContainer.isHidden)

        // 卷扫描进度进入底栏：有扫描时提示可点按，结束后清空
        var syncingVol = pendingVol
        syncingVol.state = .syncing
        controller.updateVolumeScanProgress([syncingVol])
        XCTAssertEqual(controller.volumeScanPopoverModel.volumes, [syncingVol])
        XCTAssertNotNil(controller.statusLabel.toolTip)
        controller.updateVolumeScanProgress([])
        XCTAssertTrue(controller.volumeScanPopoverModel.volumes.isEmpty)
        XCTAssertNil(controller.statusLabel.toolTip)
        XCTAssertEqual(controller.tableView.numberOfColumns, 6)
        XCTAssertEqual(
            controller.tableView.tableColumns.filter { !$0.isHidden }.map(\.identifier),
            [.columnName, .columnPath, .columnModified, .columnSize]
        )
        XCTAssertTrue(controller.tableView.autosaveTableColumns)
        XCTAssertEqual(controller.tableView.autosaveName, "SearchResultsTable")
        XCTAssertTrue(controller.tableView.usesAlternatingRowBackgroundColors)
        XCTAssertEqual(controller.tableView.rowHeight, 24)

        XCTAssertTrue(controller.bottomBar.subviews.contains(controller.pathBar))
        XCTAssertTrue(controller.bottomBar.subviews.contains(controller.statusLabel))
        XCTAssertTrue(controller.bottomBar.subviews.contains(controller.inlineProgressIndicator))
        XCTAssertTrue(controller.bottomBar.subviews.contains(controller.rebuildContainer))
        XCTAssertTrue(controller.rebuildContainer.subviews.contains(controller.rebuildButton))
        XCTAssertEqual(controller.bottomBar.constraints.first { $0.firstAttribute == .height }?.constant, 28)

        let sampleItems = [
            TestFixture.searchResult(name: "alpha.rs", path: "/tmp/src/alpha.rs", extension: "rs", size: 2048, created: 100, modified: 300, matchPositions: [FfiMatchRange(start: 0, end: 5)]),
            TestFixture.searchResult(name: "beta.md", path: "/tmp/docs/beta.md", extension: "md", size: 1024, created: 100, modified: 200),
            TestFixture.searchResult(name: "gamma_dir", path: "/tmp/gamma_dir", isDir: true, size: 0, created: 100, modified: 100),
        ]

        controller.displayResults(sampleItems, preserveSelection: false)
        XCTAssertTrue(controller.emptyStateContainer.isHidden)
        XCTAssertEqual(controller.results.count, 3)
        XCTAssertEqual(controller.numberOfRows(in: controller.tableView), 3)

        let nameCol = controller.tableView.tableColumns.first { $0.identifier == .columnName }
        let pathCol = controller.tableView.tableColumns.first { $0.identifier == .columnPath }
        let sizeCol = controller.tableView.tableColumns.first { $0.identifier == .columnSize }

        let nameCellView = controller.tableView(controller.tableView, viewFor: nameCol, row: 0)
        XCTAssertTrue(nameCellView is SearchNameTableCellView)
        XCTAssertEqual(nameCellView?.toolTip, "alpha.rs")
        XCTAssertEqual((nameCellView as? SearchNameTableCellView)?.textField?.toolTip, "alpha.rs")

        let nameCellViewNoMatch = controller.tableView(controller.tableView, viewFor: nameCol, row: 1) as? SearchNameTableCellView
        XCTAssertNotNil(nameCellViewNoMatch)
        XCTAssertEqual(nameCellViewNoMatch?.textField?.attributedStringValue.string, "beta.md")
        XCTAssertEqual(nameCellViewNoMatch?.toolTip, "beta.md")

        let pathCellView = controller.tableView(controller.tableView, viewFor: pathCol, row: 0) as? NSTableCellView
        XCTAssertEqual(pathCellView?.textField?.stringValue, "/tmp/src")
        XCTAssertEqual(pathCellView?.toolTip, "/tmp/src/alpha.rs")
        XCTAssertEqual(pathCellView?.textField?.toolTip, "/tmp/src/alpha.rs")

        let sizeCellView = controller.tableView(controller.tableView, viewFor: sizeCol, row: 2) as? NSTableCellView
        XCTAssertEqual(sizeCellView?.textField?.stringValue, "--")

        // 排序联动
        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "name", ascending: false)]
        controller.tableView(controller.tableView, sortDescriptorsDidChange: [])
        XCTAssertEqual(controller.results[0].name, "gamma_dir")
        XCTAssertEqual(controller.results[2].name, "alpha.rs")

        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "size", ascending: false)]
        controller.tableView(controller.tableView, sortDescriptorsDidChange: [])
        XCTAssertEqual(controller.results[0].name, "alpha.rs")
        XCTAssertEqual(controller.results[2].name, "gamma_dir")

        // 保留选区智能恢复
        controller.selectFirstRow()
        let selectedItem = controller.results[1]
        let targetIndex = try XCTUnwrap(controller.results.firstIndex(of: selectedItem))
        controller.tableView.selectRowIndexes(IndexSet(integer: targetIndex), byExtendingSelection: false)
        XCTAssertEqual(controller.selectedResult?.path, selectedItem.path)

        controller.displayResults(Array(sampleItems.reversed()), preserveSelection: true)
        XCTAssertEqual(controller.selectedResult?.path, selectedItem.path)

        controller.displayResults([sampleItems[0]], preserveSelection: true)
        XCTAssertNil(controller.selectedResult)

        // 代理与剪贴板/右键菜单
        let mockDelegate = MockDelegate()
        controller.delegate = mockDelegate
        controller.displayResults(sampleItems, preserveSelection: false)
        controller.selectFirstRow()
        XCTAssertEqual(controller.selectedResult?.name, "alpha.rs")
        XCTAssertEqual(mockDelegate.selectedResult?.name, "alpha.rs")

        controller.openSelected()
        XCTAssertEqual(mockDelegate.doubleClickedResult?.name, "alpha.rs")

        controller.copyFile()
        let copiedUrls = NSPasteboard.general.readObjects(forClasses: [NSURL.self], options: nil) as? [URL]
        XCTAssertEqual(copiedUrls?.first?.path, "/tmp/src/alpha.rs")
        XCTAssertEqual(NSPasteboard.general.string(forType: .string), "/tmp/src/alpha.rs")

        controller.copyPath()
        XCTAssertEqual(NSPasteboard.general.string(forType: .string), "/tmp/src/alpha.rs")

        controller.copyName()
        XCTAssertEqual(NSPasteboard.general.string(forType: .string), "alpha.rs")

        let menu = try XCTUnwrap(controller.tableView.menu)
        XCTAssertEqual(menu.items.count, 18)
        XCTAssertEqual(menu.items[0].action, #selector(controller.openSelected))
        XCTAssertTrue(menu.items[1].hasSubmenu)
        XCTAssertNotNil(menu.items[1].submenu?.delegate)
        XCTAssertEqual(menu.items[2].action, #selector(controller.quickLookSelected))
        XCTAssertEqual(menu.items[2].keyEquivalent, " ")
        XCTAssertTrue(menu.items[2].keyEquivalentModifierMask.isEmpty)
        XCTAssertEqual(menu.items[3].action, #selector(controller.revealSelected))
        XCTAssertEqual(menu.items[4].action, #selector(controller.filterByDirectorySelected))
        XCTAssertEqual(menu.items[5].action, #selector(controller.focusDirectorySelected))
        XCTAssertEqual(menu.items[6].action, #selector(controller.openInTerminalSelected))
        XCTAssertEqual(menu.items[7].action, #selector(controller.showInfoSelected))
        XCTAssertEqual(menu.items[7].keyEquivalent, "i")
        XCTAssertTrue(menu.items[8].isSeparatorItem)
        XCTAssertEqual(menu.items[9].action, #selector(controller.copyFile))
        XCTAssertEqual(menu.items[9].keyEquivalent, "c")
        XCTAssertEqual(menu.items[10].action, #selector(controller.copyPath))
        XCTAssertEqual(menu.items[11].action, #selector(controller.copyName))
        XCTAssertTrue(menu.items[12].isSeparatorItem)
        XCTAssertEqual(menu.items[13].action, #selector(controller.excludeDirectorySelected))
        XCTAssertEqual(menu.items[14].action, #selector(controller.findLargeFilesInDirectorySelected))
        XCTAssertTrue(menu.items[15].isSeparatorItem)
        XCTAssertEqual(menu.items[16].action, #selector(controller.moveToTrashSelected))
        XCTAssertEqual(menu.items[16].keyEquivalent, String(format: "%c", NSDeleteCharacter))
        XCTAssertEqual(menu.items[16].keyEquivalentModifierMask, [.command])
        XCTAssertEqual(menu.items[17].action, #selector(controller.deleteImmediatelySelected))
        XCTAssertEqual(menu.items[17].keyEquivalent, String(format: "%c", NSDeleteCharacter))
        XCTAssertEqual(menu.items[17].keyEquivalentModifierMask, [.command, .option])
        XCTAssertFalse(menu.items[17].isAlternate)
        XCTAssertTrue(menu.allowsContextMenuPlugIns)

        for item in menu.items where !item.isSeparatorItem && !item.hasSubmenu {
            XCTAssertTrue(controller.validateMenuItem(item))
        }

        // 右键菜单“在此目录查看大文件”：文件解析父目录，目录使用自身路径
        var interceptedLargeFileDirs: [String] = []
        controller.onFindLargeFilesInDirectory = { interceptedLargeFileDirs.append($0) }
        controller.selectFirstRow()
        controller.findLargeFilesInDirectorySelected()
        XCTAssertEqual(interceptedLargeFileDirs, ["/tmp/src"])

        let dirRow = try XCTUnwrap(controller.results.firstIndex(where: { $0.name == "gamma_dir" }))
        controller.tableView.selectRowIndexes(IndexSet(integer: dirRow), byExtendingSelection: false)
        controller.findLargeFilesInDirectorySelected()
        XCTAssertEqual(interceptedLargeFileDirs, ["/tmp/src", "/tmp/gamma_dir"])

        // Terminal & Reveal 单选/多选 + 路径栏点击
        var interceptedTerminalURLs: [URL] = []
        controller.openInTerminalHandler = { interceptedTerminalURLs = $0 }
        controller.selectFirstRow()
        controller.openInTerminalSelected()
        XCTAssertEqual(interceptedTerminalURLs.map(\.path), ["/tmp/src/alpha.rs"])

        controller.tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)
        controller.openInTerminalSelected()
        XCTAssertEqual(interceptedTerminalURLs.map(\.path), ["/tmp/src/alpha.rs", "/tmp/docs/beta.md"])

        var interceptedRevealURLs: [URL] = []
        controller.revealFilesHandler = { interceptedRevealURLs = $0 }
        controller.selectFirstRow()
        controller.revealSelected()
        XCTAssertEqual(interceptedRevealURLs.map(\.path), ["/tmp/src/alpha.rs"])

        controller.tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)
        controller.revealSelected()
        XCTAssertEqual(interceptedRevealURLs.map(\.path), ["/tmp/src/alpha.rs", "/tmp/docs/beta.md"])

        controller.selectFirstRow()
        controller.updateBottomPath(with: "/tmp/src/alpha.rs")
        interceptedRevealURLs.removeAll()
        if let pathBarAction = controller.pathBar.action {
            _ = controller.pathBar.target?.perform(pathBarAction, with: controller.pathBar)
        }
        XCTAssertEqual(interceptedRevealURLs.map(\.path), ["/tmp/src/alpha.rs"])

        // ⌘⌫ 等效与 moveToTrashSelected + 自愈
        let deleteEvent = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.command],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "\u{7f}",
            charactersIgnoringModifiers: "\u{7f}",
            isARepeat: false,
            keyCode: 51
        )!
        XCTAssertTrue(controller.tableView.performKeyEquivalent(with: deleteEvent))

        let interceptedTrashURLs = LockedList<URL>()
        controller.trashItemHandler = { url in
            interceptedTrashURLs.append(url)
            return url
        }
        controller.confirmTrashHandler = { _, completion in completion(true) }

        let initialCount = controller.results.count
        controller.selectFirstRow()
        controller.moveToTrashSelected()
        waitMainUntil { mockDelegate.trashCallCount == 1 }
        XCTAssertEqual(mockDelegate.trashCallCount, 1)
        XCTAssertTrue(mockDelegate.trashedPaths.contains("/tmp/src/alpha.rs"))
        XCTAssertEqual(interceptedTrashURLs.items.first?.path, "/tmp/src/alpha.rs")
        XCTAssertEqual(controller.results.count, initialCount - 1)
        XCTAssertEqual(controller.selectedResult?.name, "beta.md")

        let countBeforeStale = controller.results.count
        controller.trashItemHandler = { _ in
            throw NSError(domain: NSCocoaErrorDomain, code: NSFileNoSuchFileError, userInfo: nil)
        }
        controller.moveToTrashSelected()
        waitMainUntil { mockDelegate.trashCallCount == 2 }
        XCTAssertEqual(mockDelegate.trashCallCount, 2)
        XCTAssertEqual(controller.results.count, countBeforeStale - 1)
    }

    func testQuickLookStatusBarKeyboardNavDensityFDAAndColumnCustomization() throws {
        let controller = SearchResultsViewController()
        _ = controller.view

        let sampleItems = [
            TestFixture.searchResult(name: "alpha.rs", path: "/tmp/src/alpha.rs", extension: "rs", size: 2048, created: 100, modified: 300),
            TestFixture.searchResult(name: "beta.md", path: "/tmp/docs/beta.md", extension: "md", size: 1024, created: 100, modified: 200),
            TestFixture.searchResult(name: "gamma_dir", path: "/tmp/gamma_dir", isDir: true, size: 0, created: 100, modified: 100),
        ]
        let menu = try XCTUnwrap(controller.tableView.menu)

        controller.displayResults([], preserveSelection: false)
        XCTAssertFalse(controller.acceptsPreviewPanelControl(nil))
        XCTAssertEqual(controller.numberOfPreviewItems(in: nil), 0)
        for item in menu.items where !item.isSeparatorItem {
            XCTAssertFalse(controller.validateMenuItem(item))
        }

        controller.displayResults(sampleItems, preserveSelection: false)
        controller.selectFirstRow()
        XCTAssertTrue(controller.acceptsPreviewPanelControl(nil))
        XCTAssertEqual(controller.numberOfPreviewItems(in: nil), 1)
        let previewItem = controller.previewPanel(nil, previewItemAt: 0)
        XCTAssertEqual((previewItem as? NSURL)?.path, "/tmp/src/alpha.rs")
        XCTAssertEqual(controller.previewPanel(nil, sourceFrameOnScreenFor: previewItem), NSRect.zero)

        // 底栏状态与临时气泡
        controller.updateBottomPath(with: "/tmp/src/alpha.rs")
        XCTAssertEqual(controller.pathBar.url?.path, "/tmp/src/alpha.rs")
        XCTAssertEqual(controller.pathBar.toolTip, "/tmp/src/alpha.rs")
        controller.updateBottomPath(with: nil)
        XCTAssertNil(controller.pathBar.url)
        XCTAssertNil(controller.pathBar.toolTip)

        controller.updateStatusText("已匹配 10 项")
        XCTAssertEqual(controller.statusLabel.stringValue, "已匹配 10 项")
        controller.updateStatusText("已索引 100 个文件")
        XCTAssertEqual(controller.statusLabel.stringValue, "已索引 100 个文件")

        controller.notifyBackgroundIndexingActive()
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.backgroundRefresh"))
        XCTAssertEqual(controller.statusLabel.textColor, NSColor.controlAccentColor)
        XCTAssertFalse(controller.statusFeedbackCapsule.isHidden)
        XCTAssertTrue(controller.statusFeedbackCapsule.isSpinning)
        XCTAssertEqual(controller.statusFeedbackCapsule.label.stringValue, L("search.backgroundRefresh"))

        controller.updateStatusText("已索引 200 个文件")
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.backgroundRefresh"))

        controller.cancelTemporaryStatus()
        XCTAssertEqual(controller.statusLabel.stringValue, "已索引 200 个文件")
        XCTAssertEqual(controller.statusLabel.textColor, NSColor.secondaryLabelColor)
        XCTAssertTrue(controller.statusFeedbackCapsule.isHidden)
        XCTAssertFalse(controller.statusFeedbackCapsule.isSpinning)

        controller.setInlineProgressVisible(true)
        XCTAssertFalse(controller.inlineProgressIndicator.isHidden)
        controller.setInlineProgressVisible(false)
        XCTAssertTrue(controller.inlineProgressIndicator.isHidden)

        controller.setRebuildEnabled(true)
        XCTAssertTrue(controller.rebuildButton.isEnabled)
        controller.setRebuildSpinning(true)
        XCTAssertNotNil(controller.rebuildButton.layer?.animation(forKey: "spin"))
        controller.setRebuildSpinning(false)
        XCTAssertNil(controller.rebuildButton.layer?.animation(forKey: "spin"))

        let mockRebuildDelegate = MockDelegate()
        controller.delegate = mockRebuildDelegate
        controller.rebuildButton.sendAction(controller.rebuildButton.action!, to: controller.rebuildButton.target)
        XCTAssertEqual(mockRebuildDelegate.rebuildCallCount, 1)

        // 键盘导航与首行上移回调
        let navDelegate = MockDelegate()
        controller.delegate = navDelegate
        controller.displayResults([], preserveSelection: false)
        XCTAssertFalse(controller.focusResults())

        controller.displayResults(sampleItems, preserveSelection: false)
        XCTAssertTrue(controller.focusResults(row: 1))
        XCTAssertEqual(controller.tableView.selectedRow, 1)

        let upArrowEvent = NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{F700}", charactersIgnoringModifiers: "\u{F700}", isARepeat: false, keyCode: 126
        )!
        controller.tableView.keyDown(with: upArrowEvent)
        XCTAssertEqual(controller.tableView.selectedRow, 0)
        XCTAssertEqual(navDelegate.focusSearchFieldCallCount, 0)

        controller.tableView.keyDown(with: upArrowEvent)
        XCTAssertEqual(controller.tableView.selectedRow, 0)
        XCTAssertEqual(navDelegate.focusSearchFieldCallCount, 1)

        let cmdUpArrowEvent = NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{F700}", charactersIgnoringModifiers: "\u{F700}", isARepeat: false, keyCode: 126
        )!
        controller.tableView.keyDown(with: cmdUpArrowEvent)
        XCTAssertEqual(navDelegate.focusSearchFieldCallCount, 1)

        let shiftUpArrowEvent = NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [.shift], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{F700}", charactersIgnoringModifiers: "\u{F700}", isARepeat: false, keyCode: 126
        )!
        controller.tableView.keyDown(with: shiftUpArrowEvent)
        XCTAssertEqual(navDelegate.focusSearchFieldCallCount, 1)

        // 密度模型
        controller.applyFontSize(CGFloat(TableDensity.compact.rawValue))
        XCTAssertEqual(controller.currentFontSize, 11)
        XCTAssertEqual(controller.tableView.rowHeight, 21)
        XCTAssertEqual(controller.currentIconSize, 14)

        controller.applyFontSize(CGFloat(TableDensity.comfortable.rawValue))
        XCTAssertEqual(controller.currentFontSize, 15)
        XCTAssertEqual(controller.tableView.rowHeight, 27)
        XCTAssertEqual(controller.currentIconSize, 18)

        controller.applyFontSize(CGFloat(TableDensity.large.rawValue))
        XCTAssertEqual(controller.currentFontSize, 17)
        XCTAssertEqual(controller.tableView.rowHeight, 30)
        XCTAssertEqual(controller.currentIconSize, 20)

        controller.applyFontSize(CGFloat(TableDensity.standard.rawValue))
        XCTAssertEqual(controller.currentFontSize, 13)
        XCTAssertEqual(controller.tableView.rowHeight, 24)
        XCTAssertEqual(controller.currentIconSize, 16)

        // FDA 与路径栏互斥
        controller.updateFDAStatus(hasFDA: false)
        controller.updateBottomPath(with: nil)
        XCTAssertFalse(controller.fdaHintButton.isHidden)
        XCTAssertTrue(controller.pathBar.isHidden)

        controller.updateBottomPath(with: "/System/Library/CoreServices/Finder.app")
        XCTAssertFalse(controller.pathBar.isHidden)
        XCTAssertTrue(controller.fdaHintButton.isHidden)

        controller.updateBottomPath(with: nil)
        XCTAssertFalse(controller.fdaHintButton.isHidden)
        XCTAssertTrue(controller.pathBar.isHidden)

        controller.updateFDAStatus(hasFDA: true)
        XCTAssertTrue(controller.fdaHintButton.isHidden)
        XCTAssertFalse(controller.pathBar.isHidden)

        var fdaGuideTriggered = false
        controller.onOpenFDAGuide = { fdaGuideTriggered = true }
        if let action = controller.fdaHintButton.action {
            _ = controller.fdaHintButton.target?.perform(action, with: controller.fdaHintButton)
        }
        XCTAssertTrue(fdaGuideTriggered)

        // 列拖拽重排与末列对齐
        let modifiedCol = try XCTUnwrap(controller.tableView.tableColumns.first { $0.identifier == .columnModified })
        let testSizeCol = try XCTUnwrap(controller.tableView.tableColumns.first { $0.identifier == .columnSize })
        let testPathCol = try XCTUnwrap(controller.tableView.tableColumns.first { $0.identifier == .columnPath })

        XCTAssertEqual(controller.tableView.tableColumns.last(where: { !$0.isHidden })?.identifier, .columnSize)
        XCTAssertEqual(testSizeCol.headerCell.alignment, .right)
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: testSizeCol, row: 0) as? NSTableCellView)?.textField?.alignment, .right)
        XCTAssertEqual(modifiedCol.headerCell.alignment, .left)
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: modifiedCol, row: 0) as? NSTableCellView)?.textField?.alignment, .left)

        let oldSizeIndex = controller.tableView.column(withIdentifier: .columnSize)
        controller.tableView.moveColumn(oldSizeIndex, toColumn: 1)
        controller.tableViewColumnDidMove(Notification(
            name: NSTableView.columnDidMoveNotification,
            object: controller.tableView,
            userInfo: ["NSOldColumn": oldSizeIndex, "NSNewColumn": 1]
        ))
        XCTAssertEqual(controller.tableView.tableColumns.last(where: { !$0.isHidden })?.identifier, .columnModified)
        XCTAssertEqual(testSizeCol.headerCell.alignment, .left)
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: testSizeCol, row: 0) as? NSTableCellView)?.textField?.alignment, .left)
        XCTAssertEqual(modifiedCol.headerCell.alignment, .right)
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: modifiedCol, row: 0) as? NSTableCellView)?.textField?.alignment, .right)

        let oldPathIndex = controller.tableView.column(withIdentifier: .columnPath)
        let targetLastIndex = controller.tableView.tableColumns.count - 1
        controller.tableView.moveColumn(oldPathIndex, toColumn: targetLastIndex)
        controller.tableViewColumnDidMove(Notification(
            name: NSTableView.columnDidMoveNotification,
            object: controller.tableView,
            userInfo: ["NSOldColumn": oldPathIndex, "NSNewColumn": targetLastIndex]
        ))
        XCTAssertEqual(controller.tableView.tableColumns.last(where: { !$0.isHidden })?.identifier, .columnPath)
        XCTAssertEqual(testPathCol.headerCell.alignment, .left)
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: testPathCol, row: 0) as? NSTableCellView)?.textField?.alignment, .left)
        XCTAssertEqual(modifiedCol.headerCell.alignment, .left)

        // 自定义列显隐、持久化与创建日期/扩展名列渲染排序
        controller.resetColumnsToDefault()
        XCTAssertEqual(
            controller.tableView.tableColumns.filter { !$0.isHidden }.map(\.identifier),
            [.columnName, .columnPath, .columnModified, .columnSize]
        )

        controller.setColumnHidden(true, for: .columnName)
        XCTAssertEqual(controller.tableView.tableColumns.first { $0.identifier == .columnName }?.isHidden, false)

        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "size", ascending: false)]
        controller.setColumnHidden(false, for: .columnCreated)
        controller.setColumnHidden(false, for: .columnExtension)
        controller.setColumnHidden(true, for: .columnSize)
        XCTAssertTrue(controller.tableView.sortDescriptors.isEmpty)
        let savedHidden = Set(UserDefaults.standard.stringArray(forKey: SearchResultsViewController.hiddenColumnsDefaultsKey) ?? [])
        XCTAssertEqual(savedHidden, Set([NSUserInterfaceItemIdentifier.columnSize.rawValue]))

        controller.setColumnHidden(true, for: .columnExtension)
        let createdCol = try XCTUnwrap(controller.tableView.tableColumns.first { $0.identifier == .columnCreated })
        let extensionCol = try XCTUnwrap(controller.tableView.tableColumns.first { $0.identifier == .columnExtension })
        XCTAssertEqual(createdCol.headerCell.alignment, .right)

        controller.setColumnHidden(false, for: .columnExtension)
        let colItems = [
            TestFixture.searchResult(name: "folder_a", path: "/tmp/folder_a", isDir: true, size: 0, created: 0, modified: 100),
            TestFixture.searchResult(name: "report.pdf", path: "/tmp/report.pdf", extension: "pdf", size: 100, created: 1_700_000_200, modified: 200),
            TestFixture.searchResult(name: "README", path: "/tmp/README", extension: "", size: 50, created: 1_700_000_100, modified: 150),
            TestFixture.searchResult(name: "app.Swift", path: "/tmp/app.Swift", extension: "Swift", size: 300, created: 1_700_000_300, modified: 300),
        ]
        controller.displayResults(colItems, preserveSelection: false)
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: createdCol, row: 0) as? NSTableCellView)?.textField?.stringValue, "--")
        let validCreatedText = (controller.tableView(controller.tableView, viewFor: createdCol, row: 1) as? NSTableCellView)?.textField?.stringValue ?? ""
        XCTAssertTrue(validCreatedText != "--" && !validCreatedText.isEmpty)
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: extensionCol, row: 0) as? NSTableCellView)?.textField?.stringValue, "--")
        XCTAssertEqual((controller.tableView(controller.tableView, viewFor: extensionCol, row: 1) as? NSTableCellView)?.textField?.stringValue, "pdf")

        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "created", ascending: true)]
        controller.tableView(controller.tableView, sortDescriptorsDidChange: [])
        XCTAssertEqual(controller.results.map(\.created), [0, 1_700_000_100, 1_700_000_200, 1_700_000_300])

        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "extension", ascending: true)]
        controller.tableView(controller.tableView, sortDescriptorsDidChange: [])
        XCTAssertEqual(Array(controller.results.prefix(2).map(\.name)), ["report.pdf", "app.Swift"])

        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "extension", ascending: false)]
        controller.tableView(controller.tableView, sortDescriptorsDidChange: [])
        XCTAssertEqual(Array(controller.results.prefix(2).map(\.name)), ["app.Swift", "report.pdf"])

        XCTAssertTrue(controller.savedHeaderView === controller.tableView.headerView)
        let headerMenu = try XCTUnwrap(controller.tableView.headerView?.menu)
        headerMenu.delegate?.menuNeedsUpdate?(headerMenu)
        XCTAssertEqual(headerMenu.items.count, 8)
        XCTAssertEqual(headerMenu.items[0].state, .on)
        XCTAssertFalse(headerMenu.items[0].isEnabled)
    }

    @MainActor
    func testOfflineBlockingDynamicDegradationAndIdleEmpty() throws {
        let controller = SearchResultsViewController()
        _ = controller.view

        let testNameCol = try XCTUnwrap(controller.tableView.tableColumns.first { $0.identifier == .columnName })
        let testPathCol = try XCTUnwrap(controller.tableView.tableColumns.first { $0.identifier == .columnPath })

        var workspaceIconCalls: [String] = []
        controller.workspaceIconProvider = { path in
            workspaceIconCalls.append(path)
            return NSImage()
        }
        let offlineDelegate = MockDelegate()
        controller.delegate = offlineDelegate
        var offlineRevealCalls = 0
        var offlineTerminalCalls = 0
        let offlineTrashCalls = LockedCounter()
        controller.revealFilesHandler = { _ in offlineRevealCalls += 1 }
        controller.openInTerminalHandler = { _ in offlineTerminalCalls += 1 }
        controller.trashItemHandler = { url in
            offlineTrashCalls.increment()
            return url
        }

        let offlineItem = TestFixture.searchResult(
            name: "budget.xlsx",
            path: "/Volumes/OfflineNAS/finance/budget.xlsx",
            extension: "xlsx",
            size: 4096,
            created: 1000,
            modified: 2000,
            isOffline: true,
            volumeName: "OfflineNAS"
        )
        let onlineItem = TestFixture.searchResult(
            name: "notes.txt",
            path: "/tmp/local_notes.txt",
            extension: "txt",
            size: 128,
            created: 1000,
            modified: 2000,
            isOffline: false,
            volumeName: nil
        )
        controller.displayResults([offlineItem, onlineItem], preserveSelection: false)
        controller.updateStatusText("2 items")

        let offlineNameCell = controller.tableView(controller.tableView, viewFor: testNameCol, row: 0) as? SearchNameTableCellView
        let offlinePathCell = controller.tableView(controller.tableView, viewFor: testPathCol, row: 0) as? SearchPathTableCellView
        XCTAssertFalse(workspaceIconCalls.contains(offlineItem.path))
        XCTAssertEqual(offlineNameCell?.textField?.alphaValue, 1.0)
        XCTAssertNotEqual(offlineNameCell?.textField?.textColor, .labelColor)
        XCTAssertTrue(offlinePathCell?.textField?.stringValue.contains(L("search.result.offline")) == true)

        let onlineNameCell = controller.tableView(controller.tableView, viewFor: testNameCol, row: 1) as? SearchNameTableCellView
        let onlinePathCell = controller.tableView(controller.tableView, viewFor: testPathCol, row: 1) as? SearchPathTableCellView
        XCTAssertEqual(onlineNameCell?.textField?.alphaValue, 1.0)
        XCTAssertFalse(onlinePathCell?.textField?.stringValue.contains(L("search.result.offline")) == true)

        XCTAssertNil(controller.tableView(controller.tableView, pasteboardWriterForRow: 0))
        XCTAssertNotNil(controller.tableView(controller.tableView, pasteboardWriterForRow: 1))

        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        XCTAssertFalse(controller.acceptsPreviewPanelControl(QLPreviewPanel.shared()))
        XCTAssertEqual(controller.numberOfPreviewItems(in: QLPreviewPanel.shared()), 0)

        controller.openSelected()
        controller.revealSelected()
        controller.openInTerminalSelected()
        controller.quickLookSelected()
        controller.showInfoSelected()
        controller.copyFile()
        controller.moveToTrashSelected()

        XCTAssertEqual(offlineDelegate.doubleClickCallCount, 0)
        XCTAssertEqual(offlineRevealCalls, 0)
        XCTAssertEqual(offlineTerminalCalls, 0)
        XCTAssertEqual(offlineTrashCalls.value, 0)
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.offline.actionBlocked"))

        var offlineFindLargeFilesCalls = 0
        controller.onFindLargeFilesInDirectory = { _ in offlineFindLargeFilesCalls += 1 }
        controller.findLargeFilesInDirectorySelected()
        XCTAssertEqual(offlineFindLargeFilesCalls, 0)

        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Open", action: #selector(SearchResultsViewController.openSelected(_:)), keyEquivalent: "")))
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Reveal", action: #selector(SearchResultsViewController.revealSelected(_:)), keyEquivalent: "")))
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Copy File", action: #selector(SearchResultsViewController.copyFile(_:)), keyEquivalent: "")))
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Trash", action: #selector(SearchResultsViewController.moveToTrashSelected(_:)), keyEquivalent: "")))
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Find Large Files", action: #selector(SearchResultsViewController.findLargeFilesInDirectorySelected(_:)), keyEquivalent: "")))
        XCTAssertTrue(controller.validateMenuItem(NSMenuItem(title: "Copy Path", action: #selector(SearchResultsViewController.copyPath(_:)), keyEquivalent: "")))
        XCTAssertTrue(controller.validateMenuItem(NSMenuItem(title: "Copy Name", action: #selector(SearchResultsViewController.copyName(_:)), keyEquivalent: "")))

        let offlineBreadcrumbReveal = NSMenuItem(title: "Reveal", action: NSSelectorFromString("breadcrumbRevealInFinder:"), keyEquivalent: "")
        offlineBreadcrumbReveal.representedObject = URL(fileURLWithPath: "/Volumes/OfflineNAS/finance")
        XCTAssertFalse(controller.validateMenuItem(offlineBreadcrumbReveal))

        XCTAssertNil(controller.validRequestor(forSendType: NSPasteboard.PasteboardType("NSFilenamesPboardType"), returnType: nil))

        controller.copyPath()
        XCTAssertEqual(NSPasteboard.general.string(forType: .string), offlineItem.path)
        controller.copyName()
        XCTAssertEqual(NSPasteboard.general.string(forType: .string), offlineItem.name)
        controller.cancelTemporaryStatus()
        XCTAssertEqual(controller.statusLabel.stringValue, "2 items")

        controller.updateBottomPath(with: offlineItem.path)
        XCTAssertTrue(controller.pathBar.isOfflinePathMode)
        XCTAssertNil(controller.pathBar.url)

        let rootBreadcrumbReveal = NSMenuItem(title: "Reveal Root", action: NSSelectorFromString("breadcrumbRevealInFinder:"), keyEquivalent: "")
        rootBreadcrumbReveal.representedObject = URL(fileURLWithPath: "/")
        XCTAssertFalse(controller.validateMenuItem(rootBreadcrumbReveal))
        XCTAssertFalse(controller.isPathOffline("/"))
        XCTAssertFalse(controller.isPathOffline("/Volumes"))

        controller.tableView.selectRowIndexes(IndexSet(integer: 1), byExtendingSelection: false)
        controller.updateBottomPath(with: onlineItem.path)
        XCTAssertFalse(controller.pathBar.isOfflinePathMode)
        XCTAssertTrue(controller.validateMenuItem(rootBreadcrumbReveal))

        var excludedPaths: [String] = []
        controller.onExcludeDirectory = { excludedPaths.append($0) }
        let offlineDirItem = TestFixture.searchResult(name: "docs", path: "/Volumes/OfflineNAS/docs", isDir: true, created: 1000, modified: 2000, isOffline: true, volumeName: "OfflineNAS")
        let offlineFileInRoot = TestFixture.searchResult(name: "readme.md", path: "/Volumes/OfflineNAS/readme.md", extension: "md", size: 512, created: 1000, modified: 2000, isOffline: true, volumeName: "OfflineNAS")
        controller.displayResults([offlineDirItem, offlineFileInRoot, onlineItem], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        controller.excludeDirectorySelected()
        XCTAssertEqual(excludedPaths.last, "/Volumes/OfflineNAS/docs")

        controller.tableView.selectRowIndexes(IndexSet(integer: 1), byExtendingSelection: false)
        controller.excludeDirectorySelected()
        XCTAssertEqual(excludedPaths.last, "/Volumes/OfflineNAS")

        // 混合选区全链路拦截
        controller.displayResults([offlineItem, onlineItem], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)
        controller.openSelected()
        controller.revealSelected()
        controller.openInTerminalSelected()
        controller.quickLookSelected()
        controller.showInfoSelected()
        controller.copyFile()
        controller.moveToTrashSelected()
        let fakeOpenWithItem = NSMenuItem(title: "TextEdit", action: #selector(SearchResultsViewController.openWithApp(_:)), keyEquivalent: "")
        fakeOpenWithItem.representedObject = URL(fileURLWithPath: "/System/Applications/TextEdit.app")
        controller.openWithApp(fakeOpenWithItem)
        controller.chooseOtherAppToOpen()

        XCTAssertEqual(offlineDelegate.doubleClickCallCount, 0)
        XCTAssertEqual(offlineRevealCalls, 0)
        XCTAssertEqual(offlineTerminalCalls, 0)
        XCTAssertEqual(offlineTrashCalls.value, 0)
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.offline.actionBlocked"))
        XCTAssertFalse(controller.acceptsPreviewPanelControl(QLPreviewPanel.shared()))
        XCTAssertEqual(controller.numberOfPreviewItems(in: QLPreviewPanel.shared()), 0)
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Open", action: #selector(SearchResultsViewController.openSelected(_:)), keyEquivalent: "")))
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Terminal", action: #selector(SearchResultsViewController.openInTerminalSelected(_:)), keyEquivalent: "")))
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(title: "Open With", action: #selector(SearchResultsViewController.openWithApp(_:)), keyEquivalent: "")))
        controller.cancelTemporaryStatus()

        // 动态离线降级与即时重绘
        workspaceIconCalls.removeAll()
        var dynamicOfflineEnabled = false
        controller.isPathOfflineHandler = { path in
            dynamicOfflineEnabled && path.hasPrefix("/Volumes/DisconnectedDisk")
        }
        let dynamicallyOffline = TestFixture.searchResult(name: "archive.tar", path: "/Volumes/DisconnectedDisk/archive.tar", extension: "tar", size: 512, created: 1000, modified: 2000)
        controller.displayResults([dynamicallyOffline], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        XCTAssertNotNil(controller.tableView(controller.tableView, pasteboardWriterForRow: 0))

        dynamicOfflineEnabled = true
        controller.refreshOfflineStates()
        let refreshedPathCell = controller.tableView(controller.tableView, viewFor: testPathCol, row: 0) as? SearchPathTableCellView
        XCTAssertTrue(refreshedPathCell?.textField?.stringValue.contains(L("search.result.offline")) == true)
        XCTAssertFalse(workspaceIconCalls.contains(dynamicallyOffline.path))
        XCTAssertNil(controller.tableView(controller.tableView, pasteboardWriterForRow: 0))
        XCTAssertTrue(controller.pathBar.isOfflinePathMode)

        // 自动预选首行、纯内存图标、O(1) 底栏更新、文本编辑态 ⌘⌫ 保护
        workspaceIconCalls.removeAll()
        controller.isPathOfflineHandler = nil
        let autoSelectDelegate = MockDelegate()
        controller.delegate = autoSelectDelegate
        let localCodeItem = TestFixture.searchResult(name: "engine.swift", path: "/tmp/project/engine.swift", extension: "swift", size: 2048, created: 1000, modified: 2000)
        let localDocItem = TestFixture.searchResult(name: "guide.md", path: "/tmp/project/guide.md", extension: "md", size: 512, created: 1000, modified: 1900)
        controller.displayResults([localCodeItem, localDocItem], preserveSelection: false, autoSelectFirstRow: true)
        XCTAssertEqual(controller.tableView.selectedRow, 0)
        XCTAssertEqual(autoSelectDelegate.selectedResult?.path, localCodeItem.path)

        _ = controller.tableView(controller.tableView, viewFor: testNameCol, row: 0)
        XCTAssertFalse(workspaceIconCalls.contains(localCodeItem.path))

        controller.updateBottomPath(for: localCodeItem)
        XCTAssertEqual(controller.pathBar.url?.path, localCodeItem.path)
        XCTAssertEqual(controller.pathBar.alphaValue, 1.0)
        controller.updateBottomPath(for: offlineItem)
        XCTAssertTrue(controller.pathBar.isOfflinePathMode)
        XCTAssertNil(controller.pathBar.url)
        XCTAssertLessThan(controller.pathBar.alphaValue, 1.0)
        XCTAssertEqual(controller.pathBar.pathItems.map(\.title), ["OfflineNAS", "finance", "budget.xlsx"])
        XCTAssertEqual(
            controller.pathBar.offlineComponentURLs.map(\.path),
            ["/Volumes/OfflineNAS", "/Volumes/OfflineNAS/finance", "/Volumes/OfflineNAS/finance/budget.xlsx"]
        )
        XCTAssertTrue(controller.pathBar.pathItems.allSatisfy { ($0.image?.isTemplate == false) && (($0.image?.size.width ?? 0) > 0) })
        controller.updateBottomPath(for: localCodeItem)
        XCTAssertEqual(controller.pathBar.alphaValue, 1.0)

        let hostWin = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 400, height: 300),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        hostWin.isReleasedWhenClosed = false
        let textEditor = NSTextView(frame: NSRect(x: 0, y: 0, width: 200, height: 30))
        hostWin.contentView?.addSubview(controller.view)
        hostWin.contentView?.addSubview(textEditor)
        hostWin.makeFirstResponder(textEditor)
        let deleteEvent = NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{7f}", charactersIgnoringModifiers: "\u{7f}", isARepeat: false, keyCode: 51
        )!
        XCTAssertFalse(controller.tableView.performKeyEquivalent(with: deleteEvent))

        // idleEmpty 判定、语法速查卡片、最近搜索胶囊与无结果行动卡片
        XCTAssertTrue(SearchResultsViewController.shouldShowIdleEmptyState(hideWhenEmpty: true, query: "   ", isFilterUnconstrained: true, hasActiveDirectory: false, isIndexingIdle: true))
        XCTAssertFalse(SearchResultsViewController.shouldShowIdleEmptyState(hideWhenEmpty: false, query: "", isFilterUnconstrained: true, hasActiveDirectory: false, isIndexingIdle: true))
        XCTAssertFalse(SearchResultsViewController.shouldShowIdleEmptyState(hideWhenEmpty: true, query: "", isFilterUnconstrained: false, hasActiveDirectory: false, isIndexingIdle: true))
        XCTAssertFalse(SearchResultsViewController.shouldShowIdleEmptyState(hideWhenEmpty: true, query: "", isFilterUnconstrained: true, hasActiveDirectory: true, isIndexingIdle: true))

        controller.displayResults([], preserveSelection: false)
        controller.emptyState = .idleEmpty
        XCTAssertFalse(controller.emptyStateContainer.isHidden)
        XCTAssertEqual(controller.emptyTitleLabel.stringValue, L("search.empty.idle.title"))
        XCTAssertFalse(controller.emptySubtitleLabel.isHidden)
        XCTAssertEqual(controller.emptySubtitleLabel.stringValue, L("search.empty.idle.subtitle"))
        XCTAssertFalse(controller.emptySyntaxSection.isHidden)
        XCTAssertEqual(controller.syntaxTipButtons.count, 6)
        XCTAssertTrue(controller.emptyRecentSection.isHidden)
        XCTAssertNil(controller.tableView.headerView)

        controller.updateRecentSearches(["项目计划.pdf", "设计稿.sketch", "会议记录.docx", "q4_budget.xlsx", "架构图.png", "第六条应被截断"])
        XCTAssertFalse(controller.emptyRecentSection.isHidden)
        XCTAssertEqual(controller.recentSearchChips.count, 5)
        var selectedRecent: String?
        var removedRecent: String?
        var clearRecentCount = 0
        controller.onSelectRecentSearch = { selectedRecent = $0 }
        controller.onRemoveRecentSearch = { removedRecent = $0 }
        controller.onClearRecentSearches = { clearRecentCount += 1 }
        let chip = controller.recentSearchChips[1]
        let sizeBeforeHover = chip.fittingSize
        XCTAssertFalse(chip.isRemoveIconActive)
        chip.setHoveredForTesting(true)
        XCTAssertTrue(chip.isRemoveIconActive)
        XCTAssertEqual(chip.fittingSize, sizeBeforeHover)
        chip.setHoveredForTesting(false)
        XCTAssertFalse(chip.isRemoveIconActive)
        XCTAssertEqual(chip.fittingSize, sizeBeforeHover)
        chip.simulateClick()
        XCTAssertEqual(selectedRecent, "设计稿.sketch")
        selectedRecent = nil
        chip.simulateRemove()
        XCTAssertEqual(removedRecent, "设计稿.sketch")
        XCTAssertNil(selectedRecent)
        XCTAssertTrue(controller.recentSearchChips[0].accessibilityPerformPress())
        XCTAssertEqual(selectedRecent, "项目计划.pdf")
        controller.triggerClearRecentSearchesForTesting()
        XCTAssertEqual(clearRecentCount, 1)
        controller.updateRecentSearches([])
        XCTAssertTrue(controller.emptyRecentSection.isHidden)

        var selectedExample: String?
        controller.onSelectSyntaxExample = { selectedExample = $0 }
        let extTipButton = try XCTUnwrap(controller.syntaxTipButtons.first { $0.syntaxExample == "ext:pdf,docx" })
        extTipButton.simulateClick()
        XCTAssertEqual(selectedExample, "ext:pdf,docx")
        selectedExample = nil
        XCTAssertTrue(extTipButton.accessibilityPerformPress())
        XCTAssertEqual(selectedExample, "ext:pdf,docx")

        controller.updateEmptyContext(query: "dsafas", isFuzzyActive: false, isMatchPathActive: false)
        controller.emptyState = .noMatches
        XCTAssertTrue(controller.emptySyntaxSection.isHidden)
        XCTAssertTrue(controller.emptyRecentSection.isHidden)
        XCTAssertTrue(controller.tableView.headerView === controller.savedHeaderView)
        XCTAssertNotNil(controller.tableView.headerView?.menu)
        XCTAssertEqual(controller.emptySubtitleLabel.stringValue, String(format: L("search.empty.subtitleWithQuery"), "dsafas"))
        XCTAssertFalse(controller.emptyNoMatchActionsGrid.isHidden)
        XCTAssertEqual(controller.noMatchActionCards.count, 4)

        var enableMatchPathCalls = 0
        var enableFuzzyCalls = 0
        var openFilterCalls = 0
        var openIndexCalls = 0
        controller.onEnableMatchPath = { enableMatchPathCalls += 1 }
        controller.onEnableFuzzyMode = { enableFuzzyCalls += 1 }
        controller.onOpenFilterPopover = { openFilterCalls += 1 }
        controller.onManageIndexRules = { openIndexCalls += 1 }

        controller.noMatchActionCards[0].simulateClick()
        controller.noMatchActionCards[1].simulateClick()
        controller.noMatchActionCards[2].simulateClick()
        controller.noMatchActionCards[3].simulateClick()
        XCTAssertEqual(enableMatchPathCalls, 1)
        XCTAssertEqual(enableFuzzyCalls, 1)
        XCTAssertEqual(openFilterCalls, 1)
        XCTAssertEqual(openIndexCalls, 1)

        // 仅 MatchPath 激活时卡片 0 禁用、卡片 1 可用
        controller.updateEmptyContext(query: "dsafas", isFuzzyActive: false, isMatchPathActive: true)
        XCTAssertFalse(controller.noMatchActionCards[0].isCardEnabled)
        XCTAssertFalse(controller.noMatchActionCards[0].accessibilityPerformPress())
        controller.noMatchActionCards[0].simulateClick()
        XCTAssertEqual(enableMatchPathCalls, 1)
        XCTAssertTrue(controller.noMatchActionCards[1].isCardEnabled)

        // Fuzzy 激活时，即使 MatchPath 原本也开启（处于暂停态），卡片 0 仍可点击以切回自动并启用完整路径，卡片 1 禁用
        controller.updateEmptyContext(query: "dsafas", isFuzzyActive: true, isMatchPathActive: true)
        XCTAssertTrue(controller.noMatchActionCards[0].isCardEnabled)
        XCTAssertFalse(controller.noMatchActionCards[1].isCardEnabled)
        XCTAssertFalse(controller.noMatchActionCards[1].accessibilityPerformPress())
        controller.noMatchActionCards[1].simulateClick()
        XCTAssertEqual(enableFuzzyCalls, 1)
        controller.noMatchActionCards[0].simulateClick()
        XCTAssertEqual(enableMatchPathCalls, 2)
    }

    func testShowInfoErrorHandlingAndEntitlementInvariants() throws {
        let controller = SearchResultsViewController()
        _ = controller.view

        let infoTmpFile = "/tmp/lokii-getinfo-test-\(UUID().uuidString).txt"
        FileManager.default.createFile(atPath: infoTmpFile, contents: Data("ok".utf8))
        defer { try? FileManager.default.removeItem(atPath: infoTmpFile) }

        let missingResult = TestFixture.searchResult(
            name: "missing.txt",
            path: "/tmp/lokii-getinfo-missing-\(UUID().uuidString).txt",
            extension: "txt",
            size: 1
        )
        controller.displayResults([missingResult], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        XCTAssertEqual(controller.selectedResults.count, 1)
        controller.showInfoSelected(nil)
        waitMainUntil { controller.statusLabel.stringValue == L("search.getInfo.notFound") }
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.getInfo.notFound"))

        let existingResult = TestFixture.searchResult(name: "present.txt", path: infoTmpFile, extension: "txt", size: 2)
        controller.displayResults([existingResult], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)

        var automationPromptCount = 0
        var scriptExecutorCalls = 0
        controller.automationPermissionDeniedHandler = { automationPromptCount += 1 }

        controller.cancelTemporaryStatus()
        controller.statusLabel.stringValue = ""
        controller.appleScriptExecutor = { _ in
            DispatchQueue.main.async { scriptExecutorCalls += 1 }
            return .init(succeeded: false, errorNumber: -128, errorMessage: "User canceled.")
        }
        controller.showInfoSelected(nil)
        waitMainUntil { scriptExecutorCalls == 1 }
        CFRunLoopRunInMode(.defaultMode, 0.05, true)
        XCTAssertEqual(scriptExecutorCalls, 1)
        XCTAssertEqual(automationPromptCount, 0)
        XCTAssertEqual(controller.statusLabel.stringValue, "")

        controller.appleScriptExecutor = { _ in
            .init(succeeded: false, errorNumber: -1743, errorMessage: "Not authorized to send Apple events to Finder.")
        }
        controller.showInfoSelected(nil)
        waitMainUntil { automationPromptCount == 1 && controller.statusLabel.stringValue == L("search.getInfo.automationDenied.title") }
        XCTAssertEqual(automationPromptCount, 1)
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.getInfo.automationDenied.title"))
        XCTAssertTrue(SearchResultsViewController.automationPrivacySettingsURLs.allSatisfy { $0.contains("Privacy_Automation") })

        controller.cancelTemporaryStatus()
        controller.statusLabel.stringValue = ""
        controller.appleScriptExecutor = { _ in
            .init(succeeded: false, errorNumber: -1000, errorMessage: nil)
        }
        controller.showInfoSelected(nil)
        waitMainUntil { controller.statusLabel.stringValue == L("search.getInfo.failed") }
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.getInfo.failed"))

        controller.cancelTemporaryStatus()
        controller.statusLabel.stringValue = ""
        controller.appleScriptExecutor = { _ in
            .init(succeeded: false, errorNumber: -1000, errorMessage: "  \n\t ")
        }
        controller.showInfoSelected(nil)
        waitMainUntil { controller.statusLabel.stringValue == L("search.getInfo.failed") }
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.getInfo.failed"))

        let searchResultsSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii/Results")
        XCTAssertTrue(
            searchResultsSource.contains("NSApp.activate(ignoringOtherApps: true)")
                && !searchResultsSource.contains("NSApp.activate()")
        )

        let projectYmlSource = try TestFixture.readRepoFile("Lokii/project.yml")
        XCTAssertTrue(projectYmlSource.contains("com.apple.security.automation.apple-events: true"))
    }

    func testPackageBundleDetectionAndAdaptiveCloudBadges() {
        XCTAssertTrue(SearchResultsViewController.isPackageBundle(path: "/Users/dev/Documents/Q4.pages"))
        XCTAssertTrue(SearchResultsViewController.isPackageBundle(path: "/Users/dev/Documents/Deck.KEY"))
        XCTAssertTrue(SearchResultsViewController.isPackageBundle(path: "/Users/dev/Pictures/Photos.photoslibrary"))
        XCTAssertFalse(SearchResultsViewController.isPackageBundle(path: "/Users/dev/Documents/PlainFolder"))
        XCTAssertFalse(SearchResultsViewController.isPackageBundle(path: "/Users/dev/Documents/report.pdf"))

        XCTAssertEqual(
            SearchResultsViewController.cloudBadgeKind(for: "/Users/dev/Library/Mobile Documents/com~apple~CloudDocs/Notes.pages"),
            .icloud
        )
        XCTAssertEqual(
            SearchResultsViewController.cloudBadgeKind(for: "/Users/dev/library/cloudstorage/SynologyDrive-NAS/2026/Spec.pdf"),
            .cloudStorage
        )
        XCTAssertNil(SearchResultsViewController.cloudBadgeKind(for: "/Users/dev/Documents/Local.pages"))

        let photosUT = SearchResultsViewController.resolvedUTType(forExtension: "photoslibrary", isBundleDir: true)
        XCTAssertEqual(photosUT.identifier, "com.apple.photos.library")
        XCTAssertFalse(photosUT.isDynamic)

        let rtfdUT = SearchResultsViewController.resolvedUTType(forExtension: "rtfd", isBundleDir: true)
        XCTAssertEqual(rtfdUT.identifier, "com.apple.rtfd")
        XCTAssertFalse(rtfdUT.isDynamic)

        let pagesUT = SearchResultsViewController.resolvedUTType(forExtension: "pages", isBundleDir: true)
        XCTAssertFalse(pagesUT.isDynamic)
        XCTAssertTrue(pagesUT.conforms(to: .package))

        let prefpaneUT = SearchResultsViewController.resolvedUTType(forExtension: "prefpane", isBundleDir: true)
        XCTAssertFalse(prefpaneUT.isDynamic)
        XCTAssertTrue(prefpaneUT.conforms(to: .package))

        let controller = SearchResultsViewController()
        let folderIcon = controller.iconForFile(at: "/Users/dev/Documents/RegularFolder", isDir: true)
        let genericDataIcon = controller.iconForFile(at: "/Users/dev/Documents/NoExtensionFile", isDir: false, fileExtension: "")
        let photosBundleIcon = controller.iconForFile(at: "/Users/dev/Pictures/Photos Library.photoslibrary", isDir: true, fileExtension: "")
        XCTAssertFalse(photosBundleIcon === folderIcon, "照片图库包不应回退为普通文件夹图标")
        XCTAssertFalse(photosBundleIcon === genericDataIcon, "照片图库包不应退化为通用空白文档图标")

        let keyBundleIcon = controller.iconForFile(at: "/Users/dev/Documents/Deck.key", isDir: true, fileExtension: "")
        let plainKeyFileIcon = controller.iconForFile(at: "/Users/dev/Documents/server.key", isDir: false, fileExtension: "key")
        XCTAssertFalse(keyBundleIcon === plainKeyFileIcon, "目录包与同名普通扩展名文件应使用独立图标缓存键")

        let pagesBundleIcon = controller.iconForFile(at: "/Users/dev/Documents/Q4.pages", isDir: true, fileExtension: "")
        XCTAssertFalse(
            pagesBundleIcon === folderIcon,
            "文档包目录应使用扩展名对应的原生图标而非普通文件夹图标"
        )

        let cloudPagesIcon = controller.iconForFile(
            at: "/Users/dev/Library/Mobile Documents/com~apple~CloudDocs/Q4.pages",
            isDir: true,
            fileExtension: ""
        )
        XCTAssertFalse(cloudPagesIcon === pagesBundleIcon, "云盘路径应叠加云朵角标")

        let synologyPdfIcon = controller.iconForFile(
            at: "/Users/dev/Library/CloudStorage/SynologyDrive-NAS/Spec.pdf",
            isDir: false,
            fileExtension: "pdf"
        )
        let localPdfIcon = controller.iconForFile(
            at: "/Users/dev/Documents/Spec.pdf",
            isDir: false,
            fileExtension: "pdf"
        )
        XCTAssertFalse(synologyPdfIcon === localPdfIcon, "CloudStorage 路径应叠加云朵角标")
    }

    @MainActor
    func testMultiSelectionBottomBarSummaryAndDatalessTrashWarning() throws {
        let controller = SearchResultsViewController()
        let mockDelegate = MockDelegate()
        controller.delegate = mockDelegate
        _ = controller.view

        let bigA = TestFixture.searchResult(name: "movie_a.mov", path: "/tmp/movie_a.mov", extension: "mov", size: 2_000_000_000, created: 100, modified: 200)
        let bigB = TestFixture.searchResult(name: "movie_b.mkv", path: "/tmp/movie_b.mkv", extension: "mkv", size: 1_000_000_000, created: 100, modified: 200)
        let folderC = TestFixture.searchResult(name: "archive_dir", path: "/tmp/archive_dir", extension: "", isDir: true, size: 999_999_999, created: 100, modified: 200)
        let folderD = TestFixture.searchResult(name: "backup_dir", path: "/tmp/backup_dir", extension: "", isDir: true, size: 500_000_000, created: 100, modified: 200)

        controller.updateFDAStatus(hasFDA: false)
        controller.displayResults([bigA, bigB, folderC], preserveSelection: false)
        XCTAssertTrue(controller.multiSelectionSummaryLabel.isHidden)
        XCTAssertFalse(controller.fdaHintButton.isHidden)

        // 单选显示路径栏，不显示多选汇总
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        controller.updateBottomPath(with: bigA.path)
        XCTAssertTrue(controller.multiSelectionSummaryLabel.isHidden)
        XCTAssertFalse(controller.pathBar.isHidden)

        let formatter = ByteCountFormatter()
        formatter.countStyle = .file

        // 多选纯文件（>= 2 项）显示累计大小并隐藏路径栏与 FDA 提示
        controller.tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)
        let expected3GB = formatter.string(fromByteCount: 3_000_000_000)
        XCTAssertFalse(controller.multiSelectionSummaryLabel.isHidden)
        XCTAssertEqual(controller.multiSelectionSummaryLabel.stringValue, String(format: L("search.selection.summary"), 2, expected3GB))
        XCTAssertNil(controller.multiSelectionSummaryLabel.toolTip)
        XCTAssertTrue(controller.pathBar.isHidden)
        XCTAssertTrue(controller.fdaHintButton.isHidden)

        // 混合文件与文件夹（文件夹体积不计入累加）
        controller.tableView.selectRowIndexes(IndexSet([0, 2]), byExtendingSelection: false)
        let expected2GB = formatter.string(fromByteCount: 2_000_000_000)
        XCTAssertEqual(controller.multiSelectionSummaryLabel.stringValue, String(format: L("search.selection.summaryWithFolders"), 2, expected2GB))
        XCTAssertEqual(controller.multiSelectionSummaryLabel.toolTip, String(format: L("search.selection.summaryWithFoldersTooltip"), 2, 1))

        // 退回单选恢复路径栏
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        controller.updateBottomPath(with: bigA.path)
        XCTAssertTrue(controller.multiSelectionSummaryLabel.isHidden)
        XCTAssertFalse(controller.pathBar.isHidden)

        // 仅选中文件夹
        controller.displayResults([folderC, folderD], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)
        XCTAssertEqual(controller.multiSelectionSummaryLabel.stringValue, String(format: L("search.selection.foldersOnly"), 2))

        // 云端占位文件预检拦截与取消/确认路径
        controller.displayResults([bigA, bigB], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet([0, 1]), byExtendingSelection: false)

        let trashedPaths = LockedList<String>()
        var normalConfirmCalls = 0
        var datalessAlerts: [(Int, Int)] = []
        var shouldConfirmDataless = false

        controller.trashItemHandler = { url in
            trashedPaths.append(url.path)
            return url
        }
        controller.confirmTrashHandler = { _, completion in
            normalConfirmCalls += 1
            completion(true)
        }
        controller.datalessCheckHandler = { items in
            items.count == 2 ? 1 : 0
        }
        controller.confirmDatalessTrashHandler = { total, dataless, completion in
            datalessAlerts.append((total, dataless))
            completion(shouldConfirmDataless)
        }

        controller.moveToTrashSelected()
        waitMainUntil { datalessAlerts.count == 1 }
        XCTAssertEqual(datalessAlerts.first?.0, 2)
        XCTAssertEqual(datalessAlerts.first?.1, 1)
        XCTAssertEqual(normalConfirmCalls, 0)
        XCTAssertTrue(trashedPaths.items.isEmpty)

        shouldConfirmDataless = true
        controller.moveToTrashSelected()
        waitMainUntil { mockDelegate.trashCallCount == 1 }
        XCTAssertEqual(trashedPaths.items.count, 2)
        XCTAssertEqual(normalConfirmCalls, 0)

        // 无云端占位文件时走常规确认路径
        controller.displayResults([bigA], preserveSelection: false)
        controller.selectFirstRow()
        controller.datalessCheckHandler = { _ in 0 }
        controller.moveToTrashSelected()
        waitMainUntil { mockDelegate.trashCallCount == 2 }
        XCTAssertEqual(normalConfirmCalls, 1)

        // lstat(2) 云端占位检测只读安全边界：本地普通文件、目录与不存在路径均安全返回 false
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("lokii-dataless-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let localFile = tempDir.appendingPathComponent("local.bin")
        try Data("ok".utf8).write(to: localFile)
        XCTAssertFalse(SearchResultsViewController.isCloudDatalessFile(atPath: localFile.path))
        XCTAssertFalse(SearchResultsViewController.isCloudDatalessFile(atPath: tempDir.path))
        XCTAssertFalse(SearchResultsViewController.isCloudDatalessFile(atPath: tempDir.appendingPathComponent("missing.bin").path))
    }

    func testServerSortDelegateRoutingAndColumnHideReset() throws {
        let controller = SearchResultsViewController()
        let mockDelegate = MockDelegate()
        controller.delegate = mockDelegate
        _ = controller.view

        let small = TestFixture.searchResult(name: "small.txt", path: "/tmp/small.txt", extension: "txt", size: 100, created: 300, modified: 200)
        let large = TestFixture.searchResult(name: "large.bin", path: "/tmp/large.bin", extension: "bin", size: 2_000_000, created: 100, modified: 500)
        controller.displayResults([small, large], preserveSelection: false)

        let expectedPairs: [(String, Bool, FfiSearchSort)] = [
            ("size", true, .sizeAsc),
            ("size", false, .sizeDesc),
            ("modified", true, .modifiedAsc),
            ("modified", false, .modifiedDesc),
            ("created", true, .createdAsc),
            ("created", false, .createdDesc),
        ]
        for (key, asc, expectedSort) in expectedPairs {
            let countBefore = mockDelegate.serverSortCalls.count
            // 赋值给 NSTableView.sortDescriptors 时 AppKit 会自动派发 sortDescriptorsDidChange
            controller.tableView.sortDescriptors = [NSSortDescriptor(key: key, ascending: asc)]
            XCTAssertEqual(mockDelegate.serverSortCalls.count, countBefore + 1)
            XCTAssertEqual(mockDelegate.serverSortCalls.last, expectedSort)
        }

        let countBeforeClientOnly = mockDelegate.serverSortCalls.count
        let switchBeforeClientOnly = mockDelegate.clientSortSwitchCount
        for localKey in ["name", "path", "extension"] {
            controller.tableView.sortDescriptors = [NSSortDescriptor(key: localKey, ascending: true)]
        }
        XCTAssertEqual(mockDelegate.serverSortCalls.count, countBeforeClientOnly)
        XCTAssertEqual(mockDelegate.clientSortSwitchCount, switchBeforeClientOnly + 3)

        // 开启远端协同排序时，点击服务端排序列不抢跑本地重排
        controller.handlesServerSortRemotely = true
        controller.displayResults([small, large], preserveSelection: false)
        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "size", ascending: false)]
        XCTAssertEqual(controller.results.map(\.name), ["small.txt", "large.bin"])

        // 后端排序结果下发时保留排序指示器且不触发客户端二次重排
        controller.displayResults(
            [small, large],
            preserveSelection: false,
            preserveSortDescriptors: true,
            skipLocalSort: true
        )
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "size")
        XCTAssertEqual(controller.results.map(\.name), ["small.txt", "large.bin"])

        // 隐藏当前正在服务端排序的列应清理排序并通知回到默认相关性排序
        let callsBeforeHide = mockDelegate.serverSortCalls.count
        controller.setColumnHidden(true, for: .columnSize)
        XCTAssertTrue(controller.tableView.sortDescriptors.isEmpty)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeHide + 1)
        XCTAssertEqual(mockDelegate.serverSortCalls.last, .relevance)
    }

    @MainActor
    func testProgrammaticDefaultServerSortAndHiddenColumnInteraction() throws {
        XCTAssertNil(SearchResultsViewController.sortDescriptor(for: .relevance))
        let sortVariants: [(FfiSearchSort, String, Bool)] = [
            (.sizeDesc, "size", false),
            (.sizeAsc, "size", true),
            (.modifiedDesc, "modified", false),
            (.modifiedAsc, "modified", true),
            (.createdDesc, "created", false),
            (.createdAsc, "created", true),
        ]
        for (variant, expectedKey, expectedAsc) in sortVariants {
            let descriptor = try XCTUnwrap(SearchResultsViewController.sortDescriptor(for: variant))
            XCTAssertEqual(descriptor.key, expectedKey)
            XCTAssertEqual(descriptor.ascending, expectedAsc)
            XCTAssertEqual(
                SearchResultsViewController.serverSort(forKey: expectedKey, ascending: expectedAsc),
                variant
            )
        }

        let controller = SearchResultsViewController()
        let mockDelegate = MockDelegate()
        controller.delegate = mockDelegate
        controller.handlesServerSortRemotely = true
        _ = controller.view

        let olderBig = TestFixture.searchResult(name: "older_big.bin", path: "/tmp/older_big.bin", size: 9_000, created: 100, modified: 100)
        let newerSmall = TestFixture.searchResult(name: "newer_small.txt", path: "/tmp/newer_small.txt", size: 10, created: 200, modified: 500)

        // 显式注入服务端排序时同步表头箭头、保持后端顺序且不触发 delegate 回环
        controller.defaultServerSort = .modifiedDesc
        controller.displayResults(
            [newerSmall, olderBig],
            preserveSelection: false,
            preserveSortDescriptors: true,
            skipLocalSort: true,
            activeServerSort: .modifiedDesc
        )
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "modified")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        XCTAssertEqual(controller.results.map(\.name), ["newer_small.txt", "older_big.bin"])
        XCTAssertTrue(mockDelegate.serverSortCalls.isEmpty)

        // 切回相关度排序时清空表头箭头
        controller.displayResults(
            [olderBig, newerSmall],
            preserveSelection: false,
            preserveSortDescriptors: false,
            skipLocalSort: false,
            activeServerSort: .relevance
        )
        XCTAssertTrue(controller.tableView.sortDescriptors.isEmpty)
        XCTAssertEqual(controller.results.map(\.name), ["older_big.bin", "newer_small.txt"])
        XCTAssertTrue(mockDelegate.serverSortCalls.isEmpty)

        // 默认排序列被隐藏时，不挂不可见箭头；随后显示该列时自动恢复箭头
        controller.defaultServerSort = .createdDesc
        controller.displayResults(
            [newerSmall, olderBig],
            preserveSelection: false,
            preserveSortDescriptors: true,
            skipLocalSort: true,
            activeServerSort: .createdDesc
        )
        XCTAssertTrue(controller.tableView.sortDescriptors.isEmpty)
        XCTAssertEqual(controller.appliedServerSort, .createdDesc)
        XCTAssertEqual(controller.results.map(\.name), ["newer_small.txt", "older_big.bin"])

        controller.setColumnHidden(false, for: .columnCreated)
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "created")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        XCTAssertTrue(mockDelegate.serverSortCalls.isEmpty)

        // 临时切换到大小排序后隐藏大小列，应回落到 defaultServerSort 并恢复对应表头箭头
        controller.defaultServerSort = .modifiedDesc
        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "size", ascending: false)]
        XCTAssertEqual(mockDelegate.serverSortCalls.last, .sizeDesc)
        let callsBeforeHideSize = mockDelegate.serverSortCalls.count
        controller.setColumnHidden(true, for: .columnSize)
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "modified")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeHideSize + 1)
        XCTAssertEqual(mockDelegate.serverSortCalls.last, .modifiedDesc)

        // resetColumnsToDefault() 隐藏临时排序列（创建日期）时也回落到 defaultServerSort
        controller.setColumnHidden(false, for: .columnCreated)
        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "created", ascending: true)]
        let callsBeforeReset = mockDelegate.serverSortCalls.count
        controller.resetColumnsToDefault()
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "modified")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeReset + 1)
        XCTAssertEqual(mockDelegate.serverSortCalls.last, .modifiedDesc)

        // 验证 1：隐藏当前默认排序列（同列同方向）时不触发冗余重搜且保留行选区
        controller.displayResults(
            [newerSmall, olderBig],
            preserveSelection: false,
            preserveSortDescriptors: true,
            skipLocalSort: true,
            activeServerSort: .modifiedDesc
        )
        controller.tableView.selectRowIndexes(IndexSet(integer: 1), byExtendingSelection: false)
        let callsBeforeHideSameDefault = mockDelegate.serverSortCalls.count
        controller.setColumnHidden(true, for: .columnModified)
        XCTAssertTrue(controller.tableView.sortDescriptors.isEmpty)
        XCTAssertEqual(controller.appliedServerSort, .modifiedDesc)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeHideSameDefault)
        XCTAssertEqual(controller.tableView.selectedRow, 1)

        // 验证 2：隐藏当前默认排序列但方向相反（modifiedAsc vs default modifiedDesc）时正常通知恢复默认排序
        controller.setColumnHidden(false, for: .columnModified)
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "modified")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "modified", ascending: true)]
        let callsBeforeHideReversed = mockDelegate.serverSortCalls.count
        controller.setColumnHidden(true, for: .columnModified)
        XCTAssertTrue(controller.tableView.sortDescriptors.isEmpty)
        XCTAssertEqual(controller.appliedServerSort, .modifiedDesc)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeHideReversed + 1)
        XCTAssertEqual(mockDelegate.serverSortCalls.last, .modifiedDesc)
        controller.setColumnHidden(false, for: .columnModified)

        // 验证 3：按客户端排序列（path）排序后隐藏该列，应恢复默认排序箭头并回调代理
        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "path", ascending: true)]
        let callsBeforeHideClientPath = mockDelegate.serverSortCalls.count
        controller.setColumnHidden(true, for: .columnPath)
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "modified")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        XCTAssertEqual(controller.appliedServerSort, .modifiedDesc)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeHideClientPath + 1)
        XCTAssertEqual(mockDelegate.serverSortCalls.last, .modifiedDesc)
        controller.setColumnHidden(false, for: .columnPath)

        // 验证 4：显示并按客户端扩展名列排序后 resetColumnsToDefault()，应恢复默认排序箭头并回调代理
        controller.setColumnHidden(false, for: .columnExtension)
        controller.tableView.sortDescriptors = [NSSortDescriptor(key: "extension", ascending: true)]
        let callsBeforeResetClientExt = mockDelegate.serverSortCalls.count
        controller.resetColumnsToDefault()
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "modified")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        XCTAssertEqual(controller.appliedServerSort, .modifiedDesc)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeResetClientExt + 1)
        XCTAssertEqual(mockDelegate.serverSortCalls.last, .modifiedDesc)

        // 验证 5：默认排序为 createdDesc、显示并已按 createdDesc 排序后执行 resetColumnsToDefault()，
        // 应清空不可见箭头、保持 appliedServerSort == .createdDesc 且不触发冗余代理回调
        controller.defaultServerSort = .createdDesc
        controller.setColumnHidden(false, for: .columnCreated)
        controller.displayResults(
            [newerSmall, olderBig],
            preserveSelection: false,
            preserveSortDescriptors: true,
            skipLocalSort: true,
            activeServerSort: .createdDesc
        )
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.key, "created")
        XCTAssertEqual(controller.tableView.sortDescriptors.first?.ascending, false)
        let callsBeforeResetSameHiddenDefault = mockDelegate.serverSortCalls.count
        controller.resetColumnsToDefault()
        XCTAssertTrue(controller.tableView.sortDescriptors.isEmpty)
        XCTAssertEqual(controller.appliedServerSort, .createdDesc)
        XCTAssertEqual(mockDelegate.serverSortCalls.count, callsBeforeResetSameHiddenDefault)
    }

    func testAbbreviatedHomePathDisplayRangeSpansPrefixAndSuffix() {
        let abbr = AbbreviatedHomePath(display: "~/Desktop", prefixBytes: 12)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 0, end: 12))?.start, 0)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 0, end: 12))?.end, 1)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 0, end: 20))?.start, 0)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 0, end: 20))?.end, 9)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 7, end: 20))?.start, 0)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 7, end: 20))?.end, 9)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 13, end: 20))?.start, 2)
        XCTAssertEqual(abbr.displayRange(for: FfiMatchRange(start: 13, end: 20))?.end, 9)
        XCTAssertNil(abbr.displayRange(for: FfiMatchRange(start: 12, end: 12)))
    }

    @MainActor
    func testImmediateDeleteShortcutsNetworkFallbackAndLocalization() throws {
        let controller = SearchResultsViewController()
        let mockDelegate = MockDelegate()
        controller.delegate = mockDelegate
        _ = controller.view

        let remoteArchive = TestFixture.searchResult(
            name: "archive.zip",
            path: "/Volumes/WorkNAS/archive.zip",
            extension: "zip",
            size: 4096,
            created: 100,
            modified: 200,
            volumeName: "WorkNAS"
        )
        let remoteDoc = TestFixture.searchResult(
            name: "notes.md",
            path: "/Volumes/WorkNAS/notes.md",
            extension: "md",
            size: 512,
            created: 100,
            modified: 150,
            volumeName: "WorkNAS"
        )
        controller.displayResults([remoteArchive, remoteDoc], preserveSelection: false)
        controller.selectFirstRow()

        let trashedByTrashHandler = LockedList<String>()
        let deletedByRemoveHandler = LockedList<String>()
        var trashCalls = 0
        var permanentConfirmCalls = 0
        var fallbackConfirmCalls = 0

        controller.datalessCheckHandler = { _ in 0 }
        controller.trashItemHandler = { url in
            if url.path.hasPrefix("/Volumes/WorkNAS/") {
                throw NSError(domain: NSCocoaErrorDomain, code: NSFeatureUnsupportedError)
            }
            trashedByTrashHandler.append(url.path)
            return url
        }
        controller.removeItemHandler = { url in
            deletedByRemoveHandler.append(url.path)
        }
        controller.confirmTrashHandler = { _, completion in
            trashCalls += 1
            completion(true)
        }

        // 1) ⌘⇧⌫ 与 ⌘⌃⌫ 不误触发废纸篓或立即删除
        let cmdShiftDelete = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [.command, .shift], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{7f}", charactersIgnoringModifiers: "\u{7f}", isARepeat: false, keyCode: 51
        ))
        XCTAssertFalse(controller.tableView.performKeyEquivalent(with: cmdShiftDelete))
        controller.tableView.keyDown(with: cmdShiftDelete)
        let cmdCtrlDelete = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [.command, .control], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{7f}", charactersIgnoringModifiers: "\u{7f}", isARepeat: false, keyCode: 51
        ))
        XCTAssertFalse(controller.tableView.performKeyEquivalent(with: cmdCtrlDelete))
        controller.tableView.keyDown(with: cmdCtrlDelete)
        XCTAssertEqual(trashCalls, 0)
        XCTAssertEqual(permanentConfirmCalls, 0)

        // 2) ⌘⌥⌫ 在非文本焦点下通过 performKeyEquivalent 被右键菜单匹配，并通过 keyDown 路由至 deleteImmediatelySelected（取消时不删）
        let cancelPermanentExp = expectation(description: "permanent-delete-cancel")
        controller.confirmPermanentDeleteHandler = { targets, _, completion in
            permanentConfirmCalls += 1
            XCTAssertEqual(targets.map(\.path), ["/Volumes/WorkNAS/archive.zip"])
            completion(false)
            cancelPermanentExp.fulfill()
        }
        let cmdOptDelete = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [.command, .option], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{7f}", charactersIgnoringModifiers: "\u{7f}", isARepeat: false, keyCode: 51
        ))
        XCTAssertTrue(controller.tableView.performKeyEquivalent(with: cmdOptDelete))
        controller.tableView.keyDown(with: cmdOptDelete)
        wait(for: [cancelPermanentExp], timeout: 5.0)
        XCTAssertEqual(permanentConfirmCalls, 1)
        XCTAssertEqual(trashCalls, 0)
        XCTAssertTrue(deletedByRemoveHandler.items.isEmpty)

        // 3) ⌘⌥⌫ 确认后立即永久删除并乐观移除行
        controller.confirmPermanentDeleteHandler = { targets, _, completion in
            permanentConfirmCalls += 1
            XCTAssertEqual(targets.map(\.path), ["/Volumes/WorkNAS/archive.zip"])
            completion(true)
        }
        controller.tableView.keyDown(with: cmdOptDelete)
        waitMainUntil(timeout: 5.0) { mockDelegate.trashCallCount == 1 }
        XCTAssertEqual(mockDelegate.trashCallCount, 1)
        XCTAssertEqual(permanentConfirmCalls, 2)
        XCTAssertEqual(trashCalls, 0)
        XCTAssertEqual(deletedByRemoveHandler.items, ["/Volumes/WorkNAS/archive.zip"])
        XCTAssertEqual(controller.results.map(\.path), ["/Volumes/WorkNAS/notes.md"])

        // 4) 模拟网络卷移入废纸篓失败 -> 回退弹窗 -> 取消不删 / 确认删除
        controller.displayResults([remoteArchive], preserveSelection: false)
        controller.selectFirstRow()
        let cancelFallbackExp = expectation(description: "fallback-delete-cancel")
        controller.confirmTrashFallbackDeleteHandler = { _, fallbackTargets, proceed in
            fallbackConfirmCalls += 1
            XCTAssertEqual(fallbackTargets.map(\.path), ["/Volumes/WorkNAS/archive.zip"])
            proceed(false)
            cancelFallbackExp.fulfill()
        }
        controller.moveToTrashSelected()
        wait(for: [cancelFallbackExp], timeout: 5.0)
        XCTAssertEqual(fallbackConfirmCalls, 1)
        XCTAssertEqual(controller.results.count, 1)
        XCTAssertEqual(deletedByRemoveHandler.items.count, 1)

        controller.confirmTrashFallbackDeleteHandler = { _, fallbackTargets, proceed in
            fallbackConfirmCalls += 1
            XCTAssertEqual(fallbackTargets.map(\.path), ["/Volumes/WorkNAS/archive.zip"])
            proceed(true)
        }
        controller.moveToTrashSelected()
        waitMainUntil(timeout: 5.0) { mockDelegate.trashCallCount == 2 }
        XCTAssertEqual(mockDelegate.trashCallCount, 2)
        XCTAssertEqual(fallbackConfirmCalls, 2)
        XCTAssertEqual(deletedByRemoveHandler.items, ["/Volumes/WorkNAS/archive.zip", "/Volumes/WorkNAS/archive.zip"])
        XCTAssertTrue(controller.results.isEmpty)

        // 5) 离线条目拦截与菜单校验
        let offlineItem = TestFixture.searchResult(
            name: "offline.zip",
            path: "/Volumes/OfflineNAS/offline.zip",
            extension: "zip",
            isOffline: true,
            volumeName: "OfflineNAS"
        )
        controller.displayResults([offlineItem], preserveSelection: false)
        controller.selectFirstRow()
        XCTAssertFalse(controller.validateMenuItem(NSMenuItem(
            title: "Delete Immediately",
            action: #selector(SearchResultsViewController.deleteImmediatelySelected(_:)),
            keyEquivalent: ""
        )))
        controller.deleteImmediatelySelected()
        XCTAssertEqual(permanentConfirmCalls, 2)
        XCTAssertEqual(controller.statusLabel.stringValue, L("search.offline.actionBlocked"))

        // 6) 焦点在 NSTextView（搜索框）时，⌘⌥⌫ 返回 false 不拦截文本编辑（独立控制器避免污染后续异步状态）
        let textHostController = SearchResultsViewController()
        _ = textHostController.view
        let hostWin = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 900, height: 600),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        hostWin.isReleasedWhenClosed = false
        let textEditor = NSTextView(frame: NSRect(x: 0, y: 0, width: 200, height: 30))
        hostWin.contentView?.addSubview(textHostController.view)
        hostWin.contentView?.addSubview(textEditor)
        hostWin.makeFirstResponder(textEditor)
        XCTAssertFalse(textHostController.tableView.performKeyEquivalent(with: cmdOptDelete))
        textHostController.view.removeFromSuperview()
        textEditor.removeFromSuperview()
        hostWin.close()

        // 7) 校验新增中英文本地化键完整存在
        let zhContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let requiredKeys = [
            "search.ctx.deleteImmediately",
            "search.trash.fallbackDeleteSingleMessage",
            "search.trash.fallbackDeleteMessage",
            "search.trash.moreErrors",
            "search.delete.confirmSingleTitle",
            "search.delete.confirmMultiTitle",
            "search.delete.confirmSingleMessage",
            "search.delete.confirmMultiMessage",
            "search.delete.datalessWarning",
            "search.delete.confirmButton",
            "search.delete.failedTitle",
            "search.delete.failedMessage",
        ]
        for key in requiredKeys {
            XCTAssertTrue(zhContent.contains("\"\(key)\""), "Missing \(key) in zh-Hans Localizable.strings")
            XCTAssertTrue(enContent.contains("\"\(key)\""), "Missing \(key) in en Localizable.strings")
        }
    }

    func testQuickLookNavigationActionAndNextIndexHelpers() {
        let bareDown = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.numericPad, .function],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 125
        )!
        let bareUp = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.numericPad, .function],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 126
        )!
        let cmdDown = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.command, .numericPad, .function],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 125
        )!
        let shiftUp = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.shift, .numericPad, .function],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 126
        )!
        let space = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: " ",
            charactersIgnoringModifiers: " ",
            isARepeat: false,
            keyCode: 49
        )!
        let keyUpDown = NSEvent.keyEvent(
            with: .keyUp,
            location: .zero,
            modifierFlags: [.numericPad, .function],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 125
        )!

        XCTAssertEqual(QuickLookNavigation.action(for: bareDown), .step(1))
        XCTAssertEqual(QuickLookNavigation.action(for: bareUp), .step(-1))
        XCTAssertNil(QuickLookNavigation.action(for: cmdDown))
        XCTAssertNil(QuickLookNavigation.action(for: shiftUp))
        XCTAssertNil(QuickLookNavigation.action(for: space))
        XCTAssertNil(QuickLookNavigation.action(for: keyUpDown))

        let onlineMask = [true, false, true, false, false]
        XCTAssertEqual(
            QuickLookNavigation.nextPreviewableIndex(from: 0, delta: 1, count: onlineMask.count) { onlineMask[$0] },
            2
        )
        XCTAssertNil(
            QuickLookNavigation.nextPreviewableIndex(from: 2, delta: 1, count: onlineMask.count) { onlineMask[$0] }
        )
        XCTAssertEqual(
            QuickLookNavigation.nextPreviewableIndex(from: 2, delta: -1, count: onlineMask.count) { onlineMask[$0] },
            0
        )
        XCTAssertNil(
            QuickLookNavigation.nextPreviewableIndex(from: 0, delta: -1, count: onlineMask.count) { onlineMask[$0] }
        )
        XCTAssertEqual(
            QuickLookNavigation.nextPreviewableIndex(from: -1, delta: 1, count: onlineMask.count) { onlineMask[$0] },
            0
        )
        XCTAssertEqual(
            QuickLookNavigation.nextPreviewableIndex(from: -1, delta: -1, count: onlineMask.count) { onlineMask[$0] },
            2
        )
        XCTAssertNil(
            QuickLookNavigation.nextPreviewableIndex(from: 0, delta: 1, count: 0) { _ in true }
        )
    }

    func testSearchResultsQuickLookArrowNavigationAndOfflineSkipAndBoundary() {
        let controller = SearchResultsViewController()
        let delegate = MockDelegate()
        controller.delegate = delegate
        _ = controller.view

        var moveUpAtTopCalls = 0
        controller.tableView.onMoveUpAtTop = { moveUpAtTopCalls += 1 }

        let items = [
            TestFixture.searchResult(name: "one.txt", path: "/tmp/ql_one.txt", extension: "txt"),
            TestFixture.searchResult(name: "off.txt", path: "/Volumes/NAS/ql_off.txt", extension: "txt", isOffline: true),
            TestFixture.searchResult(name: "two.txt", path: "/tmp/ql_two.txt", extension: "txt"),
            TestFixture.searchResult(name: "three.txt", path: "/tmp/ql_three.txt", extension: "txt"),
        ]
        controller.displayResults(items, preserveSelection: false)
        controller.selectFirstRow()

        let makeArrow: (UInt16, NSEvent.ModifierFlags) -> NSEvent = { code, flags in
            NSEvent.keyEvent(
                with: .keyDown,
                location: .zero,
                modifierFlags: flags.union([.numericPad, .function]),
                timestamp: 0,
                windowNumber: 0,
                context: nil,
                characters: "",
                charactersIgnoringModifiers: "",
                isARepeat: false,
                keyCode: code
            )!
        }
        let down = makeArrow(125, [])
        let up = makeArrow(126, [])
        let right = makeArrow(124, [])
        let cmdDown = makeArrow(125, [.command])

        // 顶部按 Up 消费按键但不移走焦点（不触发 onMoveUpAtTop）
        XCTAssertTrue(controller.previewPanel(nil, handle: up))
        XCTAssertEqual(controller.tableView.selectedRow, 0)
        XCTAssertEqual(moveUpAtTopCalls, 0)

        // 左右键及带修饰键事件交还 Quick Look 原生处理
        XCTAssertFalse(controller.previewPanel(nil, handle: right))
        XCTAssertFalse(controller.previewPanel(nil, handle: cmdDown))

        // 向下跳过离线第 1 行直接选中第 2 行
        XCTAssertTrue(controller.previewPanel(nil, handle: down))
        XCTAssertEqual(controller.tableView.selectedRow, 2)
        XCTAssertEqual((controller.previewPanel(nil, previewItemAt: 0) as? NSURL)?.path, "/tmp/ql_two.txt")
        XCTAssertEqual(delegate.selectedResult?.path, "/tmp/ql_two.txt")

        // 继续向下到第 3 行，再到底部按 Down 停住
        XCTAssertTrue(controller.previewPanel(nil, handle: down))
        XCTAssertEqual(controller.tableView.selectedRow, 3)
        XCTAssertTrue(controller.previewPanel(nil, handle: down))
        XCTAssertEqual(controller.tableView.selectedRow, 3)

        // 向上跳过离线第 1 行回到第 0 行
        XCTAssertTrue(controller.previewPanel(nil, handle: up))
        XCTAssertEqual(controller.tableView.selectedRow, 2)
        XCTAssertTrue(controller.previewPanel(nil, handle: up))
        XCTAssertEqual(controller.tableView.selectedRow, 0)
        XCTAssertEqual(moveUpAtTopCalls, 0)

        // 多选态按方向键收敛为单选并定位相邻可预览项
        controller.tableView.selectRowIndexes(IndexSet([0, 2]), byExtendingSelection: false)
        XCTAssertEqual(controller.tableView.selectedRowIndexes.count, 2)
        XCTAssertTrue(controller.previewPanel(nil, handle: down))
        XCTAssertEqual(controller.tableView.selectedRowIndexes.count, 1)
    }

    func testUnindexedVolumeFilterAndDynamicEmptyStateCard() {
        let mounted = [
            MountedVolumeEntry(path: "/Volumes/Installer", displayName: "Installer", kind: "local_external", isDiskImage: true),
            MountedVolumeEntry(path: "/Volumes/IndexedSSD", displayName: "IndexedSSD", kind: "local_external", isDiskImage: false),
            MountedVolumeEntry(path: "/Volumes/BackupHDD", displayName: "BackupHDD", kind: "local_external", isDiskImage: false),
            MountedVolumeEntry(path: "/Volumes/OfficeNAS", displayName: "OfficeNAS", kind: "network", isDiskImage: false),
        ]
        let unindexed = UnindexedVolumeMonitor.filterUnindexedVolumes(
            mounted: mounted,
            configuredIndexPaths: ["/volumes/indexedssd"],
            trackedVolumePaths: []
        )
        XCTAssertEqual(unindexed.map(\.displayName), ["BackupHDD", "OfficeNAS"])

        let controller = SearchResultsViewController()
        _ = controller.view
        XCTAssertEqual(controller.noMatchActionCards.count, 4)

        // 1 个未索引卷
        controller.updateUnindexedExternalVolumes([unindexed[0]])
        XCTAssertEqual(
            controller.noMatchActionCards[3].overrideTitle,
            L("search.empty.action.enableExternalVolumes.title")
        )
        XCTAssertEqual(
            controller.noMatchActionCards[3].overrideSubtitle,
            String(format: L("search.empty.action.enableExternalVolumes.single"), "BackupHDD")
        )

        // 多个未索引卷
        controller.updateUnindexedExternalVolumes(unindexed)
        XCTAssertEqual(
            controller.noMatchActionCards[3].overrideSubtitle,
            String(format: L("search.empty.action.enableExternalVolumes.multiple"), "BackupHDD", 1)
        )

        // 无未索引卷：恢复默认文案
        controller.updateUnindexedExternalVolumes([])
        XCTAssertNil(controller.noMatchActionCards[3].overrideTitle)
        XCTAssertNil(controller.noMatchActionCards[3].overrideSubtitle)
    }

    func testNoMatchActionCardsAreEqualWidthAndIdleVolumeChipsSection() {
        let controller = SearchResultsViewController()
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 960, height: 640))
        controller.view.frame = host.bounds
        host.addSubview(controller.view)

        // 1. 无结果页 2×2 卡片在含长副标题（开启匹配完整路径 / 开启外置卷索引）时必须严格等宽
        controller.emptyState = .noMatches
        controller.updateUnindexedExternalVolumes([
            MountedVolumeEntry(
                path: "/Volumes/SynologyNAS",
                displayName: "SynologyNAS",
                kind: "network",
                isDiskImage: false
            ),
        ])
        host.layoutSubtreeIfNeeded()
        XCTAssertEqual(controller.noMatchActionCards.count, 4)
        let baseWidth = controller.noMatchActionCards[0].frame.width
        XCTAssertGreaterThan(baseWidth, 200)
        for card in controller.noMatchActionCards {
            XCTAssertEqual(card.frame.width, baseWidth, accuracy: 1.0)
        }

        // 2. 首页无外置卷时隐藏「外置卷」分区
        controller.emptyState = .idleEmpty
        controller.updateUnindexedExternalVolumes([])
        controller.updateTrackedVolumeStatuses([])
        XCTAssertTrue(controller.emptyVolumesSection.isHidden)

        // 3. 注入在线外置盘、离线卷、已消失无缓存卷与未索引网络卷（含重复挂载卷与 DMG）
        let tracked = [
            FfiVolumeStatus(
                volumeId: "ssd-1",
                configuredPath: "/Volumes/LokiiMockSSD",
                activePath: "/Volumes/LokiiMockSSD",
                displayName: "LokiiMockSSD",
                kind: "local_external",
                state: .online,
                entryCount: 12,
                lastSyncAt: 100,
                isRemounted: false,
                hasCache: true,
                confirmReason: nil,
                scannedCount: 0,
                supportsPersistentJournal: true,
                updateMode: .live,
                networkLiveWatchState: .disabled,
                mountUrl: nil
            ),
            FfiVolumeStatus(
                volumeId: "hdd-1",
                configuredPath: "/Volumes/BackupHDD",
                activePath: nil,
                displayName: "BackupHDD",
                kind: "local_external",
                state: .offline,
                entryCount: 420,
                lastSyncAt: 90,
                isRemounted: false,
                hasCache: true,
                confirmReason: nil,
                scannedCount: 0,
                supportsPersistentJournal: true,
                updateMode: .live,
                networkLiveWatchState: .disabled,
                mountUrl: nil
            ),
            FfiVolumeStatus(
                volumeId: "gone-1",
                configuredPath: "/Volumes/GhostDisk",
                activePath: nil,
                displayName: "GhostDisk",
                kind: "local_external",
                state: .missing,
                entryCount: 0,
                lastSyncAt: nil,
                isRemounted: false,
                hasCache: false,
                confirmReason: nil,
                scannedCount: 0,
                supportsPersistentJournal: false,
                updateMode: .manual(reason: .noEventJournal, explicit: false),
                networkLiveWatchState: .disabled,
                mountUrl: nil
            ),
        ]
        let mounted = [
            MountedVolumeEntry(path: "/Volumes/LokiiMockSSD", displayName: "LokiiMockSSD", kind: "local_external", isDiskImage: false),
            MountedVolumeEntry(path: "/Volumes/Installer", displayName: "Installer", kind: "local_external", isDiskImage: true),
            MountedVolumeEntry(path: "/Volumes/SynologyNAS", displayName: "SynologyNAS", kind: "network", isDiskImage: false),
        ]

        controller.updateTrackedVolumeStatuses(tracked)
        controller.updateUnindexedExternalVolumes(mounted)
        host.layoutSubtreeIfNeeded()

        XCTAssertFalse(controller.emptyVolumesSection.isHidden)
        XCTAssertEqual(
            controller.idleVolumeChips.map(\.item.displayName),
            ["LokiiMockSSD", "BackupHDD", "SynologyNAS"]
        )
        XCTAssertEqual(
            controller.idleVolumeChips.map(\.item.status),
            [.online(entryCount: 12), .offline(entryCount: 420), .unindexed]
        )

        // 4. 点击已索引卷触发限定卷搜索（携带稳定 volumeId），点击未索引卷触发管理索引设置
        var scopedItems: [IdleVolumeChipItem] = []
        var manageCalls = 0
        controller.onSelectVolumeScope = { scopedItems.append($0) }
        controller.onManageIndexRules = { manageCalls += 1 }

        controller.idleVolumeChips[0].simulateClick()
        controller.idleVolumeChips[1].simulateClick()
        controller.idleVolumeChips[2].simulateClick()
        XCTAssertEqual(scopedItems.map(\.targetPath), ["/Volumes/LokiiMockSSD", "/Volumes/BackupHDD"])
        XCTAssertEqual(scopedItems.map(\.volumeId), ["ssd-1", "hdd-1"])
        XCTAssertNil(controller.idleVolumeChips[2].item.volumeId)
        XCTAssertEqual(manageCalls, 1)

        // 5. 切回无结果态时自动隐藏首页「外置卷」分区
        controller.emptyState = .noMatches
        XCTAssertTrue(controller.emptyVolumesSection.isHidden)

        // 6. 小窗口高度下空态首页严格裁剪在滚动容器内并支持纵向滚动，不顶穿顶部也不压住底栏；最近搜索胶囊收敛为单行
        controller.emptyState = .idleEmpty
        controller.updateRecentSearches(["cwbb", "企业", "kfg", "outline", "strongswan-config-20261224.md"])
        host.frame = NSRect(x: 0, y: 0, width: 760, height: 360)
        controller.view.frame = host.bounds
        host.layoutSubtreeIfNeeded()
        controller.emptyStateScrollView.syncDocumentFrame()
        XCTAssertEqual(controller.emptyRecentChipsContainer.intrinsicContentSize.height, 28, accuracy: 0.5)
        XCTAssertTrue(controller.recentSearchChips.contains(where: \.isHidden))
        XCTAssertEqual(controller.emptyStateScrollView.frame.minY, controller.tableScrollView.frame.minY, accuracy: 0.5)
        XCTAssertGreaterThanOrEqual(controller.emptyStateScrollView.frame.minY, controller.bottomBar.frame.maxY - 0.5)
        XCTAssertLessThanOrEqual(controller.emptyStateScrollView.frame.maxY, host.bounds.maxY + 0.5)
        XCTAssertGreaterThanOrEqual(controller.emptyStateContainer.frame.minY, 15.5)
        XCTAssertGreaterThan(
            controller.emptyStateScrollView.documentContainer.frame.height,
            controller.emptyStateScrollView.contentView.bounds.height
        )

        // 拉大窗口后恢复居中且无需滚动
        host.frame = NSRect(x: 0, y: 0, width: 960, height: 720)
        controller.view.frame = host.bounds
        host.layoutSubtreeIfNeeded()
        controller.emptyStateScrollView.syncDocumentFrame()
        XCTAssertEqual(
            controller.emptyStateScrollView.documentContainer.frame.height,
            controller.emptyStateScrollView.contentView.bounds.height,
            accuracy: 0.5
        )
    }

    @MainActor
    func testLocalizedAppDisplayNameAndDualSegmentHighlighting() throws {
        let controller = SearchResultsViewController()
        _ = controller.view

        let aliasHit = TestFixture.searchResult(
            name: "WeChat.app",
            path: "/Applications/WeChat.app",
            extension: "app",
            isDir: true,
            displayName: "微信",
            displayMatchPositions: [FfiMatchRange(start: 0, end: 6)]
        )
        let diskHit = TestFixture.searchResult(
            name: "Lark.app",
            path: "/Applications/Lark.app",
            extension: "app",
            isDir: true,
            matchPositions: [FfiMatchRange(start: 0, end: 4)],
            displayName: "飞书"
        )
        controller.displayResults([aliasHit, diskHit], preserveSelection: false)

        let row0 = try XCTUnwrap(
            controller.tableView(controller.tableView, viewFor: controller.tableView.tableColumns[0], row: 0)
                as? SearchNameTableCellView
        )
        let tf0 = try XCTUnwrap(row0.textField)
        XCTAssertEqual(tf0.stringValue, "微信  WeChat.app")
        XCTAssertEqual(row0.toolTip, "微信 (WeChat.app)")

        let attr0 = tf0.attributedStringValue
        let boldFont = row0.boldFont
        let firstFont = attr0.attribute(.font, at: 0, effectiveRange: nil) as? NSFont
        let suffixFont = attr0.attribute(.font, at: 4, effectiveRange: nil) as? NSFont
        XCTAssertEqual(firstFont, boldFont)
        XCTAssertEqual(suffixFont, row0.regularFont)

        let row1 = try XCTUnwrap(
            controller.tableView(controller.tableView, viewFor: controller.tableView.tableColumns[0], row: 1)
                as? SearchNameTableCellView
        )
        let tf1 = try XCTUnwrap(row1.textField)
        XCTAssertEqual(tf1.stringValue, "飞书  Lark.app")
        let attr1 = tf1.attributedStringValue
        let leadFont = attr1.attribute(.font, at: 0, effectiveRange: nil) as? NSFont
        let diskHitFont = attr1.attribute(.font, at: 4, effectiveRange: nil) as? NSFont
        let tailExtFont = attr1.attribute(.font, at: 9, effectiveRange: nil) as? NSFont
        XCTAssertEqual(leadFont, row1.regularFont)
        XCTAssertEqual(diskHitFont, boldFont)
        XCTAssertEqual(tailExtFont, row1.regularFont)
    }

    func testResultTitleFormatterHandlesFastPathUtf8AndDualSegmentOffsets() throws {
        let regular = NSFont.systemFont(ofSize: 13, weight: .regular)
        let bold = NSFont.systemFont(ofSize: 13, weight: .semibold)
        let secondaryRegular = NSFont.systemFont(ofSize: 11.5, weight: .regular)
        let secondaryBold = NSFont.systemFont(ofSize: 11.5, weight: .semibold)
        let style = SearchResultTitleFormatter.RenderStyle(
            primaryFont: regular,
            primaryBoldFont: bold,
            primaryColor: .labelColor,
            secondaryFont: secondaryRegular,
            secondaryBoldFont: secondaryBold,
            secondaryColor: .secondaryLabelColor,
            paragraphStyle: nil
        )

        // 单段且无高亮走纯文本快路径
        let plain = SearchResultTitleFormatter.resolve(
            diskName: "Notes.txt",
            diskMatchPositions: [],
            displayName: nil,
            displayMatchPositions: []
        )
        XCTAssertEqual(plain.primary, "Notes.txt")
        XCTAssertNil(plain.secondary)
        XCTAssertNil(SearchResultTitleFormatter.attributedString(for: plain, style: style))

        // CJK UTF-8 字节偏移与双段拼接后次级段高亮偏移
        let dualPrimaryHit = SearchResultTitleFormatter.resolve(
            diskName: "WeChat.app",
            diskMatchPositions: [],
            displayName: "微信",
            displayMatchPositions: [FfiMatchRange(start: 0, end: 6)]
        )
        let attrPrimary = try XCTUnwrap(SearchResultTitleFormatter.attributedString(for: dualPrimaryHit, style: style))
        XCTAssertEqual(attrPrimary.string, "微信  WeChat.app")
        XCTAssertEqual(attrPrimary.attribute(.font, at: 0, effectiveRange: nil) as? NSFont, bold)
        XCTAssertEqual(attrPrimary.attribute(.font, at: 4, effectiveRange: nil) as? NSFont, secondaryRegular)

        let dualSecondaryHit = SearchResultTitleFormatter.resolve(
            diskName: "Lark.app",
            diskMatchPositions: [FfiMatchRange(start: 0, end: 4)],
            displayName: "飞书",
            displayMatchPositions: []
        )
        let attrSecondary = try XCTUnwrap(SearchResultTitleFormatter.attributedString(for: dualSecondaryHit, style: style))
        XCTAssertEqual(attrSecondary.string, "飞书  Lark.app")
        XCTAssertEqual(attrSecondary.attribute(.font, at: 0, effectiveRange: nil) as? NSFont, regular)
        XCTAssertEqual(attrSecondary.attribute(.font, at: 4, effectiveRange: nil) as? NSFont, secondaryBold)
        XCTAssertEqual(attrSecondary.attribute(.font, at: 8, effectiveRange: nil) as? NSFont, secondaryRegular)

        // Tooltip 格式（主表无 path / 浮窗含 path）
        XCTAssertEqual(
            SearchResultTitleFormatter.toolTip(diskName: "WeChat.app", displayName: "微信"),
            "微信 (WeChat.app)"
        )
        XCTAssertEqual(
            SearchResultTitleFormatter.toolTip(diskName: "WeChat.app", displayName: "微信", path: "/Applications/WeChat.app"),
            "微信 (WeChat.app) · /Applications/WeChat.app"
        )
        XCTAssertEqual(
            SearchResultTitleFormatter.toolTip(diskName: "Notes.txt", displayName: nil, path: "/tmp/Notes.txt"),
            "/tmp/Notes.txt"
        )
        XCTAssertEqual(
            SearchResultTitleFormatter.toolTip(diskName: "Notes.txt", displayName: nil),
            "Notes.txt"
        )
    }

    func testDisplayResultsSelectsPreferredExternalPathAndFallsBackToFirstRowWhenMissing() {
        let vc = SearchResultsViewController()
        _ = vc.view
        let delegate = MockDelegate()
        vc.delegate = delegate

        let first = TestFixture.searchResult(name: "report.pdf", path: "/Users/me/Desktop/report.pdf")
        let target = TestFixture.searchResult(name: "report.pdf", path: "/Users/me/Archive/2026/report.pdf")
        let third = TestFixture.searchResult(name: "report.pdf", path: "/Users/me/Downloads/report.pdf")

        vc.displayResults(
            [first, target, third],
            preserveSelection: false,
            autoSelectFirstRow: true,
            preferredSelectionPath: "/users/me/archive/2026/report.pdf/"
        )
        XCTAssertEqual(vc.tableView.selectedRow, 1)
        XCTAssertEqual(vc.selectedResult, target)
        XCTAssertEqual(delegate.selectedResult, target)

        vc.displayResults(
            [first, target, third],
            preserveSelection: false,
            autoSelectFirstRow: true,
            preferredSelectionPath: "/Users/me/nonexistent/report.pdf"
        )
        XCTAssertEqual(vc.tableView.selectedRow, 0)
        XCTAssertEqual(vc.selectedResult, first)
        XCTAssertEqual(delegate.selectedResult, first)
    }

    @MainActor
    func testSearchScopeBarBreadcrumbExpandSubtreeAndClear() throws {
        let controller = SearchResultsViewController()
        _ = controller.view
        let bar = controller.scopeBarView

        XCTAssertFalse(bar.isScopeVisible)
        XCTAssertEqual(controller.scopeBarHeightConstraint?.constant, 0)
        XCTAssertTrue(bar.isHidden)

        // 活跃卷范围 + 离线缓存标记展开 28 pt
        let volumeScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: nil,
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        controller.updateScopeBar(scope: volumeScope, isOffline: true, canExpandSubtree: false)
        XCTAssertTrue(bar.isScopeVisible)
        XCTAssertEqual(controller.scopeBarHeightConstraint?.constant, SearchScopeBarView.barHeight)
        XCTAssertFalse(bar.isHidden)
        XCTAssertFalse(bar.offlineBadgeContainer.isHidden)
        XCTAssertTrue(bar.expandSubtreeButton.isHidden)
        XCTAssertEqual(bar.segmentButtons.map(\.target), [.locationRoot])
        XCTAssertEqual(bar.segmentButtons.first?.button.title, "Home2")

        // 聚焦目录 + 更深子目录 + 可展开子目录按钮
        let nestedScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video/archive",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: "/Volumes/Home2/video"
        )
        controller.updateScopeBar(scope: nestedScope, isOffline: false, canExpandSubtree: true)
        XCTAssertTrue(bar.offlineBadgeContainer.isHidden)
        XCTAssertFalse(bar.expandSubtreeButton.isHidden)
        XCTAssertEqual(bar.expandSubtreeButton.title, L("search.scopeBar.expandSubtree"))
        XCTAssertEqual(bar.segmentButtons.map(\.target), [.locationRoot, .focusedRoot])
        XCTAssertEqual(bar.segmentButtons.map(\.button.title), ["Home2", "video"])
        XCTAssertEqual(bar.trailingSegmentLabel?.stringValue, "archive")

        var selectedTargets: [SearchScopeBarView.ClickTarget] = []
        var expandCount = 0
        var convertCount = 0
        var clearCount = 0
        bar.onSelectSegment = { selectedTargets.append($0) }
        bar.onExpandSubtree = { expandCount += 1 }
        bar.onConvertToQuery = { convertCount += 1 }
        bar.onClearScope = { clearCount += 1 }

        for entry in bar.segmentButtons {
            entry.button.sendAction(entry.button.action, to: entry.button.target)
        }
        XCTAssertEqual(selectedTargets, [.locationRoot, .focusedRoot])

        bar.expandSubtreeButton.sendAction(bar.expandSubtreeButton.action, to: bar.expandSubtreeButton.target)
        XCTAssertEqual(expandCount, 1)

        bar.convertToQueryButton.sendAction(bar.convertToQueryButton.action, to: bar.convertToQueryButton.target)
        XCTAssertEqual(convertCount, 1)

        bar.clearButton.sendAction(bar.clearButton.action, to: bar.clearButton.target)
        XCTAssertEqual(clearCount, 1)

        // 切回无约束范围后收起至 0 高度
        controller.updateScopeBar(scope: .all, isOffline: false, canExpandSubtree: false)
        XCTAssertFalse(bar.isScopeVisible)
        XCTAssertEqual(controller.scopeBarHeightConstraint?.constant, 0)
        XCTAssertTrue(bar.isHidden)
    }

    @MainActor
    func testLoadMorePreservesSelectionScrollAndClientSort() throws {
        let controller = SearchResultsViewController()
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 820, height: 320))
        controller.view.frame = host.bounds
        host.addSubview(controller.view)
        controller.view.autoresizingMask = [.width, .height]
        host.layoutSubtreeIfNeeded()

        XCTAssertTrue(controller.bottomBar.subviews.contains(controller.loadMoreButton))

        func makeBatch(count: Int) -> [FfiSearchResult] {
            var items: [FfiSearchResult] = []
            items.reserveCapacity(count)
            for idx in (0..<count).reversed() {
                let name = String(format: "file_%03d.txt", idx)
                let path = String(format: "/tmp/batch/file_%03d.txt", idx)
                items.append(TestFixture.searchResult(
                    name: name,
                    path: path,
                    extension: "txt",
                    size: UInt64(idx + 1) * 100,
                    modified: UInt64(1_000 + idx)
                ))
            }
            return items
        }

        // 初始 60 条结果并启用名称升序客户端排序
        let initialItems = makeBatch(count: 60)
        controller.displayResults(initialItems, preserveSelection: false)
        let nameDescriptor = NSSortDescriptor(
            key: "name",
            ascending: true,
            selector: #selector(NSString.localizedStandardCompare(_:))
        )
        controller.tableView.sortDescriptors = [nameDescriptor]
        let expectedSelectedItem = controller.results[25]
        controller.tableView.selectRowIndexes(IndexSet(integer: 25), byExtendingSelection: false)

        // 滚动至中部位置
        controller.tableView.tile()
        let clipView = controller.tableScrollView.contentView
        let targetScrollY: CGFloat = 360
        clipView.setBoundsOrigin(NSPoint(x: 0, y: targetScrollY))
        controller.tableScrollView.reflectScrolledClipView(clipView)
        let scrollBefore = clipView.bounds.origin.y
        XCTAssertGreaterThan(scrollBefore, 0)

        // 追加至 120 条（故意打乱顺序）并要求保留选区、滚动位置与客户端排序
        let expandedItems = makeBatch(count: 120)
        controller.displayResults(
            expandedItems,
            preserveSelection: true,
            preserveScrollOrigin: true
        )

        XCTAssertEqual(controller.results.count, 120)
        XCTAssertEqual(controller.results.first?.name, "file_000.txt")
        XCTAssertEqual(controller.results.last?.name, "file_119.txt")
        XCTAssertEqual(controller.selectedResult?.path, expectedSelectedItem.path)
        XCTAssertEqual(controller.tableScrollView.contentView.bounds.origin.y, scrollBefore, accuracy: 1.0)

        // 加载更多胶囊状态切换：可点击 -> 加载中禁用 -> 已达上限禁用 -> 无更多时隐藏
        var loadMoreClicks = 0
        controller.onRequestLoadMore = { loadMoreClicks += 1 }

        controller.updateLoadMoreState(hasMore: true, nextStepDelta: 1_000, cap: 10_000, isLoading: false)
        XCTAssertFalse(controller.loadMoreButton.isHidden)
        XCTAssertTrue(controller.loadMoreButton.isEnabled)
        XCTAssertEqual(controller.loadMoreButton.title, L("search.loadMore.title"))
        controller.loadMoreButton.sendAction(controller.loadMoreButton.action, to: controller.loadMoreButton.target)
        XCTAssertEqual(loadMoreClicks, 1)

        controller.updateLoadMoreState(hasMore: true, nextStepDelta: 1_000, cap: 10_000, isLoading: true)
        XCTAssertFalse(controller.loadMoreButton.isHidden)
        XCTAssertFalse(controller.loadMoreButton.isEnabled)
        XCTAssertEqual(controller.loadMoreButton.title, L("search.loadMore.title"))

        controller.updateLoadMoreState(hasMore: true, nextStepDelta: nil, cap: 10_000, isLoading: false)
        XCTAssertFalse(controller.loadMoreButton.isHidden)
        XCTAssertFalse(controller.loadMoreButton.isEnabled)
        XCTAssertEqual(controller.loadMoreButton.title, L("search.loadMore.capReached"))

        // 临时状态栏反馈期间隐藏/淡出加载更多按钮，恢复后重新呈现
        controller.updateLoadMoreState(hasMore: true, nextStepDelta: 2_000, cap: 10_000, isLoading: false)
        controller.showBlockedActionFeedback("offline")
        XCTAssertTrue(controller.loadMoreButton.isHidden || controller.loadMoreButton.alphaValue == 0)
        controller.cancelTemporaryStatus()
        XCTAssertFalse(controller.loadMoreButton.isHidden)
        XCTAssertEqual(controller.loadMoreButton.alphaValue, 1.0)

        controller.updateLoadMoreState(hasMore: false, nextStepDelta: nil, cap: 10_000, isLoading: false)
        XCTAssertTrue(controller.loadMoreButton.isHidden)
        XCTAssertEqual(controller.loadMoreWidthConstraint?.constant, 0)
    }

    @MainActor
    func testScopedReadyAndScopedZeroMatchRecoveryShowsAllLocationsButton() throws {
        let controller = SearchResultsViewController()
        _ = controller.view

        // 保持空态辅助判定函数契约
        XCTAssertTrue(SearchResultsViewController.shouldShowScopedReadyState(
            hideWhenEmpty: true,
            query: "  ",
            isFilterUnconstrained: true,
            hasActiveDirectory: false,
            isBrowsingScopedRecent: false,
            isIndexingIdle: true
        ))
        XCTAssertFalse(SearchResultsViewController.shouldShowScopedReadyState(
            hideWhenEmpty: true,
            query: "",
            isFilterUnconstrained: true,
            hasActiveDirectory: false,
            isBrowsingScopedRecent: true,
            isIndexingIdle: true
        ))

        controller.displayResults([], preserveSelection: false)
        controller.updateTrackedVolumeStatuses([
            TestFixture.volumeStatus(
                volumeId: "vol-home2",
                configuredPath: "/Volumes/Home2",
                activePath: nil,
                displayName: "Home2",
                kind: "network",
                state: .offline,
                entryCount: 65_238
            )
        ])
        controller.emptyState = .scopedReady(scopeName: "Home2", entryCount: 65_238, isOffline: true)

        XCTAssertEqual(
            controller.emptyTitleLabel.stringValue,
            String(format: L("search.empty.scopedReady.title"), "Home2")
        )
        let formattedCount = NumberFormatter.localizedString(from: NSNumber(value: 65_238), number: .decimal)
        XCTAssertEqual(
            controller.emptySubtitleLabel.stringValue,
            String(format: L("search.empty.scopedReady.subtitleOffline"), formattedCount)
        )
        XCTAssertFalse(controller.emptyScopedButtonsRow.isHidden)
        XCTAssertTrue(controller.emptyVolumesSection.isHidden)
        XCTAssertTrue(controller.emptyNoMatchScopeRow.isHidden)
        XCTAssertTrue(controller.emptyNoMatchActionsGrid.isHidden)
        XCTAssertFalse(controller.emptySyntaxSection.isHidden)
        // emptyManageRulesButton 仍须为 emptyStateContainer 的首个直接 NSButton 子项
        XCTAssertTrue(
            controller.emptyStateContainer.arrangedSubviews.compactMap { $0 as? NSButton }.first
                === controller.emptyManageRulesButton
        )

        var browseCount = 0
        var switchAllCount = 0
        controller.onBrowseScopedRecent = { browseCount += 1 }
        controller.onSwitchToAllLocations = { switchAllCount += 1 }

        controller.emptyScopedBrowseRecentButton.sendAction(
            controller.emptyScopedBrowseRecentButton.action,
            to: controller.emptyScopedBrowseRecentButton.target
        )
        controller.emptyScopedAllLocationsButton.sendAction(
            controller.emptyScopedAllLocationsButton.action,
            to: controller.emptyScopedAllLocationsButton.target
        )
        XCTAssertEqual(browseCount, 1)
        XCTAssertEqual(switchAllCount, 1)

        // 受限作用域零命中（含行内 in: 交集）展示「在全部位置中搜索」主按钮
        controller.updateEmptyContext(query: "report", isFuzzyActive: false, isMatchPathActive: false)
        controller.updateEmptyScopeContext(scopeName: "Home1", hasInlineScope: true)
        controller.emptyState = .noMatches

        XCTAssertTrue(controller.emptyScopedButtonsRow.isHidden)
        XCTAssertFalse(controller.emptyNoMatchScopeRow.isHidden)
        XCTAssertFalse(controller.emptyNoMatchActionsGrid.isHidden)
        XCTAssertEqual(
            controller.emptySubtitleLabel.stringValue,
            String(format: L("search.empty.subtitleWithScopeAndInlineIn"), "report", "Home1")
        )
        XCTAssertEqual(controller.emptyNoMatchAllLocationsButton.title, L("search.empty.searchAllLocations"))

        controller.emptyNoMatchAllLocationsButton.sendAction(
            controller.emptyNoMatchAllLocationsButton.action,
            to: controller.emptyNoMatchAllLocationsButton.target
        )
        XCTAssertEqual(switchAllCount, 2)

        // 清除范围上下文后恢复常规无结果文案并隐藏恢复按钮行
        controller.updateEmptyScopeContext(scopeName: nil, hasInlineScope: false)
        XCTAssertTrue(controller.emptyNoMatchScopeRow.isHidden)
        XCTAssertEqual(
            controller.emptySubtitleLabel.stringValue,
            String(format: L("search.empty.subtitleWithQuery"), "report")
        )
    }

    @MainActor
    func testFocusDirectoryContextMenuTriggersDelegate() throws {
        let controller = SearchResultsViewController()
        _ = controller.view
        let delegate = MockDelegate()
        controller.delegate = delegate

        let fileItem = TestFixture.searchResult(name: "notes.md", path: "/Volumes/Home2/docs/notes.md")
        controller.displayResults([fileItem], preserveSelection: false)
        controller.selectFirstRow()

        controller.focusDirectorySelected()
        XCTAssertEqual(delegate.focusedDirectoryPaths, ["/Volumes/Home2/docs"])

        // 验证面包屑右键菜单包含聚焦此目录项
        let url = URL(fileURLWithPath: "/Volumes/Home2/docs")
        let breadcrumbMenu = try XCTUnwrap(controller.breadcrumbPathControl(controller.pathBar, menuFor: url))
        let focusItem = try XCTUnwrap(breadcrumbMenu.items.first { $0.title == L("search.ctx.focusDirectory") })
        XCTAssertTrue(controller.validateMenuItem(focusItem))
        _ = controller.perform(focusItem.action, with: focusItem)
        XCTAssertEqual(delegate.focusedDirectoryPaths, ["/Volumes/Home2/docs", "/Volumes/Home2/docs"])
    }
}
