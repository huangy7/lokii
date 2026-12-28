import AppKit
import Quartz
import SwiftUI

private final class WeakWindowBox: @unchecked Sendable {
    weak var window: NSWindow?
}

/// 工具箱单实例窗口控制器：管理窗口生命周期、语言热切换标题更新与预览面板收起。
@MainActor
final class ToolkitWindowController: NSWindowController, NSWindowDelegate {
    private static let minimumSize = NSSize(width: 1080, height: 640)
    private static let defaultSize = NSSize(width: 1180, height: 720)

    private let navigationState: ToolkitNavigationState
    private(set) var largeFilesViewModel: LargeFilesViewModel
    var onClosed: (() -> Void)?

    init(
        engine: LargeFilesEngineClient,
        onOpenPreferences: (@MainActor () -> Void)? = nil
    ) {
        let navState = ToolkitNavigationState()
        let viewModel = LargeFilesViewModel(engine: engine)
        self.navigationState = navState
        self.largeFilesViewModel = viewModel

        let resolvedOpenPreferences = onOpenPreferences ?? {
            let app: NSApplication? = NSApp
            (app?.delegate as? AppDelegate)?.openIndexPreferences()
        }

        let windowBox = WeakWindowBox()
        let rootView = ToolkitView(
            navigationState: navState,
            largeFilesViewModel: viewModel,
            hostWindowProvider: { windowBox.window },
            onOpenPreferences: resolvedOpenPreferences
        )

        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: Self.defaultSize),
            styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.title = L("toolkit.windowTitle")
        window.toolbarStyle = .unified
        window.titlebarSeparatorStyle = .none
        window.minSize = Self.minimumSize
        window.isReleasedWhenClosed = false
        windowBox.window = window

        // 必须在 fullSizeContentView 与 toolbarStyle 就绪后再挂载 NSHostingController，
        // 否则 NavigationSplitView 无法向工具栏注入原生侧边栏折叠切换按钮。
        let hostingController = NSHostingController(rootView: rootView)
        hostingController.sizingOptions = []
        window.contentViewController = hostingController
        // SwiftUI 挂载后可能重置窗口 minSize，挂载完成后再次固定最小尺寸。
        window.minSize = Self.minimumSize

        window.setFrameAutosaveName("LokiiToolkitWindow")
        let restored = window.setFrameUsingName("LokiiToolkitWindow")
        if !restored
            || window.frame.width < Self.minimumSize.width
            || window.frame.height < Self.minimumSize.height {
            window.setContentSize(Self.defaultSize)
            window.center()
        }

        super.init(window: window)
        window.delegate = self

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(onLanguageChanged),
            name: L10n.languageChangedNotification,
            object: nil
        )
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    @objc private func onLanguageChanged() {
        window?.title = L("toolkit.windowTitle")
    }

    /// 打开或前置工具箱窗口，刷新可用卷范围并立即加载大文件列表；若传入 `scopePath`，则限定该目录展示。
    func open(section: ToolkitSection = .largeFiles, scopePath: String? = nil) {
        navigationState.selectedSection = section
        largeFilesViewModel.refreshVolumeScopes()
        if let scopePath {
            largeFilesViewModel.openWithScopeDirectory(scopePath)
        } else {
            largeFilesViewModel.refresh()
        }
        if let window, window.isMiniaturized {
            window.deminiaturize(nil)
        }
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
        // 阻止打开窗口时工具栏过滤输入框自动获焦并出现闪烁光标。
        DispatchQueue.main.async { [weak window] in
            if window?.firstResponder is NSTextView {
                window?.makeFirstResponder(nil)
            }
        }
    }

    /// 收起归属工具箱窗口的快速查看面板，供窗口关闭及应用退出时调用。
    func cancelActiveOperations() {
        if QLPreviewPanel.sharedPreviewPanelExists() {
            let panel = QLPreviewPanel.shared()
            // 仅在面板归属工具箱窗口或工具箱快速预览宿主时收起，避免误伤搜索主窗口预览
            let belongsToToolkitWindow = window.map {
                (panel?.currentController as? NSView)?.window === $0
            } ?? false
            if panel?.isVisible == true,
               panel?.currentController is QuickLookResponderView || belongsToToolkitWindow {
                panel?.orderOut(nil)
            }
        }
    }

    func windowWillClose(_ notification: Notification) {
        cancelActiveOperations()
        window?.contentViewController = nil
        let callback = onClosed
        onClosed = nil
        DispatchQueue.main.async {
            callback?()
        }
    }
}
