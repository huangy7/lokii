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

/// 检索视窗呈现控制器：把托盘点击、全局快捷键、失焦、Dock 重新打开与模式切换
/// 统一转化为对两个检索视窗的显式调度。
///
/// 所有入口都在这里按同一套规则决策，避免竞态补丁散落在应用委托与各视窗中；
/// 视窗与应用激活通过注入点接入，因此可以在测试里用假视窗脚本化重放快速点击等事件序列。
///
/// 托盘点击与失焦的竞态：按下托盘图标时系统先让应用失焦，随后才派发托盘点击。若失焦时就收起视窗，
/// 紧接着的托盘点击会看到「未显示」而重新打开，表现为点不关。因此失焦时若左键正按在托盘图标上，
/// 失焦路径不做任何事，交由这次点击触发的开关按视窗真实可见性决策；判定只看当下的输入状态，不依赖时间窗。
final class PresentationController {
    private let standard: PresentationSurface
    private let floating: PresentationSurface
    private let modeStore: WindowPresentationModeStore
    private let isResignHideSuppressed: () -> Bool
    private let isStatusItemPressed: () -> Bool
    private let activateApp: () -> Void
    /// 本控制器主动写入模式存储期间屏蔽自身发出的变更广播，避免重复移交
    private var isSwitchingMode = false

    init(
        standard: PresentationSurface,
        floating: PresentationSurface,
        modeStore: WindowPresentationModeStore = .shared,
        isResignHideSuppressed: @escaping () -> Bool = { false },
        isStatusItemPressed: @escaping () -> Bool = { false },
        activateApp: @escaping () -> Void = { NSApp.activate(ignoringOtherApps: true) }
    ) {
        self.standard = standard
        self.floating = floating
        self.modeStore = modeStore
        self.isResignHideSuppressed = isResignHideSuppressed
        self.isStatusItemPressed = isStatusItemPressed
        self.activateApp = activateApp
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

    /// 托盘左键或全局快捷键：任一视窗正在显示则收起，否则按当前模式显示（托盘点击以图标位置为锚点）。
    func toggle(anchorRect: NSRect? = nil) {
        if standard.isPresented {
            standard.dismiss()
        } else if floating.isPresented {
            floating.dismiss()
        } else {
            surface(for: currentMode).present(anchorRect: anchorRect)
            activateApp()
        }
    }

    /// 点击 Dock 图标重新打开应用
    func reopen() {
        surface(for: currentMode).present(anchorRect: nil)
    }

    /// 应用失焦：按各视窗策略自动收起；由托盘点击引起的失焦留给该次点击的开关处理
    func resignActive() {
        guard !isResignHideSuppressed(), !isStatusItemPressed() else { return }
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
