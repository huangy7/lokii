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
        layer.cornerRadius = 22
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
            widthAnchor.constraint(equalToConstant: 44),
            heightAnchor.constraint(equalToConstant: 44),
            imageView.centerXAnchor.constraint(equalTo: centerXAnchor),
            imageView.centerYAnchor.constraint(equalTo: centerYAnchor),
            imageView.widthAnchor.constraint(equalToConstant: 21),
            imageView.heightAnchor.constraint(equalToConstant: 21),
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

/// 纯 AppKit 自动换行流式布局容器，承载胶囊在不同窗口宽度下的自然折行（支持 maxLines 限制最大行数并自动隐藏溢出项）
final class FlowWrapView: NSView {
    var horizontalSpacing: CGFloat = 8
    var verticalSpacing: CGFloat = 8
    var maxLines: Int? = nil
    private var cachedHeight: CGFloat = 0
    private var overflowHiddenViews: Set<ObjectIdentifier> = []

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
        let liveIds = Set(subviews.map { ObjectIdentifier($0) })
        overflowHiddenViews.formIntersection(liveIds)

        var cursorX: CGFloat = 0
        var cursorY: CGFloat = 0
        var rowHeight: CGFloat = 0
        var currentLine = 0
        var reachedLineLimit = false
        var hasVisibleItem = false

        for subview in subviews {
            let oid = ObjectIdentifier(subview)
            let isEligible = !subview.isHidden || overflowHiddenViews.contains(oid)
            guard isEligible else { continue }

            if reachedLineLimit {
                subview.isHidden = true
                overflowHiddenViews.insert(oid)
                continue
            }

            let size = subview.fittingSize
            let clampedWidth = min(size.width, availableWidth)
            if cursorX > 0 && cursorX + clampedWidth > availableWidth {
                if let maxLines, currentLine + 1 >= maxLines {
                    reachedLineLimit = true
                    subview.isHidden = true
                    overflowHiddenViews.insert(oid)
                    continue
                }
                currentLine += 1
                cursorX = 0
                cursorY += rowHeight + verticalSpacing
                rowHeight = 0
            }

            if overflowHiddenViews.remove(oid) != nil {
                subview.isHidden = false
            }
            subview.frame = NSRect(x: cursorX, y: cursorY, width: clampedWidth, height: size.height)
            cursorX += clampedWidth + horizontalSpacing
            rowHeight = max(rowHeight, size.height)
            hasVisibleItem = true
        }

        let totalHeight = hasVisibleItem ? (cursorY + rowHeight) : 0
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
    var overrideSymbol: String?
    var overrideTitle: String?
    var overrideSubtitle: String?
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
        let title = overrideTitle ?? L(titleKey)
        let activeSubtitleKey = (!isCardEnabled && disabledSubtitleKey != nil) ? disabledSubtitleKey! : subtitleKey
        let subtitle = overrideSubtitle ?? L(activeSubtitleKey)
        titleLabel.stringValue = title
        subtitleLabel.stringValue = subtitle

        let symbolName = overrideSymbol ?? ((!isCardEnabled && disabledSymbol != nil) ? disabledSymbol! : normalSymbol)
        let config = NSImage.SymbolConfiguration(pointSize: 14, weight: .regular)
        iconView.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(config)

