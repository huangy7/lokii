import AppKit
import Quartz
import SwiftUI
import XCTest
@testable import LokiiAppLib

final class ToolkitUITests: XCTestCase {
    private final class MockLargeFilesEngine: LargeFilesEngineClient, @unchecked Sendable {
        private let lock = NSLock()
        private var _volumeStatuses: [FfiVolumeStatus]
        private var _queryHandler: ((FfiLargeFilesRequest) -> FfiLargeFilesResponse)?
        private(set) var getVolumeStatusesCallCount: Int = 0
        private(set) var queries: [FfiLargeFilesRequest] = []

        init(
            volumeStatuses: [FfiVolumeStatus] = [],
            queryHandler: ((FfiLargeFilesRequest) -> FfiLargeFilesResponse)? = nil
        ) {
            self._volumeStatuses = volumeStatuses
            self._queryHandler = queryHandler
        }

        func getVolumeStatuses() -> [FfiVolumeStatus] {
            lock.lock()
            defer { lock.unlock() }
            getVolumeStatusesCallCount += 1
            return _volumeStatuses
        }

        func queryLargeFiles(request: FfiLargeFilesRequest) -> FfiLargeFilesResponse {
            lock.lock()
            queries.append(request)
            let handler = _queryHandler
            lock.unlock()
            if let handler {
                return handler(request)
            }
            let zero = FfiLargeFilesCategoryStat(count: 0, bytes: 0)
            return FfiLargeFilesResponse(
                items: [],
                stats: FfiLargeFilesStats(
                    matchedFiles: 0,
                    matchedBytes: 0,
                    truncatedCount: 0,
                    skippedOfflineVolumes: 0,
                    durationMs: 1,
                    categories: FfiLargeFilesCategoryBreakdown(
                        all: zero,
                        video: zero,
                        audio: zero,
                        image: zero,
                        document: zero,
                        archive: zero,
                        code: zero,
                        other: zero
                    )
                ),
                error: nil
            )
        }

        func isItemOffline(_ path: String) -> Bool {
            false
        }
    }

    func testToolkitSectionCatalogAndSymbols() {
        XCTAssertEqual(ToolkitSection.allCases, [.largeFiles, .uninstaller])
        XCTAssertTrue(ToolkitSection.largeFiles.isAvailable)
        XCTAssertFalse(ToolkitSection.uninstaller.isAvailable)

        for section in ToolkitSection.allCases {
            XCTAssertFalse(section.title.isEmpty)
            XCTAssertFalse(section.subtitle.isEmpty)
            XCTAssertNotNil(NSImage(systemSymbolName: section.iconName, accessibilityDescription: nil))
        }
    }

    @MainActor
    func testVolumeScopePickerSummaryText() {
        let options = [
            ToolkitVolumeOption(volumeId: "vol-1", displayName: "SSD", kind: "local_external", isOffline: false, activeOrConfiguredPath: "/Volumes/SSD"),
            ToolkitVolumeOption(volumeId: "vol-2", displayName: "NAS", kind: "network", isOffline: false, activeOrConfiguredPath: "/Volumes/NAS"),
            ToolkitVolumeOption(volumeId: "vol-off", displayName: "Backup", kind: "local_external", isOffline: true, activeOrConfiguredPath: "/Volumes/Backup"),
        ]
        XCTAssertTrue(options[0].isLocalExternal)
        XCTAssertFalse(options[0].isNetwork)
        XCTAssertFalse(options[1].isLocalExternal)
        XCTAssertTrue(options[1].isNetwork)

        XCTAssertEqual(
            VolumeScopePicker.summaryText(
                includePrimary: true,
                selectedVolumeIds: ["vol-1"],
                volumeOptions: options,
                scopePath: "/Users/demo/Downloads"
            ),
            String(format: L("toolkit.scope.summary.scopedPath"), "/Users/demo/Downloads")
        )

        XCTAssertEqual(
            VolumeScopePicker.summaryText(
                includePrimary: true,
                selectedVolumeIds: ["vol-off"],
                volumeOptions: options,
                scopePath: nil
            ),
            L("toolkit.scope.summary.primaryOnly")
        )

        XCTAssertEqual(
            VolumeScopePicker.summaryText(
                includePrimary: true,
                selectedVolumeIds: ["vol-1", "vol-2", "vol-off"],
                volumeOptions: options,
                scopePath: nil
            ),
            String(format: L("toolkit.scope.summary.primaryPlusVolumes"), 2)
        )

        XCTAssertEqual(
            VolumeScopePicker.summaryText(
                includePrimary: false,
                selectedVolumeIds: ["vol-1", "vol-off"],
                volumeOptions: options,
                scopePath: nil
            ),
            String(format: L("toolkit.scope.summary.externalOnly"), 1)
        )

        XCTAssertEqual(
            VolumeScopePicker.summaryText(
                includePrimary: false,
                selectedVolumeIds: ["vol-off"],
                volumeOptions: options,
                scopePath: nil
            ),
            L("toolkit.scope.summary.none")
        )
    }

