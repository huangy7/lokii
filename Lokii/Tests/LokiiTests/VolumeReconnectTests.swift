import AppKit
import XCTest
@testable import LokiiAppLib

final class VolumeReconnectTests: XCTestCase {
    func testResolveTargetPathHandlesNormalAndDriftedMounts() {
        XCTAssertEqual(
            VolumeReconnectService.resolveTargetPath(
                originalPath: "/Volumes/SynologyNAS/Backup/2025/财务报表.xlsx",
                configuredVolumePath: "/Volumes/SynologyNAS",
                mountedPoint: "/Volumes/SynologyNAS"
            ),
            "/Volumes/SynologyNAS/Backup/2025/财务报表.xlsx"
        )

        // 系统挂载冲突漂移至 -1 后应自动重映射
        XCTAssertEqual(
            VolumeReconnectService.resolveTargetPath(
                originalPath: "/Volumes/SynologyNAS/Backup/2025/财务报表.xlsx",
                configuredVolumePath: "/Volumes/SynologyNAS",
                mountedPoint: "/Volumes/SynologyNAS-1/"
            ),
            "/Volumes/SynologyNAS-1/Backup/2025/财务报表.xlsx"
        )

        // 挂载根自身与前缀相似兄弟卷
        XCTAssertEqual(
            VolumeReconnectService.resolveTargetPath(
                originalPath: "/Volumes/Share",
                configuredVolumePath: "/Volumes/Share",
                mountedPoint: "/Volumes/Share-2"
            ),
            "/Volumes/Share-2"
        )
        XCTAssertEqual(
            VolumeReconnectService.resolveTargetPath(
                originalPath: "/Volumes/ShareExtra/doc.pdf",
                configuredVolumePath: "/Volumes/Share",
                mountedPoint: "/Volumes/Share-1"
            ),
            "/Volumes/ShareExtra/doc.pdf"
        )

        // 子目录配置在 -1 漂移重映射时保留子路径与多字节字符
        XCTAssertEqual(
            VolumeReconnectService.resolveTargetPath(
                originalPath: "/Volumes/SynologyNAS/Work/财务报表.pdf",
                configuredVolumePath: "/Volumes/SynologyNAS/Work",
                mountedPoint: "/Volumes/SynologyNAS-1"
            ),
            "/Volumes/SynologyNAS-1/Work/财务报表.pdf"
        )
        XCTAssertEqual(
            VolumeReconnectService.resolveTargetPath(
                originalPath: "/Volumes/İzmir/文档.txt",
                configuredVolumePath: "/Volumes/İzmir",
                mountedPoint: "/Volumes/İzmir-1"
            ),
            "/Volumes/İzmir-1/文档.txt"
        )
    }

    func testParseMountURLSupportsSpacesUnicodeAndEncodedAt() {
        XCTAssertNotNil(VolumeReconnectService.parseMountURL("smb://alice%40corp.com@nas.local/Share"))
        XCTAssertNotNil(VolumeReconnectService.parseMountURL("smb://nas.local/My Share/文档"))
        XCTAssertNil(VolumeReconnectService.parseMountURL("   "))
        XCTAssertNil(VolumeReconnectService.parseMountURL("/dev/disk4s1"))
    }

    func testSilentReconnectSuccessAndCoalescedConcurrentRequests() {
        var calls: [(URL, Bool)] = []
        var pendingCompletion: ((NetFSMountOutcome) -> Void)?
        let service = VolumeReconnectService(timeoutSeconds: 5) { url, allowUI, _, _, completion in
            calls.append((url, allowUI))
            pendingCompletion = completion
        }

        let descriptor = OfflineVolumeDescriptor(
            displayName: "SynologyNAS",
            configuredPath: "/Volumes/SynologyNAS",
            kind: "network",
            mountUrl: "smb://bob@nas.local/Share"
        )

        let exp1 = expectation(description: "first")
        let exp2 = expectation(description: "second")
        var result1: VolumeReconnectResult?
        var result2: VolumeReconnectResult?

        service.reconnect(
            descriptor: descriptor,
            targetPath: "/Volumes/SynologyNAS/Backup/a.xlsx"
        ) { res in
            result1 = res
            exp1.fulfill()
        }
        service.reconnect(
            descriptor: descriptor,
            targetPath: "/Volumes/SynologyNAS/Backup/b.xlsx"
        ) { res in
            result2 = res
            exp2.fulfill()
        }

        XCTAssertEqual(calls.count, 1)
        XCTAssertEqual(calls[0].1, false)
        pendingCompletion?(.success(mountPoint: "/Volumes/SynologyNAS-1"))

        wait(for: [exp1, exp2], timeout: 2)
        XCTAssertEqual(
            result1,
            .mounted(mountPoint: "/Volumes/SynologyNAS-1", resolvedPath: "/Volumes/SynologyNAS-1/Backup/a.xlsx")
        )
        XCTAssertEqual(
            result2,
            .mounted(mountPoint: "/Volumes/SynologyNAS-1", resolvedPath: "/Volumes/SynologyNAS-1/Backup/b.xlsx")
        )
    }

