import AppKit

/// 空态快捷卡片与胶囊共用的非抢焦点可点击按钮基类。
/// 统一封装：焦点封锁、追踪区域维护、悬停/按下状态机、手型光标、禁用透明度，
/// 以及在 `effectiveAppearance.performAsCurrentDrawingAppearance` 内解析深浅色图层色值。
class InteractiveSurfaceCardButton: NSButton {
    var cardCornerRadius: CGFloat = 9 {
        didSet { needsDisplay = true }
    }

    var cardPressedUsesAccentTint: Bool = true {
        didSet { needsDisplay = true }
    }

    var cardAccentBorderWhenIdle: Bool = false {
        didSet { needsDisplay = true }
    }

    var cardAlphaWhenEnabled: CGFloat = 1.0 {
        didSet {
            if isInteractiveEnabled {
                alphaValue = cardAlphaWhenEnabled
            }
        }
    }

    var cardAlphaWhenDisabled: CGFloat = 1.0 {
        didSet {
            if !isInteractiveEnabled {
                alphaValue = cardAlphaWhenDisabled
            }
        }
    }

    var onPrimaryAction: (() -> Void)?

    private(set) var isHovered = false {
        didSet {
            guard oldValue != isHovered else { return }
            hoverStateDidChange()
            needsDisplay = true
        }
    }

    private(set) var isPressed = false {
        didSet {
            guard oldValue != isPressed else { return }
            needsDisplay = true
        }
    }

    var isInteractiveEnabled: Bool = true {
        didSet {
            isEnabled = isInteractiveEnabled
            if !isInteractiveEnabled {
                isHovered = false
                isPressed = false
            }
            window?.invalidateCursorRects(for: self)
            needsDisplay = true
        }
    }

    override var acceptsFirstResponder: Bool { false }
    override var canBecomeKeyView: Bool { false }
    override var needsPanelToBecomeKey: Bool { false }
    override var wantsUpdateLayer: Bool { true }

    init() {
        super.init(frame: .zero)
        isBordered = false
        title = ""
        focusRingType = .none
        refusesFirstResponder = true
        wantsLayer = true
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func hoverStateDidChange() {}

    func shouldIgnorePrimaryClick(at location: NSPoint) -> Bool {
        false
    }

    func applyAdditionalLayerAppearance(tone: AppearanceTone) {}

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        layer.cornerRadius = cardCornerRadius
        layer.borderWidth = 1.0
        alphaValue = isInteractiveEnabled ? cardAlphaWhenEnabled : cardAlphaWhenDisabled

        withEffectiveDrawingAppearance { tone in
            let state: AppearanceTokens.InteractiveCardVisualState
            if !isInteractiveEnabled {
                state = .disabled
            } else if isPressed {
                state = .pressed
            } else if isHovered {
                state = .hovered
            } else {
                state = .normal
            }
            let surface = AppearanceTokens.cardSurface(
                for: state,
                pressedTint: cardPressedUsesAccentTint,
                accentBorderWhenIdle: cardAccentBorderWhenIdle,
                tone: tone
            )
            layer.backgroundColor = surface.fill.cgColor
            layer.borderColor = surface.border.cgColor
            applyAdditionalLayerAppearance(tone: tone)
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for area in trackingAreas {
            removeTrackingArea(area)
        }
        addTrackingArea(NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
            owner: self,
            userInfo: nil
        ))
    }

    override func resetCursorRects() {
        super.resetCursorRects()
        if isInteractiveEnabled {
            addCursorRect(bounds, cursor: .pointingHand)
        }
    }

    override func mouseEntered(with event: NSEvent) {
        guard isInteractiveEnabled else { return }
        isHovered = true
    }

    override func mouseExited(with event: NSEvent) {
        isHovered = false
        isPressed = false
    }

    override func mouseDown(with event: NSEvent) {
        guard isInteractiveEnabled else { return }
        let location = convert(event.locationInWindow, from: nil)
        guard bounds.contains(location), !shouldIgnorePrimaryClick(at: location) else { return }
        isPressed = true
    }

    override func mouseUp(with event: NSEvent) {
        let wasPressed = isPressed
        isPressed = false
        guard isInteractiveEnabled, wasPressed else { return }
        let location = convert(event.locationInWindow, from: nil)
        if bounds.contains(location) && !shouldIgnorePrimaryClick(at: location) {
            onPrimaryAction?()
        }
    }

    override func accessibilityPerformPress() -> Bool {
        guard isInteractiveEnabled else { return false }
        onPrimaryAction?()
        return true
    }

    func simulateClick() {
        guard isInteractiveEnabled else { return }
        onPrimaryAction?()
    }

    func setHoveredForTesting(_ hovered: Bool) {
        isHovered = hovered
    }
}
