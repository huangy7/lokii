import AppKit
import Foundation

/// 切换检索视窗的触发来源：全局快捷键与菜单栏托盘左键在失焦时序上需要区分对待。
enum ToggleSource {
    case hotkey
    case statusItem
}

/// 视窗显现时搜索输入框的初始焦点策略，显式跨越 `PresentationSurface` 接缝以免时序耦合。
enum SearchFieldFocusBehavior: Equatable {
    case selectAll
    case cursorAtEnd
}

/// 视窗收起原因，显式跨越 `PresentationSurface` 接缝以区分用户主动关闭/失焦与跨形态移交。
enum SurfaceDismissReason: Equatable {
    case userDismiss
    case modeHandoff
}

/// 可被呈现控制器调度的检索视窗（标准视窗或悬浮搜索条）。
/// 视窗自身只负责淡入淡出与布局，显示、收起、切换的决策全部集中在 `PresentationController`。
protocol PresentationSurface: AnyObject {
    /// 用户可感知的「正在显示」：当前空间可见且未完全遮挡
    var isPresented: Bool { get }
    /// 视窗此刻是否处于前台活跃聚焦态（含其持有的过滤气泡、下拉面板等子窗口）
    var isForeground: Bool { get }
    /// 窗口是否仍在屏幕列表中（含被遮挡）：用于失焦收起与模式切换时决定是否需要移交
    var isOnScreen: Bool { get }
    /// 失焦时是否应当自动收起（钉住、关闭失焦隐藏或正在拖出文件时保持显示）
    var hidesOnResign: Bool { get }
    func present(anchorRect: NSRect?, focusBehavior: SearchFieldFocusBehavior)
    func dismiss(reason: SurfaceDismissReason)
    func prepareForTermination()
    func handoffState() -> SearchHandoffState
    func apply(_ state: SearchHandoffState)
    func applyExternalSearch(_ request: ExternalSearchRequest)
    func releaseIdleBuffers()
}

extension PresentationSurface {
    func present(anchorRect: NSRect?) {
        present(anchorRect: anchorRect, focusBehavior: .selectAll)
    }

    func dismiss() {
        dismiss(reason: .userDismiss)
    }

    func prepareForTermination() {}

    func releaseIdleBuffers() {}
}

/// 检索视窗呈现控制器：把托盘点击、全局快捷键、失焦、Dock 重新打开与模式切换
/// 统一转化为对两个检索视窗的显式调度。
///
/// 所有入口都在这里按同一套规则决策，避免竞态补丁散落在应用委托与各视窗中；
/// 视窗与应用激活通过注入点接入，因此可以在测试里用假视窗脚本化重放快速点击等事件序列。
///
/// 托盘点击与失焦的竞态：按下托盘图标时系统先让应用失焦，随后才派发托盘点击。若原本在前台，
/// 失焦回调之前应用委托会先通过 `willResignActive()` 记录当时的前台视窗，并在按压托盘导致的
/// `resignActive()` 期间保存为一次性回执；紧随其后的托盘点击若命中该回执且窗口仍可见，仍执行收起，
/// 而全局快捷键与常规后台唤醒只看当下 `isForeground`，确保后台保留的窗口按一次即可直接置前并聚焦。
final class PresentationController {
    private enum SurfaceKind {
        case standard
        case floating
    }

    private static let statusItemResignWindow: TimeInterval = 1.0

    private let standard: PresentationSurface
    private let floating: PresentationSurface
    private let modeStore: WindowPresentationModeStore
    private let isResignHideSuppressed: () -> Bool
    private let isStatusItemPressed: () -> Bool
    private let activateApp: () -> Void
    private let now: () -> TimeInterval
    /// 本控制器主动写入模式存储期间屏蔽自身发出的变更广播，避免重复移交
    private var isSwitchingMode = false
    /// `applicationWillResignActive` 瞬间记录的前台检索视窗，供随后的 `resignActive()` 识别托盘按压失焦
    private var foregroundBeforeWillResign: SurfaceKind?
    /// 托盘左键按下引发失焦后的一次性回执，供紧随其后的 `.statusItem` 切换消费
    private var statusItemResignedSurface: (kind: SurfaceKind, at: TimeInterval)?

    init(
        standard: PresentationSurface,
        floating: PresentationSurface,
        modeStore: WindowPresentationModeStore = .shared,
        isResignHideSuppressed: @escaping () -> Bool = { false },
        isStatusItemPressed: @escaping () -> Bool = { false },
        activateApp: @escaping () -> Void = { NSApp.activate(ignoringOtherApps: true) },
        now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    ) {
        self.standard = standard
        self.floating = floating
        self.modeStore = modeStore
        self.isResignHideSuppressed = isResignHideSuppressed
        self.isStatusItemPressed = isStatusItemPressed
        self.activateApp = activateApp
        self.now = now
    }