    @MainActor
    func testLargeFilesPaneHelpersAndCategoryCatalog() {
        XCTAssertFalse(LargeFilesPane.canQueryScope(includePrimary: false, selectedVolumeIds: [], scopePath: nil))
        XCTAssertTrue(LargeFilesPane.canQueryScope(includePrimary: true, selectedVolumeIds: [], scopePath: nil))
        XCTAssertTrue(LargeFilesPane.canQueryScope(includePrimary: false, selectedVolumeIds: ["vol-1"], scopePath: nil))
        XCTAssertTrue(LargeFilesPane.canQueryScope(includePrimary: false, selectedVolumeIds: [], scopePath: "/tmp"))
        XCTAssertEqual(LargeFilesPane.formatBytes(0), L("toolkit.largeFiles.zeroBytes"))

        for category in LargeFileCategoryFilter.allCases {
            XCTAssertNotNil(NSImage(systemSymbolName: category.iconName, accessibilityDescription: nil))
        }

        let zero = FfiLargeFilesCategoryStat(count: 0, bytes: 0)
        let breakdown = FfiLargeFilesCategoryBreakdown(
            all: FfiLargeFilesCategoryStat(count: 1, bytes: 1024),
            video: zero,
            audio: zero,
            image: zero,
            document: zero,
            archive: zero,
            code: zero,
            other: FfiLargeFilesCategoryStat(count: 1, bytes: 1024)
        )
        let emptyStats = FfiLargeFilesStats(
            matchedFiles: 1,
            matchedBytes: 1024,
            truncatedCount: 0,
            skippedOfflineVolumes: 0,
            durationMs: 1,
            categories: breakdown
        )
        XCTAssertTrue(LargeFilesPane.infoBadges(from: emptyStats).isEmpty)

        let populatedStats = FfiLargeFilesStats(
            matchedFiles: 600,
            matchedBytes: 10_000_000,
            truncatedCount: 100,
            skippedOfflineVolumes: 2,
            durationMs: 3,
            categories: breakdown
        )
        XCTAssertEqual(LargeFilesPane.infoBadges(from: populatedStats).count, 2)
    }

