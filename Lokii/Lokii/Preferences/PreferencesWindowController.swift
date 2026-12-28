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
    private var viewModel: PreferencesViewModel?
    private var allowCloseAfterUnsavedPrompt = false
    var onClosed: (() -> Void)?

    init(engine: SearchEngine) {
        self.engine = engine

        let vm = PreferencesViewModel(engine: engine)
        self.viewModel = vm

        let host = NSHostingController(rootView: PreferencesView(viewModel: vm))
        let window = PreferencesWindow(contentViewController: host)
        window.styleMask = [.titled, .closable, .resizable, .miniaturizable]
        window.title = L("prefs.windowTitle")
        window.toolbarStyle = .preference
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

    /// 指定设置页签；窗口展示仍由调用方负责
    func selectTab(_ tab: String) {
        viewModel?.selectedTab = tab
    }

    /// 预填索引诊断路径（需在 showWindow 完成 loadConfig 后调用，避免被重载覆盖）
    func prefillDiagnosticPath(_ path: String) {
        viewModel?.diagnosticInput = path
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
