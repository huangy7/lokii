import AppKit
import SwiftUI
import XCTest
@testable import LokiiAppLib

final class ToolkitUITests: XCTestCase {
    private final class MockDuplicateScanEngine: DuplicateScanEngineClient, @unchecked Sendable {
        private let lock = NSLock()
        private var _volumeStatuses: [FfiVolumeStatus]
        private var nextTaskId: UInt64 = 1
        private(set) var getVolumeStatusesCallCount: Int = 0
        private(set) var startedRequests: [FfiDuplicateScanRequest] = []
        private(set) var cancelledTaskIds: [UInt64] = []

        init(volumeStatuses: [FfiVolumeStatus] = []) {
            self._volumeStatuses = volumeStatuses
        }

        func getVolumeStatuses() -> [FfiVolumeStatus] {
            lock.lock()
            defer { lock.unlock() }
            getVolumeStatusesCallCount += 1
            return _volumeStatuses
        }

        func startDuplicateScan(request: FfiDuplicateScanRequest, callback: DuplicateScanCallback) -> UInt64 {
            lock.lock()
            defer { lock.unlock() }
            let id = nextTaskId
            nextTaskId += 1
            startedRequests.append(request)
            return id
        }

        func cancelDuplicateScan(taskId: UInt64) {
            lock.lock()
            defer { lock.unlock() }
            cancelledTaskIds.append(taskId)
        }

        func isItemOffline(_ path: String) -> Bool {
            false
        }
    }

    private func makeGroup(hash: String, size: UInt64 = 10_485_760) -> FfiDuplicateGroup {
        let items = [
            FfiDuplicateItem(
                path: "/tmp/\(hash)-a.bin",
                name: "\(hash)-a.bin",
                parent: "/tmp",
                size: size,
                modified: 100,
                createdAt: 50,
                volumeId: nil,
                volumeName: nil
            ),
            FfiDuplicateItem(
                path: "/tmp/\(hash)-b.bin",
                name: "\(hash)-b.bin",
                parent: "/tmp",
                size: size,
                modified: 90,
                createdAt: 40,
                volumeId: nil,
                volumeName: nil
            ),
        ]
        return FfiDuplicateGroup(
            contentHash: hash,
            fileSize: size,
            reclaimableBytes: size,
            items: items
        )
    }

    func testToolkitSectionContainsOnlyDuplicates() {
        XCTAssertEqual(ToolkitSection.allCases, [.duplicates])
        XCTAssertEqual(ToolkitSection.duplicates.id, "duplicates")
        XCTAssertEqual(ToolkitSection.duplicates.iconName, "doc.on.doc")
        XCTAssertFalse(ToolkitSection.duplicates.title.isEmpty)
        XCTAssertNotNil(NSImage(systemSymbolName: ToolkitSection.duplicates.iconName, accessibilityDescription: nil))
    }

