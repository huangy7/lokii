import AppKit

/// 主搜索窗与悬浮搜索条共用的局部快捷键拦截入口（规避裸 Option+字母被字段编辑器当作字符插入）。
enum SearchInputShortcuts {
    /// 在 `NSWindow.sendEvent` / `performKeyEquivalent` / `keyDown` 中拦截非组字状态下的局部搜索快捷键。
    @discardableResult
    static func interceptSearchShortcutKeyDown(
        _ event: NSEvent,
        in window: NSWindow,
        store: SearchShortcutStore = .shared,
        onAction: ((SearchShortcutAction) -> Void)?
    ) -> Bool {
        guard event.type == .keyDown, let onAction else { return false }
        let hasMarkedText = (window.firstResponder as? NSTextInputClient)?.hasMarkedText() == true
        guard !hasMarkedText else { return false }
        guard let action = store.action(matching: event) else { return false }
        if !event.isARepeat {
            onAction(action)
        }
        return true
    }
}
