import AppKit
import SwiftUI
import XCTest
@testable import LokiiAppLib

private final class MockAppNavigation: AppNavigation {
    var openedPreferences: [(tab: PreferencesTab?, diagnosticPath: String?)] = []
    var showFDAGuideCount = 0
    var checkAndPromptFDACount = 0
    var openedToolkits: [(section: ToolkitSection, scopePath: String?)] = []

    func openPreferences(tab: PreferencesTab?, diagnosticPath: String?) {
        openedPreferences.append((tab: tab, diagnosticPath: diagnosticPath))
    }

    func showFDAGuide() {
        showFDAGuideCount += 1
    }

    func checkAndPromptFDA() {
        checkAndPromptFDACount += 1
    }

    @MainActor
    func openToolkit(section: ToolkitSection, scopePath: String?) {
        openedToolkits.append((section: section, scopePath: scopePath))
    }
}

final class AppNavigationTests: XCTestCase {
    private func makeIsolatedEngine(
        core: InMemoryCoreAdapter = InMemoryCoreAdapter()
    ) -> (SearchEngine, UserDefaults, String) {
        let suiteName = "com.lokii.tests.appnav.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defaults.removePersistentDomain(forName: suiteName)
        let engine = SearchEngine(
            core: core,
            defaults: defaults,
            deliverOnMain: { $0() }
        )
        return (engine, defaults, suiteName)
    }

    private func cleanupDefaults(_ suiteName: String) {
        UserDefaults(suiteName: suiteName)?.removePersistentDomain(forName: suiteName)
    }

    func testSearchWindowDispatchesNavigationThroughAppNavigationSeam() throws {
        let (engine, _, suiteName) = makeIsolatedEngine()
        defer { cleanupDefaults(suiteName) }

        let mockNav = MockAppNavigation()
        let windowController = SearchWindow(engine: engine, navigation: mockNav)
        defer { windowController.close() }

        windowController.sidebarDidRequestManageIndexRules()
        windowController.searchResultsDidRequestConfigureVolumes()
        windowController.searchResultsDidRequestOpenFDAGuide()
        windowController.searchResultsDidRequestFindLargeFiles(directory: "/tmp/big")

        windowController.lastExclusionHint = nil
        windowController.searchField.stringValue = ""
        windowController.emptyStateDidRequestManageIndexRules()

        windowController.lastExclusionHint = "node_modules"
        windowController.searchField.stringValue = "in:/tmp/excluded-dir report"
        windowController.emptyStateDidRequestManageIndexRules()

        windowController.emptyStateDidSelectVolumeScope(IdleVolumeChipItem(
            id: "unindexed-usb",
            displayName: "USB",
            targetPath: "/Volumes/USB",
            kind: "local_external",
            status: .unindexed,
            volumeId: nil
        ))

        let menu = windowController.buildViewOptionsMenu()
        let prefsItem = try XCTUnwrap(menu.items.first { $0.action == NSSelectorFromString("openPreferencesAction:") })
        _ = prefsItem.target?.perform(prefsItem.action, with: prefsItem)

        XCTAssertEqual(mockNav.showFDAGuideCount, 1)
        XCTAssertEqual(mockNav.openedToolkits.count, 1)
        XCTAssertEqual(mockNav.openedToolkits[0].section, .largeFiles)
        XCTAssertEqual(mockNav.openedToolkits[0].scopePath, "/tmp/big")

        XCTAssertEqual(mockNav.openedPreferences.count, 6)
        XCTAssertEqual(mockNav.openedPreferences[0].tab, .index)
        XCTAssertNil(mockNav.openedPreferences[0].diagnosticPath)
        XCTAssertEqual(mockNav.openedPreferences[1].tab, .index)
        XCTAssertNil(mockNav.openedPreferences[1].diagnosticPath)
        XCTAssertEqual(mockNav.openedPreferences[2].tab, .index)
        XCTAssertNil(mockNav.openedPreferences[2].diagnosticPath)
        XCTAssertEqual(mockNav.openedPreferences[3].tab, .index)
        XCTAssertEqual(mockNav.openedPreferences[3].diagnosticPath, "/tmp/excluded-dir")
        XCTAssertEqual(mockNav.openedPreferences[4].tab, .index)
        XCTAssertNil(mockNav.openedPreferences[4].diagnosticPath)
        XCTAssertNil(mockNav.openedPreferences[5].tab)
        XCTAssertNil(mockNav.openedPreferences[5].diagnosticPath)
    }