    @MainActor
    func testVolumeScopePickerSummaryText() {
        let options = [
            DuplicateVolumeOption(volumeId: "vol-1", displayName: "SSD", kind: "local_external", isOffline: false, activeOrConfiguredPath: "/Volumes/SSD"),
            DuplicateVolumeOption(volumeId: "vol-2", displayName: "NAS", kind: "network", isOffline: false, activeOrConfiguredPath: "/Volumes/NAS"),
            DuplicateVolumeOption(volumeId: "vol-off", displayName: "Backup", kind: "local_external", isOffline: true, activeOrConfiguredPath: "/Volumes/Backup"),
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
    func testDuplicatesPaneCanStartScan() {
        XCTAssertFalse(DuplicatesPane.canStartScan(includePrimary: false, selectedVolumeIds: [], scopePath: nil))
        XCTAssertTrue(DuplicatesPane.canStartScan(includePrimary: true, selectedVolumeIds: [], scopePath: nil))
        XCTAssertTrue(DuplicatesPane.canStartScan(includePrimary: false, selectedVolumeIds: ["vol-1"], scopePath: nil))
        XCTAssertTrue(DuplicatesPane.canStartScan(includePrimary: false, selectedVolumeIds: [], scopePath: "/tmp"))
    }

    @MainActor
    func testDuplicatesPaneDefaultExpandedHashes() {
        let smallGroups = (0..<12).map { makeGroup(hash: "h\($0)") }
        XCTAssertEqual(DuplicatesPane.defaultExpandedHashes(for: smallGroups).count, 12)

        let largeGroups = (0..<40).map { makeGroup(hash: "h\($0)") }
        let expanded = DuplicatesPane.defaultExpandedHashes(for: largeGroups)
        XCTAssertEqual(expanded.count, 10)
        XCTAssertTrue(expanded.contains("h0"))
        XCTAssertTrue(expanded.contains("h9"))
        XCTAssertFalse(expanded.contains("h10"))
    }

    @MainActor
    func testDuplicatesPaneSkipStatBadges() {
        let emptyStats = FfiDuplicateScanStats(
            bucketedCandidates: 10,
            samplingEliminated: 8,
            verifiedGroups: 1,
            totalReclaimableBytes: 1024,
            truncatedGroupCount: 0,
            skippedOfflineVolumes: 0,
            skippedDatalessFiles: 0,
            skippedHardlinkAliases: 0,
            skippedSymlinks: 0,
            skippedUnreadableFiles: 0,
            skippedMissingOrChanged: 0,
            durationMs: 12
        )
        XCTAssertTrue(DuplicatesPane.skipStatBadges(from: emptyStats).isEmpty)

        let populatedStats = FfiDuplicateScanStats(
            bucketedCandidates: 100,
            samplingEliminated: 50,
            verifiedGroups: 10,
            totalReclaimableBytes: 1024,
            truncatedGroupCount: 2,
            skippedOfflineVolumes: 1,
            skippedDatalessFiles: 3,
            skippedHardlinkAliases: 4,
            skippedSymlinks: 5,
            skippedUnreadableFiles: 6,
            skippedMissingOrChanged: 7,
            durationMs: 42
        )
        let badges = DuplicatesPane.skipStatBadges(from: populatedStats)
        XCTAssertEqual(badges.count, 7)
    }

    @MainActor
    func testToolkitWindowControllerLifecycleAndScopeOpen() {
        let engine = MockDuplicateScanEngine()
        let controller = ToolkitWindowController(engine: engine)
        let initialCalls = engine.getVolumeStatusesCallCount

        controller.open(section: .duplicates, scopePath: nil)
        XCTAssertGreaterThan(engine.getVolumeStatusesCallCount, initialCalls)
        XCTAssertFalse(controller.duplicatesViewModel.isScanning)
        XCTAssertEqual(controller.window?.minSize, NSSize(width: 780, height: 520))

        controller.open(section: .duplicates, scopePath: "/tmp/dup-scope")
        XCTAssertTrue(controller.duplicatesViewModel.isScanning)
        XCTAssertEqual(controller.duplicatesViewModel.scopePath, "/tmp/dup-scope")
        XCTAssertEqual(engine.startedRequests.last?.scopePath, "/tmp/dup-scope")

        let activeTaskId = controller.duplicatesViewModel.currentTaskId
        XCTAssertNotNil(activeTaskId)

        if let window = controller.window {
            controller.windowWillClose(Notification(name: NSWindow.willCloseNotification, object: window))
        }
        XCTAssertFalse(controller.duplicatesViewModel.isScanning)
        XCTAssertEqual(engine.cancelledTaskIds.last, activeTaskId)

        controller.open(section: .duplicates, scopePath: "/tmp/dup-scope-2")
        let secondTaskId = controller.duplicatesViewModel.currentTaskId
        XCTAssertNotNil(secondTaskId)
        controller.cancelActiveOperations()
        XCTAssertFalse(controller.duplicatesViewModel.isScanning)
        XCTAssertEqual(engine.cancelledTaskIds.last, secondTaskId)
        controller.close()
    }

    @MainActor
    func testToolkitWindowControllerDeallocatesCleanly() {
        weak var weakController: ToolkitWindowController?
        weak var weakWindow: NSWindow?

        autoreleasepool {
            let engine = MockDuplicateScanEngine()
            var controller: ToolkitWindowController? = ToolkitWindowController(engine: engine)
            weakController = controller
            weakWindow = controller?.window

            controller?.open(section: .duplicates, scopePath: nil)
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
            "search.ctx.findDuplicatesInDirectory",
            "toolkit.windowTitle",
            "toolkit.section.duplicates",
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
            "toolkit.duplicates.minSizeLabel",
            "toolkit.duplicates.minSize.all",
            "toolkit.duplicates.minSize.oneMB",
            "toolkit.duplicates.minSize.tenMB",
            "toolkit.duplicates.minSize.hundredMB",
            "toolkit.duplicates.categoryLabel",
            "toolkit.duplicates.category.all",
            "toolkit.duplicates.category.image",
            "toolkit.duplicates.category.media",
            "toolkit.duplicates.category.document",
            "toolkit.duplicates.category.archive",
            "toolkit.duplicates.category.code",
            "toolkit.duplicates.startScan",
            "toolkit.duplicates.rescan",
            "toolkit.duplicates.cancelScan",
            "toolkit.duplicates.scanNow",
            "toolkit.duplicates.phase.collecting",
            "toolkit.duplicates.phase.sampling",
            "toolkit.duplicates.phase.hashing",
            "toolkit.duplicates.progress.items",
            "toolkit.duplicates.progress.itemsCountOnly",
            "toolkit.duplicates.summary.found",
            "toolkit.duplicates.summary.empty",
            "toolkit.duplicates.emptyTitle",
            "toolkit.duplicates.emptyDescription",
            "toolkit.duplicates.skip.offlineVolumes",
            "toolkit.duplicates.skip.datalessFiles",
            "toolkit.duplicates.skip.hardlinkAliases",
            "toolkit.duplicates.skip.symlinks",
            "toolkit.duplicates.skip.unreadableFiles",
            "toolkit.duplicates.skip.missingOrChanged",
            "toolkit.duplicates.skip.truncatedGroups",
            "toolkit.duplicates.retainNewest",
            "toolkit.duplicates.retainOldest",
            "toolkit.duplicates.retainShortestPath",
            "toolkit.duplicates.clearSelection",
            "toolkit.duplicates.expandAll",
            "toolkit.duplicates.collapseAll",
            "toolkit.duplicates.copyCountBadge",
            "toolkit.duplicates.reclaimableBadge",
            "toolkit.duplicates.selectedInGroupBadge",
            "toolkit.duplicates.keepAtLeastOneTip",
            "toolkit.duplicates.action.quickLook",
            "toolkit.duplicates.action.open",
            "toolkit.duplicates.action.revealInFinder",
            "toolkit.duplicates.action.copyPath",
            "toolkit.duplicates.selectedSummary",
            "toolkit.duplicates.noneSelected",
            "toolkit.duplicates.moveToTrash",
            "toolkit.duplicates.trashConfirmMessage",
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
}
