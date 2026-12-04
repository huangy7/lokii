import Cocoa
import UniformTypeIdentifiers
import Quartz
import SwiftUI


/// 承载旋转微动效的居中稳定容器，锁定中心锚点规避 AppKit 图层坐标漂移
final class SearchResultsCenterSpinContainerView: NSView {
    override func layout() {
        super.layout()
        guard let subview = subviews.first else { return }
        subview.frame = bounds
        if let layer = subview.layer {
            layer.anchorPoint = CGPoint(x: 0.5, y: 0.5)
            layer.position = CGPoint(x: bounds.midX, y: bounds.midY)
        }
    }
}

/// 底栏克制权限提示按钮：提供原生手型指针交互响应
final class InteractiveHintButton: NSButton {
    override func resetCursorRects() {
        super.resetCursorRects()
        addCursorRect(bounds, cursor: .pointingHand)
    }
}

/// 空态顶部柔和圆形图标徽章：在深浅色下维持轻盈层级，不抢占标题视觉权重
final class EmptyIconBadgeView: NSView {
    let imageView = NSImageView()

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupView()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        layer.cornerRadius = 24
        layer.borderWidth = 1.0
        layer.backgroundColor = NSColor.labelColor.withAlphaComponent(isDark ? 0.065 : 0.042).cgColor
        layer.borderColor = NSColor.labelColor.withAlphaComponent(isDark ? 0.11 : 0.065).cgColor
    }

    private func setupView() {
        wantsLayer = true
        translatesAutoresizingMaskIntoConstraints = false
        setAccessibilityElement(false)

        imageView.translatesAutoresizingMaskIntoConstraints = false
        imageView.contentTintColor = .secondaryLabelColor
        imageView.imageScaling = .scaleProportionallyDown
        imageView.setAccessibilityElement(false)
        addSubview(imageView)

        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: 48),
            heightAnchor.constraint(equalToConstant: 48),
            imageView.centerXAnchor.constraint(equalTo: centerXAnchor),
            imageView.centerYAnchor.constraint(equalTo: centerYAnchor),
            imageView.widthAnchor.constraint(equalToConstant: 24),
            imageView.heightAnchor.constraint(equalToConstant: 24),
        ])
    }
}

/// 空搜索状态下的常用检索语法速查卡片：支持深浅色自适应高对比度、无位移悬停反馈与一键直填试搜
final class SyntaxTipCardView: NSView {
    let syntaxExample: String
    let descriptionKey: String
    var onSelect: ((String) -> Void)?

    private let syntaxLabel = NSTextField(labelWithString: "")
    private let descriptionLabel = NSTextField(labelWithString: "")
    private var isHovered = false {
        didSet { needsDisplay = true }
    }
    private var isPressed = false {
        didSet { needsDisplay = true }
    }