    func testSearchWindowOverlayDismissChecksFDAThroughAppNavigation() {
        let (engine, _, suiteName) = makeIsolatedEngine()
        defer { cleanupDefaults(suiteName) }

        let mockNav = MockAppNavigation()
        let windowController = SearchWindow(engine: engine, navigation: mockNav)
        defer { windowController.close() }

        windowController.showLoadingOverlay(heading: "Indexing")
        XCTAssertTrue(windowController.isOverlayVisible)
        windowController.overlayShownAt = Date(timeIntervalSinceNow: -2.0)
        windowController.hideLoadingOverlay()

        let deadline = Date().addingTimeInterval(1.5)
        while mockNav.checkAndPromptFDACount == 0 && Date() < deadline {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.02))
        }

        XCTAssertEqual(mockNav.checkAndPromptFDACount, 1)
        XCTAssertFalse(windowController.isOverlayVisible)
    }

    @MainActor
    func testToolkitAndPreferencesRouteThroughAppNavigation() throws {
        let (engine, _, suiteName) = makeIsolatedEngine()
        defer { cleanupDefaults(suiteName) }

        let mockNav = MockAppNavigation()
        let toolkit = ToolkitWindowController(engine: engine, navigation: mockNav)
        defer { toolkit.close() }
        let toolkitHost = try XCTUnwrap(toolkit.window?.contentViewController as? NSHostingController<ToolkitView>)
        toolkitHost.rootView.onOpenPreferences()

        XCTAssertEqual(mockNav.openedPreferences.count, 1)
        XCTAssertEqual(mockNav.openedPreferences[0].tab, .index)
        XCTAssertNil(mockNav.openedPreferences[0].diagnosticPath)

        let prefs = PreferencesWindowController(engine: engine, navigation: mockNav)
        defer { prefs.close() }
        let prefsHost = try XCTUnwrap(prefs.window?.contentViewController as? NSHostingController<PreferencesView>)
        prefsHost.rootView.onShowFDAGuide()

        XCTAssertEqual(mockNav.showFDAGuideCount, 1)
    }

    func testFloatingSearchWindowExcludedActionDispatchesThroughAppNavigation() {
        let (engine, _, suiteName) = makeIsolatedEngine()
        defer { cleanupDefaults(suiteName) }

        let mockNav = MockAppNavigation()
        let floating = FloatingSearchWindowController(engine: engine, navigation: mockNav)
        defer { floating.close() }

        floating.searchField.stringValue = "in:/tmp/hidden-project notes"
        let excludedResponse = FfiSearchResponse(
            results: [],
            error: nil,
            isCaseSensitive: false,
            effectiveMode: .substring,
            hint: "hidden-project",
            hasMore: false
        )
        floating.configureMessageView(for: excludedResponse)
        floating.emptyStateViewForTesting.triggerActionForTesting()

        XCTAssertEqual(mockNav.openedPreferences.count, 1)
        XCTAssertEqual(mockNav.openedPreferences[0].tab, .index)
        XCTAssertEqual(mockNav.openedPreferences[0].diagnosticPath, "/tmp/hidden-project")
    }

    func testPreferencesWindowControllerOpenIsAtomicAcrossLoadConfig() throws {
        var config = LokiiConfig.defaultConfig.ffi
        config.index.excludePaths = ["/tmp/blocked-folder"]
        final class RecordedPaths: @unchecked Sendable {
            private let lock = NSLock()
            private var values: [String] = []

            var isEmpty: Bool { lock.withLock { values.isEmpty } }

            func append(_ path: String) {
                lock.withLock { values.append(path) }
            }

            func contains(_ path: String) -> Bool {
                lock.withLock { values.contains(path) }
            }
        }

        let diagnosedPaths = RecordedPaths()
        let core = InMemoryCoreAdapter(
            config: config,
            diagnosisProvider: { path, _ in
                diagnosedPaths.append(path)
                return FfiPathDiagnosis(
                    normalizedPath: path,
                    status: .excludedByPathPrefix,
                    matchedRoot: "~",
                    matchedRule: "/tmp/blocked-folder",
                    isPresetRule: false,
                    piercedExcludePath: nil,
                    symlinkTarget: nil,
                    suggestedIndexPath: nil,
                    alsoRequiresFda: false,
                    existsOnDisk: true
                )
            }
        )
        let (engine, _, suiteName) = makeIsolatedEngine(core: core)
        defer { cleanupDefaults(suiteName) }

        let mockNav = MockAppNavigation()
        let controller = PreferencesWindowController(engine: engine, navigation: mockNav)
        defer {
            controller.viewModel?.discardIndexChanges()
            controller.windowWillClose(Notification(name: NSWindow.willCloseNotification, object: controller.window))
        }

        controller.open(tab: .index, diagnosticPath: "/tmp/blocked-folder/file.txt")
        XCTAssertEqual(controller.viewModel?.selectedTab, PreferencesTab.index.rawValue)
        XCTAssertEqual(controller.viewModel?.diagnosticInput, "/tmp/blocked-folder/file.txt")

        let deadline = Date().addingTimeInterval(1.0)
        while diagnosedPaths.isEmpty && Date() < deadline {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.02))
        }
        XCTAssertTrue(diagnosedPaths.contains("/tmp/blocked-folder/file.txt"))

        controller.open(tab: .privacy, diagnosticPath: "")
        XCTAssertEqual(controller.viewModel?.selectedTab, PreferencesTab.privacy.rawValue)
        XCTAssertEqual(controller.viewModel?.diagnosticInput, "/tmp/blocked-folder/file.txt")
    }

    func testIndexRebuildMenuControllerSingleLanguageRefreshOwnership() {
        let center = NotificationCenter()
        var refreshCount = 0
        let controller = IndexRebuildMenuController(
            modelProvider: { baseKey in
                IndexRebuildMenuModel.make(
                    indexPhase: .idle,
                    primaryScannedCount: 0,
                    isPrimaryBackgroundScanning: false,
                    volumeStatuses: [],
                    baseTitleKey: baseKey
                )
            },
            executeTarget: { _ in .started },
            notificationCenter: center
        )
        controller.onStatusToolTipChanged = { _ in
            refreshCount += 1
        }

        center.post(name: L10n.languageChangedNotification, object: nil)
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))

        XCTAssertEqual(refreshCount, 1)
    }

    func testNoAppDelegateDowncastsAndSingleInstanceGuardExtracted() throws {
        let fm = FileManager.default
        let sourceRoot = TestFixture.repoFileURL("Lokii/Lokii")
        let enumerator = try XCTUnwrap(fm.enumerator(at: sourceRoot, includingPropertiesForKeys: [.isRegularFileKey]))
        var violations: [String] = []

        for case let fileURL as URL in enumerator where fileURL.pathExtension == "swift" {
            let content = try String(contentsOf: fileURL, encoding: .utf8)
            if content.contains("as? AppDelegate") || content.contains("as! AppDelegate") {
                violations.append(fileURL.lastPathComponent)
            }
        }
        XCTAssertTrue(violations.isEmpty, "Found forbidden AppDelegate downcasts in: \(violations.joined(separator: ", "))")

        let guardSource = try TestFixture.readRepoFile("Lokii/Lokii/App/SingleInstanceGuard.swift")
        XCTAssertTrue(guardSource.contains("final class SingleInstanceGuard"))

        let appDelegateSource = try TestFixture.readRepoFile("Lokii/Lokii/App/AppDelegate.swift")
        XCTAssertFalse(appDelegateSource.contains("class SingleInstanceGuard"))
        XCTAssertFalse(appDelegateSource.contains("FDAGuideWindowController.onWillShow"))

        let langHandlerRange = try XCTUnwrap(appDelegateSource.range(of: "func onLanguageChanged()"))
        let langHandlerTail = appDelegateSource[langHandlerRange.lowerBound...].prefix(220)
        XCTAssertFalse(langHandlerTail.contains("rebuildMenuController?.refreshAll()"))
    }

    func testQuickLookOwnershipAndSurfaceVisibilityController() {
        let searchWin = NSWindow(contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: false)
        let floatingWin = NSWindow(contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: false)
        let toolkitWin = NSWindow(contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: false)

        let searchOwner = NSObject()
        let floatingOwner = NSObject()
        let toolkitView = QuickLookResponderView()
        toolkitWin.contentView?.addSubview(toolkitView)

        XCTAssertTrue(QuickLookOwnership.isOwned(currentController: searchOwner, byWindow: searchWin, controller: searchOwner))
        XCTAssertFalse(QuickLookOwnership.isOwned(currentController: toolkitView, byWindow: searchWin, controller: searchOwner))
        XCTAssertFalse(QuickLookOwnership.isOwned(currentController: toolkitView, byWindow: floatingWin, controller: floatingOwner))
        XCTAssertTrue(QuickLookOwnership.isOwned(currentController: toolkitView, byWindow: toolkitWin, matchesController: { $0 is QuickLookResponderView }))
        XCTAssertFalse(QuickLookOwnership.isOwned(currentController: searchOwner, byWindow: toolkitWin, matchesController: { $0 is QuickLookResponderView }))

        let visibility = SurfaceVisibilityController { 300 }
        let showToken = visibility.beginShowToken()
        XCTAssertTrue(visibility.isCurrentToken(showToken))
        visibility.invalidateAnimationsAndCancelIdleTrim()
        XCTAssertFalse(visibility.isCurrentToken(showToken))

        var releaseCalls = 0
        visibility.onReleaseIdleBuffers = {
            releaseCalls += 1
            return true
        }
        XCTAssertFalse(visibility.releaseIdleBuffersNow(isWindowVisible: true))
        XCTAssertEqual(releaseCalls, 0)
        XCTAssertTrue(visibility.releaseIdleBuffersNow(isWindowVisible: false))
        XCTAssertEqual(releaseCalls, 1)
    }
}

