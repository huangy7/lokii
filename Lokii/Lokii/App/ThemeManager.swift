import AppKit

enum AppTheme: String, CaseIterable, Identifiable {
    case system = "system"
    case light = "light"
    case dark = "dark"

    var id: String { rawValue }

    var appearance: NSAppearance? {
        switch self {
        case .system:
            return nil
        case .light:
            return NSAppearance(named: .aqua)
        case .dark:
            return NSAppearance(named: .darkAqua)
        }
    }
}

final class ThemeManager: ObservableObject {
    static let shared = ThemeManager()

    private let userDefaultsKey = "appTheme"

    @Published private(set) var currentTheme: AppTheme

    private init() {
        let savedRaw = UserDefaults.standard.string(forKey: userDefaultsKey) ?? AppTheme.system.rawValue
        self.currentTheme = AppTheme(rawValue: savedRaw) ?? .system
    }

    func applyTheme(_ theme: AppTheme) {
        currentTheme = theme
        UserDefaults.standard.set(theme.rawValue, forKey: userDefaultsKey)
        applyAppearance(theme)
    }

    func applyCurrentTheme() {
        applyAppearance(currentTheme)
    }

    private func applyAppearance(_ theme: AppTheme) {
        DispatchQueue.main.async {
            NSApp.appearance = theme.appearance
        }
    }
}

/// Sonoma 原生视觉 token：圆角、字号与语义选中态的唯一来源。
enum SonomaStyle {
    enum Radius {
        static let control: CGFloat = 5
        static let button: CGFloat = 6
        static let card: CGFloat = 8
        static let hud: CGFloat = 10
        static let panel: CGFloat = 12
    }

    enum FontSize {
        static let emptyTitle: CGFloat = 17
        static let body: CGFloat = NSFont.systemFontSize
        static let callout: CGFloat = 12
        static let small: CGFloat = NSFont.smallSystemFontSize
    }

    static func body(_ weight: NSFont.Weight = .regular) -> NSFont {
        .systemFont(ofSize: FontSize.body, weight: weight)
    }

    static func callout(_ weight: NSFont.Weight = .regular) -> NSFont {
        .systemFont(ofSize: FontSize.callout, weight: weight)
    }

    static func small(_ weight: NSFont.Weight = .regular) -> NSFont {
        .systemFont(ofSize: FontSize.small, weight: weight)
    }

    static func monospacedDigit(_ size: CGFloat = FontSize.callout, weight: NSFont.Weight = .regular) -> NSFont {
        .monospacedDigitSystemFont(ofSize: size, weight: weight)
    }

    static let hoverFill: NSColor = .quaternaryLabelColor

    static var accentSoftFill: NSColor {
        NSColor.controlAccentColor.withAlphaComponent(0.14)
    }

    static func selectionTextColor(emphasized: Bool) -> NSColor {
        emphasized ? .alternateSelectedControlTextColor : .labelColor
    }

    static func secondarySelectionTextColor(emphasized: Bool) -> NSColor {
        emphasized ? NSColor.alternateSelectedControlTextColor.withAlphaComponent(0.8) : .secondaryLabelColor
    }
}
