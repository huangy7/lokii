import AppKit
import SwiftUI

/// 搜索视窗局部快捷键录制策略适配器：复用 `KeyboardShortcuts.RecorderCocoa` 胶囊控件，
/// 仅承载局部快捷键的读写、保留键校验与冲突替换弹窗。
final class LocalShortcutRecorderBinding: ShortcutRecorderBinding {
    var action: SearchShortcutAction
    let store: SearchShortcutStore

    init(action: SearchShortcutAction, store: SearchShortcutStore) {
        self.action = action
        self.store = store
    }

    var currentShortcut: KeyboardShortcuts.Shortcut? {
        store.shortcut(for: action)
    }

    var allowsDoubleTapModifier: Bool {
        get { false }
        set {}
    }

    var requiresPrimaryModifier: Bool { true }
    var postsRecorderActiveStatus: Bool { false }
    var changeNotificationName: Notification.Name { .lokiiSearchShortcutsDidChange }

    func matchesChangeNotification(_ notification: Notification) -> Bool {
        (notification.object as AnyObject) === store
    }

    func clearShortcut() {
        store.setShortcut(nil, for: action)
    }

    @MainActor
    func commitShortcut(_ shortcut: KeyboardShortcuts.Shortcut, in hostWindow: NSWindow?) {
        if let menuItem = shortcut.takenByMainMenu {
            presentWarning(String(format: L("keyboard_shortcut_used_by_menu_item"), menuItem.title), in: hostWindow)
            return
        }

        if SearchShortcutStore.isReservedSearchWindowShortcut(shortcut) {
            presentWarning(L("prefs.shortcuts.reserved"), in: hostWindow)
            return
        }

        if shortcut == KeyboardShortcuts.getShortcut(for: .toggleWindow) {
            presentWarning(L("prefs.shortcuts.usedByGlobal"), in: hostWindow)
            return
        }

        if let conflicting = store.conflictingAction(for: shortcut, excluding: action) {
            let formatted = shortcut.compactDisplayString
            let targetAction = action
            let store = self.store
            DispatchQueue.main.async {
                guard let hostWindow else { return }
                let alert = NSAlert()
                alert.messageText = L("prefs.shortcuts.conflict.title")
                alert.informativeText = String(
                    format: L("prefs.shortcuts.conflict.message"),
                    formatted,
                    L(conflicting.titleKey),
                    L(targetAction.titleKey)
                )
                alert.alertStyle = .warning
                alert.addButton(withTitle: L("prefs.shortcuts.conflict.replace"))
                alert.addButton(withTitle: L("prefs.excludePatterns.editor.cancel"))
                alert.beginSheetModal(for: hostWindow) { response in
                    if response == .alertFirstButtonReturn {
                        store.setShortcut(shortcut, for: targetAction, replaceConflicting: true)
                    }
                }
            }
            return
        }

        store.setShortcut(shortcut, for: action)
    }

    private func presentWarning(_ message: String, in hostWindow: NSWindow?) {
        DispatchQueue.main.async {
            guard let hostWindow else { return }
            let alert = NSAlert()
            alert.messageText = message
            alert.alertStyle = .warning
            alert.beginSheetModal(for: hostWindow, completionHandler: nil)
        }
    }
}

struct LocalShortcutRecorder: NSViewRepresentable {
    let action: SearchShortcutAction
    let store: SearchShortcutStore

    init(action: SearchShortcutAction, store: SearchShortcutStore = .shared) {
        self.action = action
        self.store = store
    }

    final class Coordinator {
        let binding: LocalShortcutRecorderBinding

        init(binding: LocalShortcutRecorderBinding) {
            self.binding = binding
        }
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(binding: LocalShortcutRecorderBinding(action: action, store: store))
    }

    func makeNSView(context: Context) -> KeyboardShortcuts.RecorderCocoa {
        KeyboardShortcuts.RecorderCocoa(binding: context.coordinator.binding)
    }

    func updateNSView(_ nsView: KeyboardShortcuts.RecorderCocoa, context: Context) {
        guard context.coordinator.binding.action != action else { return }
        context.coordinator.binding.action = action
        nsView.reloadBindingDisplay()
    }
}
