import AppKit
import SwiftUI

/// 完全磁盘访问权限引导窗的系统版本形态：
/// - `dragAndDrop`（macOS 13–27.2）：深链接可直达「完全磁盘访问权限」子页且列表支持直接拖放，引导拖入左侧图标；
/// - `manualAdd`（macOS 27.3+）：系统将外部深链接停留在「隐私与安全」顶层并移除了列表直拖，
///   引导进入「完全磁盘访问权限」后点击「+」，再从文件选择器选取或拖入左侧图标。
enum FDAGuidePresentationStyle: Equatable {
    case dragAndDrop
    case manualAdd

    static let manualAddMinimumOSVersion = OperatingSystemVersion(
        majorVersion: 27,
        minorVersion: 3,
        patchVersion: 0
    )

    static func resolve(osVersion: OperatingSystemVersion) -> FDAGuidePresentationStyle {
        if osVersion.majorVersion > manualAddMinimumOSVersion.majorVersion {
            return .manualAdd
        }
        if osVersion.majorVersion == manualAddMinimumOSVersion.majorVersion,
           osVersion.minorVersion >= manualAddMinimumOSVersion.minorVersion {
            return .manualAdd
        }
        return .dragAndDrop
    }

    static var current: FDAGuidePresentationStyle {
        resolve(osVersion: ProcessInfo.processInfo.operatingSystemVersion)
    }

    var descriptionKey: String {
        switch self {
        case .dragAndDrop:
            return "fda.description"
        case .manualAdd:
            return "fda.description.manualAdd"
        }
    }
}

/// 隔离完全磁盘访问引导流程的外部系统依赖，避免视图与控制器直接访问全局单例并支持单测验证。
struct FDAGuideEnvironment {
    var defaults: UserDefaults = .standard
    var bundleURLProvider: () -> URL = { Bundle.main.bundleURL }
    var revealInFinder: (URL) -> Void = { NSWorkspace.shared.activateFileViewerSelecting([$0]) }
    var openFDASettings: () -> Void = { SystemPrivacySettings.open(.fullDiskAccess) }

    static let live = FDAGuideEnvironment()

    static func resolveAppBundleURL(from url: URL) -> URL {
        if url.pathExtension == "app" {
            return url
        }
        var current = url
        while current.path != "/" {
            if current.pathExtension == "app" {
                return current
            }
            current = current.deletingLastPathComponent()
        }
        return url
    }

    var resolvedAppURL: URL {
        Self.resolveAppBundleURL(from: bundleURLProvider())
    }

    var isPromptDismissed: Bool {
        defaults.bool(forKey: FDAGuideWindowController.promptDismissedKey)
    }

    func setPromptDismissed(_ dismissed: Bool) {
        if dismissed {
            defaults.set(true, forKey: FDAGuideWindowController.promptDismissedKey)
        } else {
            defaults.removeObject(forKey: FDAGuideWindowController.promptDismissedKey)
        }
    }
}

final class FDAGuideWindowController: NSWindowController, NSWindowDelegate {
    /// 权限引导窗口固定内容区尺寸，保留紧凑比例与拖拽徽章布局。
    static let contentSize = NSSize(width: 410, height: 178)

    static var current: FDAGuideWindowController?
    let presentationStyle: FDAGuidePresentationStyle
    private let environment: FDAGuideEnvironment

    /// “不再提示”标记的持久化键；引导窗、视图与应用代理共用同一份定义，避免字面量拼写漂移
    static let promptDismissedKey = "FDAPromptDismissed"

    /// 引导窗是否正在展示；供上层判断当前是否处于权限引导流程
    static var isPresenting: Bool {
        current?.window?.isVisible == true
    }

    /// 用户是否已勾选“不再提示”
    static var isPromptDismissed: Bool {
        FDAGuideEnvironment.live.isPromptDismissed
    }

    /// 清除“不再提示”标记，使权限引导在下次权限受限时重新可见
    static func clearPromptDismissed() {
        FDAGuideEnvironment.live.setPromptDismissed(false)
    }

    static func show() {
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

    init(
        presentationStyle: FDAGuidePresentationStyle = .current,
        environment: FDAGuideEnvironment = .live
    ) {
        self.presentationStyle = presentationStyle
        self.environment = environment

        let targetSize = Self.contentSize
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: targetSize),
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

        let topInset = max(32, ceil(targetSize.height - window.contentLayoutRect.maxY))
        let appURL = environment.resolvedAppURL
        let guideView = FDAGuideView(
            topInset: topInset,
            presentationStyle: presentationStyle,
            appURL: appURL,
            initialDontShowAgain: environment.isPromptDismissed,
            onRevealInFinder: { [weak self] in
                self?.handleRevealInFinder()
            },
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
        window.setContentSize(targetSize)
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

    func handleRevealInFinder() {
        environment.revealInFinder(environment.resolvedAppURL)
    }

    func handleDismiss(dontShowAgain: Bool) {
        environment.setPromptDismissed(dontShowAgain)
        window?.close()
        if Self.current === self {
            Self.current = nil
        }
    }

    func handleOpenSettings(dontShowAgain: Bool) {
        environment.setPromptDismissed(dontShowAgain)
        environment.openFDASettings()
        // 保持浮窗置顶驻留，方便用户直接将图标拖入系统设置或「+」文件选择器
    }

    static func openSystemSettingsPage() {
        SystemPrivacySettings.open(.fullDiskAccess)
    }

    static func openFilesAndFoldersSettingsPage() {
        SystemPrivacySettings.open(.filesAndFolders)
    }
}
