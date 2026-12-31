import AppKit
import SwiftUI

/// 应用级深浅外观语义枚举，隔离 AppKit `NSAppearance` 与 SwiftUI `ColorScheme` 的判定差异。
enum AppearanceTone: Equatable, Sendable {
    case light
    case dark

    init(appearance: NSAppearance) {
        self = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? .dark : .light
    }

    init(colorScheme: ColorScheme) {
        self = colorScheme == .dark ? .dark : .light
    }

    static var currentDrawing: AppearanceTone {
        AppearanceTone(appearance: NSAppearance.currentDrawing())
    }
}

extension NSView {
    var appearanceTone: AppearanceTone {
        AppearanceTone(appearance: effectiveAppearance)
    }

    /// 在视图当前 `effectiveAppearance` 绘制上下文中执行 `CALayer` / `CGColor` 解析，
    /// 确保深浅模式切换瞬间写入的是新外观下的真实颜色值。
    func withEffectiveDrawingAppearance(_ body: (AppearanceTone) -> Void) {
        let tone = appearanceTone
        effectiveAppearance.performAsCurrentDrawingAppearance {
            body(tone)
        }
    }
}

/// 全应用语义外观令牌，集中维护 AppKit 与 SwiftUI 在浅色/深色模式下的表面、描边、强调与分隔色。
enum AppearanceTokens {
    struct SurfaceColors: Equatable {
        let fill: NSColor
        let border: NSColor
    }

    enum InteractiveCardVisualState: Equatable {
        case normal
        case hovered
        case pressed
        case disabled
    }

    enum GlassPillTone: Equatable {
        case inactive
        case neutralActive
        case accentActive
        case prominentAction
    }

    // MARK: - AppKit Tokens

    static func cardSurface(
        for state: InteractiveCardVisualState,
        pressedTint: Bool = true,
        accentBorderWhenIdle: Bool = false,
        tone: AppearanceTone
    ) -> SurfaceColors {
        switch state {
        case .disabled:
            if tone == .dark {
                return SurfaceColors(
                    fill: NSColor.white.withAlphaComponent(0.03),
                    border: NSColor.white.withAlphaComponent(0.07)
                )
            }
            return SurfaceColors(
                fill: NSColor.labelColor.withAlphaComponent(0.025),
                border: NSColor.separatorColor.withAlphaComponent(0.35)
            )
        case .pressed:
            if pressedTint {
                if tone == .dark {
                    return SurfaceColors(
                        fill: NSColor.controlAccentColor.withAlphaComponent(0.14),
                        border: NSColor.controlAccentColor.withAlphaComponent(0.50)
                    )
                }
                return SurfaceColors(
                    fill: NSColor.controlAccentColor.withAlphaComponent(0.09),
                    border: NSColor.controlAccentColor.withAlphaComponent(0.48)
                )
            }
            if tone == .dark {
                return SurfaceColors(
                    fill: NSColor.white.withAlphaComponent(0.12),
                    border: NSColor.controlAccentColor.withAlphaComponent(0.45)
                )
            }
            return SurfaceColors(
                fill: NSColor.controlAccentColor.withAlphaComponent(0.08),
                border: NSColor.controlAccentColor.withAlphaComponent(0.40)
            )
        case .hovered:
            if tone == .dark {
                return SurfaceColors(
                    fill: NSColor.white.withAlphaComponent(0.085),
                    border: NSColor.controlAccentColor.withAlphaComponent(accentBorderWhenIdle ? 0.48 : 0.45)
                )
            }
            return SurfaceColors(
                fill: NSColor.controlAccentColor.withAlphaComponent(0.04),
                border: NSColor.controlAccentColor.withAlphaComponent(accentBorderWhenIdle ? 0.45 : 0.40)
            )
        case .normal:
            if tone == .dark {
                return SurfaceColors(
                    fill: NSColor.white.withAlphaComponent(0.048),
                    border: accentBorderWhenIdle
                        ? NSColor.controlAccentColor.withAlphaComponent(0.32)
                        : NSColor.white.withAlphaComponent(0.10)
                )
            }
            return SurfaceColors(
                fill: .controlBackgroundColor,
                border: accentBorderWhenIdle
                    ? NSColor.controlAccentColor.withAlphaComponent(0.32)
                    : NSColor.separatorColor.withAlphaComponent(0.55)
            )
        }
    }

