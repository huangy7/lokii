import AppKit
import XCTest
@testable import LokiiAppLib

/// 呈现控制器事件序列测试：以假视窗替换 AppKit 窗口，脚本化重放托盘点击、失焦、模式切换等竞态场景
final class PresentationControllerTests: XCTestCase {
    private final class FakeSurface: PresentationSurface {
        var isPresented = false
        var isOnScreen = false
        var hidesOnResign = true
        var handoff = SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto)
        private(set) var applied: [SearchHandoffState] = []
        private(set) var log: [String] = []

        func present(anchorRect: NSRect?) {
            isPresented = true
            isOnScreen = true
            log.append(anchorRect == nil ? "present" : "present@anchor")
        }

        func dismiss() {
            isPresented = false
            isOnScreen = false
            log.append("dismiss")
        }

        func handoffState() -> SearchHandoffState { handoff }

        func apply(_ state: SearchHandoffState) {
            applied.append(state)
            handoff = state
        }
    }

    private var standard: FakeSurface!
    private var floating: FakeSurface!
    private var store: WindowPresentationModeStore!
    private var center: NotificationCenter!
    private var suiteName: String!
    private var now: TimeInterval = 100
    private var activations = 0
    private var suppressed = false

    override func setUp() {
        super.setUp()
        standard = FakeSurface()
        floating = FakeSurface()
        suiteName = "PresentationControllerTests.\(UUID().uuidString)"
        center = NotificationCenter()
        store = WindowPresentationModeStore(defaults: UserDefaults(suiteName: suiteName)!, notificationCenter: center)
        now = 100
        activations = 0
        suppressed = false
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
            activateApp: { [unowned self] in self.activations += 1 },
            uptime: { [unowned self] in self.now }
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
        controller.toggle(anchorRect: anchor, fromStatusItem: true)
        XCTAssertEqual(floating.log, ["present@anchor"])
    }

    func testTrayClickRightAfterResignHideDoesNotReopen() {
        let controller = makeController()
        controller.toggle()
        XCTAssertTrue(standard.isPresented)

        // 点击托盘先触发失焦收起，10ms 后托盘点击到达：视为关闭意图已完成
        controller.resignActive()
        XCTAssertFalse(standard.isPresented)
        now += 0.01
        controller.toggle(fromStatusItem: true)
        XCTAssertFalse(standard.isPresented, "失焦收起后紧随的托盘点击不得重开")

        // 下一次托盘点击正常打开
        now += 0.01
        controller.toggle(fromStatusItem: true)
        XCTAssertTrue(standard.isPresented)
    }

    func testShortcutRightAfterResignHideStillReopens() {
        let controller = makeController()
        controller.toggle()
        controller.resignActive()
        now += 0.01
        controller.toggle(fromStatusItem: false)
        XCTAssertTrue(standard.isPresented, "抑制只针对托盘点击，全局快捷键不受影响")
    }

    func testResignHideSuppressionExpires() {
        let controller = makeController()
        controller.toggle()
        controller.resignActive()
        now += 0.3
        controller.toggle(fromStatusItem: true)
        XCTAssertTrue(standard.isPresented)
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

        // 未因失焦收起任何视窗时不刷新抑制点：越过上一次抑制窗口后的托盘点击正常打开
        now += 1
        controller.resignActive()
        controller.toggle(fromStatusItem: true)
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
        controller.toggle()
        XCTAssertEqual(standard.log, ["present"], "被遮挡视为未显示，开关应把它带到前台")
    }
}