    init(syntaxExample: String, descriptionKey: String) {
        self.syntaxExample = syntaxExample
        self.descriptionKey = descriptionKey
        super.init(frame: .zero)
        setupView()
        refreshLocalization()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        layer.cornerRadius = 9
        layer.borderWidth = 1.0
        if isDark {
            if isPressed {
                layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.14).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.50).cgColor
            } else if isHovered {
                layer.backgroundColor = NSColor.white.withAlphaComponent(0.085).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.45).cgColor
            } else {
                layer.backgroundColor = NSColor.white.withAlphaComponent(0.048).cgColor
                layer.borderColor = NSColor.white.withAlphaComponent(0.10).cgColor
            }
        } else {
            if isPressed {
                layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.09).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.48).cgColor
            } else if isHovered {
                layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.04).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.40).cgColor
            } else {
                layer.backgroundColor = NSColor.controlBackgroundColor.cgColor
                layer.borderColor = NSColor.separatorColor.withAlphaComponent(0.55).cgColor
            }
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
        addCursorRect(bounds, cursor: .pointingHand)
    }

    override func mouseEntered(with event: NSEvent) {
        isHovered = true
    }

    override func mouseExited(with event: NSEvent) {
        isHovered = false
        isPressed = false
    }

    override func mouseDown(with event: NSEvent) {
        isPressed = true
    }

    override func mouseUp(with event: NSEvent) {
        let wasPressed = isPressed
        isPressed = false
        guard wasPressed else { return }
        let location = convert(event.locationInWindow, from: nil)
        if bounds.contains(location) {
            onSelect?(syntaxExample)
        }
    }

    /// 供自动化测试触发与鼠标点击完全一致的回调路径
    func simulateClick() {
        onSelect?(syntaxExample)
    }

    override func accessibilityPerformPress() -> Bool {
        onSelect?(syntaxExample)
        return true
    }

    func refreshLocalization() {
        let desc = L(descriptionKey)
        descriptionLabel.stringValue = desc
        setAccessibilityLabel("\(syntaxExample), \(desc)")
    }

    private func setupView() {
        wantsLayer = true
        translatesAutoresizingMaskIntoConstraints = false
        setAccessibilityElement(true)
        setAccessibilityRole(.button)

        syntaxLabel.translatesAutoresizingMaskIntoConstraints = false
        syntaxLabel.stringValue = syntaxExample
        syntaxLabel.font = .monospacedSystemFont(ofSize: 12, weight: .medium)
        syntaxLabel.textColor = .labelColor
        syntaxLabel.lineBreakMode = .byTruncatingTail
        syntaxLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        syntaxLabel.setContentHuggingPriority(.required, for: .horizontal)

        descriptionLabel.translatesAutoresizingMaskIntoConstraints = false
        descriptionLabel.font = .systemFont(ofSize: 11.5, weight: .regular)
        descriptionLabel.textColor = .secondaryLabelColor
        descriptionLabel.alignment = .right
        descriptionLabel.lineBreakMode = .byTruncatingTail
        descriptionLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        addSubview(syntaxLabel)
        addSubview(descriptionLabel)

        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: 38),
            syntaxLabel.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
            syntaxLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            descriptionLabel.leadingAnchor.constraint(greaterThanOrEqualTo: syntaxLabel.trailingAnchor, constant: 10),
            descriptionLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            descriptionLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }
}

/// 最近搜索历史单行胶囊：悬停时右上角浮现圆形移除按钮，支持一键回填与单条移除
final class RecentSearchChipView: NSView {
    let query: String
    var onSelect: ((String) -> Void)?
    var onRemove: ((String) -> Void)?

    private let clockView = NSImageView()
    private let titleLabel = NSTextField(labelWithString: "")
    private let removeButton = RecentSearchRemoveButton(pointSize: 11)

    private var isHovered = false {
        didSet {
            guard oldValue != isHovered else { return }
            removeButton.isHidden = !isHovered
            needsDisplay = true
        }
    }
    private var isPressed = false {
        didSet {
            guard oldValue != isPressed else { return }
            needsDisplay = true
        }
    }

    var isRemoveIconActive: Bool {
        !removeButton.isHidden
    }

