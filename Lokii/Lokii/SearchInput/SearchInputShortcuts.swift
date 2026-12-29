import AppKit

/// 主搜索窗与悬浮搜索条共用的按键拦截规则（规避裸 Option+字母被字段编辑器当作字符插入）。
enum SearchInputShortcuts {
    static func matchesOptionLetter(_ event: NSEvent, letter: String, keyCode: UInt16) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
        guard flags == .option else { return false }
        if let chars = event.charactersIgnoringModifiers?.lowercased(),
           chars.count == 1,
           let scalar = chars.unicodeScalars.first,
           scalar.isASCII && Character(scalar).isLetter {
            return chars == letter
        }
        return event.keyCode == keyCode
    }

    /// 在 `NSWindow.sendEvent` 中提前拦截非组字状态下的 `Option+F`，避免字符 "ƒ" 落入输入框。
    static func interceptFilterToggleKeyDown(
        _ event: NSEvent,
        in window: NSWindow,
        onOptionF: (() -> Void)?
    ) -> Bool {
        guard event.type == .keyDown, let onOptionF else { return false }
        let hasMarkedText = (window.firstResponder as? NSTextInputClient)?.hasMarkedText() == true
        guard !hasMarkedText else { return false }
        guard matchesOptionLetter(event, letter: "f", keyCode: 3) else { return false }
        if !event.isARepeat {
            onOptionF()
        }
        return true
    }
}