    static func iconWellFill(hovered: Bool, enabled: Bool, tone: AppearanceTone) -> NSColor {
        let alpha: CGFloat
        if tone == .dark {
            alpha = (hovered && enabled) ? 0.09 : 0.06
        } else {
            alpha = (hovered && enabled) ? 0.06 : 0.042
        }
        return NSColor.labelColor.withAlphaComponent(alpha)
    }

    static func emptyIconBadgeSurface(tone: AppearanceTone) -> SurfaceColors {
        let isDark = tone == .dark
        return SurfaceColors(
            fill: NSColor.labelColor.withAlphaComponent(isDark ? 0.065 : 0.042),
            border: NSColor.labelColor.withAlphaComponent(isDark ? 0.11 : 0.065)
        )
    }

    static var querySyntaxPillBackground: NSColor {
        NSColor(name: nil) { appearance in
            let tone = AppearanceTone(appearance: appearance)
            return NSColor.controlAccentColor.withAlphaComponent(tone == .dark ? 0.24 : 0.14)
        }
    }

    /// 创建随 `NSAppearance` 惰性解析的带透明系统语义色，避免直接调用
    /// `NSColor.labelColor.withAlphaComponent(...)` 在初始化瞬间被固化为静态 RGBA。
    static func dynamic(_ color: NSColor, alpha: CGFloat) -> NSColor {
        NSColor(name: nil) { appearance in
            var resolved = color
            appearance.performAsCurrentDrawingAppearance {
                resolved = color.withAlphaComponent(alpha)
            }
            return resolved
        }
    }

    /// macOS 26+ 原生 `NSGlassEffectView` 底染色：浅色模式保持 `nil` 原生通透，
    /// 深色模式叠加中低透明度深炭底染，防止浮在纯白网页上时被折射冲淡成浅灰，同时保持玻璃通透感。
    static func nativeGlassTintColor(tone: AppearanceTone) -> NSColor? {
        guard tone == .dark else { return nil }
        return NSColor(srgbRed: 0.08, green: 0.085, blue: 0.10, alpha: 0.42)
    }

    /// 未选中结果行普通字符颜色：深色模式存在命中区间时略微柔和非命中字符，让纯白加粗命中字符自然突出。
    static func unselectedMatchBaseColor(
        defaultColor: NSColor,
        hasMatches: Bool,
        tone: AppearanceTone
    ) -> NSColor {
        guard tone == .dark, hasMatches, defaultColor == .labelColor else {
            return defaultColor
        }
        return dynamic(.labelColor, alpha: 0.74)
    }

    struct ToastStyle: Equatable {
        let fill: NSColor
        let border: NSColor
        let text: NSColor
    }

    /// 强调选中态前景色派生：基于系统 `alternateSelectedControlTextColor`，兼容深浅强调色与高对比度模式。
    static func selectedForegroundColor(alpha: CGFloat = 1.0) -> NSColor {
        alpha >= 1.0
            ? .alternateSelectedControlTextColor
            : dynamic(.alternateSelectedControlTextColor, alpha: alpha)
    }

    static func sidebarSelectedBadgeFill() -> NSColor {
        selectedForegroundColor(alpha: 0.22)
    }

    static func transientToastStyle(tone: AppearanceTone) -> ToastStyle {
        if tone == .dark {
            return ToastStyle(
                fill: NSColor(calibratedWhite: 0.14, alpha: 0.90),
                border: NSColor.white.withAlphaComponent(0.14),
                text: .labelColor
            )
        }
        return ToastStyle(
            fill: NSColor.black.withAlphaComponent(0.76),
            border: NSColor.white.withAlphaComponent(0.12),
            text: .alternateSelectedControlTextColor
        )
    }

    static func matchHighlightColor(isSelected: Bool, tone: AppearanceTone) -> NSColor {
        if isSelected {
            return selectedForegroundColor()
        }
        return .labelColor
    }