    @MainActor
    func testToolkitWindowControllerLifecycleAndScopeOpen() {
        let engine = MockLargeFilesEngine()
        var openPrefsCount = 0
        let controller = ToolkitWindowController(engine: engine) {
            openPrefsCount += 1
        }
        let initialCalls = engine.getVolumeStatusesCallCount

        XCTAssertTrue(controller.window?.styleMask.contains(.fullSizeContentView) == true)
        XCTAssertEqual(controller.window?.toolbarStyle, .unified)
        XCTAssertEqual(controller.window?.titlebarSeparatorStyle, NSTitlebarSeparatorStyle.none)
        XCTAssertGreaterThanOrEqual(controller.window?.minSize.width ?? 0, 1080)
        XCTAssertGreaterThanOrEqual(controller.window?.minSize.height ?? 0, 640)
        XCTAssertGreaterThanOrEqual(controller.window?.frame.width ?? 0, 1080)
        XCTAssertGreaterThanOrEqual(controller.window?.frame.height ?? 0, 640)
        XCTAssertEqual(openPrefsCount, 0)

        controller.open(section: .largeFiles, scopePath: nil)
        XCTAssertGreaterThan(engine.getVolumeStatusesCallCount, initialCalls)
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        let toolbarItems = controller.window?.toolbar?.items ?? []
        let hasSidebarToggle = toolbarItems.contains { item in
            item.itemIdentifier == .toggleSidebar
                || item.itemIdentifier.rawValue.localizedCaseInsensitiveContains("toggleSidebar")
                || item.action == #selector(NSSplitViewController.toggleSidebar(_:))
        }
        XCTAssertTrue(
            hasSidebarToggle,
            "Toolkit window toolbar must expose the native sidebar toggle button (found: \(toolbarItems.map { $0.itemIdentifier.rawValue }))"
        )

        let deadline1 = Date().addingTimeInterval(2.0)
        while engine.queries.isEmpty && Date() < deadline1 {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        XCTAssertFalse(engine.queries.isEmpty)

        controller.open(section: .largeFiles, scopePath: "/tmp/large-scope")
        XCTAssertEqual(controller.largeFilesViewModel.scopePath, "/tmp/large-scope")
        let deadline2 = Date().addingTimeInterval(2.0)
        while engine.queries.last?.scopePath != "/tmp/large-scope" && Date() < deadline2 {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        XCTAssertEqual(engine.queries.last?.scopePath, "/tmp/large-scope")

        let queryCountBeforeConfigReload = engine.queries.count
        NotificationCenter.default.post(name: SearchEngine.configReloadedNotification, object: nil)
        let deadline3 = Date().addingTimeInterval(2.0)
        while engine.queries.count == queryCountBeforeConfigReload && Date() < deadline3 {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        XCTAssertGreaterThan(engine.queries.count, queryCountBeforeConfigReload)

        controller.cancelActiveOperations()
        controller.close()
    }

    @MainActor
    func testLargeFilesListScrollViewHasBoundedViewportAndScrollsAllRows() {
        let items: [FfiLargeFileItem] = (0..<40).map { index in
            let size = UInt64(4_000_000_000 - index * 50_000_000)
            return FfiLargeFileItem(
                path: "/Users/demo/Downloads/file_\(index).iso",
                name: "file_\(index).iso",
                parent: "/Users/demo/Downloads",
                extension: "iso",
                size: size,
                modified: 1_700_000_000 + UInt64(index),
                createdAt: 1_690_000_000,
                volumeId: nil,
                volumeName: nil
            )
        }
        let totalBytes = items.reduce(into: UInt64(0)) { $0 += $1.size }
        let zero = FfiLargeFilesCategoryStat(count: 0, bytes: 0)
        let breakdown = FfiLargeFilesCategoryBreakdown(
            all: FfiLargeFilesCategoryStat(count: UInt64(items.count), bytes: totalBytes),
            video: zero,
            audio: zero,
            image: zero,
            document: zero,
            archive: FfiLargeFilesCategoryStat(count: UInt64(items.count), bytes: totalBytes),
            code: zero,
            other: zero
        )

        let engine = MockLargeFilesEngine { _ in
            FfiLargeFilesResponse(
                items: items,
                stats: FfiLargeFilesStats(
                    matchedFiles: UInt64(items.count),
                    matchedBytes: totalBytes,
                    truncatedCount: 0,
                    skippedOfflineVolumes: 0,
                    durationMs: 2,
                    categories: breakdown
                ),
                error: nil
            )
        }

        let controller = ToolkitWindowController(engine: engine)
        controller.open(section: .largeFiles, scopePath: nil)

        let deadline = Date().addingTimeInterval(2.0)
        while controller.largeFilesViewModel.displayedRows.count < 40 && Date() < deadline {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        XCTAssertEqual(controller.largeFilesViewModel.displayedRows.count, 40)

        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.2))
        controller.window?.contentView?.layoutSubtreeIfNeeded()

        var hostingScrollViews: [NSScrollView] = []
        func collectHostingScrollViews(in view: NSView) {
            if let sv = view as? NSScrollView,
               String(describing: type(of: sv)).contains("HostingScrollView") {
                hostingScrollViews.append(sv)
            }
            for subview in view.subviews {
                collectHostingScrollViews(in: subview)
            }
        }
        if let contentView = controller.window?.contentView {
            collectHostingScrollViews(in: contentView)
        }

        XCTAssertEqual(hostingScrollViews.count, 1, "Detail pane should contain a single HostingScrollView for file rows")
        guard let listScrollView = hostingScrollViews.first,
              let windowHeight = controller.window?.frame.height,
              let documentHeight = listScrollView.documentView?.frame.height else {
            XCTFail("Missing list NSScrollView or documentView")
            return
        }

        let viewportHeight = listScrollView.contentView.bounds.height
        XCTAssertGreaterThanOrEqual(listScrollView.contentView.bounds.width, 600)
        XCTAssertGreaterThan(viewportHeight, 200)
        XCTAssertLessThan(viewportHeight, windowHeight)
        XCTAssertGreaterThan(documentHeight, viewportHeight)
        // Sonoma 行高 44pt：40 行文档高度至少为 40 * 44
        XCTAssertGreaterThanOrEqual(documentHeight, 40 * 44)
        XCTAssertTrue(listScrollView.hasVerticalScroller)

        let maxScrollY = documentHeight - viewportHeight
        listScrollView.contentView.scroll(to: NSPoint(x: 0, y: maxScrollY))
        listScrollView.reflectScrolledClipView(listScrollView.contentView)
        XCTAssertGreaterThan(listScrollView.contentView.bounds.origin.y, 0)

        if let minSize = controller.window?.minSize {
            controller.window?.setContentSize(minSize)
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.1))
            controller.window?.contentView?.layoutSubtreeIfNeeded()
            XCTAssertGreaterThanOrEqual(listScrollView.contentView.bounds.width, 600)
        }

        controller.cancelActiveOperations()
        controller.close()
    }

