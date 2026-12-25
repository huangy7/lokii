import AppKit
import SwiftUI

final class FDAGuideWindowController: NSWindowController, NSWindowDelegate {
    /// 权限引导窗口内容区固定尺寸；控制器与 SwiftUI 视图共用同一常量避免安全区缩放错位
    static let contentSize = NSSize(width: 410, height: 178)

    static var current: FDAGuideWindowController?
    /// 权限引导窗口呈现前的回调钩子，用于在需要时提前升格应用激活策略。
    static var onWillShow: (() -> Void)?

    /// “不再提示”标记的持久化键；引导窗、视图与应用代理共用同一份定义，避免字面量拼写漂移
    static let promptDismissedKey = "FDAPromptDismissed"

    /// 引导窗是否正在展示；供上层判断当前是否处于权限引导流程
    static var isPresenting: Bool {
        current?.window?.isVisible == true
    }

    /// 用户是否已勾选“不再提示”
    static var isPromptDismissed: Bool {
        UserDefaults.standard.bool(forKey: promptDismissedKey)
    }

    /// 清除“不再提示”标记，使权限引导在下次权限受限时重新可见
    static func clearPromptDismissed() {
        UserDefaults.standard.removeObject(forKey: promptDismissedKey)
    }

    static func show() {
        onWillShow?()
        if let existing = current, existing.window?.isVisible == true {
            existing.window?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }
        let controller = FDAGuideWindowController()
        current = controller
        controller.showWindow(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    static func closeIfOpen() {
        current?.close()
        current = nil
    }

    init() {
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: Self.contentSize),
            styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.title = L("fda.windowTitle")
        window.titleVisibility = .hidden
        window.isReleasedWhenClosed = false
        // 关闭背景拖窗：macOS 13–15 上开启该属性会导致 WindowServer 抢先拦截 NSHostingView 内
        // NSViewRepresentable 区域的拖动事件，使图标拖拽变成移动窗口；窗口移动由顶部透明标题栏承担。
        window.isMovableByWindowBackground = false
        window.titlebarAppearsTransparent = true
        window.level = .floating
        window.center()

        // 隐藏不适用的最小化与缩放按钮，保持轻量弹窗整洁外观
        window.standardWindowButton(.miniaturizeButton)?.isHidden = true
        window.standardWindowButton(.zoomButton)?.isHidden = true

        super.init(window: window)
        window.delegate = self

        let topInset = max(32, ceil(Self.contentSize.height - window.contentLayoutRect.maxY))
        let guideView = FDAGuideView(
            topInset: topInset,
            onLater: { [weak self] dontShowAgain in
                self?.handleDismiss(dontShowAgain: dontShowAgain)
            },
            onOpenSettings: { [weak self] dontShowAgain in
                self?.handleOpenSettings(dontShowAgain: dontShowAgain)
            }
        )
        let hostingView = NSHostingView(rootView: guideView)
        // 禁用 NSHostingView 自动按安全区扩展窗口固有尺寸，避免 .fullSizeContentView 下窗口高度叠加标题栏高度导致底部多出空白
        hostingView.sizingOptions = []
        window.contentView = hostingView
        window.setContentSize(Self.contentSize)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func windowWillClose(_ notification: Notification) {
        window?.contentView = nil
        if Self.current === self {
            Self.current = nil
        }
        MemoryReclaimer.reclaimProcessMemory()
    }

    private func handleDismiss(dontShowAgain: Bool) {
        updateDismissedState(dontShowAgain: dontShowAgain)
        window?.close()
        if Self.current === self {
            Self.current = nil
        }
    }

    private func handleOpenSettings(dontShowAgain: Bool) {
        updateDismissedState(dontShowAgain: dontShowAgain)
        Self.openSystemSettingsPage()
        // Window stays open and floating so user can drag the icon into System Settings!
    }

    private func updateDismissedState(dontShowAgain: Bool) {
        if dontShowAgain {
            UserDefaults.standard.set(true, forKey: Self.promptDismissedKey)
        } else {
            Self.clearPromptDismissed()
        }
    }

    static func openSystemSettingsPage() {
        openPrivacySettings(anchor: "Privacy_AllFiles")
    }

    static func openFilesAndFoldersSettingsPage() {
        openPrivacySettings(anchor: "Privacy_FilesAndFolders")
    }

    static func openPrivacySettings(anchor: String) {
        let urls = [
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?\(anchor)",
            "x-apple.systempreferences:com.apple.preference.security?\(anchor)",
        ]

        for rawValue in urls {
            guard let url = URL(string: rawValue) else { continue }
            if NSWorkspace.shared.open(url) {
                return
            }
        }
    }
}