    func testAuthRequiredFallsBackToAllowUIOnce() {
        var allowUIFlags: [Bool] = []
        var timeouts: [TimeInterval] = []
        let service = VolumeReconnectService(timeoutSeconds: 5) { _, allowUI, _, timeout, completion in
            allowUIFlags.append(allowUI)
            timeouts.append(timeout)
            if !allowUI {
                completion(.authRequired(EAUTH))
            } else {
                completion(.success(mountPoint: "/Volumes/SynologyNAS"))
            }
        }

        let descriptor = OfflineVolumeDescriptor(
            displayName: "SynologyNAS",
            configuredPath: "/Volumes/SynologyNAS",
            kind: "network",
            mountUrl: "smb://bob@nas.local/Share"
        )

        let exp = expectation(description: "auth fallback")
        var outcome: VolumeReconnectResult?
        service.reconnect(
            descriptor: descriptor,
            targetPath: "/Volumes/SynologyNAS/doc.pdf"
        ) { res in
            outcome = res
            exp.fulfill()
        }

        wait(for: [exp], timeout: 2)
        XCTAssertEqual(allowUIFlags, [false, true])
        XCTAssertEqual(timeouts.first, 5)
        XCTAssertGreaterThanOrEqual(timeouts.last ?? 0, 120)
        XCTAssertEqual(
            outcome,
            .mounted(mountPoint: "/Volumes/SynologyNAS", resolvedPath: "/Volumes/SynologyNAS/doc.pdf")
        )
    }

    func testTimeoutAndCancelledOutcomes() {
        let timeoutService = VolumeReconnectService(timeoutSeconds: 5) { _, _, _, _, completion in
            completion(.timedOut)
        }
        let descriptor = OfflineVolumeDescriptor(
            displayName: "OfficeNAS",
            configuredPath: "/Volumes/OfficeNAS",
            kind: "network",
            mountUrl: "smb://nas.local/Office"
        )

        let timeoutExp = expectation(description: "timeout")
        var timeoutResult: VolumeReconnectResult?
        timeoutService.reconnect(descriptor: descriptor, targetPath: "/Volumes/OfficeNAS/a.txt") { res in
            timeoutResult = res
            timeoutExp.fulfill()
        }
        wait(for: [timeoutExp], timeout: 2)
        XCTAssertEqual(
            timeoutResult,
            .failed(String(format: L("search.offline.reconnect.timeout"), "OfficeNAS"))
        )

        let cancelService = VolumeReconnectService(timeoutSeconds: 5) { _, _, _, _, completion in
            completion(.cancelled)
        }
        let cancelExp = expectation(description: "cancelled")
        var cancelResult: VolumeReconnectResult?
        cancelService.reconnect(descriptor: descriptor, targetPath: "/Volumes/OfficeNAS/a.txt") { res in
            cancelResult = res
            cancelExp.fulfill()
        }
        wait(for: [cancelExp], timeout: 2)
        XCTAssertEqual(cancelResult, .cancelled)
    }

    func testOfflineMenuValidationAndUnavailableMessages() {
        let controller = SearchResultsViewController()
        _ = controller.view
        let offlineItem = TestFixture.searchResult(
            name: "财务报表.xlsx",
            path: "/Volumes/SynologyNAS/Backup/2025/财务报表.xlsx",
            extension: "xlsx",
            isOffline: true,
            volumeName: "SynologyNAS"
        )
        controller.displayResults([offlineItem], preserveSelection: false)
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)