    @MainActor
    func testToolkitWindowControllerDeallocatesCleanly() {
        weak var weakController: ToolkitWindowController?
        weak var weakWindow: NSWindow?

        autoreleasepool {
            let engine = MockLargeFilesEngine()
            var controller: ToolkitWindowController? = ToolkitWindowController(engine: engine)
            weakController = controller
            weakWindow = controller?.window

            controller?.open(section: .largeFiles, scopePath: nil)
            controller?.close()
            controller = nil
        }

        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        XCTAssertNil(weakController, "ToolkitWindowController should deallocate without retain cycles")
        XCTAssertNil(weakWindow, "ToolkitWindowController's NSWindow should deallocate without retain cycles")
    }

    func testLocalizationKeysExistInBothBundles() throws {
        let zhContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")

        let zhKeys = parseLocalizationKeys(in: zhContent)
        let enKeys = parseLocalizationKeys(in: enContent)
        XCTAssertEqual(zhKeys, enKeys, "zh-Hans and en Localizable.strings must define identical key sets")

        let requiredKeys = [
            "menu.toolkit",
            "tray.toolkit",
            "search.ctx.findLargeFilesInDirectory",
            "toolkit.windowTitle",
            "toolkit.sidebar.subtitle",
            "toolkit.sidebar.sectionCleanup",
            "toolkit.sidebar.scanSettings",
            "toolkit.badge.comingSoon",
            "toolkit.action.backToLargeFiles",
            "toolkit.section.largeFiles",
            "toolkit.section.largeFiles.subtitle",
            "toolkit.section.uninstaller",
            "toolkit.section.uninstaller.subtitle",
            "toolkit.scope.summary.scopedPath",
            "toolkit.scope.summary.primaryOnly",
            "toolkit.scope.summary.primaryPlusVolumes",
            "toolkit.scope.summary.externalOnly",
            "toolkit.scope.summary.none",
            "toolkit.scope.pinnedFolder",
            "toolkit.scope.selectFolder",
            "toolkit.scope.clearFolder",
            "toolkit.scope.includeLocations",
            "toolkit.scope.primaryLocation",
            "toolkit.scope.networkTag",
            "toolkit.scope.offlineTag",
            "toolkit.minSize.all",
            "toolkit.minSize.hundredMB",
            "toolkit.minSize.oneGB",
            "toolkit.minSize.customTitle",
            "toolkit.minSize.customPlaceholder",
            "toolkit.minSize.apply",
            "toolkit.minSize.invalidHint",
            "toolkit.largeFiles.refresh",
            "toolkit.largeFiles.refreshTooltip",
            "toolkit.largeFiles.searchPlaceholder",
            "toolkit.largeFiles.zeroBytes",
            "toolkit.largeFiles.category.all",
            "toolkit.largeFiles.category.video",
            "toolkit.largeFiles.category.audio",
            "toolkit.largeFiles.category.image",
            "toolkit.largeFiles.category.document",
            "toolkit.largeFiles.category.archive",
            "toolkit.largeFiles.category.code",
            "toolkit.largeFiles.category.other",
            "toolkit.largeFiles.filterLocationPrefix",
            "toolkit.largeFiles.filterMinSizePrefix",
            "toolkit.largeFiles.column.name",
            "toolkit.largeFiles.column.modified",
            "toolkit.largeFiles.column.size",
            "toolkit.largeFiles.infoDetailsTitle",
            "toolkit.largeFiles.info.offlineVolumes",
            "toolkit.largeFiles.info.truncatedCount",
            "toolkit.largeFiles.selectAll",
            "toolkit.largeFiles.deselectAll",
            "toolkit.largeFiles.noScopeTitle",
            "toolkit.largeFiles.noScopeDescription",
            "toolkit.largeFiles.includePrimaryAction",
            "toolkit.largeFiles.summary.empty",
            "toolkit.largeFiles.emptySuggestDescription",
            "toolkit.largeFiles.quickThresholdHundredMB",
            "toolkit.largeFiles.quickThresholdAll",
            "toolkit.largeFiles.quickResetCategory",
            "toolkit.largeFiles.quickChooseFolder",
            "toolkit.largeFiles.searchNoMatch",
            "toolkit.largeFiles.clearSearch",
            "toolkit.largeFiles.bottomSelectedLabel",
            "toolkit.largeFiles.bottomSelectedCountLabel",
            "toolkit.largeFiles.bottomTotalLabel",
            "toolkit.largeFiles.clearSelection",
            "toolkit.largeFiles.moveToTrash",
            "toolkit.largeFiles.trashConfirmMessage",
            "toolkit.largeFiles.action.quickLook",
            "toolkit.largeFiles.action.open",
            "toolkit.largeFiles.action.revealInFinder",
            "toolkit.largeFiles.action.copyPath",
            "toolkit.largeFiles.action.more",
        ]

        for key in requiredKeys {
            XCTAssertTrue(zhKeys.contains(key), "Missing key \(key) in Localizable.strings")
        }
    }

