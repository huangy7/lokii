import AppKit
import XCTest
@testable import LokiiAppLib

/// 呈现控制器事件序列测试：以假视窗替换 AppKit 窗口，脚本化重放托盘点击、失焦、模式切换等竞态场景
final class PresentationControllerTests: XCTestCase {
    private final class FakeSurface: PresentationSurface {
        var isPresented = false
        var isForeground = false
        var isOnScreen = false
        var hidesOnResign = true
        var handoff = SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto)
        private(set) var applied: [SearchHandoffState] = []
        private(set) var appliedExternalRequests: [ExternalSearchRequest] = []
        private(set) var dismissReasons: [SurfaceDismissReason] = []
        private(set) var log: [String] = []

        func present(anchorRect: NSRect?, focusBehavior: SearchFieldFocusBehavior) {
            isPresented = true
            isForeground = true
            isOnScreen = true
            if focusBehavior == .cursorAtEnd {
                log.append("present@cursorAtEnd")
            } else {
                log.append(anchorRect == nil ? "present" : "present@anchor")
            }
        }

        func dismiss(reason: SurfaceDismissReason) {
            dismissReasons.append(reason)
            isPresented = false
            isForeground = false
            isOnScreen = false
            log.append("dismiss")
        }

        func prepareForTermination() {
            log.append("prepareForTermination")
        }

        func handoffState() -> SearchHandoffState { handoff }

        func apply(_ state: SearchHandoffState) {
            applied.append(state)
            handoff = state
        }

        func applyExternalSearch(_ request: ExternalSearchRequest) {
            appliedExternalRequests.append(request)
        }

