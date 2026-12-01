import AppKit
import Foundation

/// 可被呈现控制器调度的检索视窗（标准视窗或悬浮搜索条）。
/// 视窗自身只负责淡入淡出与布局，显示、收起、切换的决策全部集中在 `PresentationController`。
protocol PresentationSurface: AnyObject {
    /// 用户可感知的「正在显示」：用于托盘 / 快捷键开关判定（被遮挡或位于其他桌面空间时视为未显示）
    var isPresented: Bool { get }
    /// 窗口是否仍在屏幕列表中（含被遮挡）：用于失焦收起与模式切换时决定是否需要移交
    var isOnScreen: Bool { get }
    /// 失焦时是否应当自动收起（钉住、关闭失焦隐藏或正在拖出文件时保持显示）
    var hidesOnResign: Bool { get }
    func present(anchorRect: NSRect?)
    func dismiss()
    func handoffState() -> SearchHandoffState
    func apply(_ state: SearchHandoffState)
}

/// 状态栏图标点击与失焦自动收起的竞态抑制守卫：
/// 点击状态栏图标时，系统会先激活菜单栏宿主窗口导致 `applicationDidResignActive` 隐藏当前浮窗；
/// 若随后的托盘点击见窗口已不可见而再次执行显示分支，就会表现为“点不闭反而重开”。
/// 记录最近一次因失焦触发的自动收起时间戳，并在极短窗口内消费一次以完成原本的“点击关闭”意图。
struct StatusItemResignToggleGuard {
    static let defaultSuppressionWindow: TimeInterval = 0.25

    private let suppressionWindow: TimeInterval
    private var lastResignAutoHideUptime: TimeInterval?

    init(suppressionWindow: TimeInterval = StatusItemResignToggleGuard.defaultSuppressionWindow) {
        self.suppressionWindow = suppressionWindow
    }

    mutating func recordResignAutoHide(at uptime: TimeInterval) {
        lastResignAutoHideUptime = uptime
    }

    mutating func clear() {
        lastResignAutoHideUptime = nil
    }

    mutating func consumeRecentResignHide(at uptime: TimeInterval) -> Bool {
        guard let recorded = lastResignAutoHideUptime else { return false }
        lastResignAutoHideUptime = nil
        let delta = uptime - recorded
        return delta >= 0 && delta <= suppressionWindow
    }
}

/// 检索视窗呈现控制器：把托盘点击、全局快捷键、失焦、Dock 重新打开与模式切换
/// 统一转化为对两个检索视窗的显式调度。
///
/// 所有入口都在这里按同一套规则决策，避免竞态补丁散落在应用委托与各视窗中；
/// 视窗与应用激活通过注入点接入，因此可以在测试里用假视窗脚本化重放快速点击等事件序列。
final class PresentationController {
    private let standard: PresentationSurface
    private let floating: PresentationSurface
    private let modeStore: WindowPresentationModeStore
    private let isResignHideSuppressed: () -> Bool
    private let activateApp: () -> Void
    private let uptime: () -> TimeInterval
    private var toggleGuard: StatusItemResignToggleGuard
    /// 本控制器主动写入模式存储期间屏蔽自身发出的变更广播，避免重复移交
    private var isSwitchingMode = false

    init(
        standard: PresentationSurface,
        floating: PresentationSurface,
        modeStore: WindowPresentationModeStore = .shared,
        isResignHideSuppressed: @escaping () -> Bool = { false },
        activateApp: @escaping () -> Void = { NSApp.activate(ignoringOtherApps: true) },
        uptime: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
        toggleGuard: StatusItemResignToggleGuard = StatusItemResignToggleGuard()
    ) {
        self.standard = standard
        self.floating = floating
        self.modeStore = modeStore
        self.isResignHideSuppressed = isResignHideSuppressed
        self.activateApp = activateApp
        self.uptime = uptime
        self.toggleGuard = toggleGuard
    }

    var currentMode: WindowPresentationMode { modeStore.currentMode }

    private func surface(for mode: WindowPresentationMode) -> PresentationSurface {
        mode == .floatingBar ? floating : standard
    }

    // MARK: - Events