        toolTip = "\(title) — \(subtitle)"
        setAccessibilityEnabled(isCardEnabled)
        setAccessibilityLabel("\(title), \(subtitle)")
        needsDisplay = true
    }

    private func setupView() {
        wantsLayer = true
        translatesAutoresizingMaskIntoConstraints = false
        setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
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
        titleLabel.cell?.wraps = false
        titleLabel.cell?.isScrollable = false
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        subtitleLabel.translatesAutoresizingMaskIntoConstraints = false
        subtitleLabel.font = .systemFont(ofSize: 11, weight: .regular)
        subtitleLabel.textColor = .secondaryLabelColor
        subtitleLabel.lineBreakMode = .byTruncatingTail
        subtitleLabel.maximumNumberOfLines = 1
        subtitleLabel.cell?.wraps = false
        subtitleLabel.cell?.isScrollable = false
        subtitleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        let textStack = NSStackView(views: [titleLabel, subtitleLabel])
        textStack.translatesAutoresizingMaskIntoConstraints = false
        textStack.orientation = .vertical
        textStack.alignment = .leading
        textStack.spacing = 2
        textStack.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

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
    var isInteractive: Bool = true {
        didSet {
            guard isInteractive != oldValue else { return }
            window?.invalidateCursorRects(for: self)
        }
    }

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
        if isInteractive {
            addCursorRect(bounds, cursor: .pointingHand)
        }
    }

    override func mouseDown(with event: NSEvent) {
        guard isInteractive else { return }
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

/// 首页外置卷胶囊状态模型
enum IdleVolumeChipStatus: Equatable {
    case online(entryCount: UInt64)
    case syncing(scannedCount: UInt64)
    case offline(entryCount: UInt64)
    case needsConfirmation
    case unindexed

    var sortPriority: Int {
        switch self {
        case .online, .syncing, .needsConfirmation:
            return 0
        case .offline:
            return 1
        case .unindexed:
            return 2
        }
    }

    var shortStatusText: String? {
        switch self {
        case .online:
            return nil
        case .syncing:
            return L("search.empty.idle.volumes.syncing")
        case .offline:
            return L("search.empty.idle.volumes.offline")
        case .needsConfirmation:
            return L("search.empty.idle.volumes.needsConfirm")
        case .unindexed:
            return L("search.empty.idle.volumes.unindexed")
        }
    }
}

/// 首页外置卷胶囊数据项
struct IdleVolumeChipItem: Equatable {
    let id: String
    let displayName: String
    let targetPath: String
    let kind: String
    let status: IdleVolumeChipStatus
    /// 关联的稳定卷分片标识；未索引卷为 `nil`，点击时据此走结构化位置路由而非拼接查询文本
    let volumeId: String?

    init(
        id: String,
        displayName: String,
        targetPath: String,
        kind: String,
        status: IdleVolumeChipStatus,
        volumeId: String? = nil
    ) {
        self.id = id
        self.displayName = displayName
        self.targetPath = targetPath
        self.kind = kind
        self.status = status
        self.volumeId = volumeId
    }
}

/// 首页（空搜索态）外置卷轻量状态胶囊：沿用「最近搜索」胶囊视觉语言，展示在线/同步/离线/待确认/未索引态
final class IdleVolumeChipView: NSView {
    let item: IdleVolumeChipItem
    var onClick: ((IdleVolumeChipItem) -> Void)?

    private let dotView = NSView()
    private let plusIconView = NSImageView()
    private let driveIconView = NSImageView()
    private let nameLabel = NSTextField(labelWithString: "")
    private let statusLabel = NSTextField(labelWithString: "")

    private var isHovered = false {
        didSet { needsDisplay = true }
    }
    private var isPressed = false {
        didSet { needsDisplay = true }
    }

    private var isUnindexed: Bool {
        if case .unindexed = item.status { return true }
        return false
    }

    private var isOffline: Bool {
        if case .offline = item.status { return true }
        return false
    }

    init(item: IdleVolumeChipItem) {
        self.item = item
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
        alphaValue = isOffline ? 0.72 : 1.0

        effectiveAppearance.performAsCurrentDrawingAppearance {
            if isDark {
                let bgAlpha: CGFloat = isPressed ? 0.12 : (isHovered ? 0.085 : 0.048)
                layer.backgroundColor = NSColor.white.withAlphaComponent(bgAlpha).cgColor
                if isHovered {
                    layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.48).cgColor
                } else if isUnindexed {
                    layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.32).cgColor
                } else {
                    layer.borderColor = NSColor.white.withAlphaComponent(0.10).cgColor
                }
            } else {
                if isPressed {
                    layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.08).cgColor
                } else if isHovered {
                    layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.04).cgColor
                } else {
                    layer.backgroundColor = NSColor.controlBackgroundColor.cgColor
                }
                if isHovered {
                    layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.45).cgColor
                } else if isUnindexed {
                    layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.32).cgColor
                } else {
                    layer.borderColor = NSColor.separatorColor.withAlphaComponent(0.55).cgColor
                }
            }

            dotView.layer?.cornerRadius = 3
            switch item.status {
            case .online:
                dotView.layer?.backgroundColor = NSColor.systemGreen.cgColor
            case .syncing:
                dotView.layer?.backgroundColor = NSColor.controlAccentColor.cgColor
            case .needsConfirmation:
                dotView.layer?.backgroundColor = NSColor.systemOrange.cgColor
            case .offline:
                dotView.layer?.backgroundColor = NSColor.tertiaryLabelColor.cgColor
            case .unindexed:
                break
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
        let location = convert(event.locationInWindow, from: nil)
        guard bounds.contains(location) else { return }
        isPressed = true
    }

    override func mouseUp(with event: NSEvent) {
        let wasPressed = isPressed
        isPressed = false
        guard wasPressed else { return }
        let location = convert(event.locationInWindow, from: nil)
        if bounds.contains(location) {
            onClick?(item)
        }
    }

    func simulateClick() {
        onClick?(item)
    }

    override func accessibilityPerformPress() -> Bool {
        onClick?(item)
        return true
    }

    private func formattedCount(_ count: UInt64) -> String {
        NumberFormatter.localizedString(from: NSNumber(value: count), number: .decimal)
    }

    private func resolvedToolTip() -> String {
        switch item.status {
        case .online(let count):
            return String(format: L("search.empty.idle.volumes.tip.online"), item.targetPath, formattedCount(count))
        case .offline(let count):
            return String(format: L("search.empty.idle.volumes.tip.offline"), item.targetPath, formattedCount(count))
        case .syncing(let scanned):
            return String(format: L("search.empty.idle.volumes.tip.syncing"), item.targetPath, formattedCount(scanned))
        case .needsConfirmation:
            return String(format: L("search.empty.idle.volumes.tip.needsConfirm"), item.targetPath)
        case .unindexed:
            return String(format: L("search.empty.idle.volumes.tip.unindexed"), item.targetPath)
        }
    }

    private func setupView() {
        wantsLayer = true
        // 由 FlowWrapView 直接基于 frame 自动折行排布
        translatesAutoresizingMaskIntoConstraints = true
        let tip = resolvedToolTip()
        toolTip = tip
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityLabel(
            item.status.shortStatusText.map { "\(item.displayName), \($0)" } ?? item.displayName
        )

        let indicatorView: NSView
        if isUnindexed {
            let plusConfig = NSImage.SymbolConfiguration(pointSize: 10.5, weight: .medium)
            plusIconView.translatesAutoresizingMaskIntoConstraints = false
            plusIconView.image = NSImage(systemSymbolName: "plus.circle", accessibilityDescription: nil)?
                .withSymbolConfiguration(plusConfig)
            plusIconView.contentTintColor = .controlAccentColor
            plusIconView.setAccessibilityElement(false)
            indicatorView = plusIconView
        } else {
            dotView.wantsLayer = true
            dotView.translatesAutoresizingMaskIntoConstraints = false
            dotView.setAccessibilityElement(false)
            indicatorView = dotView
        }

        let symbolName = item.kind == "network"
            ? "externaldrive.connected.to.line.below"
            : "externaldrive"
        let driveConfig = NSImage.SymbolConfiguration(pointSize: 11, weight: .regular)
        driveIconView.translatesAutoresizingMaskIntoConstraints = false
        driveIconView.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(driveConfig)
        driveIconView.contentTintColor = isUnindexed ? .controlAccentColor : .secondaryLabelColor
        driveIconView.setAccessibilityElement(false)

        nameLabel.translatesAutoresizingMaskIntoConstraints = false
        nameLabel.stringValue = item.displayName
        nameLabel.font = .systemFont(ofSize: 12, weight: .regular)
        nameLabel.textColor = .labelColor
        nameLabel.lineBreakMode = .byTruncatingMiddle
        nameLabel.maximumNumberOfLines = 1
        nameLabel.cell?.wraps = false
        nameLabel.cell?.isScrollable = false

        addSubview(indicatorView)
        addSubview(driveIconView)
        addSubview(nameLabel)

        let indicatorSize: CGFloat = isUnindexed ? 11 : 6
        var constraints: [NSLayoutConstraint] = [
            indicatorView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            indicatorView.centerYAnchor.constraint(equalTo: centerYAnchor),
            indicatorView.widthAnchor.constraint(equalToConstant: indicatorSize),
            indicatorView.heightAnchor.constraint(equalToConstant: indicatorSize),

            driveIconView.leadingAnchor.constraint(equalTo: indicatorView.trailingAnchor, constant: 5),
            driveIconView.centerYAnchor.constraint(equalTo: centerYAnchor),
            driveIconView.widthAnchor.constraint(equalToConstant: 12),
            driveIconView.heightAnchor.constraint(equalToConstant: 12),

            nameLabel.leadingAnchor.constraint(equalTo: driveIconView.trailingAnchor, constant: 5),
            nameLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            nameLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 140),
        ]

        if let statusText = item.status.shortStatusText, !statusText.isEmpty {
            statusLabel.translatesAutoresizingMaskIntoConstraints = false
            statusLabel.stringValue = statusText
            statusLabel.font = .systemFont(ofSize: 11, weight: .regular)
            statusLabel.textColor = .secondaryLabelColor
            statusLabel.lineBreakMode = .byTruncatingTail
            statusLabel.maximumNumberOfLines = 1
            statusLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
            statusLabel.setContentHuggingPriority(.required, for: .horizontal)
            addSubview(statusLabel)
            constraints.append(contentsOf: [
                statusLabel.leadingAnchor.constraint(equalTo: nameLabel.trailingAnchor, constant: 5),
                statusLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
                statusLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            ])
        } else {
            constraints.append(
                nameLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10)
            )
        }

        NSLayoutConstraint.activate(constraints)
    }

    override var fittingSize: NSSize {
        let indicatorWidth: CGFloat = isUnindexed ? 11 : 6
        let nameWidth = min(ceil(nameLabel.intrinsicContentSize.width), 140)
        let statusWidth: CGFloat
        if item.status.shortStatusText != nil {
            statusWidth = 5 + ceil(statusLabel.intrinsicContentSize.width)
        } else {
            statusWidth = 0
        }
        return NSSize(width: 10 + indicatorWidth + 5 + 12 + 5 + nameWidth + statusWidth + 10, height: 28)
    }
}