        final class ReconnectCaptureDelegate: SearchResultsSurfaceDelegate {
            var lastAction: OfflineReconnectAction?
            func searchResultsDidRequestOfflineReconnect(item: FfiSearchResult, action: OfflineReconnectAction) {
                lastAction = action
            }
        }
        let surfaceDelegate = ReconnectCaptureDelegate()
        controller.surfaceDelegate = surfaceDelegate

        let openItem = NSMenuItem(
            title: L("search.ctx.open"),
            action: #selector(ResultsActionCoordinator.openSelected(_:)),
            keyEquivalent: ""
        )
        let revealItem = NSMenuItem(
            title: L("search.ctx.revealInFinder"),
            action: #selector(ResultsActionCoordinator.revealSelected(_:)),
            keyEquivalent: ""
        )

        // 不可自动重连时保持禁用并维持原标题
        controller.actionCoordinator.environment.canReconnectOfflinePath = { _ in false }
        XCTAssertFalse(controller.actionCoordinator.validateMenuItem(openItem))
        XCTAssertEqual(openItem.title, L("search.ctx.open"))
        XCTAssertFalse(controller.actionCoordinator.validateMenuItem(revealItem))
        XCTAssertEqual(revealItem.title, L("search.ctx.revealInFinder"))

        // 可自动重连网络卷时启用并动态切换为重连文案
        controller.actionCoordinator.environment.canReconnectOfflinePath = { _ in true }
        XCTAssertTrue(controller.actionCoordinator.validateMenuItem(openItem))
        XCTAssertEqual(openItem.title, L("search.ctx.reconnectAndOpen"))
        XCTAssertTrue(controller.actionCoordinator.validateMenuItem(revealItem))
        XCTAssertEqual(revealItem.title, L("search.ctx.reconnectAndReveal"))

        // 校验触发动作透传
        controller.actionCoordinator.openSelected()
        XCTAssertEqual(surfaceDelegate.lastAction, .open)
        controller.actionCoordinator.revealSelected()
        XCTAssertEqual(surfaceDelegate.lastAction, .reveal)