final class BackgroundLaunchTests: XCTestCase {
    private final class FakeDelayScheduler {
        private(set) var scheduledDelays: [TimeInterval] = []
        private var entries: [(cancelled: Bool, work: () -> Void)] = []

        var activeCount: Int {
            entries.filter { !$0.cancelled }.count
        }

        func schedule(_ delay: TimeInterval, work: @escaping () -> Void) -> () -> Void {
            scheduledDelays.append(delay)
            let index = entries.count
            entries.append((cancelled: false, work: work))
            return { [weak self] in
                self?.entries[index].cancelled = true
            }
        }

        func fireNext() {
            while let idx = entries.indices.first(where: { !entries[$0].cancelled }) {
                let work = entries[idx].work
                entries[idx].cancelled = true
                work()
                return
            }
        }
    }

    func testBackgroundLaunchRequiresLoginEventOrExplicitFlag() {
        func launchEvent(_ id: AEEventID, eventClass: AEEventClass = kCoreEventClass) -> NSAppleEventDescriptor {
            NSAppleEventDescriptor(eventClass: eventClass, eventID: id, targetDescriptor: nil,
                                   returnID: AEReturnID(kAutoGenerateReturnID),
                                   transactionID: AETransactionID(kAnyTransactionID))
        }

        let manual = launchEvent(kAEOpenApplication)
        let login = launchEvent(kAEOpenApplication)
        let reopen = launchEvent(kAEReopenApplication)
        let unrelated = launchEvent(kAEOpenApplication, eventClass: kAEInternetSuite)
        for event in [login, reopen, unrelated] {
            event.setParam(NSAppleEventDescriptor(enumCode: keyAELaunchedAsLogInItem), forKeyword: keyAEPropData)
        }

        XCTAssertTrue(LokiiApplication.shouldLaunchInBackground(arguments: ["Lokii"], event: login))
        XCTAssertTrue(LokiiApplication.shouldLaunchInBackground(arguments: ["Lokii", "--background"], event: nil))
        XCTAssertFalse(LokiiApplication.shouldLaunchInBackground(arguments: ["--background"], event: nil))
        XCTAssertFalse(LokiiApplication.shouldLaunchInBackground(arguments: ["Lokii"], event: manual))
        XCTAssertFalse(LokiiApplication.shouldLaunchInBackground(arguments: ["Lokii"], event: reopen))
        XCTAssertFalse(LokiiApplication.shouldLaunchInBackground(arguments: ["Lokii"], event: unrelated))
        XCTAssertFalse(LokiiApplication.shouldLaunchInBackground(arguments: ["Lokii"], event: nil))
    }