    init(query: String) {
        self.query = query
        super.init(frame: .zero)
        setupView()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        layer.cornerRadius = 8
        layer.borderWidth = 1.0
        if isDark {
            layer.backgroundColor = NSColor.white.withAlphaComponent(isPressed ? 0.12 : (isHovered ? 0.085 : 0.048)).cgColor
            layer.borderColor = (isHovered
                ? NSColor.controlAccentColor.withAlphaComponent(0.45)
                : NSColor.white.withAlphaComponent(0.10)).cgColor
        } else {
            layer.backgroundColor = (isPressed
                ? NSColor.controlAccentColor.withAlphaComponent(0.08)
                : (isHovered ? NSColor.controlAccentColor.withAlphaComponent(0.04) : NSColor.controlBackgroundColor)).cgColor
            layer.borderColor = (isHovered
                ? NSColor.controlAccentColor.withAlphaComponent(0.40)
                : NSColor.separatorColor.withAlphaComponent(0.55)).cgColor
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
        addCursorRect(bounds, cursor: .pointingHand)
    }

    override func mouseEntered(with event: NSEvent) {
        isHovered = true
    }

    override func mouseExited(with event: NSEvent) {
        isHovered = false
        isPressed = false
    }

    override func mouseDown(with event: NSEvent) {
        let location = convert(event.locationInWindow, from: nil)
        guard bounds.contains(location), !hitsRemoveButton(at: location) else { return }
        isPressed = true
    }

    override func mouseUp(with event: NSEvent) {
        let wasPressed = isPressed
        isPressed = false
        guard wasPressed else { return }
        let location = convert(event.locationInWindow, from: nil)
        if bounds.contains(location) && !hitsRemoveButton(at: location) {
            onSelect?(query)
        }
    }

    private func hitsRemoveButton(at location: NSPoint) -> Bool {
        !removeButton.isHidden && removeButton.frame.contains(location)
    }

    func simulateClick() {
        onSelect?(query)
    }

    func simulateRemove() {
        onRemove?(query)
    }

    func setHoveredForTesting(_ hovered: Bool) {
        isHovered = hovered
    }

    override func accessibilityPerformPress() -> Bool {
        onSelect?(query)
        return true
    }

    private func setupView() {
        wantsLayer = true
        // 由父容器 FlowWrapView 直接基于 frame 执行自动换行排布，保留 autoresizing 转换避免约束冲突
        translatesAutoresizingMaskIntoConstraints = true
        toolTip = query
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityLabel(query)

        let iconConfig = NSImage.SymbolConfiguration(pointSize: 11, weight: .regular)
        clockView.translatesAutoresizingMaskIntoConstraints = false
        clockView.image = NSImage(systemSymbolName: "clock", accessibilityDescription: nil)?
            .withSymbolConfiguration(iconConfig)
        clockView.contentTintColor = .tertiaryLabelColor
        clockView.setAccessibilityElement(false)

        let displayTitle = RecentSearchHistory.truncatedDisplayTitle(query)
        removeButton.isHidden = true
        removeButton.toolTip = String(format: L("search.history.removeItem"), displayTitle)
        removeButton.setAccessibilityLabel(String(format: L("search.history.removeItem"), query))
        removeButton.target = self
        removeButton.action = #selector(removeButtonClicked)

        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.stringValue = query
        titleLabel.font = .systemFont(ofSize: 12, weight: .regular)
        titleLabel.textColor = .labelColor
        titleLabel.lineBreakMode = .byTruncatingMiddle
        titleLabel.maximumNumberOfLines = 1

        addSubview(clockView)
        addSubview(titleLabel)
        addSubview(removeButton)

        NSLayoutConstraint.activate([
            clockView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            clockView.centerYAnchor.constraint(equalTo: centerYAnchor),
            clockView.widthAnchor.constraint(equalToConstant: 12),
            clockView.heightAnchor.constraint(equalToConstant: 12),

            titleLabel.leadingAnchor.constraint(equalTo: clockView.trailingAnchor, constant: 6),
            titleLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -22),
            titleLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            titleLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 170),

            removeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -3),
            removeButton.topAnchor.constraint(equalTo: topAnchor, constant: 3),
            removeButton.widthAnchor.constraint(equalToConstant: 14),
            removeButton.heightAnchor.constraint(equalToConstant: 14),
        ])
    }

    @objc private func removeButtonClicked() {
        onRemove?(query)
    }

    override var fittingSize: NSSize {
        let labelWidth = min(ceil(titleLabel.intrinsicContentSize.width), 170)
        return NSSize(width: 10 + 12 + 6 + labelWidth + 22, height: 28)
    }
}

/// 纯 AppKit 自动换行流式布局容器，承载最近搜索胶囊在不同窗口宽度下的自然折行
final class FlowWrapView: NSView {
    var horizontalSpacing: CGFloat = 8
    var verticalSpacing: CGFloat = 8
    private var cachedHeight: CGFloat = 0

    override var isFlipped: Bool { true }

    override var intrinsicContentSize: NSSize {
        NSSize(width: NSView.noIntrinsicMetric, height: cachedHeight)
    }

    override func layout() {
        super.layout()
        recalculateLayout()
    }

