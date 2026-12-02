import AppKit
import Quartz
import SwiftUI

/// 工具箱单实例窗口控制器：管理窗口生命周期、语言热切换标题更新与活跃扫描取消。
@MainActor
final class ToolkitWindowController: NSWindowController, NSWindowDelegate {
    private let navigationState: ToolkitNavigationState
    private(set) var duplicatesViewModel: DuplicatesViewModel

    init(engine: DuplicateScanEngineClient) {
        let navState = ToolkitNavigationState()
        let viewModel = DuplicatesViewModel(engine: engine)
        self.navigationState = navState
        self.duplicatesViewModel = viewModel

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 940, height: 640),
            styleMask: [.titled, .closable, .resizable, .miniaturizable],
            backing: .buffered,
            defer: false
        )
        window.title = L("toolkit.windowTitle")
        window.toolbarStyle = .unified
        window.minSize = NSSize(width: 780, height: 520)
        window.setFrameAutosaveName("LokiiToolkitWindow")
        window.isReleasedWhenClosed = false
        if !window.setFrameUsingName("LokiiToolkitWindow") {
            window.setContentSize(NSSize(width: 940, height: 640))
            window.center()
        }

        let rootView = ToolkitView(
            navigationState: navState,
            duplicatesViewModel: viewModel,
            hostWindowProvider: { [weak window] in window }
        )
        window.contentViewController = NSHostingController(rootView: rootView)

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

    /// 打开或前置工具箱窗口，刷新可用卷范围；若传入 `scopePath`，立即针对该目录启动重复扫描。
    func open(section: ToolkitSection = .duplicates, scopePath: String? = nil) {
        navigationState.selectedSection = section
        duplicatesViewModel.refreshVolumeScopes()
        if let scopePath {
            duplicatesViewModel.openWithScopeDirectory(scopePath)
        }
        if let window, window.isMiniaturized {
            window.deminiaturize(nil)
        }
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
    }

    /// 终止工具箱当前正在进行的后台扫描与预览面板，供窗口关闭及应用退出时调用。
    func cancelActiveOperations() {
        duplicatesViewModel.cancelScan()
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
    }
}
