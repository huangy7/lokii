import AppKit

/// Custom window subclass that handles keyboard events for the search interface.
/// Escape closes the window, Enter opens the selected result,
/// and arrow keys navigate while the search field has focus.
final class LokiiWindow: NSWindow {
    var onEscape: (() -> Void)?
    var onReturn: (() -> Void)?
    var onCommandF: (() -> Void)?
    var onOptionF: (() -> Void)?
    var onOptionP: (() -> Void)?
    var onCommandP: (() -> Void)?
    var onCommandShiftM: (() -> Void)?

    override func cancelOperation(_ sender: Any?) {
        if let onEscape = onEscape {
            onEscape()
        } else {
            super.cancelOperation(sender)
        }
    }

    override func sendEvent(_ event: NSEvent) {
        if event.type == .keyDown {
            let hasMarkedText = (firstResponder as? NSTextInputClient)?.hasMarkedText() == true
            if !hasMarkedText {
                // Bare Option+letter routes directly to field-editor keyDown as text input ("π"/"ƒ")
                // instead of performKeyEquivalent, so intercept before AppKit inserts characters.
                if matchesOptionShortcut(event, letter: "p", keyCode: 35), let onOptionP = onOptionP {
                    if !event.isARepeat {
                        onOptionP()
                    }
                    return
                }
                if matchesOptionShortcut(event, letter: "f", keyCode: 3), let onOptionF = onOptionF {
                    if !event.isARepeat {
                        onOptionF()
                    }
                    return
                }
            }
        }
        super.sendEvent(event)
    }

    private func matchesOptionShortcut(_ event: NSEvent, letter: String, keyCode: UInt16) -> Bool {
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

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
        if flags == [.command, .shift] && event.charactersIgnoringModifiers?.lowercased() == "m" {
            if let onCommandShiftM = onCommandShiftM {
                onCommandShiftM()
                return true
            }
        }
        if flags == .command && event.charactersIgnoringModifiers?.lowercased() == "p" {
            if let onCommandP = onCommandP {
                onCommandP()
                return true
            }
        }
        if matchesOptionShortcut(event, letter: "f", keyCode: 3) {
            if let onOptionF = onOptionF {
                onOptionF()
                return true
            }
        }
        if matchesOptionShortcut(event, letter: "p", keyCode: 35) {
            if let onOptionP = onOptionP {
                onOptionP()
                return true
            }
        }
        return super.performKeyEquivalent(with: event)
    }

    override func keyDown(with event: NSEvent) {
        switch Int(event.keyCode) {
        case 53: // Escape
            onEscape?()
        case 36: // Return
            onReturn?()
        default:
            let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
            if flags == [.command, .shift],
               event.charactersIgnoringModifiers?.lowercased() == "m" {
                onCommandShiftM?()
                return
            }
            if flags == .command,
               event.charactersIgnoringModifiers?.lowercased() == "p" {
                onCommandP?()
                return
            }
            if flags == .command,
               event.charactersIgnoringModifiers?.lowercased() == "f" {
                onCommandF?()
                return
            }
            if matchesOptionShortcut(event, letter: "f", keyCode: 3) {
                onOptionF?()
                return
            }
            if matchesOptionShortcut(event, letter: "p", keyCode: 35) {
                onOptionP?()
                return
            }
            super.keyDown(with: event)
        }
    }

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}