    func recalculateLayout() {
        let availableWidth = bounds.width > 0 ? bounds.width : 560
        var cursorX: CGFloat = 0
        var cursorY: CGFloat = 0
        var rowHeight: CGFloat = 0

        for subview in subviews where !subview.isHidden {
            let size = subview.fittingSize
            let clampedWidth = min(size.width, availableWidth)
            if cursorX > 0 && cursorX + clampedWidth > availableWidth {
                cursorX = 0
                cursorY += rowHeight + verticalSpacing
                rowHeight = 0
            }
            subview.frame = NSRect(x: cursorX, y: cursorY, width: clampedWidth, height: size.height)
            cursorX += clampedWidth + horizontalSpacing
            rowHeight = max(rowHeight, size.height)
        }

        let totalHeight = subviews.contains(where: { !$0.isHidden }) ? (cursorY + rowHeight) : 0
        if abs(totalHeight - cachedHeight) > 0.5 {
            cachedHeight = totalHeight
            invalidateIntrinsicContentSize()
        }
    }
}

/// 无结果页的可点击行动建议卡片：图标底托 + 标题 + 说明，支持禁用态（例如模糊匹配已开启）
final class EmptyActionCardView: NSView {
    let normalSymbol: String
    let disabledSymbol: String?
    let titleKey: String
    let subtitleKey: String
    let disabledSubtitleKey: String?
    var onAction: (() -> Void)?

    private let iconWell = NSView()
    private let iconView = NSImageView()
    private let titleLabel = NSTextField(labelWithString: "")
    private let subtitleLabel = NSTextField(labelWithString: "")

    private var isHovered = false {
        didSet { needsDisplay = true }
    }
    private var isPressed = false {
        didSet { needsDisplay = true }
    }

    var isCardEnabled: Bool = true {
        didSet {
            if !isCardEnabled {
                isHovered = false
                isPressed = false
            }
            refreshContent()
            window?.invalidateCursorRects(for: self)
        }
    }

    init(
        symbol: String,
        disabledSymbol: String? = nil,
        titleKey: String,
        subtitleKey: String,
        disabledSubtitleKey: String? = nil
    ) {
        self.normalSymbol = symbol
        self.disabledSymbol = disabledSymbol
        self.titleKey = titleKey
        self.subtitleKey = subtitleKey
        self.disabledSubtitleKey = disabledSubtitleKey
        super.init(frame: .zero)
        setupView()
        refreshContent()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        updateAppearance()
    }

