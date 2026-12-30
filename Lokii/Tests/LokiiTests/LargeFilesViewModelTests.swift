import XCTest
@testable import LokiiAppLib

final class LargeFilesViewModelTests: XCTestCase {
    private static func emptyBreakdown() -> FfiLargeFilesCategoryBreakdown {
        let zero = FfiLargeFilesCategoryStat(count: 0, bytes: 0)
        return FfiLargeFilesCategoryBreakdown(
            all: zero,
            video: zero,
            audio: zero,
            image: zero,
            document: zero,
            archive: zero,
            code: zero,
            other: zero
        )
    }

    private final class MockLargeFilesEngine: LargeFilesEngineClient, @unchecked Sendable {
        private let lock = NSLock()
        private var _volumeStatuses: [FfiVolumeStatus]
        private var _offlinePaths: Set<String>
        private var _queryHandler: ((FfiLargeFilesRequest) -> FfiLargeFilesResponse)?
        private(set) var requests: [FfiLargeFilesRequest] = []

        init(
            volumeStatuses: [FfiVolumeStatus] = [],
            offlinePaths: Set<String> = []
        ) {
            self._volumeStatuses = volumeStatuses
            self._offlinePaths = offlinePaths
        }

        func setVolumeStatuses(_ statuses: [FfiVolumeStatus]) {
            lock.lock()
            _volumeStatuses = statuses
            lock.unlock()
        }

        func setQueryHandler(_ handler: @escaping (FfiLargeFilesRequest) -> FfiLargeFilesResponse) {
            lock.lock()
            _queryHandler = handler
            lock.unlock()
        }

        func getVolumeStatuses() -> [FfiVolumeStatus] {
            lock.lock()
            defer { lock.unlock() }
            return _volumeStatuses
        }

        func queryLargeFiles(request: FfiLargeFilesRequest) -> FfiLargeFilesResponse {
            lock.lock()
            requests.append(request)
            let handler = _queryHandler
            lock.unlock()
            if let handler {
                return handler(request)
            }
            return FfiLargeFilesResponse(
                items: [],
                stats: FfiLargeFilesStats(
                    matchedFiles: 0,
                    matchedBytes: 0,
                    truncatedCount: 0,
                    skippedOfflineVolumes: 0,
                    durationMs: 1,
                    categories: LargeFilesViewModelTests.emptyBreakdown()
                ),
                error: nil
            )
        }