    func testBackgroundLaunchDefersUpdaterAndFDAPromptUntilFirstVisibleSearch() {
        let scheduler = FakeDelayScheduler()
        var isVisible = false
        var promptCount = 0
        var updaterCount = 0

        let coordinator = DeferredBackgroundLaunchCoordinator(
            launchedInBackground: true,
            scheduleAfter: scheduler.schedule,
            isSearchSurfaceVisible: { isVisible },
            onPromptFDA: { promptCount += 1 },
            onStartUpdater: { updaterCount += 1 }
        )

        XCTAssertFalse(coordinator.hasStartedUpdater)
        XCTAssertTrue(coordinator.isAwaitingFirstSearch)
        XCTAssertFalse(coordinator.shouldAllowFDAPrompt)
        XCTAssertEqual(updaterCount, 0)
        XCTAssertEqual(promptCount, 0)
        XCTAssertEqual(scheduler.activeCount, 0)

        isVisible = true
        coordinator.searchSurfaceWillShow()
        XCTAssertTrue(coordinator.hasStartedUpdater)
        XCTAssertEqual(updaterCount, 1)
        XCTAssertEqual(scheduler.scheduledDelays, [0.3])
        XCTAssertEqual(scheduler.activeCount, 1)
        XCTAssertFalse(coordinator.shouldAllowFDAPrompt)

        scheduler.fireNext()
        XCTAssertFalse(coordinator.isAwaitingFirstSearch)
        XCTAssertTrue(coordinator.shouldAllowFDAPrompt)
        XCTAssertEqual(promptCount, 1)

        // 后续再次展示搜索视窗不再重复启动更新器或重复调度首次 FDA 检查
        coordinator.searchSurfaceWillShow()
        XCTAssertEqual(updaterCount, 1)
        XCTAssertEqual(scheduler.scheduledDelays.count, 1)
        XCTAssertEqual(promptCount, 1)
    }

