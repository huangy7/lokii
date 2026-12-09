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
        if flags == .option && event.charactersIgnoringModifiers?.lowercased() == "f" {
            if let onOptionF = onOptionF {
                onOptionF()
                return true
            }
        }
        if flags == .option && event.charactersIgnoringModifiers?.lowercased() == "p" {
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
            if flags == .option,
               event.charactersIgnoringModifiers?.lowercased() == "f" {
                onOptionF?()
                return
            }
            if flags == .option,
               event.charactersIgnoringModifiers?.lowercased() == "p" {
                onOptionP?()
                return
            }
            super.keyDown(with: event)
        }
    }

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}