        func releaseIdleBuffers() {
            log.append("releaseIdleBuffers")
        }
    }

    private var standard: FakeSurface!
    private var floating: FakeSurface!
    private var store: WindowPresentationModeStore!
    private var center: NotificationCenter!
    private var suiteName: String!
    private var activations = 0
    private var suppressed = false
    private var statusItemPressed = false
    private var currentTime: TimeInterval = 100.0

    override func setUp() {
        super.setUp()
        standard = FakeSurface()
        floating = FakeSurface()
        suiteName = "PresentationControllerTests.\(UUID().uuidString)"
        center = NotificationCenter()
        store = WindowPresentationModeStore(defaults: UserDefaults(suiteName: suiteName)!, notificationCenter: center)
        activations = 0
        suppressed = false
        statusItemPressed = false
        currentTime = 100.0
    }

    override func tearDown() {
        UserDefaults().removePersistentDomain(forName: suiteName)
        super.tearDown()
    }

    private func makeController() -> PresentationController {
        PresentationController(
            standard: standard,
            floating: floating,
            modeStore: store,
            isResignHideSuppressed: { [unowned self] in self.suppressed },
            isStatusItemPressed: { [unowned self] in self.statusItemPressed },
            activateApp: { [unowned self] in self.activations += 1 },
            now: { [unowned self] in self.currentTime }
        )
    }

    func testToggleShowsCurrentModeThenHidesWhicheverIsPresented() {
        let controller = makeController()
        controller.toggle()
        XCTAssertTrue(standard.isPresented)
        XCTAssertEqual(activations, 1)

        controller.toggle()
        XCTAssertFalse(standard.isPresented)

        store.currentMode = .floatingBar
        let anchor = NSRect(x: 10, y: 10, width: 20, height: 20)
        controller.toggle(anchorRect: anchor)
        XCTAssertEqual(floating.log, ["present@anchor"])
    }

    func testTrayPressThatCausesResignLeavesDecisionToTheClick() {
        let controller = makeController()
        controller.toggle(source: .statusItem)
        XCTAssertTrue(standard.isPresented)

        // 按下托盘图标：系统先派发即将失焦与失焦，此时左键正按在图标上，失焦路径不收起
        statusItemPressed = true
        controller.willResignActive()
        standard.isForeground = false
        controller.resignActive()
        XCTAssertTrue(standard.isPresented)
        // 随后到达的托盘点击消费回执并按真实可见性收起，完成「点击关闭」
        controller.toggle(source: .statusItem)
        XCTAssertFalse(standard.isPresented)
        statusItemPressed = false

        // 下一次托盘点击正常打开，不存在被吞掉的点击
        controller.toggle(source: .statusItem)
        XCTAssertTrue(standard.isPresented)
    }

    func testOrdinaryResignStillHidesAndNextToggleReopens() {
        let controller = makeController()
        controller.toggle()
        controller.willResignActive()
        standard.isForeground = false
        controller.resignActive()
        XCTAssertFalse(standard.isPresented, "切到其他应用时照常失焦收起")
        controller.toggle()
        XCTAssertTrue(standard.isPresented, "收起后立即点击托盘或快捷键都能重新打开")
    }

    func testResignRespectsPinnedDraggingAndSuppression() {
        let controller = makeController()
        standard.present(anchorRect: nil)
        standard.hidesOnResign = false
        controller.resignActive()
        XCTAssertTrue(standard.isOnScreen, "钉住或关闭失焦隐藏时保持显示")

        standard.hidesOnResign = true
        suppressed = true
        controller.resignActive()
        XCTAssertTrue(standard.isOnScreen, "程序坞保活或授权引导期间不自动收起")

        suppressed = false
        controller.resignActive()
        XCTAssertFalse(standard.isOnScreen)

        controller.toggle()
        XCTAssertTrue(standard.isPresented)
    }

    func testSwitchModeHandsOffContextAndIgnoresOwnBroadcast() {
        let controller = makeController()
        var broadcasts = 0
        let token = center.addObserver(forName: WindowPresentationModeStore.didChangeNotification, object: nil, queue: nil) { _ in
            broadcasts += 1
            controller.modeStoreDidChange()
        }
        defer { center.removeObserver(token) }

        standard.present(anchorRect: nil)
        let state = SearchHandoffState(query: "foo", mode: .regex, caseSensitivity: .sensitive)
        controller.switchMode(to: .floatingBar, handoff: state)

        XCTAssertEqual(broadcasts, 1)
        XCTAssertEqual(store.currentMode, .floatingBar)
        XCTAssertFalse(standard.isOnScreen)
        XCTAssertEqual(floating.applied, [state], "自身广播不得触发二次移交")
        XCTAssertEqual(floating.log, ["present"])
    }

    func testTogglePresentationModeUsesCurrentSurfaceContext() {
        let controller = makeController()
        standard.handoff = SearchHandoffState(query: "bar", mode: .fuzzy, caseSensitivity: .auto)
        controller.togglePresentationMode()
        XCTAssertEqual(store.currentMode, .floatingBar)
        XCTAssertEqual(floating.applied.first?.query, "bar")

        floating.handoff = SearchHandoffState(query: "baz", mode: .auto, caseSensitivity: .insensitive)
        controller.togglePresentationMode()
        XCTAssertEqual(store.currentMode, .standardWindow)
        XCTAssertEqual(standard.applied.last?.query, "baz")
    }

    func testExternalModeChangeOnlyMigratesVisibleSurface() {
        let controller = makeController()
        store.currentMode = .floatingBar
        controller.modeStoreDidChange()
        XCTAssertTrue(floating.log.isEmpty, "旧形态视窗未显示时只记录模式，不主动弹出")

        store.currentMode = .standardWindow
        floating.present(anchorRect: nil)
        floating.handoff = SearchHandoffState(query: "q", mode: .auto, caseSensitivity: .auto)
        controller.modeStoreDidChange()
        XCTAssertFalse(floating.isOnScreen)
        XCTAssertTrue(standard.isPresented)
        XCTAssertEqual(standard.applied.first?.query, "q")
    }

    func testOccludedStandardWindowIsReshownByToggleInsteadOfHidden() {
        let controller = makeController()
        standard.isOnScreen = true
        standard.isPresented = false
        standard.isForeground = false
        controller.toggle()
        XCTAssertEqual(standard.log, ["present"], "被遮挡视为未显示，开关应把它带到前台")
    }

    func testBackgroundRetainedWindowIsBroughtToForegroundOnFirstHotkeyThenDismissedOnSecond() {
        let controller = makeController()
        standard.hidesOnResign = false
        controller.toggle(source: .hotkey)
        XCTAssertEqual(standard.log, ["present"])
        XCTAssertEqual(activations, 1)

        // 用户切换到其他应用，窗口留在后台可见但失去前台焦点
        controller.willResignActive()
        standard.isForeground = false
        controller.resignActive()
        XCTAssertTrue(standard.isPresented)

        // 第一次按下快捷键：直接置前并重新聚焦，不能先隐藏
        controller.toggle(source: .hotkey)
        XCTAssertEqual(standard.log, ["present", "present"])
        XCTAssertEqual(activations, 2)
        XCTAssertTrue(standard.isForeground)

        // 已在前台时第二次按下快捷键：收起窗口
        controller.toggle(source: .hotkey)
        XCTAssertEqual(standard.log, ["present", "present", "dismiss"])
        XCTAssertFalse(standard.isPresented)
    }

    func testBackgroundRetainedWindowIsBroughtToForegroundOnFirstStatusItemClick() {
        let controller = makeController()
        standard.hidesOnResign = false
        controller.toggle(source: .hotkey)

        // 在其他应用活跃时（失焦前已在后台），随后用户左键点击状态栏图标
        controller.willResignActive()
        standard.isForeground = false
        controller.resignActive()
        statusItemPressed = true
        controller.willResignActive()
        controller.resignActive()

        controller.toggle(source: .statusItem)
        XCTAssertEqual(standard.log, ["present", "present"])
        XCTAssertTrue(standard.isForeground)
        statusItemPressed = false
    }

    func testAuxiliaryWindowFocusedInSameAppBringsSearchWindowToFront() {
        let controller = makeController()
        controller.toggle(source: .hotkey)

        // 焦点位于同应用的「偏好设置」或「工具箱」，主搜索窗可见但不是前台窗口
        standard.isForeground = false
        controller.toggle(source: .hotkey)
        XCTAssertEqual(standard.log, ["present", "present"])

        // 模拟按下状态栏时焦点也在偏好设置窗，点击托盘应把主搜索窗置前而非关闭
        standard.isForeground = false
        statusItemPressed = true
        controller.willResignActive()
        controller.resignActive()
        controller.toggle(source: .statusItem)
        XCTAssertEqual(standard.log, ["present", "present", "present"])
        statusItemPressed = false
    }

    func testStatusItemResignReceiptIgnoredByHotkeyAndExpiresCleanly() {
        let controller = makeController()
        standard.hidesOnResign = false
        controller.toggle(source: .hotkey)

        // 模拟刚从前台按下状态栏引发失焦并记录回执，此时误按全局快捷键必须无视回执并置前
        statusItemPressed = true
        controller.willResignActive()
        standard.isForeground = false
        controller.resignActive()
        statusItemPressed = false
        controller.toggle(source: .hotkey)
        XCTAssertEqual(standard.log, ["present", "present"])

        // 回执超过 1 秒有效窗口后，点击托盘应按当前后台状态置前而非关闭
        statusItemPressed = true
        controller.willResignActive()
        standard.isForeground = false
        controller.resignActive()
        currentTime += 1.5
        controller.toggle(source: .statusItem)
        XCTAssertEqual(standard.log, ["present", "present", "present"])
        statusItemPressed = false

        // didBecomeActive 应清理未消费的回执
        statusItemPressed = true
        controller.willResignActive()
        standard.isForeground = false
        controller.resignActive()
        statusItemPressed = false
        controller.didBecomeActive()
        controller.toggle(source: .statusItem)
        XCTAssertEqual(standard.log, ["present", "present", "present", "present"])
    }

    func testTrayClickBeforeResignStillDismissesForegroundWindow() {
        let controller = makeController()
        controller.toggle(source: .hotkey)
        XCTAssertTrue(standard.isForeground)

        // 先派发点击再进入失焦序列：仍立即收起且不会在随后的失焦回调里重复操作
        statusItemPressed = true
        controller.toggle(source: .statusItem)
        XCTAssertFalse(standard.isPresented)
        controller.willResignActive()
        controller.resignActive()
        statusItemPressed = false
        XCTAssertEqual(standard.log, ["present", "dismiss"])
    }

    func testTrayClickBetweenWillResignAndDidResignStillDismissesForegroundWindow() {
        let controller = makeController()
        controller.toggle(source: .hotkey)
        XCTAssertTrue(standard.isForeground)

        // 点击在 willResignActive 与 didResignActive 之间到达：仍可凭前态与按压状态正常关闭，并在松手后重新打开
        statusItemPressed = true
        controller.willResignActive()
        standard.isForeground = false
        controller.toggle(source: .statusItem)
        XCTAssertFalse(standard.isPresented)
        controller.resignActive()
        statusItemPressed = false

        controller.toggle(source: .statusItem)
        XCTAssertEqual(standard.log, ["present", "dismiss", "present"])
    }

    func testFloatingBarForegroundToggleAndBackgroundWake() {
        let controller = makeController()
        store.currentMode = .floatingBar
        controller.toggle(source: .hotkey)
        XCTAssertTrue(floating.isForeground)

        // 若悬浮条在拖动出文件期间保持显示并失去焦点，按快捷键直接拉回前台
        floating.hidesOnResign = false
        controller.willResignActive()
        floating.isForeground = false
        controller.resignActive()
        controller.toggle(source: .hotkey)
        XCTAssertEqual(floating.log, ["present", "present"])

        // 已在前台再按一次快捷键则收起
        controller.toggle(source: .hotkey)
        XCTAssertEqual(floating.log, ["present", "present", "dismiss"])
    }

    func testBackgroundLaunchWaitsForReopen() {
        store.currentMode = .standardWindow
        let controller = makeController()
        controller.presentInitial(background: true)
        XCTAssertFalse(standard.isPresented)
        XCTAssertEqual(activations, 0)

        controller.reopen()
        XCTAssertTrue(standard.isPresented)
    }

    func testBackgroundLaunchWaitsForHotkey() {
        store.currentMode = .floatingBar
        let controller = makeController()
        controller.presentInitial(background: true)
        XCTAssertTrue(standard.log.isEmpty)
        XCTAssertTrue(floating.log.isEmpty)
        XCTAssertEqual(activations, 0)

        controller.toggle(source: .hotkey)
        XCTAssertTrue(floating.isPresented)
        XCTAssertEqual(activations, 1)
    }

    func testSwitchModeReleasesInactiveSurfaceBuffers() {
        let controller = makeController()
        store.currentMode = .standardWindow
        controller.presentInitial()
        controller.switchMode(
            to: .floatingBar,
            handoff: SearchHandoffState(query: "report", mode: .auto, caseSensitivity: .auto)
        )
        XCTAssertTrue(standard.log.contains("dismiss"))
        XCTAssertTrue(standard.log.contains("releaseIdleBuffers"))
        XCTAssertEqual(floating.applied.last?.query, "report")
    }

    func testPresentExternalSearchOverridesWindowOneShotWithoutMutatingStoredPreference() {
        let controller = makeController()
        store.currentMode = .floatingBar
        controller.presentInitial()
        XCTAssertTrue(floating.isPresented)

        let request = ExternalSearchRequest(
            query: "report",
            selectPath: "/Users/me/report.pdf",
            windowMode: .standardWindow
        )
        controller.presentExternalSearch(request)

        XCTAssertEqual(store.currentMode, .floatingBar, "一次性外部指定窗体不得覆盖持久化的默认形态")
        XCTAssertFalse(floating.isOnScreen)
        XCTAssertTrue(floating.log.contains("releaseIdleBuffers"))
        XCTAssertTrue(standard.isPresented)
        XCTAssertEqual(standard.appliedExternalRequests, [request])
        XCTAssertEqual(standard.log.last, "present@cursorAtEnd")
        XCTAssertEqual(activations, 2)

        // 收起临时展示的标准窗后，下一次快捷键唤醒仍遵循原本的悬浮条偏好
        controller.toggle(source: .hotkey)
        XCTAssertFalse(standard.isPresented)
        controller.toggle(source: .hotkey)
        XCTAssertTrue(floating.isPresented)
    }

    func testPresentExternalSearchDefaultsToStoredModeWhenWindowOmitted() {
        let controller = makeController()
        store.currentMode = .floatingBar
        let request = ExternalSearchRequest(query: "main.rs")
        controller.presentExternalSearch(request)

        XCTAssertTrue(floating.isPresented)
        XCTAssertFalse(standard.isPresented)
        XCTAssertEqual(floating.appliedExternalRequests, [request])
        XCTAssertEqual(floating.log.last, "present@cursorAtEnd")
    }

    func testPresentExternalSearchActivateOnlyUsesSelectAllFocus() {
        let controller = makeController()
        store.currentMode = .floatingBar
        let request = ExternalSearchRequest(windowMode: .standardWindow)
        controller.presentExternalSearch(request)

        XCTAssertTrue(standard.isPresented)
        XCTAssertEqual(standard.appliedExternalRequests, [request])
        XCTAssertEqual(standard.log.last, "present")
    }

    func testPresentExternalSearchStandardToFloatingSurvivesSuppressedResign() {
        let controller = makeController()
        let standardRequest = ExternalSearchRequest(
            selectPath: "/Applications/Safari.app",
            windowMode: .standardWindow
        )
        controller.presentExternalSearch(standardRequest)
        XCTAssertTrue(standard.isPresented)
        XCTAssertFalse(floating.isPresented)

        let floatingRequest = ExternalSearchRequest(
            selectPath: "/Applications/Safari.app",
            windowMode: .floatingBar
        )
        controller.presentExternalSearch(floatingRequest)
        XCTAssertFalse(standard.isOnScreen)
        XCTAssertTrue(floating.isPresented)

        // 模拟策略从 .regular 回落 .accessory 期间系统派发异步失焦通知：保活抑制期内悬浮条保持显示
        suppressed = true
        controller.willResignActive()
        floating.isForeground = false
        controller.resignActive()
        XCTAssertTrue(floating.isPresented)
        XCTAssertTrue(floating.isOnScreen)

        // 保活稳定期结束后用户真实切走焦点：悬浮条正常失焦收起
        suppressed = false
        controller.resignActive()
        XCTAssertFalse(floating.isOnScreen)
    }

    func testHandoffBetweenModesPreservesSearchScope() {
        let controller = makeController()
        let volumeScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: "/Volumes/Home2/video"
        )
        let standardState = SearchHandoffState(
            query: "arch",
            mode: .regex,
            caseSensitivity: .sensitive,
            matchPath: true,
            scope: volumeScope
        )

        standard.handoff = standardState
        controller.togglePresentationMode()
        XCTAssertEqual(store.currentMode, .floatingBar)
        XCTAssertEqual(floating.applied.last, standardState)
        XCTAssertEqual(floating.applied.last?.scope, volumeScope)

        let narrowedLocalScope = SearchScope(
            location: .localOnly,
            directoryPath: "/Users/me/Documents",
            locationDisplayName: nil,
            focusedDirectoryRoot: nil
        )
        let floatingState = SearchHandoffState(
            query: "spec",
            mode: .auto,
            caseSensitivity: .auto,
            matchPath: false,
            scope: narrowedLocalScope
        )
        floating.handoff = floatingState
        controller.togglePresentationMode()
        XCTAssertEqual(store.currentMode, .standardWindow)
        XCTAssertEqual(standard.applied.last, floatingState)
        XCTAssertEqual(standard.applied.last?.scope, narrowedLocalScope)
    }

    func testModeSwitchDismissesWithoutRecordingHistoryWhileToggleAndBlurRecordHistory() {
        let controller = makeController()
        controller.toggle()
        XCTAssertTrue(standard.isPresented)

        // 显式模式切换不得提前归档旧窗口历史
        standard.handoff = SearchHandoffState(query: "pdf", mode: .auto, caseSensitivity: .auto)
        controller.togglePresentationMode()
        XCTAssertEqual(standard.dismissReasons, [.modeHandoff])
        XCTAssertTrue(floating.isPresented)

        // 外部配置改写触发模式切换同样不得提前归档
        store.currentMode = .standardWindow
        controller.modeStoreDidChange()
        XCTAssertEqual(floating.dismissReasons, [.modeHandoff])
        XCTAssertTrue(standard.isPresented)

        // 主动快捷键收起与失焦收起应走 .userDismiss
        controller.toggle()
        XCTAssertFalse(standard.isPresented)
        XCTAssertEqual(standard.dismissReasons, [.modeHandoff, .userDismiss])

        controller.toggle()
        standard.isForeground = false
        controller.resignActive()
        XCTAssertFalse(standard.isPresented)
        XCTAssertEqual(standard.dismissReasons, [.modeHandoff, .userDismiss, .userDismiss])

        // 退出应用前仅通知仍在屏幕上的视窗归档待保存历史
        controller.toggle()
        let floatingLogBeforeTerm = floating.log.count
        controller.prepareForTermination()
        XCTAssertEqual(standard.log.last, "prepareForTermination")
        XCTAssertEqual(floating.log.count, floatingLogBeforeTerm)
    }

    func testHasVisibleSurfaceReflectsOnScreenSurfaces() {
        let controller = makeController()
        XCTAssertFalse(controller.hasVisibleSurface)

        standard.isOnScreen = true
        XCTAssertTrue(controller.hasVisibleSurface)

        standard.isOnScreen = false
        floating.isOnScreen = true
        XCTAssertTrue(controller.hasVisibleSurface)

        floating.isOnScreen = false
        XCTAssertFalse(controller.hasVisibleSurface)
    }
}