    func testBackgroundLaunchQuickDismissCancelsDeferredFDACheckAndRetriesOnNextShow() {
        let scheduler = FakeDelayScheduler()
        var isVisible = false
        var promptCount = 0
        var updaterCount = 0

        let coordinator = DeferredBackgroundLaunchCoordinator(
            launchedInBackground: true,
            scheduleAfter: scheduler.schedule,
            isSearchSurfaceVisible: { isVisible },
            onPromptFDA: { promptCount += 1 },
            onStartUpdater: { updaterCount += 1 }
        )

        // 场景 A：0.3s 窗口期内快速关闭搜索窗，直接取消延迟检查
        isVisible = true
        coordinator.searchSurfaceWillShow()
        XCTAssertEqual(scheduler.activeCount, 1)
        isVisible = false
        coordinator.searchSurfaceWillHide()
        XCTAssertEqual(scheduler.activeCount, 0)
        scheduler.fireNext()
        XCTAssertEqual(promptCount, 0)
        XCTAssertTrue(coordinator.isAwaitingFirstSearch)
        XCTAssertFalse(coordinator.shouldAllowFDAPrompt)

        // 场景 B：若延迟回调触发瞬间搜索窗已不可见，同样放弃弹窗并保留待首次搜索状态
        isVisible = true
        coordinator.searchSurfaceWillShow()
        XCTAssertEqual(scheduler.activeCount, 1)
        isVisible = false
        scheduler.fireNext()
        XCTAssertEqual(promptCount, 0)
        XCTAssertTrue(coordinator.isAwaitingFirstSearch)
        XCTAssertFalse(coordinator.shouldAllowFDAPrompt)
        XCTAssertEqual(updaterCount, 1)

        // 场景 C：下次打开并保持可见时正常完成 FDA 检查
        isVisible = true
        coordinator.searchSurfaceWillShow()
        XCTAssertEqual(scheduler.activeCount, 1)
        scheduler.fireNext()
        XCTAssertEqual(promptCount, 1)
        XCTAssertFalse(coordinator.isAwaitingFirstSearch)
        XCTAssertTrue(coordinator.shouldAllowFDAPrompt)
        XCTAssertEqual(updaterCount, 1)
    }