    static func resultVolumeBadgeFill(isSelected: Bool, tone: AppearanceTone) -> NSColor {
        if isSelected {
            return selectedForegroundColor(alpha: 0.18)
        }
        return dynamic(.labelColor, alpha: tone == .dark ? 0.09 : 0.055)
    }

    static func hairlineDividerColor(tone: AppearanceTone) -> NSColor {
        tone == .dark
            ? NSColor.white.withAlphaComponent(0.10)
            : NSColor.black.withAlphaComponent(0.06)
    }

    static func floatingScopePillSurface(isOffline: Bool, tone: AppearanceTone) -> SurfaceColors {
        if isOffline {
            if tone == .dark {
                return SurfaceColors(
                    fill: NSColor.white.withAlphaComponent(0.065),
                    border: NSColor.white.withAlphaComponent(0.11)
                )
            }
            return SurfaceColors(
                fill: NSColor.black.withAlphaComponent(0.038),
                border: NSColor.black.withAlphaComponent(0.06)
            )
        }
        if tone == .dark {
            return SurfaceColors(
                fill: NSColor.white.withAlphaComponent(0.14),
                border: NSColor.white.withAlphaComponent(0.20)
            )
        }
        return SurfaceColors(
            fill: NSColor.black.withAlphaComponent(0.08),
            border: NSColor.black.withAlphaComponent(0.11)
        )
    }

    static func floatingGlassPillSurface(
        tone pillTone: GlassPillTone,
        isHovered: Bool,
        isHighlighted: Bool,
        appearance: AppearanceTone
    ) -> SurfaceColors {
        switch pillTone {
        case .accentActive:
            let fill = isHighlighted
                ? (NSColor.controlAccentColor.blended(withFraction: 0.14, of: .black) ?? .controlAccentColor)
                : NSColor.controlAccentColor
            return SurfaceColors(fill: fill, border: .clear)
        case .neutralActive:
            if appearance == .dark {
                let alpha: CGFloat = isHighlighted ? 0.25 : (isHovered ? 0.22 : 0.18)
                return SurfaceColors(
                    fill: NSColor.white.withAlphaComponent(alpha),
                    border: NSColor.white.withAlphaComponent(0.20)
                )
            }
            let alpha: CGFloat = isHighlighted ? 0.15 : (isHovered ? 0.12 : 0.09)
            return SurfaceColors(
                fill: NSColor.black.withAlphaComponent(alpha),
                border: NSColor.black.withAlphaComponent(0.10)
            )
        case .prominentAction:
            if appearance == .dark {
                let fill: NSColor
                if isHighlighted {
                    fill = NSColor.controlAccentColor.blended(withFraction: 0.16, of: .black) ?? .controlAccentColor
                } else if isHovered {
                    fill = NSColor.controlAccentColor.withAlphaComponent(0.94)
                } else {
                    fill = NSColor.controlAccentColor.withAlphaComponent(0.86)
                }
                return SurfaceColors(fill: fill, border: NSColor.white.withAlphaComponent(0.18))
            }
            let fillAlpha: CGFloat = isHighlighted ? 0.24 : (isHovered ? 0.19 : 0.13)
            return SurfaceColors(
                fill: NSColor.controlAccentColor.withAlphaComponent(fillAlpha),
                border: NSColor.controlAccentColor.withAlphaComponent(isHovered ? 0.42 : 0.28)
            )
        case .inactive:
            if appearance == .dark {
                let alpha: CGFloat = isHighlighted ? 0.18 : (isHovered ? 0.14 : 0.09)
                return SurfaceColors(
                    fill: NSColor.white.withAlphaComponent(alpha),
                    border: NSColor.white.withAlphaComponent(isHovered ? 0.24 : 0.15)
                )
            }
            let alpha: CGFloat = isHighlighted ? 0.105 : (isHovered ? 0.075 : 0.038)
            return SurfaceColors(
                fill: NSColor.black.withAlphaComponent(alpha),
                border: NSColor.black.withAlphaComponent(isHovered ? 0.11 : 0.055)
            )
        }
    }

