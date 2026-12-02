import Foundation
import XCTest
@testable import LokiiAppLib

final class DuplicatesViewModelTests: XCTestCase {
    private final class MockDuplicateScanEngine: DuplicateScanEngineClient, @unchecked Sendable {
        struct StartedScan {
            let taskId: UInt64
            let request: FfiDuplicateScanRequest
            let callback: DuplicateScanCallback
        }

        private let lock = NSLock()
        private var _volumeStatuses: [FfiVolumeStatus]
        private var nextTaskId: UInt64 = 1
        private var getVolumeStatusesCallCount: Int = 0
        private var startedScans: [StartedScan] = []
        private var cancelledTaskIds: [UInt64] = []
        private var offlinePaths: Set<String> = []
        var onStartScan: ((UInt64, FfiDuplicateScanRequest, DuplicateScanCallback) -> Void)?

        init(volumeStatuses: [FfiVolumeStatus] = []) {
            self._volumeStatuses = volumeStatuses
        }

        func setOfflinePaths(_ paths: Set<String>) {
            lock.lock()
            offlinePaths = paths
            lock.unlock()
        }

        func isItemOffline(_ path: String) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            return offlinePaths.contains(path)
        }

        func setVolumeStatuses(_ statuses: [FfiVolumeStatus]) {
            lock.lock()
            _volumeStatuses = statuses
            lock.unlock()
        }

        func getVolumeStatuses() -> [FfiVolumeStatus] {
            lock.lock()
            defer { lock.unlock() }
            getVolumeStatusesCallCount += 1
            return _volumeStatuses
        }

        func startDuplicateScan(request: FfiDuplicateScanRequest, callback: DuplicateScanCallback) -> UInt64 {
            lock.lock()
            let assignedId = nextTaskId
            nextTaskId += 1
            startedScans.append(StartedScan(taskId: assignedId, request: request, callback: callback))
            let hook = onStartScan
            lock.unlock()

            hook?(assignedId, request, callback)
            return assignedId
        }

        func cancelDuplicateScan(taskId: UInt64) {
            lock.lock()
            cancelledTaskIds.append(taskId)
            lock.unlock()
        }

        func recordedGetVolumeStatusesCallCount() -> Int {
            lock.lock()
            defer { lock.unlock() }
            return getVolumeStatusesCallCount
        }

        func recordedStartedScans() -> [StartedScan] {
            lock.lock()
            defer { lock.unlock() }
            return startedScans
        }