        // 校验不可重连文案区分本地外置盘与缺 URL 旧网络卷
        let engine = SearchEngine()
        let localDesc = OfflineVolumeDescriptor(
            displayName: "BackupHDD",
            configuredPath: "/Volumes/BackupHDD",
            kind: "local_external",
            mountUrl: nil
        )
        XCTAssertEqual(
            engine.offlineUnavailableMessage(for: localDesc, fallbackVolumeName: nil),
            String(format: L("search.offline.reconnect.localPrompt"), "BackupHDD")
        )
        let missingUrlDesc = OfflineVolumeDescriptor(
            displayName: "OldNAS",
            configuredPath: "/Volumes/OldNAS",
            kind: "network",
            mountUrl: nil
        )
        XCTAssertEqual(
            engine.offlineUnavailableMessage(for: missingUrlDesc, fallbackVolumeName: nil),
            String(format: L("search.offline.reconnect.missingUrl"), "OldNAS")
        )
    }

    func testReconnectRequiresConfirmationAndSuppressesBlurDismissal() {
        let core = InMemoryCoreAdapter(volumeStatuses: [
            TestFixture.volumeStatus(
                volumeId: "nas-1",
                configuredPath: "/Volumes/SynologyNAS",
                activePath: nil,
                displayName: "SynologyNAS",
                kind: "network",
                state: .offline,
                hasCache: true,
                mountUrl: "smb://bob@nas.local/Share"
            ),
        ])
        let engine = SearchEngine.makeInMemoryForTesting(core: core)
        engine.refreshVolumeStatusesSync()
        let offlineItem = TestFixture.searchResult(
            name: "财务报表.xlsx",
            path: "/Volumes/SynologyNAS/Backup/2025/财务报表.xlsx",
            extension: "xlsx",
            isOffline: true,
            volumeName: "SynologyNAS"
        )

        var mountCalls = 0
        var pendingMountCompletion: ((NetFSMountOutcome) -> Void)?
        let mockService = VolumeReconnectService(timeoutSeconds: 5) { _, _, _, _, completion in
            mountCalls += 1
            pendingMountCompletion = completion
        }

        let floating = FloatingSearchWindowController(engine: engine)
        floating.volumeReconnectService = mockService
        XCTAssertTrue(floating.hidesOnResign)

        // 1. 用户在确认弹窗点击取消：不发起底层挂载，状态与失焦自动隐藏恢复
        var confirmCalls = 0
        floating.confirmOfflineReconnectHandler = { descriptor, itemName, action, _, completion in
            confirmCalls += 1
            XCTAssertEqual(descriptor.displayName, "SynologyNAS")
            XCTAssertEqual(itemName, "财务报表.xlsx")
            XCTAssertEqual(action, .open)
            XCTAssertFalse(floating.hidesOnResign)
            completion(false)
        }
        floating.handleOfflineAction(offlineItem, action: .open)
        XCTAssertEqual(confirmCalls, 1)
        XCTAssertEqual(mountCalls, 0)
        XCTAssertFalse(floating.isReconnectingOrConfirming)
        XCTAssertTrue(floating.hidesOnResign)

        // 2. 用户点击确认：挂载期间保持 hidesOnResign == false，结束后复位
        floating.confirmOfflineReconnectHandler = { _, _, _, _, completion in
            completion(true)
        }
        floating.handleOfflineAction(offlineItem, action: .open)
        XCTAssertEqual(mountCalls, 1)
        XCTAssertTrue(floating.isReconnectingOrConfirming)
        XCTAssertFalse(floating.hidesOnResign)

        let doneExp = expectation(description: "reconnect finished")
        pendingMountCompletion?(.cancelled)
        DispatchQueue.main.async {
            doneExp.fulfill()
        }
        wait(for: [doneExp], timeout: 2)
        XCTAssertFalse(floating.isReconnectingOrConfirming)
        XCTAssertTrue(floating.hidesOnResign)
    }

    func testPreferencesViewModelReconnectVolumeTracksStateAndErrors() {
        let engine = SearchEngine()
        let vm = PreferencesViewModel(engine: engine)
        var pendingCompletion: ((NetFSMountOutcome) -> Void)?
        vm.volumeReconnectService = VolumeReconnectService(timeoutSeconds: 5) { _, _, _, _, completion in
            pendingCompletion = completion
        }

        let nasStatus = TestFixture.volumeStatus(
            volumeId: "nas-prefs-1",
            configuredPath: "/Volumes/SynologyNAS",
            activePath: nil,
            displayName: "SynologyNAS",
            kind: "network",
            state: .offline,
            hasCache: true,
            mountUrl: "smb://bob@nas.local/Share"
        )
        let nasItem = ManagedVolumeItem(
            id: "/volumes/synologynas",
            configuredPath: "/Volumes/SynologyNAS",
            activePath: nil,
            displayName: "SynologyNAS",
            kind: "network",
            isIndexed: true,
            isSavedIndexed: true,
            isMounted: false,
            status: nasStatus
        )

        // 1. 发起连接时标记进行中，失败后清空并写入错误提示
        vm.reconnectVolume(nasItem)
        XCTAssertTrue(vm.reconnectingVolumeIds.contains(nasItem.id))
        XCTAssertNil(vm.volumeActionErrorMessage)

        let failExp = expectation(description: "reconnect failed")
        pendingCompletion?(.timedOut)
        DispatchQueue.main.async { failExp.fulfill() }
        wait(for: [failExp], timeout: 2)
        XCTAssertFalse(vm.reconnectingVolumeIds.contains(nasItem.id))
        XCTAssertEqual(
            vm.volumeActionErrorMessage,
            String(format: L("search.offline.reconnect.timeout"), "SynologyNAS")
        )

        // 2. 取消时清空进行中状态且不覆盖为空错误
        vm.reconnectVolume(nasItem)
        XCTAssertTrue(vm.reconnectingVolumeIds.contains(nasItem.id))
        XCTAssertNil(vm.volumeActionErrorMessage)
        let cancelExp = expectation(description: "reconnect cancelled")
        pendingCompletion?(.cancelled)
        DispatchQueue.main.async { cancelExp.fulfill() }
        wait(for: [cancelExp], timeout: 2)
        XCTAssertFalse(vm.reconnectingVolumeIds.contains(nasItem.id))
        XCTAssertNil(vm.volumeActionErrorMessage)

        // 3. 本地外置盘不会触发网络重连
        let localItem = ManagedVolumeItem(
            id: "/volumes/lokiimockssd",
            configuredPath: "/Volumes/LokiiMockSSD",
            activePath: nil,
            displayName: "LokiiMockSSD",
            kind: "local_external",
            isIndexed: true,
            isSavedIndexed: true,
            isMounted: false,
            status: TestFixture.volumeStatus(
                volumeId: "ssd-1",
                configuredPath: "/Volumes/LokiiMockSSD",
                activePath: nil,
                displayName: "LokiiMockSSD",
                kind: "local_external",
                state: .offline,
                hasCache: true
            )
        )
        pendingCompletion = nil
        vm.reconnectVolume(localItem)
        XCTAssertFalse(vm.reconnectingVolumeIds.contains(localItem.id))
        XCTAssertNil(pendingCompletion)
    }

    func testReconnectStateSyncsFromSharedServiceToPreferencesViewModel() {
        var pendingCompletion: ((NetFSMountOutcome) -> Void)?
        let sharedService = VolumeReconnectService(timeoutSeconds: 5) { _, _, _, _, completion in
            pendingCompletion = completion
        }

        let engine = SearchEngine()
        let vm = PreferencesViewModel(engine: engine)
        vm.volumeReconnectService = sharedService

        let descriptor = OfflineVolumeDescriptor(
            displayName: "SynologyNAS",
            configuredPath: "/Volumes/SynologyNAS",
            kind: "network",
            mountUrl: "smb://bob@nas.local/Share"
        )
        let expectedId = "/volumes/synologynas"

        XCTAssertFalse(sharedService.isReconnecting(configuredPath: descriptor.configuredPath))
        XCTAssertFalse(vm.reconnectingVolumeIds.contains(expectedId))

        // 模拟从搜索窗口或悬浮条直接经由共享服务发起重连
        let doneExp = expectation(description: "shared reconnect finished")
        sharedService.reconnect(
            descriptor: descriptor,
            targetPath: "/Volumes/SynologyNAS/Backup/report.pdf"
        ) { _ in
            XCTAssertFalse(self.isServiceActive(sharedService, path: descriptor.configuredPath))
            XCTAssertFalse(vm.reconnectingVolumeIds.contains(expectedId))
            doneExp.fulfill()
        }

        // 设置页视图模型应自动同步进入连接中状态
        XCTAssertTrue(sharedService.isReconnecting(configuredPath: descriptor.configuredPath))
        XCTAssertTrue(vm.reconnectingVolumeIds.contains(expectedId))

        // 完成后服务与设置页状态一并清空
        pendingCompletion?(.cancelled)
        wait(for: [doneExp], timeout: 2)
    }

    private func isServiceActive(_ service: VolumeReconnectService, path: String) -> Bool {
        service.isReconnecting(configuredPath: path)
    }

    func testUnindexedVolumeFilterExcludesDriftedActivePath() {
        let mounted = [
            MountedVolumeEntry(
                path: "/Volumes/SynologyNAS-1",
                displayName: "SynologyNAS",
                kind: "network",
                isDiskImage: false
            ),
            MountedVolumeEntry(
                path: "/Volumes/BrandNewSSD",
                displayName: "BrandNewSSD",
                kind: "local_external",
                isDiskImage: false
            ),
        ]
        let filtered = UnindexedVolumeMonitor.filterUnindexedVolumes(
            mounted: mounted,
            configuredIndexPaths: ["/Volumes/SynologyNAS"],
            trackedVolumePaths: ["/Volumes/SynologyNAS", "/Volumes/SynologyNAS-1"]
        )
        XCTAssertEqual(filtered.map(\.path), ["/Volumes/BrandNewSSD"])
    }

    func testReconnectVolumeSkipsWhenLiveStatusIsAlreadyOnline() {
        let engine = SearchEngine()
        let vm = PreferencesViewModel(engine: engine)
        var mountCalls = 0
        vm.volumeReconnectService = VolumeReconnectService(timeoutSeconds: 5) { _, _, _, _, completion in
            mountCalls += 1
            completion(.cancelled)
        }

        let onlineStatus = TestFixture.volumeStatus(
            volumeId: "nas-live-online",
            configuredPath: "/Volumes/SynologyNAS",
            activePath: "/Volumes/SynologyNAS",
            displayName: "SynologyNAS",
            kind: "network",
            state: .online,
            hasCache: true,
            mountUrl: "smb://bob@nas.local/Share"
        )
        vm.volumeStatuses = [onlineStatus]

        let staleOfflineItem = ManagedVolumeItem(
            id: "/volumes/synologynas",
            configuredPath: "/Volumes/SynologyNAS",
            activePath: nil,
            displayName: "SynologyNAS",
            kind: "network",
            isIndexed: true,
            isSavedIndexed: true,
            isMounted: false,
            status: TestFixture.volumeStatus(
                volumeId: "nas-live-online",
                configuredPath: "/Volumes/SynologyNAS",
                activePath: nil,
                displayName: "SynologyNAS",
                kind: "network",
                state: .offline,
                hasCache: true,
                mountUrl: "smb://bob@nas.local/Share"
            )
        )

        vm.reconnectVolume(staleOfflineItem)
        XCTAssertEqual(mountCalls, 0)
        XCTAssertFalse(vm.reconnectingVolumeIds.contains(staleOfflineItem.id))
    }

    func testOfflineResultActionCoordinatorCoversUnavailableCancelAndMountedReveal() {
        let core = InMemoryCoreAdapter()
        let engine = SearchEngine.makeInMemoryForTesting(core: core)
        let nasStatus = TestFixture.volumeStatus(
            volumeId: "nas-coord-1",
            configuredPath: "/Volumes/CoordNAS",
            activePath: nil,
            displayName: "CoordNAS",
            kind: "network",
            state: .offline,
            hasCache: true,
            mountUrl: "smb://bob@nas.local/Share"
        )
        let localDiskStatus = TestFixture.volumeStatus(
            volumeId: "usb-coord-1",
            configuredPath: "/Volumes/CoordUSB",
            activePath: nil,
            displayName: "CoordUSB",
            kind: "external",
            state: .offline,
            hasCache: true,
            mountUrl: nil
        )
        core.volumeStatuses = [nasStatus, localDiskStatus]
        engine.refreshVolumeStatusesSync()

        var blockedMessages: [String] = []
        var progressMessages: [String] = []
        var cancelCount = 0
        var revealedPaths: [String] = []
        var confirmResult = false
        var mountCalls = 0
        let mockService = VolumeReconnectService(timeoutSeconds: 2) { _, _, _, _, completion in
            mountCalls += 1
            completion(.success(mountPoint: "/Volumes/CoordNAS"))
        }

        let coordinator = OfflineResultActionCoordinator(
            volumeReconnectService: mockService,
            confirmHandler: { _, _, _, _, completion in
                completion(confirmResult)
            }
        )
        let presentation = OfflineResultActionCoordinator.Presentation(
            window: { nil },
            onShowBlocked: { blockedMessages.append($0) },
            onShowProgress: { message, _ in progressMessages.append(message) },
            onCancelProgress: { cancelCount += 1 },
            onOpenSucceeded: {},
            onRevealResolved: { revealedPaths.append($0) }
        )

        let usbItem = TestFixture.searchResult(
            name: "doc.pdf",
            path: "/Volumes/CoordUSB/doc.pdf",
            volumeName: "CoordUSB"
        )
        coordinator.handle(item: usbItem, action: .reveal, engine: engine, presentation: presentation)
        XCTAssertEqual(blockedMessages.count, 1)
        XCTAssertFalse(coordinator.isReconnectingOrConfirming)
        XCTAssertEqual(mountCalls, 0)

        let nasItem = TestFixture.searchResult(
            name: "spec.md",
            path: "/Volumes/CoordNAS/spec.md",
            volumeName: "CoordNAS"
        )
        confirmResult = false
        coordinator.handle(item: nasItem, action: .reveal, engine: engine, presentation: presentation)
        XCTAssertFalse(coordinator.isReconnectingOrConfirming)
        XCTAssertEqual(mountCalls, 0)

        confirmResult = true
        let revealExp = expectation(description: "mounted reveal dispatched")
        let revealPresentation = OfflineResultActionCoordinator.Presentation(
            window: { nil },
            onShowBlocked: { blockedMessages.append($0) },
            onShowProgress: { message, _ in progressMessages.append(message) },
            onCancelProgress: { cancelCount += 1 },
            onOpenSucceeded: {},
            onRevealResolved: {
                revealedPaths.append($0)
                revealExp.fulfill()
            }
        )
        coordinator.handle(item: nasItem, action: .reveal, engine: engine, presentation: revealPresentation)
        wait(for: [revealExp], timeout: 2)
        XCTAssertEqual(mountCalls, 1)
        XCTAssertEqual(progressMessages.count, 1)
        XCTAssertEqual(cancelCount, 1)
        XCTAssertEqual(revealedPaths, ["/Volumes/CoordNAS/spec.md"])
        XCTAssertFalse(coordinator.isReconnectingOrConfirming)
    }
}
