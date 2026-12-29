import AppKit
import SwiftUI

/// 设置窗口子类：点击当前编辑文本框之外的空白处或其他非文本区域时主动结束编辑态，
/// 使数值输入框等控件立即失焦、隐藏焦点环并触发提交校验。
private final class PreferencesWindow: NSWindow {
    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDown,
           let editor = firstResponder as? NSTextView {
            let hitView = contentView?.hitTest(event.locationInWindow)
            let delegateView = editor.delegate as? NSView
            let clickedInsideEditor = hitView != nil && (
                hitView === editor
                || hitView!.isDescendant(of: editor)
                || (delegateView != nil && (hitView === delegateView || hitView!.isDescendant(of: delegateView!)))
            )
            if !clickedInsideEditor {
                makeFirstResponder(nil)
            }
        }
        super.sendEvent(event)
    }
}

final class PreferencesWindowController: NSWindowController, NSWindowDelegate {
    private let engine: SearchEngine
    private(set) var viewModel: PreferencesViewModel?
    private var allowCloseAfterUnsavedPrompt = false
    var onClosed: (() -> Void)?

    init(engine: SearchEngine, navigation: AppNavigation? = nil) {
        self.engine = engine

        let vm = PreferencesViewModel(engine: engine)
        self.viewModel = vm

        let resolvedShowFDAGuide: () -> Void = navigation.map { nav in
            { [weak nav] in
                nav?.showFDAGuide()
            }
        } ?? {
            FDAGuideWindowController.show()
        }

        let host = NSHostingController(rootView: PreferencesView(viewModel: vm, onShowFDAGuide: resolvedShowFDAGuide))
        let window = PreferencesWindow(contentViewController: host)
        window.styleMask = [.titled, .closable, .resizable, .miniaturizable]
        window.title = L("prefs.windowTitle")
        window.toolbarStyle = .unified
        window.minSize = NSSize(width: 580, height: 480)
        window.setFrameAutosaveName("LokiiPreferencesWindow")
        window.isReleasedWhenClosed = false
        if !window.setFrameUsingName("LokiiPreferencesWindow") {
            window.setContentSize(NSSize(width: 620, height: 520))
            window.center()
        }

        super.init(window: window)
        window.delegate = self
        NotificationCenter.default.addObserver(self, selector: #selector(onLanguageChanged),
                                               name: L10n.languageChangedNotification, object: nil)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    @objc private func onLanguageChanged() {
        window?.title = L("prefs.windowTitle")
    }

    override func showWindow(_ sender: Any?) {
        super.showWindow(sender)
        viewModel?.loadConfig()
        viewModel?.updateFDAStatus()
    }

    /// 原子化打开偏好设置窗口：先切换页签，再加载最新配置并展示窗口，最后回填非空诊断路径并置前窗口，
    /// 消除调用方必须手动维护 `selectTab` / `showWindow` / `prefillDiagnosticPath` 调用顺序的时序陷阱。
    func open(tab: PreferencesTab? = nil, diagnosticPath: String? = nil) {
        if let tab {
            viewModel?.selectedTab = tab.rawValue
        }
        showWindow(nil)
        if let diagnosticPath, !diagnosticPath.isEmpty {
            viewModel?.diagnosticInput = diagnosticPath
        }
        window?.makeKeyAndOrderFront(nil)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if allowCloseAfterUnsavedPrompt {
            allowCloseAfterUnsavedPrompt = false
            return true
        }

        guard let viewModel = viewModel, viewModel.isIndexDirty else { return true }
        
        handleUnsavedIndexChangesIfNeeded { [weak self] shouldClose in
            guard let self = self, shouldClose else { return }
            self.allowCloseAfterUnsavedPrompt = true
            self.window?.performClose(nil)
        }
        
        return false
    }

    func windowWillClose(_ notification: Notification) {
        window?.contentViewController = nil
        viewModel = nil
        let callback = onClosed
        onClosed = nil
        DispatchQueue.main.async {
            callback?()
        }
    }

    private func handleUnsavedIndexChangesIfNeeded(completion: @escaping (Bool) -> Void) {
        guard let window = window else {
            completion(true)
            return
        }

        let alert = NSAlert()
        alert.messageText = L("prefs.unsavedChanges.title")
        alert.informativeText = L("prefs.unsavedChanges.message")
        
        let saveButton = alert.addButton(withTitle: L("prefs.unsavedChanges.save"))
        saveButton.keyEquivalent = "\r"
        alert.addButton(withTitle: L("prefs.unsavedChanges.discard"))
        alert.addButton(withTitle: L("prefs.unsavedChanges.cancel"))

        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self = self, let viewModel = self.viewModel else {
                completion(false)
                return
            }

            switch response {
            case .alertFirstButtonReturn:
                completion(viewModel.saveIndexChanges())
            case .alertSecondButtonReturn:
                viewModel.discardIndexChanges()
                completion(true)
            default:
                completion(false)
            }
        }
    }
}