    private func updateAppearance() {
        guard let layer else { return }
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        layer.cornerRadius = 10
        layer.borderWidth = 1.0
        alphaValue = isCardEnabled ? 1.0 : 0.58

        if !isCardEnabled {
            layer.backgroundColor = (isDark
                ? NSColor.white.withAlphaComponent(0.03)
                : NSColor.labelColor.withAlphaComponent(0.025)).cgColor
            layer.borderColor = (isDark
                ? NSColor.white.withAlphaComponent(0.07)
                : NSColor.separatorColor.withAlphaComponent(0.35)).cgColor
            iconView.contentTintColor = .tertiaryLabelColor
        } else if isDark {
            if isPressed {
                layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.14).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.50).cgColor
            } else if isHovered {
                layer.backgroundColor = NSColor.white.withAlphaComponent(0.085).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.45).cgColor
            } else {
                layer.backgroundColor = NSColor.white.withAlphaComponent(0.048).cgColor
                layer.borderColor = NSColor.white.withAlphaComponent(0.10).cgColor
            }
            iconView.contentTintColor = isHovered ? .controlAccentColor : .secondaryLabelColor
        } else {
            if isPressed {
                layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.09).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.48).cgColor
            } else if isHovered {
                layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.04).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.40).cgColor
            } else {
                layer.backgroundColor = NSColor.controlBackgroundColor.cgColor
                layer.borderColor = NSColor.separatorColor.withAlphaComponent(0.55).cgColor
            }
            iconView.contentTintColor = isHovered ? .controlAccentColor : .secondaryLabelColor
        }

        iconWell.layer?.cornerRadius = 7
        iconWell.layer?.backgroundColor = NSColor.labelColor.withAlphaComponent(
            isDark ? (isHovered && isCardEnabled ? 0.09 : 0.06) : (isHovered && isCardEnabled ? 0.06 : 0.042)
        ).cgColor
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
        if isCardEnabled {
            addCursorRect(bounds, cursor: .pointingHand)
        }
    }

    override func mouseEntered(with event: NSEvent) {
        guard isCardEnabled else { return }
        isHovered = true
    }

    override func mouseExited(with event: NSEvent) {
        isHovered = false
        isPressed = false
    }

    override func mouseDown(with event: NSEvent) {
        guard isCardEnabled else { return }
        isPressed = true
    }

    override func mouseUp(with event: NSEvent) {
        let wasPressed = isPressed
        isPressed = false
        guard isCardEnabled, wasPressed else { return }
        let location = convert(event.locationInWindow, from: nil)
        if bounds.contains(location) {
            onAction?()
        }
    }

    func simulateClick() {
        guard isCardEnabled else { return }
        onAction?()
    }

    override func accessibilityPerformPress() -> Bool {
        guard isCardEnabled else { return false }
        onAction?()
        return true
    }

    func refreshContent() {
        let title = L(titleKey)
        let activeSubtitleKey = (!isCardEnabled && disabledSubtitleKey != nil) ? disabledSubtitleKey! : subtitleKey
        let subtitle = L(activeSubtitleKey)
        titleLabel.stringValue = title
        subtitleLabel.stringValue = subtitle

        let symbolName = (!isCardEnabled && disabledSymbol != nil) ? disabledSymbol! : normalSymbol
        let config = NSImage.SymbolConfiguration(pointSize: 14, weight: .regular)
        iconView.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(config)

        setAccessibilityEnabled(isCardEnabled)
        setAccessibilityLabel("\(title), \(subtitle)")
        needsDisplay = true
    }

    private func setupView() {
        wantsLayer = true
        translatesAutoresizingMaskIntoConstraints = false
        setAccessibilityElement(true)
        setAccessibilityRole(.button)

        iconWell.wantsLayer = true
        iconWell.translatesAutoresizingMaskIntoConstraints = false
        iconWell.setAccessibilityElement(false)

        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.imageScaling = .scaleProportionallyDown
        iconView.setAccessibilityElement(false)
        iconWell.addSubview(iconView)

        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.font = .systemFont(ofSize: 12.5, weight: .medium)
        titleLabel.textColor = .labelColor
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.maximumNumberOfLines = 1

        subtitleLabel.translatesAutoresizingMaskIntoConstraints = false
        subtitleLabel.font = .systemFont(ofSize: 11, weight: .regular)
        subtitleLabel.textColor = .secondaryLabelColor
        subtitleLabel.lineBreakMode = .byTruncatingTail
        subtitleLabel.maximumNumberOfLines = 1

        let textStack = NSStackView(views: [titleLabel, subtitleLabel])
        textStack.translatesAutoresizingMaskIntoConstraints = false
        textStack.orientation = .vertical
        textStack.alignment = .leading
        textStack.spacing = 2

        addSubview(iconWell)
        addSubview(textStack)

        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: 58),
            iconWell.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            iconWell.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconWell.widthAnchor.constraint(equalToConstant: 32),
            iconWell.heightAnchor.constraint(equalToConstant: 32),
            iconView.centerXAnchor.constraint(equalTo: iconWell.centerXAnchor),
            iconView.centerYAnchor.constraint(equalTo: iconWell.centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 16),
            iconView.heightAnchor.constraint(equalToConstant: 16),
            textStack.leadingAnchor.constraint(equalTo: iconWell.trailingAnchor, constant: 10),
            textStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            textStack.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }
}