/// 顶左坐标系的空态滚动文档容器：确保内容高度超出视口时从顶部向下自然排布并支持纵向滚动
final class FlippedEmptyStateDocumentView: NSView {
    override var isFlipped: Bool { true }
}

/// 透明无边框空态滚动容器：大窗口下内容垂直居中且无滚动条，小窗口下严格裁剪在正文区内平滑滚动，永不侵入顶部搜索栏与底栏
final class EmptyStateScrollView: NSScrollView {
    let documentContainer = FlippedEmptyStateDocumentView()
    weak var contentStackView: NSView?
    private var isSyncingDocumentFrame = false

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupView()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setupView()
    }

    private func setupView() {
        translatesAutoresizingMaskIntoConstraints = false
        drawsBackground = false
        borderType = .noBorder
        hasVerticalScroller = true
        hasHorizontalScroller = false
        autohidesScrollers = true
        scrollerStyle = .overlay
        automaticallyAdjustsContentInsets = false
        contentInsets = NSEdgeInsetsZero

        documentContainer.translatesAutoresizingMaskIntoConstraints = true
        documentContainer.frame = NSRect(x: 0, y: 0, width: 640, height: 480)
        documentView = documentContainer
    }

    override func layout() {
        super.layout()
        syncDocumentFrame()
    }

    func syncDocumentFrame() {
        guard !isSyncingDocumentFrame else { return }
        let viewport = contentView.bounds.size
        guard viewport.width > 0, viewport.height > 0 else { return }

        isSyncingDocumentFrame = true
        defer { isSyncingDocumentFrame = false }

        if abs(documentContainer.frame.width - viewport.width) > 0.5 {
            documentContainer.frame.size.width = viewport.width
        }
        documentContainer.layoutSubtreeIfNeeded()

        let measuredHeight = contentStackView.map { ceil($0.fittingSize.height) } ?? 0
        let contentHeight = measuredHeight > 0 ? (measuredHeight + 32) : 0
        let targetHeight = max(viewport.height, contentHeight)

        if abs(documentContainer.frame.width - viewport.width) > 0.5
            || abs(documentContainer.frame.height - targetHeight) > 0.5 {
            documentContainer.frame = NSRect(x: 0, y: 0, width: viewport.width, height: targetHeight)
            documentContainer.layoutSubtreeIfNeeded()
        }

        if contentHeight <= viewport.height + 0.5 && contentView.bounds.origin != .zero {
            contentView.scroll(to: .zero)
            reflectScrolledClipView(contentView)
        }
    }
}