    static func floatingGlassPillForeground(tone pillTone: GlassPillTone, appearance: AppearanceTone) -> NSColor {
        switch pillTone {
        case .inactive:
            return dynamic(.labelColor, alpha: appearance == .dark ? 0.88 : 0.78)
        case .neutralActive:
            return .labelColor
        case .accentActive:
            return selectedForegroundColor()
        case .prominentAction:
            return appearance == .dark ? selectedForegroundColor() : .controlAccentColor
        }
    }

    static func specularRimBorderColor(tone: AppearanceTone) -> NSColor {
        tone == .dark
            ? NSColor.white.withAlphaComponent(0.20)
            : NSColor.white.withAlphaComponent(0.55)
    }

    static func dropdownRimGradientColors(tone: AppearanceTone) -> [NSColor] {
        let isDark = tone == .dark
        return [
            NSColor.white.withAlphaComponent(isDark ? 0.46 : 0.98),
            NSColor.white.withAlphaComponent(isDark ? 0.15 : 0.48),
            isDark ? NSColor.white.withAlphaComponent(0.08) : NSColor.black.withAlphaComponent(0.12),
        ]
    }

    static func dropdownContentTint(tone: AppearanceTone) -> NSColor {
        tone == .dark ? .clear : NSColor.white.withAlphaComponent(0.46)
    }

    static func dropdownRowFill(isSelected: Bool, isHovered: Bool, tone: AppearanceTone) -> NSColor {
        let isDark = tone == .dark
        if isSelected {
            return NSColor.controlAccentColor.withAlphaComponent(isDark ? 0.26 : 0.14)
        }
        if isHovered {
            return neutralHoverFill(tone: tone)
        }
        return .clear
    }

    static func neutralHoverFill(tone: AppearanceTone) -> NSColor {
        NSColor.labelColor.withAlphaComponent(tone == .dark ? 0.10 : 0.055)
    }

    static func shortcutRecorderSurface(
        isRecording: Bool,
        isHovered: Bool,
        tone: AppearanceTone
    ) -> SurfaceColors {
        if isRecording {
            return SurfaceColors(
                fill: NSColor.controlAccentColor.withAlphaComponent(tone == .dark ? 0.12 : 0.06),
                border: .controlAccentColor
            )
        }
        if tone == .dark {
            return SurfaceColors(
                fill: NSColor(white: 1.0, alpha: isHovered ? 0.18 : 0.10),
                border: NSColor(white: 1.0, alpha: 0.10)
            )
        }
        return SurfaceColors(
            fill: NSColor.quaternaryLabelColor.withAlphaComponent(isHovered ? 0.12 : 0.06),
            border: NSColor.separatorColor.withAlphaComponent(0.2)
        )
    }

    static func cloudBadgePillSurface(tone: AppearanceTone) -> SurfaceColors {
        if tone == .dark {
            return SurfaceColors(
                fill: NSColor(calibratedWhite: 0.16, alpha: 0.94),
                border: NSColor.white.withAlphaComponent(0.14)
            )
        }
        return SurfaceColors(
            fill: NSColor.white.withAlphaComponent(0.94),
            border: NSColor.black.withAlphaComponent(0.08)
        )
    }

    // MARK: - SwiftUI Tokens

    struct SwiftUISurface {
        let tone: AppearanceTone

        var isDark: Bool { tone == .dark }

        init(colorScheme: ColorScheme) {
            self.tone = AppearanceTone(colorScheme: colorScheme)
        }

        // Filter Popover
        var popoverBackground: Color {
            isDark
                ? Color(red: 0.14, green: 0.145, blue: 0.165).opacity(0.96)
                : Color(red: 0.965, green: 0.968, blue: 0.978).opacity(0.96)
        }

        var cardBackground: Color {
            isDark ? Color.white.opacity(0.055) : Color.white
        }

        var cardBorder: Color {
            isDark ? Color.white.opacity(0.09) : Color.black.opacity(0.07)
        }

        var dividerOpacity: Double {
            isDark ? 0.4 : 0.6
        }

        func chipFill(isSelected: Bool) -> Color {
            if isSelected {
                return Color.accentColor.opacity(isDark ? 0.20 : 0.10)
            }
            return cardBackground
        }