/// 底部状态栏微反馈轻量气泡视图：展示后台扫描提示文案与独立旋转微动效
final class StatusFeedbackCapsuleView: NSView {
    let label = NSTextField(labelWithString: "")
    let iconContainer = SearchResultsCenterSpinContainerView()
    let iconView = NSImageView()
    var onClick: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupView()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setupView()
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer = layer else { return }
        layer.cornerRadius = 5
        layer.borderWidth = 1.0
        layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.32).cgColor
        layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.14).cgColor
    }

    override func resetCursorRects() {
        super.resetCursorRects()
        addCursorRect(bounds, cursor: .pointingHand)
    }

    override func mouseDown(with event: NSEvent) {
        onClick?()
    }

    private func setupView() {
        wantsLayer = true
        translatesAutoresizingMaskIntoConstraints = false

        layer?.cornerRadius = 5
        layer?.borderWidth = 1.0
        layer?.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.32).cgColor
        layer?.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.14).cgColor

        label.translatesAutoresizingMaskIntoConstraints = false
        label.font = .systemFont(ofSize: 11, weight: .medium)
        label.textColor = .controlAccentColor
        label.alignment = .right
        addSubview(label)

        iconContainer.translatesAutoresizingMaskIntoConstraints = false
        addSubview(iconContainer)

        iconView.translatesAutoresizingMaskIntoConstraints = true
        iconView.frame = NSRect(x: 0, y: 0, width: 12, height: 12)
        iconView.wantsLayer = true
        let iconConfig = NSImage.SymbolConfiguration(pointSize: 11, weight: .medium)
        iconView.image = NSImage(
            systemSymbolName: "arrow.triangle.2.circlepath",
            accessibilityDescription: nil
        )?.withSymbolConfiguration(iconConfig) ?? NSImage(systemSymbolName: "arrow.clockwise", accessibilityDescription: nil)
        iconView.contentTintColor = .controlAccentColor
        iconContainer.addSubview(iconView)

        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 7),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),

            iconContainer.leadingAnchor.constraint(equalTo: label.trailingAnchor, constant: 5),
            iconContainer.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -7),
            iconContainer.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconContainer.widthAnchor.constraint(equalToConstant: 12),
            iconContainer.heightAnchor.constraint(equalToConstant: 12),

            heightAnchor.constraint(equalToConstant: 20),
        ])
    }

    var isSpinning: Bool {
        iconView.layer?.animation(forKey: "spin") != nil
    }

    func startSpin() {
        iconView.layer?.addInfiniteSpin()
    }

    func stopSpin() {
        iconView.layer?.removeAnimation(forKey: "spin")
    }

    func pulse() {
        guard let layer = layer else { return }
        layer.removeAnimation(forKey: "capsulePulse")
        let pop = CASpringAnimation(keyPath: "transform.scale")
        pop.fromValue = 0.92
        pop.toValue = 1.0
        pop.damping = 12
        pop.stiffness = 260
        pop.duration = pop.settlingDuration
        layer.add(pop, forKey: "capsulePulse")
    }
}

extension CALayer {
    /// 追加匀速无限旋转；自适应 AppKit 默认 (0, 0) 锚点与居中 (0.5, 0.5) 锚点，确保绝对绕几何中心原位旋转规避漂移
    func addInfiniteSpin() {
        let anim = CAKeyframeAnimation(keyPath: "transform")
        let w = bounds.width > 0 ? bounds.width : 20.0
        let h = bounds.height > 0 ? bounds.height : 20.0
        let cx = w * (0.5 - anchorPoint.x)
        let cy = h * (0.5 - anchorPoint.y)

        func makeTransform(angle: CGFloat) -> CATransform3D {
            var t = CATransform3DMakeTranslation(cx, cy, 0)
            t = CATransform3DRotate(t, angle, 0, 0, 1)
            t = CATransform3DTranslate(t, -cx, -cy, 0)
            return t
        }

        anim.values = [
            NSValue(caTransform3D: makeTransform(angle: 0)),
            NSValue(caTransform3D: makeTransform(angle: -CGFloat.pi * 0.5)),
            NSValue(caTransform3D: makeTransform(angle: -CGFloat.pi)),
            NSValue(caTransform3D: makeTransform(angle: -CGFloat.pi * 1.5)),
            NSValue(caTransform3D: makeTransform(angle: -CGFloat.pi * 2)),
        ]
        anim.keyTimes = [0, 0.25, 0.5, 0.75, 1.0]
        anim.duration = 1.0
        anim.repeatCount = .infinity
        anim.timingFunction = CAMediaTimingFunction(name: .linear)
        anim.isRemovedOnCompletion = false
        add(anim, forKey: "spin")
    }
}