    var currentMode: WindowPresentationMode { modeStore.currentMode }

    /// 当前是否有任一检索视窗仍在屏幕上（含淡出动画进行中）。
    var hasVisibleSurface: Bool {
        standard.isOnScreen || floating.isOnScreen
    }

    private func surface(for mode: WindowPresentationMode) -> PresentationSurface {
        mode == .floatingBar ? floating : standard
    }

    private var currentForegroundKind: SurfaceKind? {
        if standard.isForeground {
            return .standard
        }
        if floating.isForeground {
            return .floating
        }
        return nil
    }

    private func clearTransientResignState() {
        foregroundBeforeWillResign = nil
        statusItemResignedSurface = nil
    }

    // MARK: - Events

    /// 启动时按持久化模式呈现检索视窗
    func presentInitial(background: Bool = false) {
        guard !background else { return }
        clearTransientResignState()
        surface(for: currentMode).present(anchorRect: nil)
        activateApp()
    }

    /// 托盘左键或全局快捷键：仅当目标视窗已在前台交互（或托盘左键刚把前台视窗打失焦）时收起，
    /// 其余状态（包括关闭「失焦隐藏」/钉住后留在背景露出的视窗）一律直接唤醒置前并激活应用。
    func toggle(anchorRect: NSRect? = nil, source: ToggleSource = .hotkey) {
        let pendingWillResign = foregroundBeforeWillResign
        let resignedByStatusItem = statusItemResignedSurface
        clearTransientResignState()

        let shouldDismiss: (PresentationSurface, SurfaceKind) -> Bool = { surface, kind in
            if surface.isForeground {
                return true
            }
            guard source == .statusItem, surface.isPresented else {
                return false
            }
            if let resigned = resignedByStatusItem,
               resigned.kind == kind,
               self.now() - resigned.at <= Self.statusItemResignWindow {
                return true
            }
            // 若点击在 `willResignActive` 与 `didResignActive` 之间提前到达，直接以当时的按压与前态收起。
            if pendingWillResign == kind && self.isStatusItemPressed() {
                return true
            }
            return false
        }

        if shouldDismiss(standard, .standard) {
            standard.dismiss()
        } else if shouldDismiss(floating, .floating) {
            floating.dismiss()
        } else {
            surface(for: currentMode).present(anchorRect: anchorRect)
            activateApp()
        }
    }

    /// 点击 Dock 图标重新打开应用
    func reopen() {
        clearTransientResignState()
        surface(for: currentMode).present(anchorRect: nil)
    }

    /// 应用即将失焦：在系统清空 `isActive` / `isKeyWindow` 前记录此刻真正处于前台的检索视窗
    func willResignActive() {
        foregroundBeforeWillResign = currentForegroundKind
    }

    /// 应用回到前台后清理任何未消费的托盘失焦临时状态（如按下后取消拖拽状态栏图标）
    func didBecomeActive() {
        clearTransientResignState()
    }

    /// 应用失焦：按各视窗策略自动收起；由托盘点击引起的失焦留给该次点击的开关处理
    func resignActive() {
        let previousForeground = foregroundBeforeWillResign
        foregroundBeforeWillResign = nil

        if isStatusItemPressed() {
            if let previousForeground {
                statusItemResignedSurface = (kind: previousForeground, at: now())
            }
            return
        }

        statusItemResignedSurface = nil
        guard !isResignHideSuppressed() else { return }
        for surface in [floating, standard] where surface.isOnScreen && surface.hidesOnResign {
            surface.dismiss()
        }
    }

    /// 切换到另一种呈现模式，并以当前视窗的检索上下文完成移交
    func togglePresentationMode() {
        let target: WindowPresentationMode = currentMode == .floatingBar ? .standardWindow : .floatingBar
        switchMode(to: target, handoff: surface(for: currentMode).handoffState())
    }

    /// 由视窗内按钮发起的显式模式切换
    func switchMode(to target: WindowPresentationMode, handoff: SearchHandoffState) {
        clearTransientResignState()
        isSwitchingMode = true
        modeStore.currentMode = target
        isSwitchingMode = false
        let source = surface(for: target == .floatingBar ? .standardWindow : .floatingBar)
        let destination = surface(for: target)
        source.dismiss(reason: .modeHandoff)
        source.releaseIdleBuffers()
        destination.apply(handoff)
        destination.present(anchorRect: nil)
    }

