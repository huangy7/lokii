import AppKit
import Foundation

extension Notification.Name {
    static let lokiiSearchShortcutsDidChange = Self("LokiiSearchShortcutsDidChange")
}

/// 搜索视窗内可自定义的局部快捷键动作（仅在主搜索窗或悬浮搜索条激活时生效）。
enum SearchShortcutAction: String, CaseIterable, Identifiable, Hashable, Sendable {
    case toggleFilterPanel
    case filterCode
    case filterDocument
    case filterImage
    case filterMedia
    case filterArchive
    case filterFolder

    static let fileTypeActions: [SearchShortcutAction] = [
        .filterCode,
        .filterDocument,
        .filterImage,
        .filterMedia,
        .filterArchive,
        .filterFolder,
    ]

    var id: String { rawValue }

    var fileType: FfiFileType? {
        switch self {
        case .toggleFilterPanel: return nil
        case .filterCode: return .code
        case .filterDocument: return .document
        case .filterImage: return .image
        case .filterMedia: return .media
        case .filterArchive: return .archive
        case .filterFolder: return .folder
        }
    }

    var titleKey: String {
        fileType?.titleKey ?? "prefs.shortcuts.toggleFilterPanel"
    }

    var symbolName: String {
        fileType?.symbolName ?? "line.3.horizontal.decrease"
    }

    var defaultShortcut: KeyboardShortcuts.Shortcut? {
        switch self {
        case .toggleFilterPanel:
            return .init(.f, modifiers: [.option])
        case .filterCode, .filterDocument, .filterImage, .filterMedia, .filterArchive, .filterFolder:
            return nil
        }
    }
}

/// 搜索视窗局部快捷键持久化仓库与内存高速映射表。
/// 击键匹配直接查内存字典，避免每次按键读取 UserDefaults 或跨框架查询。
final class SearchShortcutStore: ObservableObject {
    static let shared = SearchShortcutStore()

    private static let keyPrefix = "LokiiSearchShortcut_"
    private static let disabledSentinel = "disabled"

    private let defaults: UserDefaults
    private let notificationCenter: NotificationCenter

    @Published private(set) var bindings: [SearchShortcutAction: KeyboardShortcuts.Shortcut]

    init(
        defaults: UserDefaults = .standard,
        notificationCenter: NotificationCenter = .default
    ) {
        self.defaults = defaults
        self.notificationCenter = notificationCenter
        var loaded: [SearchShortcutAction: KeyboardShortcuts.Shortcut] = [:]
        for action in SearchShortcutAction.allCases {
            if let shortcut = Self.loadShortcut(for: action, from: defaults) {
                loaded[action] = shortcut
            }
        }
        self.bindings = loaded
    }

    func shortcut(for action: SearchShortcutAction) -> KeyboardShortcuts.Shortcut? {
        bindings[action]
    }

    func conflictingAction(
        for shortcut: KeyboardShortcuts.Shortcut,
        excluding action: SearchShortcutAction
    ) -> SearchShortcutAction? {
        let normalizedMods = shortcut.modifiers.intersection([.command, .option, .control, .shift])
        for candidate in SearchShortcutAction.allCases where candidate != action {
            guard let existing = bindings[candidate], !existing.isDoubleTapModifier else { continue }
            let existingMods = existing.modifiers.intersection([.command, .option, .control, .shift])
            if existing.carbonKeyCode == shortcut.carbonKeyCode && existingMods == normalizedMods {
                return candidate
            }
        }
        return nil
    }

    func setShortcut(
        _ shortcut: KeyboardShortcuts.Shortcut?,
        for action: SearchShortcutAction,
        replaceConflicting: Bool = false
    ) {
        if let shortcut, replaceConflicting,
           let conflict = conflictingAction(for: shortcut, excluding: action) {
            persist(nil, for: conflict)
            bindings.removeValue(forKey: conflict)
        }

        if let shortcut, !shortcut.isDoubleTapModifier {
            persist(shortcut, for: action)
            bindings[action] = shortcut
        } else {
            persist(nil, for: action)
            bindings.removeValue(forKey: action)
        }

        notificationCenter.post(name: .lokiiSearchShortcutsDidChange, object: self)
    }

