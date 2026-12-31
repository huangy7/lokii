import AppKit
import Quartz
import XCTest
@testable import LokiiAppLib

final class DockVisibilityCoordinatorTests: XCTestCase {
    func testTargetPolicyMatrix() {
        XCTAssertEqual(DockVisibilityCoordinator.targetPolicy(for: .always, hasOpenUserWindow: false), .regular)
        XCTAssertEqual(DockVisibilityCoordinator.targetPolicy(for: .always, hasOpenUserWindow: true), .regular)

        XCTAssertEqual(DockVisibilityCoordinator.targetPolicy(for: .whenOpen, hasOpenUserWindow: true), .regular)
        XCTAssertEqual(DockVisibilityCoordinator.targetPolicy(for: .whenOpen, hasOpenUserWindow: false), .accessory)

        XCTAssertEqual(DockVisibilityCoordinator.targetPolicy(for: .never, hasOpenUserWindow: false), .accessory)
        XCTAssertEqual(DockVisibilityCoordinator.targetPolicy(for: .never, hasOpenUserWindow: true), .accessory)
    }

    func testWindowSnapshotFiltering() {
        let normalVisible = DockWindowSnapshot(className: "LokiiWindow", level: .normal, isVisible: true)
        let floatingPinned = DockWindowSnapshot(className: "LokiiWindow", level: .floating, isVisible: true)
        let modalDialog = DockWindowSnapshot(className: "NSOpenPanel", level: .modalPanel, isVisible: true)
        let miniaturized = DockWindowSnapshot(
            className: "PreferencesWindow",
            level: .normal,
            isVisible: false,
            isMiniaturized: true
        )

        XCTAssertTrue(normalVisible.countsAsOpenUserWindow)
        XCTAssertTrue(floatingPinned.countsAsOpenUserWindow)
        XCTAssertTrue(modalDialog.countsAsOpenUserWindow)
        XCTAssertTrue(miniaturized.countsAsOpenUserWindow)

        let hiddenWindow = DockWindowSnapshot(className: "LokiiWindow", level: .normal, isVisible: false)
        let statusBar = DockWindowSnapshot(
            className: "NSStatusBarWindow",
            level: .statusBar,
            isVisible: true,
            hasTitledStyle: false,
            isExcludedAuxiliary: true
        )
        let popover = DockWindowSnapshot(
            className: "_NSPopoverWindow",
            level: .floating,
            isVisible: true,
            hasTitledStyle: true,
            isExcludedAuxiliary: DockWindowSnapshot.isExcludedClassName("_NSPopoverWindow")
        )
        let tooltip = DockWindowSnapshot(
            className: "NSToolTipWindow",
            level: .floating,
            isVisible: true,
            hasTitledStyle: true,
            isExcludedAuxiliary: DockWindowSnapshot.isExcludedClassName("NSToolTipWindow")
        )
        let menuWindow = DockWindowSnapshot(
            className: "NSMenuWindow",
            level: .popUpMenu,
            isVisible: true,
            hasTitledStyle: true,
            isExcludedAuxiliary: DockWindowSnapshot.isExcludedClassName("NSMenuWindow")
        )
        let quickLook = DockWindowSnapshot(
            className: "QLPreviewPanel",
            level: .floating,
            isVisible: true,
            hasTitledStyle: true,
            isExcludedAuxiliary: true
        )
        let untitledHelper = DockWindowSnapshot(
            className: "NSWindow",
            level: .normal,
            isVisible: true,
            hasTitledStyle: false
        )

        XCTAssertFalse(hiddenWindow.countsAsOpenUserWindow)
        XCTAssertFalse(statusBar.countsAsOpenUserWindow)
        XCTAssertFalse(popover.countsAsOpenUserWindow)
        XCTAssertFalse(tooltip.countsAsOpenUserWindow)
        XCTAssertFalse(menuWindow.countsAsOpenUserWindow)
        XCTAssertFalse(quickLook.countsAsOpenUserWindow)
        XCTAssertFalse(untitledHelper.countsAsOpenUserWindow)
        XCTAssertFalse(
            DockVisibilityCoordinator.hasOpenUserWindow(in: [
                hiddenWindow, statusBar, popover, tooltip, menuWindow, quickLook, untitledHelper,
            ])
        )
    }