    func testBackgroundLaunchSecondaryWindowStartsUpdaterWithoutTriggeringFDAPrompt() {
        let scheduler = FakeDelayScheduler()
        var promptCount = 0
        var updaterCount = 0

        let coordinator = DeferredBackgroundLaunchCoordinator(
            launchedInBackground: true,
            scheduleAfter: scheduler.schedule,
            isSearchSurfaceVisible: { false },
            onPromptFDA: { promptCount += 1 },
            onStartUpdater: { updaterCount += 1 }
        )

        coordinator.startUpdaterIfNeeded()
        coordinator.startUpdaterIfNeeded()

        XCTAssertTrue(coordinator.hasStartedUpdater)
        XCTAssertEqual(updaterCount, 1)
        XCTAssertFalse(coordinator.shouldAllowFDAPrompt)
        XCTAssertEqual(scheduler.activeCount, 0)
        XCTAssertEqual(promptCount, 0)
    }

    func testForegroundLaunchStartsUpdaterAndSchedulesFDAPromptImmediately() {
        let scheduler = FakeDelayScheduler()
        var promptCount = 0
        var updaterCount = 0

        let coordinator = DeferredBackgroundLaunchCoordinator(
            launchedInBackground: false,
            scheduleAfter: scheduler.schedule,
            isSearchSurfaceVisible: { false },
            onPromptFDA: { promptCount += 1 },
            onStartUpdater: { updaterCount += 1 }
        )

        coordinator.startImmediatelyForForegroundLaunch()
        XCTAssertTrue(coordinator.hasStartedUpdater)
        XCTAssertEqual(updaterCount, 1)
        XCTAssertTrue(coordinator.shouldAllowFDAPrompt)
        XCTAssertEqual(scheduler.scheduledDelays, [0.3])
        XCTAssertEqual(scheduler.activeCount, 1)

        scheduler.fireNext()
        XCTAssertEqual(promptCount, 1)
        XCTAssertEqual(updaterCount, 1)
    }