    /// 偏好设置等外部入口改写了模式存储：仅当旧形态视窗仍在屏幕上时才移交并切换
    func modeStoreDidChange() {
        guard !isSwitchingMode else { return }
        let destination = surface(for: currentMode)
        let source = destination === floating ? standard : floating
        guard source.isOnScreen else { return }
        clearTransientResignState()
        let handoff = source.handoffState()
        source.dismiss(reason: .modeHandoff)
        source.releaseIdleBuffers()
        destination.apply(handoff)
        destination.present(anchorRect: nil)
    }

    /// 应用退出前归档仍在屏幕上的检索视窗待保存历史。
    func prepareForTermination() {
        for surface in [floating, standard] where surface.isOnScreen {
            surface.prepareForTermination()
        }
    }

    /// 外部深链接接力：按一次性目标形态呈现（未指定时跟随当前配置），不改写用户持久化的默认形态偏好。
    func presentExternalSearch(_ request: ExternalSearchRequest) {
        clearTransientResignState()
        let targetMode = request.windowMode ?? currentMode
        let destination = surface(for: targetMode)
        let other = surface(for: targetMode == .floatingBar ? .standardWindow : .floatingBar)
        if other.isOnScreen {
            other.dismiss()
            other.releaseIdleBuffers()
        }
        let focusBehavior: SearchFieldFocusBehavior = (request.query != nil || request.selectPath != nil)
            ? .cursorAtEnd
            : .selectAll
        destination.applyExternalSearch(request)
        destination.present(anchorRect: nil, focusBehavior: focusBehavior)
        activateApp()
    }
}

// MARK: - Surface Adapters

private extension NSWindow {
    /// 视窗本身（或其持有的气泡、下拉面板等子窗口）是否正在响应当前活跃应用的按键焦点。
    var isForegroundSearchWindow: Bool {
        NSApp.isActive
            && (isKeyWindow
                || isMainWindow
                || (childWindows?.contains(where: \.isKeyWindow) ?? false))
    }
}

extension SearchWindow: PresentationSurface {
    var isPresented: Bool {
        guard let window else { return false }
        return window.isVisible
            && !window.isMiniaturized
            && window.isOnActiveSpace
            && window.occlusionState.contains(.visible)
    }

    var isForeground: Bool {
        guard isPresented, let window else { return false }
        return window.isForegroundSearchWindow
    }

    var isOnScreen: Bool { window?.isVisible == true }

    var hidesOnResign: Bool {
        !isPinned && hideOnBlurEnabled && !isReconnectingOrConfirming && window?.attachedSheet == nil
    }

    func present(anchorRect: NSRect?, focusBehavior: SearchFieldFocusBehavior) {
        showWindow(nil, focusBehavior: focusBehavior)
    }

    func dismiss(reason: SurfaceDismissReason) {
        hideWindow(animated: false, endReason: reason == .modeHandoff ? .modeHandoff : .dismissed)
    }

    func prepareForTermination() {
        guard window?.isVisible == true else { return }
        session.endViewing(reason: .dismissed)
    }

    func handoffState() -> SearchHandoffState { currentHandoffState() }

    func apply(_ state: SearchHandoffState) { applyHandoffState(state) }

    func applyExternalSearch(_ request: ExternalSearchRequest) {
        applyExternalSearchRequest(request)
    }
}

extension FloatingSearchWindowController: PresentationSurface {
    /// 无标题栏透明浮动面板不依赖 occlusionState，直接以 isVisible && isOnActiveSpace 判定，避免误判导致点不开或关不掉
    var isPresented: Bool {
        guard let panel = window else { return false }
        return panel.isVisible && panel.isOnActiveSpace
    }

    var isForeground: Bool {
        guard isPresented, let panel = window else { return false }
        return panel.isForegroundSearchWindow
    }

    var isOnScreen: Bool { window?.isVisible == true }

    var hidesOnResign: Bool {
        !isDraggingOut && !isReconnectingOrConfirming && window?.attachedSheet == nil
    }

    func present(anchorRect: NSRect?, focusBehavior: SearchFieldFocusBehavior) {
        showWindow(anchorRect: anchorRect, focusBehavior: focusBehavior)
    }

    func dismiss(reason: SurfaceDismissReason) {
        hideWindow(animated: false, endReason: reason == .modeHandoff ? .modeHandoff : .dismissed)
    }

    func prepareForTermination() {
        guard window?.isVisible == true else { return }
        session.endViewing(reason: .dismissed)
    }

    func handoffState() -> SearchHandoffState { currentHandoffState() }

    func apply(_ state: SearchHandoffState) { applyHandoffState(state) }

    func applyExternalSearch(_ request: ExternalSearchRequest) {
        applyExternalSearchRequest(request)
    }
}
