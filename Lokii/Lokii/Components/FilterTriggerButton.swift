import AppKit

/// 点击透传的堆栈容器，承载过滤图标与计数标签而不拦截按钮鼠标事件。
final class FilterTriggerContentStack: NSStackView {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

/// 镶嵌于搜索框右侧的内联过滤触发按钮。
/// 核心设计：
/// 1. 锁定固定几何尺寸（由调用方约束控制，默认固有尺寸 38 x 22pt），彻底消除激活数字角标出现/消失时引发的工具栏重排与浮层定位漂移；
/// 2. 自绘轻量级悬停与激活态圆角胶囊底衬，不产生冗余系统级双层套环。
final class FilterTriggerButton: NSButton {
    override var acceptsFirstResponder: Bool { false }
    override var canBecomeKeyView: Bool { false }
    override var needsPanelToBecomeKey: Bool { false }

    var activeCount: Int = 0 {
        didSet {
            if oldValue != activeCount {
                updateContentAppearance()
            }
        }
    }

    override var isHighlighted: Bool {
        didSet {
            if oldValue != isHighlighted {
                updateContentAppearance()
            }
        }
    }

    private var isHovered: Bool = false {
        didSet {
            if oldValue != isHovered {
                updateContentAppearance()
            }
        }
    }

    private let contentStack = FilterTriggerContentStack()
    private let iconView = NSImageView()
    private let countLabel = NSTextField(labelWithString: "")
    private var trackingAreaRef: NSTrackingArea?
    private var shortcutObserver: NSObjectProtocol?

    override var intrinsicContentSize: NSSize {
        NSSize(width: 38, height: 22)
    }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupContentViews()
        shortcutObserver = NotificationCenter.default.addObserver(
            forName: .lokiiSearchShortcutsDidChange,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.updateTooltipAndAccessibility()
        }
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setupContentViews()
        shortcutObserver = NotificationCenter.default.addObserver(
            forName: .lokiiSearchShortcutsDidChange,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.updateTooltipAndAccessibility()
        }
    }

    deinit {
        if let shortcutObserver {
            NotificationCenter.default.removeObserver(shortcutObserver)
        }
    }

    func apply(filterState: FilterState) {
        let count = filterState.activeCount
        activeCount = count
        state = count > 0 ? .on : .off
        updateTooltipAndAccessibility()
    }

    func updateTooltipAndAccessibility() {
        let shortcutText = MainActor.assumeIsolated {
            SearchShortcutStore.shared.shortcut(for: .toggleFilterPanel)
                .map { SearchShortcutStore.formattedSymbolString(for: $0) }
        }
        let tooltip: String
        if activeCount > 0 {
            if let shortcutText {
                tooltip = String(format: L("filter.button.tooltip.active.withShortcut"), activeCount, shortcutText)
            } else {
                tooltip = String(format: L("filter.button.tooltip.active.noShortcut"), activeCount)
            }
        } else {
            if let shortcutText {
                tooltip = String(format: L("filter.button.tooltip.withShortcut"), shortcutText)
            } else {
                tooltip = L("filter.button.tooltip.noShortcut")
            }
        }
        toolTip = tooltip
        setAccessibilityLabel(tooltip)
        updateContentAppearance()
    }

    private func setupContentViews() {
        isBordered = false
        focusRingType = .none
        refusesFirstResponder = true

        contentStack.translatesAutoresizingMaskIntoConstraints = false
        contentStack.orientation = .horizontal
        contentStack.alignment = .centerY
        contentStack.spacing = 3

        iconView.imageScaling = .scaleNone
        countLabel.font = .monospacedDigitSystemFont(ofSize: 11, weight: .semibold)
        countLabel.isEditable = false
        countLabel.isSelectable = false
        countLabel.isBezeled = false
        countLabel.drawsBackground = false

        contentStack.addArrangedSubview(iconView)
        contentStack.addArrangedSubview(countLabel)
        addSubview(contentStack)

        NSLayoutConstraint.activate([
            contentStack.centerXAnchor.constraint(equalTo: centerXAnchor),
            contentStack.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])

        updateTooltipAndAccessibility()
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateContentAppearance()
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingAreaRef {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingAreaRef = area
    }

    override func mouseEntered(with event: NSEvent) {
        super.mouseEntered(with: event)
        isHovered = true
    }

    override func mouseExited(with event: NSEvent) {
        super.mouseExited(with: event)
        isHovered = false
    }

    private func updateContentAppearance() {
        let isActive = activeCount > 0
        let fgColor: NSColor = isActive ? .controlAccentColor : (isHovered ? .labelColor : .secondaryLabelColor)
        let symbolConfig = NSImage.SymbolConfiguration(pointSize: 11.5, weight: isActive ? .semibold : .medium)
        iconView.image = NSImage(
            systemSymbolName: "line.3.horizontal.decrease",
            accessibilityDescription: L("filter.title")
        )?.withSymbolConfiguration(symbolConfig)
        iconView.contentTintColor = fgColor
        countLabel.stringValue = isActive ? "\(activeCount)" : ""
        countLabel.textColor = fgColor
        countLabel.isHidden = !isActive
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        let isActive = activeCount > 0
        let isPressed = isHighlighted

        // 仅自绘轻量级悬停或激活态圆角微胶囊底衬，图标与计数由原生子视图渲染
        let pillRect = bounds.insetBy(dx: 1, dy: 1)
        let pillPath = NSBezierPath(roundedRect: pillRect, xRadius: 6, yRadius: 6)

        if isActive {
            let alpha: CGFloat = isPressed ? 0.22 : (isHovered ? 0.17 : 0.12)
            NSColor.controlAccentColor.withAlphaComponent(alpha).setFill()
            pillPath.fill()
        } else if isPressed {
            NSColor.labelColor.withAlphaComponent(0.10).setFill()
            pillPath.fill()
        } else if isHovered {
            NSColor.labelColor.withAlphaComponent(0.06).setFill()
            pillPath.fill()
        }
    }
}