    var isAtDefaults: Bool {
        for action in SearchShortcutAction.allCases {
            if bindings[action] != action.defaultShortcut {
                return false
            }
        }
        return true
    }

    func resetToDefaults() {
        var changed = false
        for action in SearchShortcutAction.allCases {
            let target = action.defaultShortcut
            if bindings[action] != target {
                changed = true
            }
            defaults.removeObject(forKey: Self.storageKey(for: action))
            if let target {
                bindings[action] = target
            } else {
                bindings.removeValue(forKey: action)
            }
        }
        if changed {
            notificationCenter.post(name: .lokiiSearchShortcutsDidChange, object: self)
        }
    }

    func action(matching event: NSEvent) -> SearchShortcutAction? {
        guard event.type == .keyDown else { return nil }
        let eventMods = event.modifierFlags.intersection([.command, .option, .control, .shift])
        let keyCode = Int(event.keyCode)
        for (action, shortcut) in bindings where !shortcut.isDoubleTapModifier {
            let targetMods = shortcut.modifiers.intersection([.command, .option, .control, .shift])
            if shortcut.carbonKeyCode == keyCode && targetMods == eventMods {
                return action
            }
        }
        return nil
    }

    /// 阻止局部筛选快捷键覆盖搜索视窗的核心内建操作。
    static func isReservedSearchWindowShortcut(_ shortcut: KeyboardShortcuts.Shortcut) -> Bool {
        guard !shortcut.isDoubleTapModifier else { return false }
        let reserved: [KeyboardShortcuts.Shortcut] = [
            .init(.f, modifiers: [.command]),
            .init(.p, modifiers: [.command]),
            .init(.t, modifiers: [.command]),
            .init(.y, modifiers: [.command]),
            .init(.c, modifiers: [.command, .shift]),
            .init(.m, modifiers: [.command, .shift]),
            .init(.return, modifiers: [.command]),
            .init(.equal, modifiers: [.command]),
            .init(.minus, modifiers: [.command]),
            .init(.zero, modifiers: [.command]),
            .init(.zero, modifiers: [.command, .option]),
        ]
        let mods = shortcut.modifiers.intersection([.command, .option, .control, .shift])
        return reserved.contains { candidate in
            candidate.carbonKeyCode == shortcut.carbonKeyCode
                && candidate.modifiers.intersection([.command, .option, .control, .shift]) == mods
        }
    }

    /// 委托 `Shortcut.compactDisplayString` 获取紧凑符号文本（例如 `⌥F`）。
    @MainActor
    static func formattedSymbolString(for shortcut: KeyboardShortcuts.Shortcut) -> String {
        shortcut.compactDisplayString
    }

    private static func storageKey(for action: SearchShortcutAction) -> String {
        "\(keyPrefix)\(action.rawValue)"
    }

    private static func loadShortcut(
        for action: SearchShortcutAction,
        from defaults: UserDefaults
    ) -> KeyboardShortcuts.Shortcut? {
        guard let raw = defaults.string(forKey: storageKey(for: action)) else {
            return action.defaultShortcut
        }
        if raw == disabledSentinel {
            return nil
        }
        guard let data = raw.data(using: .utf8),
              let decoded = try? JSONDecoder().decode(KeyboardShortcuts.Shortcut.self, from: data),
              !decoded.isDoubleTapModifier else {
            return action.defaultShortcut
        }
        return decoded
    }

    private func persist(_ shortcut: KeyboardShortcuts.Shortcut?, for action: SearchShortcutAction) {
        let key = Self.storageKey(for: action)
        if let shortcut,
           let data = try? JSONEncoder().encode(shortcut),
           let encoded = String(data: data, encoding: .utf8) {
            defaults.set(encoded, forKey: key)
        } else if action.defaultShortcut != nil {
            defaults.set(Self.disabledSentinel, forKey: key)
        } else {
            defaults.removeObject(forKey: key)
        }
    }
}