        func isItemOffline(_ path: String) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            return _offlinePaths.contains(path)
        }
    }

    private func makeVolumeStatus(
        volumeId: String,
        displayName: String = "Disk",
        kind: String = "local_external",
        state: FfiVolumeState = .online
    ) -> FfiVolumeStatus {
        FfiVolumeStatus(
            volumeId: volumeId,
            configuredPath: "/Volumes/\(displayName)",
            activePath: state == .online ? "/Volumes/\(displayName)" : nil,
            displayName: displayName,
            kind: kind,
            state: state,
            entryCount: 100,
            lastSyncAt: nil,
            isRemounted: false,
            hasCache: true,
            confirmReason: nil,
            scannedCount: 0,
            supportsPersistentJournal: kind == "local_external",
            updateMode: .live,
            networkLiveWatchState: .disabled,
            mountUrl: nil
        )
    }

    private func makeItem(
        path: String,
        size: UInt64,
        modified: UInt64 = 1_700_000_000,
        extension ext: String = "bin",
        category: FfiLargeFileCategory = .other,
        volumeId: String? = nil,
        volumeName: String? = nil
    ) -> FfiLargeFileItem {
        let name = (path as NSString).lastPathComponent
        let parent = (path as NSString).deletingLastPathComponent
        return FfiLargeFileItem(
            path: path,
            name: name,
            parent: parent,
            extension: ext,
            category: category,
            size: size,
            modified: modified,
            createdAt: 1_690_000_000,
            volumeId: volumeId,
            volumeName: volumeName
        )
    }

    private func makeStats(
        matchedFiles: UInt64 = 0,
        matchedBytes: UInt64 = 0,
        all: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0),
        video: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0),
        audio: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0),
        image: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0),
        document: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0),
        archive: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0),
        code: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0),
        other: FfiLargeFilesCategoryStat = FfiLargeFilesCategoryStat(count: 0, bytes: 0)
    ) -> FfiLargeFilesStats {
        FfiLargeFilesStats(
            matchedFiles: matchedFiles,
            matchedBytes: matchedBytes,
            truncatedCount: 0,
            skippedOfflineVolumes: 0,
            durationMs: 2,
            categories: FfiLargeFilesCategoryBreakdown(
                all: all,
                video: video,
                audio: audio,
                image: image,
                document: document,
                archive: archive,
                code: code,
                other: other
            )
        )
    }

    @MainActor
    private func waitUntil(timeout: TimeInterval = 2.0, _ predicate: @MainActor () -> Bool) {
        let deadline = Date().addingTimeInterval(timeout)
        while !predicate() && Date() < deadline {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
    }

    @MainActor
    func testCustomSizeThresholdParsingAndHomeAbbreviation() {
        XCTAssertEqual(LargeFilesViewModel.parseCustomSizeBytes(text: "0", unit: .mb), 0)
        XCTAssertEqual(LargeFilesViewModel.parseCustomSizeBytes(text: "2", unit: .gb), 2 * 1_073_741_824)
        XCTAssertEqual(LargeFilesViewModel.parseCustomSizeBytes(text: "1.5", unit: .gb), 1_610_612_736)
        XCTAssertEqual(LargeFilesViewModel.parseCustomSizeBytes(text: "500", unit: .mb), 500 * 1_048_576)
        XCTAssertEqual(LargeFilesViewModel.parseCustomSizeBytes(text: "256", unit: .kb), 256 * 1_024)

        XCTAssertNil(LargeFilesViewModel.parseCustomSizeBytes(text: "", unit: .mb))
        XCTAssertNil(LargeFilesViewModel.parseCustomSizeBytes(text: "-5", unit: .gb))
        XCTAssertNil(LargeFilesViewModel.parseCustomSizeBytes(text: "abc", unit: .kb))

        XCTAssertEqual(LargeFilesViewModel.formattedThresholdLabel(bytes: 0), L("toolkit.minSize.all"))
        XCTAssertEqual(LargeFilesViewModel.formattedThresholdLabel(bytes: 104_857_600), "≥ 100 MB")
        XCTAssertEqual(LargeFilesViewModel.formattedThresholdLabel(bytes: 1_073_741_824), "≥ 1 GB")
        XCTAssertEqual(LargeFilesViewModel.formattedThresholdLabel(bytes: 1_610_612_736), "≥ 1.5 GB")

        XCTAssertEqual(
            LargeFilesViewModel.abbreviateHomePath("/Users/alice/Downloads", homeDirectory: "/Users/alice"),
            "~/Downloads"
        )
        XCTAssertEqual(
            LargeFilesViewModel.abbreviateHomePath("/Users/alice", homeDirectory: "/Users/alice"),
            "~"
        )
        // 兄弟用户目录边界防护
        XCTAssertEqual(
            LargeFilesViewModel.abbreviateHomePath("/Users/alice2/Downloads", homeDirectory: "/Users/alice"),
            "/Users/alice2/Downloads"
        )
    }

    @MainActor
    func testVolumeScopePreselectsLocalExternalExcludesNetworkAndRefreshesChanges() {
        let engine = MockLargeFilesEngine(volumeStatuses: [
            makeVolumeStatus(volumeId: "usb-1", displayName: "SSD", kind: "local_external", state: .online),
            makeVolumeStatus(volumeId: "smb-1", displayName: "NAS", kind: "network", state: .online),
            makeVolumeStatus(volumeId: "off-1", displayName: "Backup", kind: "local_external", state: .offline),
        ])

        let vm = LargeFilesViewModel(engine: engine)
        XCTAssertEqual(vm.selectedVolumeIds, Set(["usb-1"]))
        XCTAssertEqual(vm.volumeOptions.count, 3)

        vm.selectedVolumeIds.remove("usb-1")
        vm.selectedVolumeIds.insert("smb-1")
        engine.setVolumeStatuses([
            makeVolumeStatus(volumeId: "usb-1", displayName: "SSD", kind: "local_external", state: .online),
            makeVolumeStatus(volumeId: "smb-1", displayName: "NAS", kind: "network", state: .offline),
            makeVolumeStatus(volumeId: "usb-2", displayName: "Thumb", kind: "local_external", state: .online),
        ])
        vm.refreshVolumeScopes()
        XCTAssertEqual(vm.selectedVolumeIds, Set(["usb-2"]))
    }

    @MainActor
    func testRefreshDiscardsStaleResponsesAndHandlesErrors() {
        let engine = MockLargeFilesEngine()
        let stateLock = NSLock()
        var firstEntered = false
        let allowFirstFinish = DispatchSemaphore(value: 0)

        engine.setQueryHandler { req in
            if req.minSizeBytes == 100 {
                stateLock.lock()
                firstEntered = true
                stateLock.unlock()
                allowFirstFinish.wait()
                return FfiLargeFilesResponse(
                    items: [self.makeItem(path: "/tmp/stale.bin", size: 9_999)],
                    stats: self.makeStats(
                        matchedFiles: 1,
                        matchedBytes: 9_999,
                        all: FfiLargeFilesCategoryStat(count: 1, bytes: 9_999),
                        other: FfiLargeFilesCategoryStat(count: 1, bytes: 9_999)
                    ),
                    error: nil
                )
            }
            return FfiLargeFilesResponse(
                items: [self.makeItem(path: "/tmp/fresh.mov", size: 2_048, extension: "mov")],
                stats: self.makeStats(
                    matchedFiles: 1,
                    matchedBytes: 2_048,
                    all: FfiLargeFilesCategoryStat(count: 1, bytes: 2_048),
                    video: FfiLargeFilesCategoryStat(count: 1, bytes: 2_048)
                ),
                error: nil
            )
        }

        let vm = LargeFilesViewModel(engine: engine)
        vm.minSizeBytes = 100
        vm.refresh()
        waitUntil {
            stateLock.lock()
            defer { stateLock.unlock() }
            return firstEntered
        }

        vm.minSizeBytes = 200
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 1 }
        XCTAssertEqual(vm.items.first?.path, "/tmp/fresh.mov")

        allowFirstFinish.signal()
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        XCTAssertEqual(vm.items.first?.path, "/tmp/fresh.mov")

        engine.setQueryHandler { _ in
            FfiLargeFilesResponse(items: [], stats: self.makeStats(), error: "卷已离线")
        }
        vm.refresh()
        waitUntil { !vm.isLoading && vm.errorMessage != nil }
        XCTAssertEqual(vm.errorMessage, "卷已离线")
        XCTAssertTrue(vm.items.isEmpty)
        XCTAssertNil(vm.stats)
    }

    @MainActor
    func testFilterSortSelectionAndTrashRemovalDecrementBreakdownAccurately() {
        let engine = MockLargeFilesEngine()
        let video = makeItem(path: "/tmp/beta.mp4", size: 2_000, modified: 200, extension: "mp4", category: .video)
        let audio = makeItem(path: "/tmp/song.flac", size: 1_500, modified: 250, extension: "flac", category: .audio)
        let archive = makeItem(path: "/tmp/alpha.dmg", size: 5_000, modified: 100, extension: "dmg", category: .archive)
        let other = makeItem(path: "/sub/dump.hprof", size: 1_000, modified: 300, extension: "hprof", category: .other)

        engine.setQueryHandler { _ in
            FfiLargeFilesResponse(
                items: [archive, video, audio, other],
                stats: self.makeStats(
                    matchedFiles: 4,
                    matchedBytes: 9_500,
                    all: FfiLargeFilesCategoryStat(count: 4, bytes: 9_500),
                    video: FfiLargeFilesCategoryStat(count: 1, bytes: 2_000),
                    audio: FfiLargeFilesCategoryStat(count: 1, bytes: 1_500),
                    archive: FfiLargeFilesCategoryStat(count: 1, bytes: 5_000),
                    other: FfiLargeFilesCategoryStat(count: 1, bytes: 1_000)
                ),
                error: nil
            )
        }

        let vm = LargeFilesViewModel(engine: engine)
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 4 }

        XCTAssertEqual(vm.displayedItems.map(\.name), ["alpha.dmg", "beta.mp4", "song.flac", "dump.hprof"])
        XCTAssertEqual(vm.displayedRows.count, 4)
        XCTAssertEqual(vm.displayedRows.first?.formattedSize, LargeFilesPane.formatBytes(5_000))
        XCTAssertEqual(vm.displayedRows.first?.formattedModified, LargeFilesPane.formatTimestamp(100))
        XCTAssertEqual(vm.allFilesTotalBytes, 9_500)

        vm.toggleSelection(for: "/tmp/alpha.dmg")
        XCTAssertEqual(vm.selectedPaths, Set(["/tmp/alpha.dmg"]))

        // 点击修改时间列：默认按最新修改降序，再次点击切换升序，且不改变复选框选中集。
        vm.toggleSort(by: .modified)
        XCTAssertEqual(vm.sortColumn, .modified)
        XCTAssertFalse(vm.sortAscending)
        XCTAssertEqual(vm.displayedItems.map(\.name), ["dump.hprof", "song.flac", "beta.mp4", "alpha.dmg"])
        XCTAssertEqual(vm.selectedPaths, Set(["/tmp/alpha.dmg"]))

        vm.toggleSort(by: .modified)
        XCTAssertTrue(vm.sortAscending)
        XCTAssertEqual(vm.displayedItems.map(\.name), ["alpha.dmg", "beta.mp4", "song.flac", "dump.hprof"])

        // 点击文件名列：默认 A→Z 升序，再次点击 Z→A 降序。
        vm.toggleSort(by: .name)
        XCTAssertEqual(vm.sortColumn, .name)
        XCTAssertTrue(vm.sortAscending)
        XCTAssertEqual(vm.displayedItems.map(\.name), ["alpha.dmg", "beta.mp4", "dump.hprof", "song.flac"])

        vm.toggleSort(by: .name)
        XCTAssertFalse(vm.sortAscending)
        XCTAssertEqual(vm.displayedItems.map(\.name), ["song.flac", "dump.hprof", "beta.mp4", "alpha.dmg"])

        // 点击大小列：默认按体积降序，再次点击升序。
        vm.toggleSort(by: .size)
        XCTAssertEqual(vm.sortColumn, .size)
        XCTAssertFalse(vm.sortAscending)
        XCTAssertEqual(vm.displayedItems.map(\.name), ["alpha.dmg", "beta.mp4", "song.flac", "dump.hprof"])

        vm.toggleSort(by: .size)
        XCTAssertTrue(vm.sortAscending)
        XCTAssertEqual(vm.displayedItems.map(\.name), ["dump.hprof", "song.flac", "beta.mp4", "alpha.dmg"])

        XCTAssertEqual(vm.selectedPaths, Set(["/tmp/alpha.dmg"]))
        vm.clearSelection()

        vm.searchQuery = "/tmp/"
        XCTAssertEqual(vm.displayedItems.map(\.name), ["song.flac", "beta.mp4", "alpha.dmg"])
        vm.toggleSelectAllDisplayed()
        XCTAssertTrue(vm.isAllDisplayedSelected())
        XCTAssertEqual(vm.selectedTotalBytes, 8_500)

        vm.toggleSelectAllDisplayed()
        XCTAssertTrue(vm.selectedPaths.isEmpty)

        vm.searchQuery = ""
        vm.toggleSelection(for: "/tmp/alpha.dmg")
        vm.toggleSelection(for: "/sub/dump.hprof")
        vm.removeTrashedPaths(Set(["/tmp/alpha.dmg", "/sub/dump.hprof"]))
        XCTAssertEqual(vm.items.count, 2)
        XCTAssertTrue(vm.selectedPaths.isEmpty)
        XCTAssertEqual(vm.stats?.matchedFiles, 2)
        XCTAssertEqual(vm.stats?.matchedBytes, 3_500)
        XCTAssertEqual(vm.stats?.categories.all, FfiLargeFilesCategoryStat(count: 2, bytes: 3_500))
        XCTAssertEqual(vm.stats?.categories.archive, FfiLargeFilesCategoryStat(count: 0, bytes: 0))
        XCTAssertEqual(vm.stats?.categories.other, FfiLargeFilesCategoryStat(count: 0, bytes: 0))
        XCTAssertEqual(vm.stats?.categories.video, FfiLargeFilesCategoryStat(count: 1, bytes: 2_000))
        XCTAssertEqual(vm.stats?.categories.audio, FfiLargeFilesCategoryStat(count: 1, bytes: 1_500))
    }

    @MainActor
    func testSelectionPersistsAcrossCategorySwitchesAndTrashesCrossCategoryItems() {
        let engine = MockLargeFilesEngine()
        let iso = makeItem(path: "/tmp/centos.iso", size: 4_000, modified: 100, extension: "iso", category: .archive)
        let dmg = makeItem(path: "/tmp/app.dmg", size: 3_000, modified: 120, extension: "dmg", category: .archive)
        let swiftFile = makeItem(path: "/tmp/main.swift", size: 2_000, modified: 150, extension: "swift", category: .code)
        let allItems = [iso, dmg, swiftFile]

        engine.setQueryHandler { req in
            let filtered: [FfiLargeFileItem]
            switch req.category {
            case "archive":
                filtered = [iso, dmg]
            case "code":
                filtered = [swiftFile]
            default:
                filtered = allItems
            }
            let matchedBytes = filtered.reduce(into: UInt64(0)) { $0 += $1.size }
            return FfiLargeFilesResponse(
                items: filtered,
                stats: self.makeStats(
                    matchedFiles: UInt64(filtered.count),
                    matchedBytes: matchedBytes,
                    all: FfiLargeFilesCategoryStat(count: 3, bytes: 9_000),
                    archive: FfiLargeFilesCategoryStat(count: 2, bytes: 7_000),
                    code: FfiLargeFilesCategoryStat(count: 1, bytes: 2_000)
                ),
                error: nil
            )
        }

        let vm = LargeFilesViewModel(engine: engine)
        vm.categoryFilter = .archive
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 2 }

        vm.toggleSelection(for: iso.path)
        vm.toggleSelection(for: dmg.path)
        XCTAssertEqual(vm.selectedPaths, Set([iso.path, dmg.path]))
        XCTAssertEqual(vm.selectedTotalBytes, 7_000)
        XCTAssertEqual(vm.selectedCount(in: .archive), 2)
        XCTAssertEqual(vm.selectedCount(in: .code), 0)

        // 切换到代码分类，原有归档分类选择必须保留且计入全局合计。
        vm.categoryFilter = .code
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 1 }
        XCTAssertEqual(vm.selectedPaths, Set([iso.path, dmg.path]))
        XCTAssertEqual(vm.selectedTotalBytes, 7_000)
        XCTAssertEqual(vm.selectedCount(in: .archive), 2)
        XCTAssertFalse(vm.isAllDisplayedSelected())
        XCTAssertFalse(vm.isPartiallyDisplayedSelected())

        vm.toggleSelection(for: swiftFile.path)
        XCTAssertEqual(vm.selectedItems.map(\.path), [iso.path, dmg.path, swiftFile.path])
        XCTAssertEqual(vm.selectedCount, 3)
        XCTAssertEqual(vm.selectedTotalBytes, 9_000)
        XCTAssertEqual(vm.selectedCount(in: .code), 1)

        // 切回归档分类，之前选中的两项仍处于全选态。
        vm.categoryFilter = .archive
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 2 }
        XCTAssertTrue(vm.isAllDisplayedSelected())
        XCTAssertFalse(vm.isPartiallyDisplayedSelected())

        // 在只勾选 1 个归档项 + 1 个代码项的情况下切到「所有文件」应呈现部分选中态。
        vm.toggleSelection(for: dmg.path)
        vm.categoryFilter = .all
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 3 }
        XCTAssertFalse(vm.isAllDisplayedSelected())
        XCTAssertTrue(vm.isPartiallyDisplayedSelected())

        // 切到代码分类后一次性清理包含归档项与代码项的跨分类选择集。
        vm.categoryFilter = .code
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 1 }
        vm.removeTrashedPaths(Set([iso.path, swiftFile.path]))

        XCTAssertTrue(vm.items.isEmpty)
        XCTAssertTrue(vm.selectedPaths.isEmpty)
        XCTAssertEqual(vm.selectedCount, 0)
        XCTAssertEqual(vm.selectedTotalBytes, 0)
        // 当前处于 `.code` 分类，因此 matchedFiles/matchedBytes 仅扣减该分类的 swiftFile。
        XCTAssertEqual(vm.stats?.matchedFiles, 0)
        XCTAssertEqual(vm.stats?.matchedBytes, 0)
        // 全局 all 与跨分类 breakdown 必须同时扣减 iso 与 swiftFile，仅保留 dmg。
        XCTAssertEqual(vm.stats?.categories.all, FfiLargeFilesCategoryStat(count: 1, bytes: 3_000))
        XCTAssertEqual(vm.stats?.categories.archive, FfiLargeFilesCategoryStat(count: 1, bytes: 3_000))
        XCTAssertEqual(vm.stats?.categories.code, FfiLargeFilesCategoryStat(count: 0, bytes: 0))
    }

    @MainActor
    func testSelectionClearedOnLocationChangeAndPrunedOnMinSizeIncrease() {
        let engine = MockLargeFilesEngine()
        let big = makeItem(path: "/tmp/big.iso", size: 2_000_000_000, extension: "iso", category: .archive)
        let medium = makeItem(path: "/tmp/medium.iso", size: 200_000_000, extension: "iso", category: .archive)

        engine.setQueryHandler { req in
            let list = [big, medium].filter { $0.size >= req.minSizeBytes }
            let sum = list.reduce(into: UInt64(0)) { $0 += $1.size }
            return FfiLargeFilesResponse(
                items: list,
                stats: self.makeStats(
                    matchedFiles: UInt64(list.count),
                    matchedBytes: sum,
                    all: FfiLargeFilesCategoryStat(count: UInt64(list.count), bytes: sum),
                    archive: FfiLargeFilesCategoryStat(count: UInt64(list.count), bytes: sum)
                ),
                error: nil
            )
        }

        let vm = LargeFilesViewModel(engine: engine)
        vm.minSizeBytes = 100_000_000
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 2 }

        vm.toggleSelection(for: big.path)
        vm.toggleSelection(for: medium.path)
        XCTAssertEqual(vm.selectedCount, 2)

        // 提高最小体积阈值至 1 GB：低于阈值的已选项应被剪除，高于阈值的保留。
        vm.minSizeBytes = 1_000_000_000
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 1 }
        XCTAssertEqual(vm.selectedPaths, Set([big.path]))

        // 切换目录作用域：定位变化后旧作用域的选择集合应清空，避免误删。
        vm.scopePath = "/tmp/other"
        vm.refresh()
        waitUntil { !vm.isLoading }
        XCTAssertTrue(vm.selectedPaths.isEmpty)
        XCTAssertEqual(vm.selectedCount, 0)
    }

    @MainActor
    func testTsItemUsesBackendCodeCategoryInsteadOfVideo() {
        let engine = MockLargeFilesEngine()
        let tsFile = makeItem(path: "/tmp/app.ts", size: 4_096, extension: "ts", category: .code)
        let videoFile = makeItem(path: "/tmp/clip.m4v", size: 8_192, extension: "m4v", category: .video)

        engine.setQueryHandler { _ in
            FfiLargeFilesResponse(
                items: [videoFile, tsFile],
                stats: self.makeStats(
                    matchedFiles: 2,
                    matchedBytes: 12_288,
                    all: FfiLargeFilesCategoryStat(count: 2, bytes: 12_288),
                    video: FfiLargeFilesCategoryStat(count: 1, bytes: 8_192),
                    code: FfiLargeFilesCategoryStat(count: 1, bytes: 4_096)
                ),
                error: nil
            )
        }

        let vm = LargeFilesViewModel(engine: engine)
        vm.refresh()
        waitUntil { !vm.isLoading && vm.items.count == 2 }

        vm.removeTrashedPaths(Set([tsFile.path]))
        XCTAssertEqual(vm.stats?.categories.code, FfiLargeFilesCategoryStat(count: 0, bytes: 0))
        XCTAssertEqual(vm.stats?.categories.video, FfiLargeFilesCategoryStat(count: 1, bytes: 8_192))
    }
}