    func testPrepareForWindowPresentationUpgradesWhenOpenAndIsIdempotent() {
        var currentPolicy: NSApplication.ActivationPolicy = .accessory
        var appliedPolicies: [NSApplication.ActivationPolicy] = []

        let coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            observeWindowNotifications: false,
            policyReader: { currentPolicy },
            policySetter: { next in
                currentPolicy = next
                appliedPolicies.append(next)
                return true
            },
            windowSnapshotProvider: { [] },
            activeWindowRestorerBuilder: { nil },
            asyncScheduler: { $0() }
        )

        XCTAssertTrue(coordinator.prepareForWindowPresentation())
        XCTAssertEqual(currentPolicy, .regular)
        XCTAssertEqual(appliedPolicies, [.regular])

        // 幂等守卫：已是 .regular 时不再触发重复调用
        XCTAssertFalse(coordinator.prepareForWindowPresentation())
        XCTAssertEqual(appliedPolicies, [.regular])

        // .never 模式下呈现窗口不升格为 .regular
        coordinator.updateMode(.never)
        XCTAssertEqual(currentPolicy, .accessory)
        appliedPolicies.removeAll()
        XCTAssertFalse(coordinator.prepareForWindowPresentation())
        XCTAssertEqual(currentPolicy, .accessory)
        XCTAssertTrue(appliedPolicies.isEmpty)
    }

    func testSchedulePolicySyncCoalescesBurstsAndRespectsRemainingOpenWindows() {
        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var appliedPolicies: [NSApplication.ActivationPolicy] = []
        var snapshots: [DockWindowSnapshot] = [
            DockWindowSnapshot(className: "PreferencesWindow", level: .normal, isVisible: true),
        ]
        var scheduledBlocks: [() -> Void] = []
        var restorerInvocations = 0

        let coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            observeWindowNotifications: false,
            policyReader: { currentPolicy },
            policySetter: { next in
                currentPolicy = next
                appliedPolicies.append(next)
                return true
            },
            windowSnapshotProvider: { snapshots },
            activeWindowRestorerBuilder: {
                { restorerInvocations += 1 }
            },
            asyncScheduler: { block in
                scheduledBlocks.append(block)
            }
        )

        // 同一回合多次触发合并为一次异步评估
        coordinator.schedulePolicySync()
        coordinator.schedulePolicySync()
        coordinator.schedulePolicySync()
        XCTAssertEqual(scheduledBlocks.count, 1)

        // 设置窗仍打开，保持 .regular
        scheduledBlocks.removeFirst()()
        XCTAssertEqual(currentPolicy, .regular)
        XCTAssertTrue(appliedPolicies.isEmpty)

        // 所有窗口关闭后，自动回落 .accessory 且不主动抢夺焦点
        snapshots = [
            DockWindowSnapshot(className: "NSStatusBarWindow", level: .statusBar, isVisible: true, hasTitledStyle: false, isExcludedAuxiliary: true),
        ]
        coordinator.schedulePolicySync()
        XCTAssertEqual(scheduledBlocks.count, 1)
        scheduledBlocks.removeFirst()()
        XCTAssertEqual(currentPolicy, .accessory)
        XCTAssertEqual(appliedPolicies, [.accessory])
        XCTAssertEqual(restorerInvocations, 0)
    }

    func testUpdateModeNeverPreservesFrontWindowWhenDroppingFromRegular() {
        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var appliedPolicies: [NSApplication.ActivationPolicy] = []
        var restorerBuiltBeforePolicyChange = false
        var restorerInvocations = 0

        let coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            observeWindowNotifications: false,
            policyReader: { currentPolicy },
            policySetter: { next in
                currentPolicy = next
                appliedPolicies.append(next)
                return true
            },
            windowSnapshotProvider: {
                [DockWindowSnapshot(className: "PreferencesWindow", level: .normal, isVisible: true)]
            },
            activeWindowRestorerBuilder: {
                // 必须在策略切换前捕获前台窗口，验证调用时仍为 .regular
                restorerBuiltBeforePolicyChange = (currentPolicy == .regular)
                return { restorerInvocations += 1 }
            },
            asyncScheduler: { $0() }
        )

        coordinator.updateMode(.never)
        XCTAssertEqual(currentPolicy, .accessory)
        XCTAssertEqual(appliedPolicies, [.accessory])
        XCTAssertTrue(restorerBuiltBeforePolicyChange)
        XCTAssertEqual(restorerInvocations, 1)

        // 切回 .always 不触发 accessory 焦点恢复器
        coordinator.updateMode(.always)
        XCTAssertEqual(currentPolicy, .regular)
        XCTAssertEqual(restorerInvocations, 1)
    }

    func testWillCloseNotificationExcludesClosingWindowAndHidesDock() {
        let center = NotificationCenter()
        let closingWindow = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 120),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: true
        )
        let closingId = ObjectIdentifier(closingWindow)

        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var scheduledBlocks: [() -> Void] = []

        let coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            notificationCenter: center,
            observeWindowNotifications: true,
            policyReader: { currentPolicy },
            policySetter: { next in
                currentPolicy = next
                return true
            },
            windowSnapshotProvider: {
                // 模拟 willClose 触发瞬间窗口快照仍为可见
                [DockWindowSnapshot(identifier: closingId, className: "PreferencesWindow", level: .normal, isVisible: true)]
            },
            activeWindowRestorerBuilder: { nil },
            asyncScheduler: { block in
                scheduledBlocks.append(block)
            }
        )
        _ = coordinator

        center.post(name: NSWindow.willCloseNotification, object: closingWindow)
        XCTAssertEqual(scheduledBlocks.count, 1)
        scheduledBlocks.removeFirst()()
        XCTAssertEqual(currentPolicy, .accessory)
    }

    func testBeginTerminationBlocksFurtherPolicyTransitions() {
        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var appliedPolicies: [NSApplication.ActivationPolicy] = []

        let coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            observeWindowNotifications: false,
            policyReader: { currentPolicy },
            policySetter: { next in
                currentPolicy = next
                appliedPolicies.append(next)
                return true
            },
            windowSnapshotProvider: { [] },
            activeWindowRestorerBuilder: { nil },
            asyncScheduler: { $0() }
        )

        coordinator.beginTermination()
        XCTAssertFalse(coordinator.prepareForWindowPresentation())
        coordinator.schedulePolicySync()
        coordinator.syncPolicyNow()
        coordinator.updateMode(.never)

        XCTAssertEqual(currentPolicy, .regular)
        XCTAssertTrue(appliedPolicies.isEmpty)
    }

    func testGeneralConfigDockIconModeDefaults() {
        // show_in_dock 遗留键迁移由核心配置解析负责并在核心测试中覆盖
        XCTAssertEqual(LokiiConfig.GeneralConfig().dockIconMode, .whenOpen)
        XCTAssertEqual(LokiiConfig.defaultConfig.general.dockIconMode, .whenOpen)
    }

    func testUpdateModeNeverSuppressesBlurHideDuringPolicyTransition() {
        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var preservingDuringSetter = false
        var scheduledBlocks: [() -> Void] = []

        var coordinator: DockVisibilityCoordinator!
        coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            observeWindowNotifications: false,
            policyReader: { currentPolicy },
            policySetter: { next in
                preservingDuringSetter = coordinator.isPreservingActiveWindow
                currentPolicy = next
                return true
            },
            windowSnapshotProvider: {
                [DockWindowSnapshot(className: "PreferencesWindow", level: .normal, isVisible: true)]
            },
            activeWindowRestorerBuilder: {
                { }
            },
            asyncScheduler: { block in
                scheduledBlocks.append(block)
            }
        )

        XCTAssertFalse(coordinator.isPreservingActiveWindow)
        coordinator.updateMode(.never)
        XCTAssertTrue(preservingDuringSetter, "切换至 .accessory 同步期间必须抑制失焦隐藏")
        XCTAssertTrue(coordinator.isPreservingActiveWindow, "下一轮主线程复焦完成前应继续抑制失焦隐藏")
        XCTAssertEqual(scheduledBlocks.count, 1)

        scheduledBlocks.removeFirst()()
        XCTAssertFalse(coordinator.isPreservingActiveWindow)

        // 若系统拒绝切换策略，不得遗留常驻抑制标记
        currentPolicy = .regular
        let failingCoordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            observeWindowNotifications: false,
            policyReader: { currentPolicy },
            policySetter: { _ in false },
            windowSnapshotProvider: {
                [DockWindowSnapshot(className: "PreferencesWindow", level: .normal, isVisible: true)]
            },
            activeWindowRestorerBuilder: { { } },
            asyncScheduler: { block in
                scheduledBlocks.append(block)
            }
        )
        failingCoordinator.updateMode(.never)
        XCTAssertFalse(failingCoordinator.isPreservingActiveWindow)
    }

    func testPrepareForWindowPresentationInvalidatesStaleWillCloseSync() {
        let center = NotificationCenter()
        let reusedWindow = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 120),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: true
        )
        let reusedId = ObjectIdentifier(reusedWindow)

        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var snapshots: [DockWindowSnapshot] = [
            DockWindowSnapshot(identifier: reusedId, className: "PreferencesWindow", level: .normal, isVisible: true),
        ]
        var scheduledBlocks: [() -> Void] = []

        let coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            notificationCenter: center,
            observeWindowNotifications: true,
            policyReader: { currentPolicy },
            policySetter: { next in
                currentPolicy = next
                return true
            },
            windowSnapshotProvider: { snapshots },
            activeWindowRestorerBuilder: { nil },
            asyncScheduler: { block in
                scheduledBlocks.append(block)
            }
        )

        // 1. 复用窗口触发关闭，排入旧异步回落任务（排除 reusedId）
        center.post(name: NSWindow.willCloseNotification, object: reusedWindow)
        XCTAssertEqual(scheduledBlocks.count, 1)

        // 2. 旧任务尚未落地前立刻重新呈现窗口：应作废旧异步同步并清空排除集
        _ = coordinator.prepareForWindowPresentation()

        // 3. 旧异步回调执行后，不得把刚重开的窗口排除掉并误降级为 .accessory
        scheduledBlocks.removeFirst()()
        XCTAssertEqual(currentPolicy, .regular)

        // 4. 随后真正关闭全部窗口并重新排入同步，仍应正常回落为 .accessory
        snapshots = []
        coordinator.schedulePolicySync()
        XCTAssertEqual(scheduledBlocks.count, 1)
        scheduledBlocks.removeFirst()()
        XCTAssertEqual(currentPolicy, .accessory)
    }

    func testSearchWindowReopenDuringFadeOutRestoresOpacity() throws {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { false }
        let window = try XCTUnwrap(searchWindow.window)
        defer { window.orderOut(nil) }

        var didHideCount = 0
        searchWindow.onDidHide = {
            didHideCount += 1
        }

        searchWindow.showWindow(nil)
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertTrue(window.isVisible)

        // 触发 0.15s 淡出动画后立刻重新唤起，验证旧收起回调被取消且窗口透明度恢复为 1.0
        searchWindow.hideWindow(animated: true)
        RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        searchWindow.showWindow(nil)
        RunLoop.main.run(until: Date().addingTimeInterval(0.25))

        XCTAssertTrue(window.isVisible)
        XCTAssertEqual(window.alphaValue, 1.0, accuracy: 0.01)
        XCTAssertEqual(didHideCount, 0)
    }

    func testSearchWindowOnWillHideFiresSynchronouslyBeforeFadeOutCompletes() throws {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { false }
        let window = try XCTUnwrap(searchWindow.window)
        defer { window.orderOut(nil) }

        var willHideCount = 0
        var didHideCount = 0
        searchWindow.onWillHide = {
            willHideCount += 1
        }
        searchWindow.onDidHide = {
            didHideCount += 1
        }

        searchWindow.showWindow(nil)
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertTrue(window.isVisible)

        searchWindow.hideWindow(animated: true)
        XCTAssertEqual(willHideCount, 1, "onWillHide 必须在淡出开始前同步触发，以便取消后台启动延迟检查")
        XCTAssertEqual(didHideCount, 0)

        // 中途重新唤起应取消旧淡出并抑制 onDidHide
        RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        searchWindow.showWindow(nil)
        RunLoop.main.run(until: Date().addingTimeInterval(0.25))
        XCTAssertEqual(willHideCount, 1)
        XCTAssertEqual(didHideCount, 0)

        // 完整收起后 onWillHide 与 onDidHide 均触发
        searchWindow.hideWindow(animated: true)
        XCTAssertEqual(willHideCount, 2)
        waitForCondition { !window.isVisible }
        XCTAssertEqual(didHideCount, 1)
    }

    private func waitForCondition(
        timeout: TimeInterval = 2.0,
        step: TimeInterval = 0.02,
        _ condition: () -> Bool
    ) {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(step))
        }
    }

    func testSearchWindowShowDoesNotScaleContentLayerIndependently() throws {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { false }
        let window = try XCTUnwrap(searchWindow.window)
        defer { window.orderOut(nil) }

        searchWindow.showWindow(nil)

        XCTAssertTrue(window.isVisible)
        XCTAssertNil(window.contentView?.layer?.animation(forKey: "springScale"))
        XCTAssertTrue(CATransform3DIsIdentity(window.contentView?.layer?.transform ?? CATransform3DIdentity))

        waitForCondition { abs(window.alphaValue - 1.0) <= 0.01 }
        XCTAssertEqual(window.alphaValue, 1.0, accuracy: 0.01)
    }

    func testSearchWindowRespectsReduceMotionOnShowAndHide() throws {
        _ = NSApplication.shared
        let searchWindow = SearchWindow(engine: SearchEngine())
        searchWindow.shouldReduceMotion = { true }
        let window = try XCTUnwrap(searchWindow.window)
        defer { window.orderOut(nil) }

        var didHideCount = 0
        searchWindow.onDidHide = {
            didHideCount += 1
        }

        searchWindow.showWindow(nil)

        XCTAssertTrue(window.isVisible)
        XCTAssertEqual(window.alphaValue, 1.0, accuracy: 0.01)
        XCTAssertTrue(CATransform3DIsIdentity(window.contentView?.layer?.transform ?? CATransform3DIdentity))

        searchWindow.hideWindow(animated: true)

        XCTAssertFalse(window.isVisible)
        XCTAssertEqual(window.alphaValue, 1.0, accuracy: 0.01)
        XCTAssertEqual(didHideCount, 1)
    }

    @MainActor
    func testCheckForUpdatesSkipsBeforePresentingWhenUpdaterCannotCheck() {
        var beforePresentingCalled = false
        let started = AppUpdater.shared.checkForUpdates(isUserInitiated: true) {
            beforePresentingCalled = true
        }
        XCTAssertFalse(started)
        XCTAssertFalse(beforePresentingCalled)
    }

    func testStatusItemVisibilityControllerStartsHiddenWithoutCreating() {
        var createCount = 0
        var removeCount = 0

        let controller = StatusItemVisibilityController<NSObject>(
            createItem: {
                createCount += 1
                return NSObject()
            },
            removeItem: { _ in
                removeCount += 1
            }
        )

        controller.setVisible(false)

        XCTAssertEqual(createCount, 0)
        XCTAssertEqual(removeCount, 0)
        XCTAssertNil(controller.currentItem)
    }

    func testStatusItemVisibilityControllerTogglesIdempotently() {
        var createCount = 0
        var removedItems: [NSObject] = []
        var currentItemDuringRemove: NSObject?

        var controller: StatusItemVisibilityController<NSObject>!
        controller = StatusItemVisibilityController<NSObject>(
            createItem: {
                createCount += 1
                return NSObject()
            },
            removeItem: { item in
                currentItemDuringRemove = controller.currentItem
                removedItems.append(item)
            }
        )

        controller.setVisible(true)
        let firstItem = controller.currentItem
        XCTAssertNotNil(firstItem)
        XCTAssertEqual(createCount, 1)

        controller.setVisible(true)
        XCTAssertTrue(controller.currentItem === firstItem)
        XCTAssertEqual(createCount, 1)

        controller.setVisible(false)
        XCTAssertNil(controller.currentItem)
        XCTAssertNil(currentItemDuringRemove, "移除回调执行前必须先清空当前状态栏句柄")
        XCTAssertEqual(removedItems.count, 1)
        XCTAssertTrue(removedItems.first === firstItem)

        controller.setVisible(false)
        XCTAssertEqual(removedItems.count, 1)

        controller.setVisible(true)
        let secondItem = controller.currentItem
        XCTAssertNotNil(secondItem)
        XCTAssertFalse(secondItem === firstItem)
        XCTAssertEqual(createCount, 2)
    }

    func testFloatingSearchPanelSnapshotCountsAsFloatingButNotOpenUserWindow() {
        let visibleFloating = DockWindowSnapshot(
            className: "FloatingSearchPanel",
            level: .floating,
            isVisible: true,
            hasTitledStyle: false,
            isExcludedAuxiliary: false,
            isFloatingSearchPanel: true
        )
        XCTAssertFalse(visibleFloating.countsAsOpenUserWindow)
        XCTAssertTrue(visibleFloating.countsAsVisibleFloatingPanel)

        let hiddenFloating = DockWindowSnapshot(
            className: "FloatingSearchPanel",
            level: .floating,
            isVisible: false,
            hasTitledStyle: false,
            isExcludedAuxiliary: false,
            isFloatingSearchPanel: true
        )
        XCTAssertFalse(hiddenFloating.countsAsOpenUserWindow)
        XCTAssertFalse(hiddenFloating.countsAsVisibleFloatingPanel)

        _ = NSApplication.shared
        let realPanel = FloatingSearchPanel(contentRect: NSRect(x: 0, y: 0, width: 580, height: 58))
        let realSnapshot = DockWindowSnapshot(window: realPanel)
        XCTAssertTrue(realSnapshot.isFloatingSearchPanel)
        XCTAssertFalse(realSnapshot.countsAsOpenUserWindow)
    }

    func testPrepareForFloatingPresentationDropsFromRegularWithPreservationAndHandlesResignOnce() {
        let center = NotificationCenter()
        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var appliedPolicies: [NSApplication.ActivationPolicy] = []
        var preservingDuringSetter = false
        var scheduledAsyncBlocks: [() -> Void] = []
        var scheduledSettleBlocks: [() -> Void] = []
        var restorerInvocations = 0

        var coordinator: DockVisibilityCoordinator!
        coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            notificationCenter: center,
            observeWindowNotifications: true,
            policyReader: { currentPolicy },
            policySetter: { next in
                preservingDuringSetter = coordinator.isPreservingActiveWindow
                currentPolicy = next
                appliedPolicies.append(next)
                return true
            },
            windowSnapshotProvider: { [] },
            activeWindowRestorerBuilder: {
                { restorerInvocations += 1 }
            },
            asyncScheduler: { block in
                scheduledAsyncBlocks.append(block)
            },
            preserveSettleScheduler: { block in
                scheduledSettleBlocks.append(block)
            }
        )

        // 先排队一个旧的延迟回落同步任务，模拟前一个窗口隐藏后的异步调度
        coordinator.schedulePolicySync()
        XCTAssertEqual(scheduledAsyncBlocks.count, 1)

        let dropped = coordinator.prepareForFloatingPresentation()
        XCTAssertTrue(dropped)
        XCTAssertEqual(currentPolicy, .accessory)
        XCTAssertEqual(appliedPolicies, [.accessory])
        XCTAssertTrue(preservingDuringSetter)
        XCTAssertTrue(coordinator.isPreservingActiveWindow)
        XCTAssertEqual(restorerInvocations, 1)
        XCTAssertEqual(scheduledSettleBlocks.count, 1)

        // 旧的同步任务因世代号过期应空转退出，不再重复切换策略或触发恢复
        scheduledAsyncBlocks.removeFirst()()
        XCTAssertEqual(appliedPolicies, [.accessory])
        XCTAssertEqual(restorerInvocations, 1)

        // 模拟 WindowServer 在策略切到 .accessory 后异步派发失焦广播：应补做一次复焦且仅一次
        center.post(name: NSApplication.didResignActiveNotification, object: NSApp)
        XCTAssertEqual(scheduledAsyncBlocks.count, 1)
        scheduledAsyncBlocks.removeFirst()()
        XCTAssertEqual(restorerInvocations, 2)

        // 稳定窗口到期前再次收到失焦广播，不应重复排入复焦回调
        center.post(name: NSApplication.didResignActiveNotification, object: NSApp)
        XCTAssertTrue(scheduledAsyncBlocks.isEmpty)

        // 稳定窗口期结束后解除失焦隐藏抑制
        scheduledSettleBlocks.removeFirst()()
        XCTAssertFalse(coordinator.isPreservingActiveWindow)
    }

    func testCancelActiveWindowPreservationStopsLateResignRestore() {
        let center = NotificationCenter()
        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var scheduledAsyncBlocks: [() -> Void] = []
        var scheduledSettleBlocks: [() -> Void] = []
        var restorerInvocations = 0

        let coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            notificationCenter: center,
            observeWindowNotifications: true,
            policyReader: { currentPolicy },
            policySetter: { next in
                currentPolicy = next
                return true
            },
            windowSnapshotProvider: { [] },
            activeWindowRestorerBuilder: {
                { restorerInvocations += 1 }
            },
            asyncScheduler: { block in
                scheduledAsyncBlocks.append(block)
            },
            preserveSettleScheduler: { block in
                scheduledSettleBlocks.append(block)
            }
        )

        XCTAssertTrue(coordinator.prepareForFloatingPresentation())
        XCTAssertTrue(coordinator.isPreservingActiveWindow)
        XCTAssertEqual(restorerInvocations, 1)

        coordinator.cancelActiveWindowPreservation()
        XCTAssertFalse(coordinator.isPreservingActiveWindow)

        center.post(name: NSApplication.didResignActiveNotification, object: NSApp)
        XCTAssertTrue(scheduledAsyncBlocks.isEmpty)
        XCTAssertEqual(restorerInvocations, 1)

        // 已被取消的旧稳定回调落地时不得产生任何副作用
        scheduledSettleBlocks.removeFirst()()
        XCTAssertFalse(coordinator.isPreservingActiveWindow)
    }

    func testSchedulePolicySyncPreservesVisibleFloatingPanelWhenLastTitledWindowCloses() {
        let center = NotificationCenter()
        let closingWindow = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 120),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: true
        )
        let closingId = ObjectIdentifier(closingWindow)

        var currentPolicy: NSApplication.ActivationPolicy = .regular
        var preservingDuringSetter = false
        var scheduledAsyncBlocks: [() -> Void] = []
        var scheduledSettleBlocks: [() -> Void] = []
        var restorerInvocations = 0

        var coordinator: DockVisibilityCoordinator!
        coordinator = DockVisibilityCoordinator(
            initialMode: .whenOpen,
            notificationCenter: center,
            observeWindowNotifications: true,
            policyReader: { currentPolicy },
            policySetter: { next in
                preservingDuringSetter = coordinator.isPreservingActiveWindow
                currentPolicy = next
                return true
            },
            windowSnapshotProvider: {
                [
                    DockWindowSnapshot(
                        identifier: closingId,
                        className: "PreferencesWindow",
                        level: .normal,
                        isVisible: true
                    ),
                    DockWindowSnapshot(
                        className: "FloatingSearchPanel",
                        level: .floating,
                        isVisible: true,
                        hasTitledStyle: false,
                        isExcludedAuxiliary: false,
                        isFloatingSearchPanel: true
                    ),
                ]
            },
            activeWindowRestorerBuilder: {
                { restorerInvocations += 1 }
            },
            asyncScheduler: { block in
                scheduledAsyncBlocks.append(block)
            },
            preserveSettleScheduler: { block in
                scheduledSettleBlocks.append(block)
            }
        )

        center.post(name: NSWindow.willCloseNotification, object: closingWindow)
        XCTAssertEqual(scheduledAsyncBlocks.count, 1)
        scheduledAsyncBlocks.removeFirst()()

        XCTAssertEqual(currentPolicy, .accessory)
        XCTAssertTrue(preservingDuringSetter)
        XCTAssertTrue(coordinator.isPreservingActiveWindow)
        XCTAssertEqual(restorerInvocations, 1)
        XCTAssertEqual(scheduledSettleBlocks.count, 1)

        scheduledSettleBlocks.removeFirst()()
        XCTAssertFalse(coordinator.isPreservingActiveWindow)
    }
}