    func testLaunchOptionsParsesFlagsSkippingExecutableAndMatchesAppleEvents() {
        XCTAssertFalse(LaunchOptions(arguments: ["Lokii"]).isDiskAccessProbe)
        XCTAssertFalse(LaunchOptions(arguments: ["--check-disk-access"]).isDiskAccessProbe)
        XCTAssertTrue(LaunchOptions(arguments: ["Lokii", "--check-disk-access"]).isDiskAccessProbe)

        XCTAssertFalse(LaunchOptions(arguments: ["--background"]).hasBackgroundFlag)
        XCTAssertTrue(LaunchOptions(arguments: ["--background"]).shouldActivateExistingInstance)
        XCTAssertTrue(LaunchOptions(arguments: ["Lokii", "--background"]).hasBackgroundFlag)
        XCTAssertFalse(LaunchOptions(arguments: ["Lokii", "--background"]).shouldActivateExistingInstance)

        let login = NSAppleEventDescriptor(
            eventClass: kCoreEventClass,
            eventID: kAEOpenApplication,
            targetDescriptor: nil,
            returnID: AEReturnID(kAutoGenerateReturnID),
            transactionID: AETransactionID(kAnyTransactionID)
        )
        login.setParam(NSAppleEventDescriptor(enumCode: keyAELaunchedAsLogInItem), forKeyword: keyAEPropData)
        XCTAssertTrue(LaunchOptions(arguments: ["Lokii"]).shouldLaunchInBackground(event: login))
        XCTAssertFalse(LaunchOptions(arguments: ["Lokii"]).shouldLaunchInBackground(event: nil))
    }

    func testForegroundQuickDismissCancelsInitialFDACheckAndRetriesOnNextShow() {
        let scheduler = FakeDelayScheduler()
        var isVisible = false
        var promptCount = 0
        var updaterCount = 0

        let coordinator = DeferredBackgroundLaunchCoordinator(
            launchedInBackground: false,
            scheduleAfter: scheduler.schedule,
            isSearchSurfaceVisible: { isVisible },
            onPromptFDA: { promptCount += 1 },
            onStartUpdater: { updaterCount += 1 }
        )

        coordinator.startImmediatelyForForegroundLaunch()
        XCTAssertEqual(updaterCount, 1)
        XCTAssertEqual(scheduler.activeCount, 1)
        XCTAssertFalse(coordinator.hasCompletedInitialFDAPrompt)

        // 0.3s 窗口期内快速关闭搜索窗应取消首次检查，并在下次展示时补检
        coordinator.searchSurfaceWillHide()
        XCTAssertEqual(scheduler.activeCount, 0)
        scheduler.fireNext()
        XCTAssertEqual(promptCount, 0)
        XCTAssertFalse(coordinator.hasCompletedInitialFDAPrompt)

        isVisible = true
        coordinator.searchSurfaceWillShow()
        XCTAssertEqual(scheduler.activeCount, 1)
        scheduler.fireNext()
        XCTAssertEqual(promptCount, 1)
        XCTAssertTrue(coordinator.hasCompletedInitialFDAPrompt)

        // 完成首次检查后再次打开不应重复调度
        coordinator.searchSurfaceWillShow()
        XCTAssertEqual(scheduler.scheduledDelays.count, 2)
        XCTAssertEqual(promptCount, 1)
    }

    func testAppDelegateSecondaryWindowGateAndProbeFlagWiringInvariants() throws {
        let source = try TestFixture.readRepoFile("Lokii/Lokii/App/AppDelegate.swift")
        XCTAssertTrue(source.contains("private func prepareForSecondaryWindowPresentation()"))
        XCTAssertTrue(source.contains("LaunchOptions().isDiskAccessProbe"))
        XCTAssertFalse(source.contains("CommandLine.arguments.contains(\"--check-disk-access\")"))
        XCTAssertFalse(source.contains("class DeferredBackgroundLaunchCoordinator"))
        XCTAssertFalse(source.contains("class StatusItemVisibilityController"))

        let fdaRange = try XCTUnwrap(source.range(of: "func showFDAGuide()"))
        let fdaTail = source[fdaRange.lowerBound...].prefix(120)
        XCTAssertTrue(fdaTail.contains("prepareForSecondaryWindowPresentation()"))

        let updatesRange = try XCTUnwrap(source.range(of: "func checkForUpdates()"))
        let updatesTail = source[updatesRange.lowerBound...].prefix(160)
        XCTAssertTrue(updatesTail.contains("launchCoordinator?.startUpdaterIfNeeded()"))
    }
}