    private func parseLocalizationKeys(in content: String) -> Set<String> {
        var keys = Set<String>()
        for line in content.components(separatedBy: .newlines) {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            guard trimmed.hasPrefix("\""), let eqRange = trimmed.range(of: "\" = \"") else {
                continue
            }
            let keyStart = trimmed.index(after: trimmed.startIndex)
            let key = String(trimmed[keyStart..<eqRange.lowerBound])
            keys.insert(key)
        }
        return keys
    }

    @MainActor
    func testLargeFilesQuickLookHostCoordinatorStepsConsecutivelyAndSkipsOffline() {
        let rows: [(path: String, offline: Bool)] = [
            ("/tmp/lf_1.dmg", false),
            ("/Volumes/NAS/lf_offline.iso", true),
            ("/tmp/lf_2.zip", false),
            ("/tmp/lf_3.mov", false),
        ]

        let coordinator = QuickLookHost.Coordinator()
        coordinator.previewURL = URL(fileURLWithPath: rows[0].path)
        coordinator.onStepPreview = { currentPath, delta in
            let curIdx = currentPath.flatMap { path in
                rows.firstIndex(where: { $0.path == path })
            } ?? -1
            guard let nextIdx = QuickLookNavigation.nextPreviewableIndex(
                from: curIdx,
                delta: delta,
                count: rows.count,
                isPreviewable: { !rows[$0].offline }
            ) else {
                return nil
            }
            return URL(fileURLWithPath: rows[nextIdx].path)
        }

        let down = NSEvent.keyEvent(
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
        let up = NSEvent.keyEvent(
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
        let escape = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 53
        )!

        // 连续 Down：跳过离线项到达第 2 项、第 3 项，越界保留当前 URL
        XCTAssertTrue(coordinator.previewPanel(nil, handle: down))
        XCTAssertEqual(coordinator.previewURL?.path, "/tmp/lf_2.zip")
        XCTAssertTrue(coordinator.previewPanel(nil, handle: down))
        XCTAssertEqual(coordinator.previewURL?.path, "/tmp/lf_3.mov")
        XCTAssertTrue(coordinator.previewPanel(nil, handle: down))
        XCTAssertEqual(coordinator.previewURL?.path, "/tmp/lf_3.mov")

        // 连续 Up：返回第 2 项并跳过离线项回到第 0 项
        XCTAssertTrue(coordinator.previewPanel(nil, handle: up))
        XCTAssertEqual(coordinator.previewURL?.path, "/tmp/lf_2.zip")
        XCTAssertTrue(coordinator.previewPanel(nil, handle: up))
        XCTAssertEqual(coordinator.previewURL?.path, "/tmp/lf_1.dmg")
        XCTAssertTrue(coordinator.previewPanel(nil, handle: up))
        XCTAssertEqual(coordinator.previewURL?.path, "/tmp/lf_1.dmg")

        // 非上下键返回 false
        XCTAssertFalse(coordinator.previewPanel(nil, handle: escape))
    }

    @MainActor
    func testWindowControllersReleaseContentAndNotifyOnClose() {
        let toolkit = ToolkitWindowController(engine: MockLargeFilesEngine())
        var toolkitClosed = false
        toolkit.onClosed = { toolkitClosed = true }
        toolkit.windowWillClose(Notification(name: NSWindow.willCloseNotification, object: toolkit.window))
        XCTAssertNil(toolkit.window?.contentViewController)

        let prefs = PreferencesWindowController(engine: SearchEngine())
        var prefsClosed = false
        prefs.onClosed = { prefsClosed = true }
        prefs.windowWillClose(Notification(name: NSWindow.willCloseNotification, object: prefs.window))
        XCTAssertNil(prefs.window?.contentViewController)

        let exp = expectation(description: "onClosed callbacks invoked")
        DispatchQueue.main.async {
            exp.fulfill()
        }
        wait(for: [exp], timeout: 1.0)
        XCTAssertTrue(toolkitClosed)
        XCTAssertTrue(prefsClosed)
    }
}
