import AppKit
import Quartz

/// 统一校验并收起归属于指定视窗/控制器的系统 `QLPreviewPanel`，
/// 防止标准搜索窗口、悬浮搜索条与工具箱窗口之间误关彼此正在展示的快速查看预览。
enum QuickLookOwnership {
    static func isOwned(
        currentController: AnyObject?,
        byWindow window: NSWindow?,
        controller: AnyObject? = nil,
        matchesController: ((AnyObject) -> Bool)? = nil
    ) -> Bool {
        guard let currentController else { return false }
        if let controller, currentController === controller {
            return true
        }
        if let matchesController, matchesController(currentController) {
            return true
        }
        if let window, let responderView = currentController as? NSView, responderView.window === window {
            return true
        }
        return false
    }

    @discardableResult
    static func dismissIfOwned(
        byWindow window: NSWindow?,
        controller: AnyObject? = nil,
        matchesController: ((AnyObject) -> Bool)? = nil
    ) -> Bool {
        guard QLPreviewPanel.sharedPreviewPanelExists(),
              let panel = QLPreviewPanel.shared(),
              panel.isVisible else {
            return false
        }
        guard isOwned(
            currentController: panel.currentController as AnyObject?,
            byWindow: window,
            controller: controller,
            matchesController: matchesController
        ) else {
            return false
        }
        panel.orderOut(nil)
        return true
    }
}

/// 统一管理 `SearchSurface` 的显隐动画代际令牌、系统「减弱动态效果」适配、
/// 程序化改框守卫、附属表单收起与隐藏态空闲缓冲回收定时器。
final class SurfaceVisibilityController {
    private(set) var hideAnimationToken: UInt64 = 0
    private(set) var isApplyingProgrammaticFrame = false
    var shouldReduceMotion: () -> Bool = {
        NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }
    var idleBufferTrimDelayProvider: () -> TimeInterval
    var onReleaseIdleBuffers: (() -> Bool)?

    private var idleTrimWorkItem: DispatchWorkItem?

    init(idleBufferTrimDelayProvider: @escaping () -> TimeInterval) {
        self.idleBufferTrimDelayProvider = idleBufferTrimDelayProvider
    }

    deinit {
        idleTrimWorkItem?.cancel()
    }

    func beginShowToken() -> UInt64 {
        cancelIdleTrim()
        hideAnimationToken &+= 1
        return hideAnimationToken
    }

    func isCurrentToken(_ token: UInt64) -> Bool {
        hideAnimationToken == token
    }

    func invalidateAnimationsAndCancelIdleTrim() {
        cancelIdleTrim()
        hideAnimationToken &+= 1
    }

    func cancelIdleTrim() {
        idleTrimWorkItem?.cancel()
        idleTrimWorkItem = nil
    }

    func scheduleIdleTrim() {
        idleTrimWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            self?.releaseIdleBuffersNow(isWindowVisible: false)
        }
        idleTrimWorkItem = work
        DispatchQueue.main.asyncAfter(
            deadline: .now() + idleBufferTrimDelayProvider(),
            execute: work
        )
    }

    /// 立即执行隐藏态空闲缓冲回收；仅当宿主确实释放了结果数组时才触发进程级内存归还。
    @discardableResult
    func releaseIdleBuffersNow(isWindowVisible: Bool) -> Bool {
        cancelIdleTrim()
        guard !isWindowVisible else { return false }
        guard onReleaseIdleBuffers?() == true else { return false }
        MemoryReclaimer.reclaimProcessMemory()
        return true
    }

    func finishShowAnimation(
        window: NSWindow,
        isFirstAppear: Bool,
        fadeInDuration: TimeInterval = 0.12,
        onComplete: (() -> Void)? = nil
    ) {
        if isFirstAppear && !shouldReduceMotion() {
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = fadeInDuration
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                window.animator().alphaValue = 1.0
            }, completionHandler: {
                onComplete?()
            })
        } else {
            // 窗口可能正处于淡出收起动画中途（isVisible 仍为 true）；用零时长动画覆盖在途透明度衰减，
            // 防止旧淡出回调被令牌取消后视窗停留在全透明状态。
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0
                window.animator().alphaValue = 1.0
            }
            window.alphaValue = 1.0
        }
    }

    func hide(
        window: NSWindow,
        animated: Bool,
        fadeOutDuration: TimeInterval,
        onWillHide: (() -> Void)? = nil,
        onDidHide: (() -> Void)? = nil
    ) {
        if let sheet = window.attachedSheet {
            window.endSheet(sheet, returnCode: .cancel)
        }

        hideAnimationToken &+= 1
        let hideToken = hideAnimationToken
        onWillHide?()

        guard animated && !shouldReduceMotion() else {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0
                window.animator().alphaValue = 1.0
            }
            window.orderOut(nil)
            window.alphaValue = 1.0
            onDidHide?()
            scheduleIdleTrim()
            return
        }

        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = fadeOutDuration
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            window.animator().alphaValue = 0.0
        }, completionHandler: { [weak self, weak window] in
            guard let self, self.hideAnimationToken == hideToken else { return }
            window?.orderOut(nil)
            window?.alphaValue = 1.0
            onDidHide?()
            self.scheduleIdleTrim()
        })
    }

    func applyProgrammaticFrame(
        _ frame: NSRect,
        to window: NSWindow,
        display: Bool,
        animate: Bool
    ) {
        isApplyingProgrammaticFrame = true
        defer { isApplyingProgrammaticFrame = false }
        let shouldAnimate = animate && !shouldReduceMotion()
        window.setFrame(frame, display: display, animate: shouldAnimate)
    }
}