        func chipBorder(isSelected: Bool) -> Color {
            if isSelected {
                return Color.accentColor.opacity(isDark ? 0.55 : 0.40)
            }
            return cardBorder
        }

        func chipForeground(isSelected: Bool) -> Color {
            if isSelected {
                return isDark ? Color.white : Color.accentColor
            }
            return Color.primary.opacity(0.9)
        }

        func sectionBadgeFill(isActive: Bool) -> Color {
            if isActive {
                return Color.accentColor.opacity(isDark ? 0.22 : 0.12)
            }
            return isDark ? Color.white.opacity(0.06) : Color.black.opacity(0.04)
        }

        func checkboxFill(isChecked: Bool) -> Color {
            if isChecked {
                return Color.accentColor
            }
            return isDark ? Color.white.opacity(0.04) : Color.clear
        }

        func checkboxBorder(isChecked: Bool) -> Color {
            if isChecked {
                return Color.accentColor
            }
            return isDark ? Color.white.opacity(0.20) : Color.black.opacity(0.18)
        }

        func inputFill(isEnabled: Bool) -> Color {
            if isDark {
                return Color.white.opacity(isEnabled ? 0.08 : 0.03)
            }
            return isEnabled
                ? Color(red: 0.96, green: 0.965, blue: 0.975)
                : Color.black.opacity(0.025)
        }

        func inputBorder(isEnabled: Bool) -> Color {
            if isDark {
                return Color.white.opacity(isEnabled ? 0.16 : 0.06)
            }
            return Color.black.opacity(isEnabled ? 0.12 : 0.05)
        }

        // Toolkit
        var sidebarBackdrop: Color {
            isDark ? Color.black.opacity(0.08) : Color.white.opacity(0.12)
        }

        var comingSoonCardFill: Color {
            isDark
                ? Color.white.opacity(0.048)
                : Color(nsColor: .controlBackgroundColor)
        }

        var comingSoonCardBorder: Color {
            isDark ? Color.white.opacity(0.095) : Color.black.opacity(0.075)
        }

        var comingSoonCardShadow: Color {
            isDark ? Color.black.opacity(0.24) : Color.black.opacity(0.045)
        }

        var comingSoonPathChipFill: Color {
            isDark ? Color.white.opacity(0.055) : Color.black.opacity(0.035)
        }

        var comingSoonPathChipBorder: Color {
            isDark ? Color.white.opacity(0.09) : Color.black.opacity(0.065)
        }

        func comingSoonStatusFill(accent: Color) -> Color {
            accent.opacity(isDark ? 0.18 : 0.10)
        }

        func comingSoonStatusBorder(accent: Color) -> Color {
            accent.opacity(isDark ? 0.36 : 0.24)
        }

        func comingSoonHaloFill(accent: Color) -> Color {
            accent.opacity(isDark ? 0.16 : 0.10)
        }

        func comingSoonHaloBorder(accent: Color) -> Color {
            accent.opacity(isDark ? 0.28 : 0.18)
        }

        func sidebarComingSoonBadgeFill(isSelected: Bool) -> Color {
            isSelected
                ? Color.white.opacity(0.20)
                : Color.primary.opacity(isDark ? 0.08 : 0.055)
        }

        var subtlePaneFill: Color {
            Color.primary.opacity(isDark ? 0.03 : 0.018)
        }

        var tableHeaderFill: Color {
            Color.primary.opacity(isDark ? 0.025 : 0.015)
        }

        func accentSelectionFill(strong: Bool) -> Color {
            if strong {
                return Color.accentColor.opacity(isDark ? 0.22 : 0.12)
            }
            return Color.accentColor.opacity(isDark ? 0.18 : 0.085)
        }

        func rowHoverFill(subtle: Bool) -> Color {
            if subtle {
                return Color.primary.opacity(isDark ? 0.05 : 0.03)
            }
            return Color.primary.opacity(isDark ? 0.06 : 0.04)
        }

        var controlHoverFill: Color {
            Color.primary.opacity(isDark ? 0.08 : 0.05)
        }
    }
}