        func recordedCancelledTaskIds() -> [UInt64] {
            lock.lock()
            defer { lock.unlock() }
            return cancelledTaskIds
        }
    }

    private func makeItem(
        path: String,
        size: UInt64 = 1000,
        modified: UInt64 = 100,
        createdAt: UInt64 = 50,
        volumeId: String? = nil,
        volumeName: String? = nil
    ) -> FfiDuplicateItem {
        let url = URL(fileURLWithPath: path)
        return FfiDuplicateItem(
            path: path,
            name: url.lastPathComponent,
            parent: url.deletingLastPathComponent().path,
            size: size,
            modified: modified,
            createdAt: createdAt,
            volumeId: volumeId,
            volumeName: volumeName
        )
    }

    private func makeGroup(
        hash: String,
        fileSize: UInt64,
        items: [FfiDuplicateItem]
    ) -> FfiDuplicateGroup {
        let reclaimable = items.count > 1 ? fileSize * UInt64(items.count - 1) : 0
        return FfiDuplicateGroup(
            contentHash: hash,
            fileSize: fileSize,
            reclaimableBytes: reclaimable,
            items: items
        )
    }

    private func makeStats(
        verifiedGroups: UInt64 = 0,
        totalReclaimableBytes: UInt64 = 0
    ) -> FfiDuplicateScanStats {
        FfiDuplicateScanStats(
            bucketedCandidates: 10,
            samplingEliminated: 4,
            verifiedGroups: verifiedGroups,
            totalReclaimableBytes: totalReclaimableBytes,
            truncatedGroupCount: 0,
            skippedOfflineVolumes: 0,
            skippedDatalessFiles: 0,
            skippedHardlinkAliases: 0,
            skippedSymlinks: 0,
            skippedUnreadableFiles: 0,
            skippedMissingOrChanged: 0,
            durationMs: 12
        )
    }

    @MainActor
    func testVolumeDefaultSelectionPreselectsLocalAndExcludesNetwork() {
        let engine = MockDuplicateScanEngine(volumeStatuses: [
            TestFixture.volumeStatus(
                volumeId: "local-1",
                configuredPath: "/Volumes/SSD",
                activePath: "/Volumes/SSD",
                displayName: "SSD",
                kind: "local_external",
                state: .online
            ),
            TestFixture.volumeStatus(
                volumeId: "net-1",
                configuredPath: "/Volumes/NAS",
                activePath: "/Volumes/NAS",
                displayName: "NAS",
                kind: "network",
                state: .online
            ),
            TestFixture.volumeStatus(
                volumeId: "local-off",
                configuredPath: "/Volumes/Backup",
                activePath: nil,
                displayName: "Backup",
                kind: "local_external",
                state: .offline
            ),
            TestFixture.volumeStatus(
                volumeId: "net-miss",
                configuredPath: "/Volumes/Missing",
                activePath: nil,
                displayName: "Missing",
                kind: "network",
                state: .missing
            ),
        ])

        let vm = DuplicatesViewModel(engine: engine)

        XCTAssertEqual(vm.volumeOptions.count, 4)
        XCTAssertEqual(vm.selectedVolumeIds, ["local-1"])
        XCTAssertEqual(vm.volumeOptions.first(where: { $0.volumeId == "local-1" })?.isLocalExternal, true)
        XCTAssertEqual(vm.volumeOptions.first(where: { $0.volumeId == "local-1" })?.isNetwork, false)
        XCTAssertEqual(vm.volumeOptions.first(where: { $0.volumeId == "net-1" })?.isLocalExternal, false)
        XCTAssertEqual(vm.volumeOptions.first(where: { $0.volumeId == "net-1" })?.isNetwork, true)
        XCTAssertEqual(
            vm.volumeOptions.first(where: { $0.volumeId == "local-off" })?.isOffline,
            true
        )
        XCTAssertEqual(
            vm.volumeOptions.first(where: { $0.volumeId == "net-miss" })?.isOffline,
            true
        )
        XCTAssertEqual(
            vm.volumeOptions.first(where: { $0.volumeId == "local-off" })?.activeOrConfiguredPath,
            "/Volumes/Backup"
        )

        // 用户显式取消 local-1 并勾选 net-1，刷新后应保留这两项的显式选择
        vm.selectedVolumeIds = ["net-1"]

        engine.setVolumeStatuses([
            TestFixture.volumeStatus(
                volumeId: "local-1",
                configuredPath: "/Volumes/SSD",
                activePath: "/Volumes/SSD",
                displayName: "SSD",
                kind: "local_external",
                state: .online
            ),
            TestFixture.volumeStatus(
                volumeId: "net-1",
                configuredPath: "/Volumes/NAS",
                activePath: "/Volumes/NAS",
                displayName: "NAS",
                kind: "network",
                state: .online
            ),
            TestFixture.volumeStatus(
                volumeId: "local-new",
                configuredPath: "/Volumes/USB",
                activePath: "/Volumes/USB",
                displayName: "USB",
                kind: "local_external",
                state: .online
            ),
            TestFixture.volumeStatus(
                volumeId: "net-new",
                configuredPath: "/Volumes/SMB",
                activePath: "/Volumes/SMB",
                displayName: "SMB",
                kind: "network",
                state: .online
            ),
            TestFixture.volumeStatus(
                volumeId: "local-off",
                configuredPath: "/Volumes/Backup",
                activePath: nil,
                displayName: "Backup",
                kind: "local_external",
                state: .offline
            ),
        ])
        vm.refreshVolumeScopes()

        XCTAssertEqual(vm.selectedVolumeIds, ["net-1", "local-new"])

        // 卷离线或消失后应立即移出选中集合，但离线卷仍保留在展示列表供禁用态呈现
        engine.setVolumeStatuses([
            TestFixture.volumeStatus(
                volumeId: "net-1",
                configuredPath: "/Volumes/NAS",
                activePath: nil,
                displayName: "NAS",
                kind: "network",
                state: .offline
            ),
        ])
        vm.refreshVolumeScopes()

        XCTAssertEqual(vm.selectedVolumeIds, [])
        XCTAssertEqual(vm.volumeOptions.map(\.volumeId), ["net-1"])
        XCTAssertEqual(vm.volumeOptions.first?.isOffline, true)
    }

    @MainActor
    func testRetentionPoliciesAndDeterministicTieBreakers() {
        // 1. keepNewestModified: modified DESC -> createdAt DESC -> path.count ASC -> path ASC
        let newestItems = [
            makeItem(path: "/tmp/zzzz/file.bin", modified: 200, createdAt: 100),
            makeItem(path: "/tmp/b/file.bin", modified: 300, createdAt: 90),
            makeItem(path: "/tmp/a/file.bin", modified: 300, createdAt: 100),
            makeItem(path: "/tmp/c/file.bin", modified: 300, createdAt: 100),
            makeItem(path: "/tmp/long/file.bin", modified: 300, createdAt: 100),
        ]
        XCTAssertEqual(
            DuplicatesViewModel.preferredKeepIndex(in: newestItems, policy: .keepNewestModified),
            2
        )

        // 2. keepOldestCreated: 有效 createdAt(>0) 优先于 0，随后 createdAt ASC -> modified ASC -> path.count ASC -> path ASC
        let createdValidItems = [
            makeItem(path: "/tmp/missing-created.bin", modified: 10, createdAt: 0),
            makeItem(path: "/tmp/newer-created.bin", modified: 50, createdAt: 200),
            makeItem(path: "/tmp/b/old.bin", modified: 80, createdAt: 100),
            makeItem(path: "/tmp/a/old.bin", modified: 80, createdAt: 100),
        ]
        XCTAssertEqual(
            DuplicatesViewModel.preferredKeepIndex(in: createdValidItems, policy: .keepOldestCreated),
            3
        )

        // 当全部条目 createdAt == 0 时，回退到 modified ASC -> path.count ASC -> path ASC
        let createdZeroFallbackItems = [
            makeItem(path: "/tmp/b/fallback.bin", modified: 100, createdAt: 0),
            makeItem(path: "/tmp/a/fallback.bin", modified: 100, createdAt: 0),
            makeItem(path: "/tmp/later.bin", modified: 200, createdAt: 0),
        ]
        XCTAssertEqual(
            DuplicatesViewModel.preferredKeepIndex(in: createdZeroFallbackItems, policy: .keepOldestCreated),
            1
        )

        // 3. keepShortestPath: path.count ASC -> modified DESC -> path ASC
        let shortestItems = [
            makeItem(path: "/tmp/longer/a.bin", modified: 999, createdAt: 1),
            makeItem(path: "/tmp/b.bin", modified: 100, createdAt: 1),
            makeItem(path: "/tmp/a.bin", modified: 100, createdAt: 1),
            makeItem(path: "/tmp/c.bin", modified: 200, createdAt: 1),
        ]
        XCTAssertEqual(
            DuplicatesViewModel.preferredKeepIndex(in: shortestItems, policy: .keepShortestPath),
            3
        )
    }

    @MainActor
    func testRetentionHardGuardPreventsSelectingLastRemainingItemInGroup() async throws {
        let engine = MockDuplicateScanEngine()
        let itemA = makeItem(path: "/tmp/dup/a.bin", size: 2048, modified: 10, createdAt: 10)
        let itemB = makeItem(path: "/tmp/dup/b.bin", size: 2048, modified: 20, createdAt: 20)
        let itemC = makeItem(path: "/tmp/dup/c.bin", size: 2048, modified: 30, createdAt: 30)
        let twoItemGroup = makeGroup(hash: "h2", fileSize: 2048, items: [itemA, itemB])
        let threeItemGroup = makeGroup(hash: "h3", fileSize: 2048, items: [itemA, itemB, itemC])

        engine.onStartScan = { taskId, _, callback in
            let report = FfiDuplicateScanReport(
                taskId: taskId,
                groups: [twoItemGroup],
                stats: self.makeStats(verifiedGroups: 1, totalReclaimableBytes: 2048)
            )
            callback.onCompleted(report: report)
        }

        let vm = DuplicatesViewModel(engine: engine)
        vm.startScan()
        await Task.yield()

        XCTAssertEqual(vm.groups.count, 1)
        XCTAssertTrue(vm.canToggleSelection(path: itemA.path, inGroup: twoItemGroup))
        XCTAssertTrue(vm.canToggleSelection(path: itemB.path, inGroup: twoItemGroup))

        vm.toggleSelection(path: itemA.path, inGroup: twoItemGroup)
        XCTAssertEqual(vm.selectedPaths, [itemA.path])
        XCTAssertFalse(vm.canToggleSelection(path: itemB.path, inGroup: twoItemGroup))

        // 尝试强制勾选组内最后一项必须被阻止
        vm.toggleSelection(path: itemB.path, inGroup: twoItemGroup)
        XCTAssertEqual(vm.selectedPaths, [itemA.path])

        // 取消已勾选项始终允许
        XCTAssertTrue(vm.canToggleSelection(path: itemA.path, inGroup: twoItemGroup))
        vm.toggleSelection(path: itemA.path, inGroup: twoItemGroup)
        XCTAssertEqual(vm.selectedPaths, [])

        // 三条目组最多只能选中两项，最后一项禁止勾选
        vm.toggleSelection(path: itemA.path, inGroup: threeItemGroup)
        vm.toggleSelection(path: itemB.path, inGroup: threeItemGroup)
        XCTAssertFalse(vm.canToggleSelection(path: itemC.path, inGroup: threeItemGroup))
        vm.toggleSelection(path: itemC.path, inGroup: threeItemGroup)
        XCTAssertEqual(vm.selectedPaths, [itemA.path, itemB.path])

        // 验证一键保留策略与重复路径保护：keepNewestModified 应保留 twoItemGroup 中 modified 更大的 itemB
        vm.clearSelection()
        XCTAssertEqual(vm.selectedPaths, [])
        vm.applyRetentionPolicy(.keepNewestModified)
        XCTAssertEqual(vm.selectedPaths, [itemA.path])
        XCTAssertEqual(vm.safeTrashTargets().map(\.path), [itemA.path])
    }

    @MainActor
    func testStaleTaskCallbacksAreIgnoredAfterNewScanStarts() async throws {
        let engine = MockDuplicateScanEngine()
        let vm = DuplicatesViewModel(engine: engine)

        vm.startScan()
        XCTAssertTrue(vm.isScanning)
        XCTAssertEqual(engine.recordedStartedScans().count, 1)
        let firstScan = engine.recordedStartedScans()[0]

        // 启动第二次扫描时应取消前序任务
        vm.startScan()
        XCTAssertEqual(engine.recordedCancelledTaskIds(), [firstScan.taskId])
        XCTAssertEqual(engine.recordedStartedScans().count, 2)
        let secondScan = engine.recordedStartedScans()[1]

        // 模拟后台线程投递的旧任务各类延迟回调，均须被当前任务守卫丢弃
        let staleItem1 = makeItem(path: "/tmp/stale1.bin", size: 512)
        let staleItem2 = makeItem(path: "/tmp/stale2.bin", size: 512)
        let staleReport = FfiDuplicateScanReport(
            taskId: firstScan.taskId,
            groups: [makeGroup(hash: "stale", fileSize: 512, items: [staleItem1, staleItem2])],
            stats: makeStats(verifiedGroups: 1, totalReclaimableBytes: 512)
        )

        let bgDone = expectation(description: "stale callbacks dispatched")
        DispatchQueue.global().async {
            firstScan.callback.onProgress(
                progress: FfiDuplicateScanProgress(
                    taskId: firstScan.taskId,
                    phase: .hashing,
                    processedItems: 3,
                    totalItems: 10,
                    processedBytes: 300,
                    totalBytes: 1000
                )
            )
            firstScan.callback.onError(taskId: firstScan.taskId, message: "stale failure")
            firstScan.callback.onCancelled(taskId: firstScan.taskId)
            firstScan.callback.onCompleted(report: staleReport)
            bgDone.fulfill()
        }
        await fulfillment(of: [bgDone], timeout: 2.0)
        await Task.yield()

        XCTAssertTrue(vm.isScanning)
        XCTAssertNil(vm.progress)
        XCTAssertNil(vm.errorMessage)
        XCTAssertTrue(vm.groups.isEmpty)
        XCTAssertNil(vm.stats)

        // 当前任务的正常进度与完成回调应当生效
        secondScan.callback.onProgress(
            progress: FfiDuplicateScanProgress(
                taskId: secondScan.taskId,
                phase: .sampling,
                processedItems: 5,
                totalItems: 10,
                processedBytes: 500,
                totalBytes: 1000
            )
        )
        await Task.yield()
        XCTAssertEqual(vm.progress?.taskId, secondScan.taskId)
        XCTAssertEqual(vm.progress?.phase, .sampling)

        let freshItem1 = makeItem(path: "/tmp/fresh1.bin", size: 4096)
        let freshItem2 = makeItem(path: "/tmp/fresh2.bin", size: 4096)
        let freshReport = FfiDuplicateScanReport(
            taskId: secondScan.taskId,
            groups: [makeGroup(hash: "fresh", fileSize: 4096, items: [freshItem1, freshItem2])],
            stats: makeStats(verifiedGroups: 1, totalReclaimableBytes: 4096)
        )
        secondScan.callback.onCompleted(report: freshReport)
        await Task.yield()

        XCTAssertFalse(vm.isScanning)
        XCTAssertNil(vm.progress)
        XCTAssertEqual(vm.groups.map(\.contentHash), ["fresh"])
        XCTAssertEqual(vm.stats?.verifiedGroups, 1)

        // 手动取消后不再接收旧任务回调
        vm.startScan()
        let thirdScan = engine.recordedStartedScans()[2]
        vm.cancelScan()
        XCTAssertFalse(vm.isScanning)
        XCTAssertEqual(engine.recordedCancelledTaskIds().last, thirdScan.taskId)
        thirdScan.callback.onError(taskId: thirdScan.taskId, message: "late error after cancel")
        await Task.yield()
        XCTAssertNil(vm.errorMessage)
    }

    @MainActor
    func testApplyTrashedPathsRemovesSingletonGroupsAndUpdatesReclaimableSummary() async throws {
        let engine = MockDuplicateScanEngine()
        let g1a = makeItem(path: "/tmp/g1/a.bin", size: 1000, modified: 10, createdAt: 10)
        let g1b = makeItem(path: "/tmp/g1/b.bin", size: 1000, modified: 20, createdAt: 20)
        let g1c = makeItem(path: "/tmp/g1/c.bin", size: 1000, modified: 30, createdAt: 30)
        let g2a = makeItem(path: "/tmp/g2/a.bin", size: 500, modified: 10, createdAt: 10)
        let g2b = makeItem(path: "/tmp/g2/b.bin", size: 500, modified: 20, createdAt: 20)

        let group1 = makeGroup(hash: "hash-1", fileSize: 1000, items: [g1a, g1b, g1c])
        let group2 = makeGroup(hash: "hash-2", fileSize: 500, items: [g2a, g2b])

        engine.onStartScan = { taskId, _, callback in
            let report = FfiDuplicateScanReport(
                taskId: taskId,
                groups: [group1, group2],
                stats: self.makeStats(verifiedGroups: 2, totalReclaimableBytes: 2500)
            )
            callback.onCompleted(report: report)
        }

        let vm = DuplicatesViewModel(engine: engine)
        vm.startScan()
        await Task.yield()

        vm.expandedGroupHashes = ["hash-1", "hash-2"]
        vm.toggleSelection(path: g1a.path, inGroup: group1)
        vm.toggleSelection(path: g2a.path, inGroup: group2)

        XCTAssertEqual(vm.selectedCount, 2)
        XCTAssertEqual(vm.selectedReclaimableBytes, 1500)
        XCTAssertEqual(
            Set(vm.safeTrashTargets().map(\.path)),
            Set([g1a.path, g2a.path])
        )

        vm.applyTrashedPaths([g1a.path, g2a.path])

        // group2 只剩 1 项，应当被剔除且从展开集合移除；group1 剩 2 项，可回收字节数重算为 1000 * 1
        XCTAssertEqual(vm.groups.count, 1)
        XCTAssertEqual(vm.groups.first?.contentHash, "hash-1")
        XCTAssertEqual(vm.groups.first?.items.map(\.path), [g1b.path, g1c.path])
        XCTAssertEqual(vm.groups.first?.reclaimableBytes, 1000)
        XCTAssertEqual(vm.expandedGroupHashes, ["hash-1"])
        XCTAssertEqual(vm.selectedPaths, [])
        XCTAssertEqual(vm.selectedCount, 0)
        XCTAssertEqual(vm.selectedReclaimableBytes, 0)
        XCTAssertTrue(vm.safeTrashTargets().isEmpty)
    }

    @MainActor
    func testStartScanWithScopePathSetsCustomDirectoryAndStartsImmediately() {
        let engine = MockDuplicateScanEngine(volumeStatuses: [
            TestFixture.volumeStatus(
                volumeId: "local-1",
                configuredPath: "/Volumes/SSD",
                activePath: "/Volumes/SSD",
                displayName: "SSD",
                kind: "local_external",
                state: .online
            ),
        ])

        let vm = DuplicatesViewModel(engine: engine)
        vm.minSizePreset = .hundredMB
        vm.categoryFilter = .document

        vm.startScan(scopePathOverride: "  /tmp/custom-dir  ")

        XCTAssertTrue(vm.isScanning)
        XCTAssertEqual(vm.scopePath, "/tmp/custom-dir")
        let initialScans = engine.recordedStartedScans()
        XCTAssertEqual(initialScans.count, 1)
        let firstReq = initialScans[0].request
        XCTAssertEqual(firstReq.scopePath, "/tmp/custom-dir")
        XCTAssertEqual(firstReq.minSizeBytes, DuplicateMinSizePreset.hundredMB.rawValue)
        XCTAssertEqual(firstReq.category, "doc")
        XCTAssertEqual(firstReq.volumeIds, ["local-1"])

        // 模拟外部新增挂载卷，随后通过 openWithScopeDirectory 入口直达查重
        engine.setVolumeStatuses([
            TestFixture.volumeStatus(
                volumeId: "local-1",
                configuredPath: "/Volumes/SSD",
                activePath: "/Volumes/SSD",
                displayName: "SSD",
                kind: "local_external",
                state: .online
            ),
            TestFixture.volumeStatus(
                volumeId: "local-2",
                configuredPath: "/Volumes/Media",
                activePath: "/Volumes/Media",
                displayName: "Media",
                kind: "local_external",
                state: .online
            ),
        ])

        let refreshCallsBefore = engine.recordedGetVolumeStatusesCallCount()
        vm.openWithScopeDirectory("  /Users/test/Downloads  ")

        XCTAssertGreaterThan(engine.recordedGetVolumeStatusesCallCount(), refreshCallsBefore)
        XCTAssertEqual(vm.scopePath, "/Users/test/Downloads")
        XCTAssertTrue(vm.isScanning)
        XCTAssertEqual(engine.recordedCancelledTaskIds(), [1])
        let scansAfterOpen = engine.recordedStartedScans()
        XCTAssertEqual(scansAfterOpen.count, 2)
        XCTAssertEqual(scansAfterOpen[1].request.scopePath, "/Users/test/Downloads")
        XCTAssertEqual(Set(scansAfterOpen[1].request.volumeIds), Set(["local-1", "local-2"]))

        // 仅空白字符串应规范化为 nil，避免向核心传入无效空路径
        vm.openWithScopeDirectory("   \n  ")
        XCTAssertNil(vm.scopePath)
        XCTAssertNil(engine.recordedStartedScans()[2].request.scopePath)
    }

    @MainActor
    func testSafeTrashTargetsFallbackProtectionAndCrossGroupDeduplication() async throws {
        let engine = MockDuplicateScanEngine()
        let itemA = makeItem(path: "/tmp/overlap/a.bin", size: 1000, modified: 10, createdAt: 10)
        let itemB = makeItem(path: "/tmp/overlap/b.bin", size: 1000, modified: 20, createdAt: 20)
        let itemC = makeItem(path: "/tmp/overlap/c.bin", size: 1000, modified: 30, createdAt: 30)
        let itemD = makeItem(path: "/tmp/overlap/d.bin", size: 1000, modified: 40, createdAt: 40)

        // group1=[a, b], group2=[b, c], group3=[a, d]：
        // 在 group1 中选中 a，在 group2 中选中 b（因 c 未选所以合法），此时 group1 的全部条目均落入 selectedPaths；
        // 且 a 同时出现在 group1 与 group3 中，用于验证跨组保护与路径去重计数。
        let group1 = makeGroup(hash: "g1", fileSize: 1000, items: [itemA, itemB])
        let group2 = makeGroup(hash: "g2", fileSize: 1000, items: [itemB, itemC])
        let group3 = makeGroup(hash: "g3", fileSize: 1000, items: [itemA, itemD])

        engine.onStartScan = { taskId, _, callback in
            let report = FfiDuplicateScanReport(
                taskId: taskId,
                groups: [group1, group2, group3],
                stats: self.makeStats(verifiedGroups: 3, totalReclaimableBytes: 3000)
            )
            callback.onCompleted(report: report)
        }

        let vm = DuplicatesViewModel(engine: engine)
        vm.startScan()
        await Task.yield()

        vm.toggleSelection(path: itemA.path, inGroup: group1)
        vm.toggleSelection(path: itemB.path, inGroup: group2)

        XCTAssertEqual(vm.selectedPaths, [itemA.path, itemB.path])
        // selectedCount / selectedReclaimableBytes 必须按路径去重，避免 itemA/itemB 在多组出现时被双倍计数
        XCTAssertEqual(vm.selectedCount, 2)
        XCTAssertEqual(vm.selectedReclaimableBytes, 2000)

        // group1 全选时按 keepNewestModified 回退保护 modified 更大的 itemB，
        // 即使 group2 中 itemC 未选，也不得从 group2 发射 itemB；且 itemA 仅发射一次。
        let targets = vm.safeTrashTargets()
        XCTAssertEqual(targets.map(\.path), [itemA.path])
    }

    @MainActor
    func testCanToggleSelectionAndToggleSelectionEdgeGroupsAndAbsentPath() async throws {
        let engine = MockDuplicateScanEngine()
        let itemA = makeItem(path: "/tmp/edge/a.bin", size: 512)
        let itemB = makeItem(path: "/tmp/edge/b.bin", size: 512)
        let emptyGroup = makeGroup(hash: "empty", fileSize: 512, items: [])
        let singleGroup = makeGroup(hash: "single", fileSize: 512, items: [itemA])
        let twoGroup = makeGroup(hash: "two", fileSize: 512, items: [itemA, itemB])

        let vm = DuplicatesViewModel(engine: engine)

        XCTAssertFalse(vm.canToggleSelection(path: itemA.path, inGroup: emptyGroup))
        vm.toggleSelection(path: itemA.path, inGroup: emptyGroup)
        XCTAssertEqual(vm.selectedPaths, [])

        XCTAssertFalse(vm.canToggleSelection(path: itemA.path, inGroup: singleGroup))
        vm.toggleSelection(path: itemA.path, inGroup: singleGroup)
        XCTAssertEqual(vm.selectedPaths, [])

        XCTAssertFalse(vm.canToggleSelection(path: "/tmp/edge/absent.bin", inGroup: twoGroup))
        vm.toggleSelection(path: "/tmp/edge/absent.bin", inGroup: twoGroup)
        XCTAssertEqual(vm.selectedPaths, [])

        XCTAssertTrue(vm.canToggleSelection(path: itemA.path, inGroup: twoGroup))
        vm.toggleSelection(path: itemA.path, inGroup: twoGroup)
        XCTAssertEqual(vm.selectedPaths, [itemA.path])
    }

    @MainActor
    func testActiveTaskErrorAndEngineInitiatedCancellationUpdateState() async throws {
        let engine = MockDuplicateScanEngine()
        let vm = DuplicatesViewModel(engine: engine)

        vm.startScan()
        let firstScan = engine.recordedStartedScans()[0]
        firstScan.callback.onProgress(
            progress: FfiDuplicateScanProgress(
                taskId: firstScan.taskId,
                phase: .hashing,
                processedItems: 2,
                totalItems: 8,
                processedBytes: 200,
                totalBytes: 800
            )
        )
        await Task.yield()
        XCTAssertTrue(vm.isScanning)
        XCTAssertNotNil(vm.progress)

        firstScan.callback.onError(taskId: firstScan.taskId, message: "disk read failed")
        await Task.yield()

        XCTAssertFalse(vm.isScanning)
        XCTAssertNil(vm.progress)
        XCTAssertNil(vm.currentTaskId)
        XCTAssertEqual(vm.errorMessage, "disk read failed")

        // 引擎主动触发 onCancelled 时应清空扫描状态并保留无错误态
        vm.startScan()
        XCTAssertNil(vm.errorMessage)
        let secondScan = engine.recordedStartedScans()[1]
        secondScan.callback.onProgress(
            progress: FfiDuplicateScanProgress(
                taskId: secondScan.taskId,
                phase: .sampling,
                processedItems: 1,
                totalItems: 4,
                processedBytes: 100,
                totalBytes: 400
            )
        )
        await Task.yield()
        XCTAssertNotNil(vm.progress)

        secondScan.callback.onCancelled(taskId: secondScan.taskId)
        await Task.yield()

        XCTAssertFalse(vm.isScanning)
        XCTAssertNil(vm.progress)
        XCTAssertNil(vm.currentTaskId)
        XCTAssertNil(vm.errorMessage)
    }

    @MainActor
    func testApplyTrashedPathsEmptyNoOpFullGroupRemovalAndStatsSync() async throws {
        let engine = MockDuplicateScanEngine()
        let g1a = makeItem(path: "/tmp/sync/g1a.bin", size: 1000, modified: 10, createdAt: 10)
        let g1b = makeItem(path: "/tmp/sync/g1b.bin", size: 1000, modified: 20, createdAt: 20)
        let g1c = makeItem(path: "/tmp/sync/g1c.bin", size: 1000, modified: 30, createdAt: 30)
        let g2a = makeItem(path: "/tmp/sync/g2a.bin", size: 500, modified: 10, createdAt: 10)
        let g2b = makeItem(path: "/tmp/sync/g2b.bin", size: 500, modified: 20, createdAt: 20)

        let group1 = makeGroup(hash: "hash-1", fileSize: 1000, items: [g1a, g1b, g1c])
        let group2 = makeGroup(hash: "hash-2", fileSize: 500, items: [g2a, g2b])

        engine.onStartScan = { taskId, _, callback in
            let report = FfiDuplicateScanReport(
                taskId: taskId,
                groups: [group1, group2],
                stats: self.makeStats(verifiedGroups: 2, totalReclaimableBytes: 2500)
            )
            callback.onCompleted(report: report)
        }

        let vm = DuplicatesViewModel(engine: engine)
        vm.startScan()
        await Task.yield()

        vm.expandedGroupHashes = ["hash-1", "hash-2"]
        vm.toggleSelection(path: g1a.path, inGroup: group1)

        // 空集合应为无操作，状态与统计保持不变
        vm.applyTrashedPaths([])
        XCTAssertEqual(vm.groups.count, 2)
        XCTAssertEqual(vm.selectedPaths, [g1a.path])
        XCTAssertEqual(vm.stats?.verifiedGroups, 2)
        XCTAssertEqual(vm.stats?.totalReclaimableBytes, 2500)

        // 删除 group1 的一项后，组数仍为 2，但可回收字节数减少 1000
        vm.applyTrashedPaths([g1a.path])
        XCTAssertEqual(vm.groups.count, 2)
        XCTAssertEqual(vm.stats?.verifiedGroups, 2)
        XCTAssertEqual(vm.stats?.totalReclaimableBytes, 1500)

        // 将 group2 全部条目移入废纸篓（remaining.isEmpty），组应被移除且 stats 同步扣减
        vm.applyTrashedPaths([g2a.path, g2b.path])
        XCTAssertEqual(vm.groups.map(\.contentHash), ["hash-1"])
        XCTAssertEqual(vm.expandedGroupHashes, ["hash-1"])
        XCTAssertEqual(vm.stats?.verifiedGroups, 1)
        XCTAssertEqual(vm.stats?.totalReclaimableBytes, 1000)

        // 将剩余 group1 全部条目移入废纸篓，饱和减法归零不发生下溢
        vm.applyTrashedPaths([g1b.path, g1c.path])
        XCTAssertTrue(vm.groups.isEmpty)
        XCTAssertEqual(vm.stats?.verifiedGroups, 0)
        XCTAssertEqual(vm.stats?.totalReclaimableBytes, 0)
    }

    @MainActor
    func testStartScanFiltersUnknownSelectedVolumeIdsViaOnlineIntersection() {
        let engine = MockDuplicateScanEngine(volumeStatuses: [
            TestFixture.volumeStatus(
                volumeId: "local-1",
                configuredPath: "/Volumes/SSD",
                activePath: "/Volumes/SSD",
                displayName: "SSD",
                kind: "local_external",
                state: .online
            ),
        ])

        let vm = DuplicatesViewModel(engine: engine)
        vm.selectedVolumeIds.insert("stale-unknown-volume")
        vm.startScan()

        let scans = engine.recordedStartedScans()
        XCTAssertEqual(scans.count, 1)
        XCTAssertEqual(scans[0].request.volumeIds, ["local-1"])
    }

    @MainActor
    func testIsItemOfflineChecksVolumeOptionsAndEngineFallback() {
        let engine = MockDuplicateScanEngine(volumeStatuses: [
            TestFixture.volumeStatus(
                volumeId: "vol-off",
                configuredPath: "/Volumes/Backup",
                activePath: nil,
                displayName: "Backup",
                kind: "local_external",
                state: .offline
            ),
            TestFixture.volumeStatus(
                volumeId: "vol-on",
                configuredPath: "/Volumes/SSD",
                activePath: "/Volumes/SSD",
                displayName: "SSD",
                kind: "local_external",
                state: .online
            ),
        ])
        engine.setOfflinePaths(["/Volumes/Disconnected/file.bin"])

        let vm = DuplicatesViewModel(engine: engine)

        XCTAssertTrue(vm.isItemOffline(makeItem(path: "/Volumes/Backup/file.bin", volumeId: "vol-off")))
        XCTAssertTrue(vm.isItemOffline(makeItem(path: "/Volumes/Disconnected/file.bin", volumeId: nil)))
        XCTAssertFalse(vm.isItemOffline(makeItem(path: "/Volumes/SSD/file.bin", volumeId: "vol-on")))
    }

    @MainActor
    func testDeinitCancelsActiveScanTask() {
        let engine = MockDuplicateScanEngine()
        var vm: DuplicatesViewModel? = DuplicatesViewModel(engine: engine)
        vm?.startScan()
        XCTAssertEqual(engine.recordedStartedScans().count, 1)
        XCTAssertTrue(engine.recordedCancelledTaskIds().isEmpty)

        vm = nil
        XCTAssertEqual(engine.recordedCancelledTaskIds(), [1])
    }
}