    /// 启动时按持久化模式呈现检索视窗
    func presentInitial() {
        surface(for: currentMode).present(anchorRect: nil)
        activateApp()
    }

    /// 托盘左键或全局快捷键：任一视窗正在显示则收起，否则按当前模式显示。
    /// 托盘点击若紧随一次失焦自动收起，则视为本次点击的关闭意图已完成，不再重开。
    func toggle(anchorRect: NSRect? = nil, fromStatusItem: Bool = false) {
        if standard.isPresented {
            toggleGuard.clear()
            standard.dismiss()
        } else if floating.isPresented {
            toggleGuard.clear()
            floating.dismiss()
        } else {
            if fromStatusItem && toggleGuard.consumeRecentResignHide(at: uptime()) {
                return
            }
            toggleGuard.clear()
            surface(for: currentMode).present(anchorRect: anchorRect)
            activateApp()
        }
    }

    /// 点击 Dock 图标重新打开应用
    func reopen() {
        surface(for: currentMode).present(anchorRect: nil)
    }

    /// 应用失焦：按各视窗策略自动收起，并为紧随其后的托盘点击记录抑制时间点
    func resignActive() {
        guard !isResignHideSuppressed() else { return }
        var hiddenByResign = false
        for surface in [floating, standard] where surface.isOnScreen && surface.hidesOnResign {
            surface.dismiss()
            hiddenByResign = true
        }
        if hiddenByResign {
            toggleGuard.recordResignAutoHide(at: uptime())
        }
    }

    /// 切换到另一种呈现模式，并以当前视窗的检索上下文完成移交
    func togglePresentationMode() {
        let target: WindowPresentationMode = currentMode == .floatingBar ? .standardWindow : .floatingBar
        switchMode(to: target, handoff: surface(for: currentMode).handoffState())
    }

    /// 由视窗内按钮发起的显式模式切换
    func switchMode(to target: WindowPresentationMode, handoff: SearchHandoffState) {
        isSwitchingMode = true
        modeStore.currentMode = target
        isSwitchingMode = false
        let source = surface(for: target == .floatingBar ? .standardWindow : .floatingBar)
        let destination = surface(for: target)
        source.dismiss()
        destination.apply(handoff)
        destination.present(anchorRect: nil)
    }

    /// 偏好设置等外部入口改写了模式存储：仅当旧形态视窗仍在屏幕上时才移交并切换
    func modeStoreDidChange() {
        guard !isSwitchingMode else { return }
        let destination = surface(for: currentMode)
        let source = destination === floating ? standard : floating
        guard source.isOnScreen else { return }
        let handoff = source.handoffState()
        source.dismiss()
        destination.apply(handoff)
        destination.present(anchorRect: nil)
    }
}

// MARK: - Surface Adapters

extension SearchWindow: PresentationSurface {
    var isPresented: Bool {
        guard let window else { return false }
        return window.isVisible && window.occlusionState.contains(.visible)
    }

    var isOnScreen: Bool { window?.isVisible == true }

    var hidesOnResign: Bool { !isPinned && hideOnBlurEnabled }

    func present(anchorRect: NSRect?) { showWindow(nil) }

    func dismiss() { hideWindow(animated: false) }

    func handoffState() -> SearchHandoffState { currentHandoffState() }

    func apply(_ state: SearchHandoffState) { applyHandoffState(state) }
}

extension FloatingSearchWindowController: PresentationSurface {
    /// 无标题栏透明浮动面板不依赖 occlusionState，直接以 isVisible && isOnActiveSpace 判定，避免误判导致点不开或关不掉
    var isPresented: Bool {
        guard let panel = window else { return false }
        return panel.isVisible && panel.isOnActiveSpace
    }

    var isOnScreen: Bool { window?.isVisible == true }

    var hidesOnResign: Bool { !isDraggingOut }

    func present(anchorRect: NSRect?) { showWindow(anchorRect: anchorRect) }

    func dismiss() { hideWindow(animated: false) }

    func handoffState() -> SearchHandoffState { currentHandoffState() }

    func apply(_ state: SearchHandoffState) { applyHandoffState(state) }
}
