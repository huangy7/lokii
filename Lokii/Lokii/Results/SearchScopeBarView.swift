import AppKit

/// 点击时不抢占搜索输入框焦点的辅助条按钮，确保用户调整范围或加载更多后仍可连续键入。
final class NonActivatingBarButton: NSButton {
    override var acceptsFirstResponder: Bool { false }

    override func resetCursorRects() {
        super.resetCursorRects()
        if isEnabled {
            addCursorRect(bounds, cursor: .pointingHand)
        }
    }
}

/// 范围条内可点击层级片段按钮，直接携带点击目标以区分位置根与已聚焦子树根。
private final class ScopeSegmentButton: NSButton {
    let targetSegment: SearchScopeBarView.ClickTarget

    init(target: SearchScopeBarView.ClickTarget) {
        self.targetSegment = target
        super.init(frame: .zero)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var acceptsFirstResponder: Bool { false }

    override func resetCursorRects() {
        super.resetCursorRects()
        if isEnabled {
            addCursorRect(bounds, cursor: .pointingHand)
        }
    }
}

/// 底栏内联「加载更多」胶囊按钮：在 28 pt 底栏内以紧凑胶囊呈现增量探测状态与上限提示。
final class LoadMorePillButton: NSButton {
    enum VisualStyle: Equatable {
        case action
        case loading
        case capReached
    }

    var visualStyle: VisualStyle = .action {
        didSet {
            if oldValue != visualStyle {
                needsDisplay = true
                window?.invalidateCursorRects(for: self)
            }
        }
    }

    override var acceptsFirstResponder: Bool { false }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        isBordered = false
        focusRingType = .none
        refusesFirstResponder = true
        setButtonType(.momentaryChange)
        font = .systemFont(ofSize: 11, weight: .medium)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        layer.cornerRadius = 9.5
        layer.borderWidth = 1.0
        effectiveAppearance.performAsCurrentDrawingAppearance {
            switch visualStyle {
            case .action, .loading:
                layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.14).cgColor
                layer.borderColor = NSColor.controlAccentColor.withAlphaComponent(0.36).cgColor
            case .capReached:
                layer.backgroundColor = NSColor.labelColor.withAlphaComponent(0.06).cgColor
                layer.borderColor = NSColor.separatorColor.withAlphaComponent(0.50).cgColor
            }
        }
    }

    override func resetCursorRects() {
        super.resetCursorRects()
        if isEnabled && visualStyle == .action {
            addCursorRect(bounds, cursor: .pointingHand)
        }
    }

    override var fittingSize: NSSize {
        let measuredTitle = (attributedTitle.length > 0 ? attributedTitle.size().width : (title as NSString).size(withAttributes: [.font: font ?? .systemFont(ofSize: 11, weight: .medium)]).width)
        return NSSize(width: ceil(measuredTitle) + 16, height: 19)
    }

    func applyContent(title: String, style: VisualStyle, toolTip: String?) {
        self.visualStyle = style
        self.title = title
        self.toolTip = toolTip
        self.setAccessibilityLabel(title)
        let color: NSColor
        switch style {
        case .action:
            color = .controlAccentColor
            isEnabled = true
            alphaValue = 1.0
        case .loading:
            color = .controlAccentColor
            isEnabled = false
            alphaValue = 0.65
        case .capReached:
            color = .secondaryLabelColor
            isEnabled = false
            alphaValue = 0.90
        }
        attributedTitle = NSAttributedString(
            string: title,
            attributes: [
                .font: font ?? .systemFont(ofSize: 11, weight: .medium),
                .foregroundColor: color,
            ]
        )
    }
}

/// 标准窗口结果列表上方的可折叠范围条（28 pt）：
/// 在侧边栏收起或深度钻取时持续回显当前生效的位置/聚焦根/子目录层级，并提供展开子目录、写入行内 `in:` 与一键清除操作。
/// 内容锚定在底部边缘并开启裁剪，确保折叠动画期间自下而上平滑收起而不发生纵向挤压。
final class SearchScopeBarView: NSView {
    static let barHeight: CGFloat = 28

    enum ClickTarget: Equatable {
        case locationRoot
        case focusedRoot
    }

    var onSelectSegment: ((ClickTarget) -> Void)?
    var onExpandSubtree: (() -> Void)?
    var onConvertToQuery: (() -> Void)?
    var onClearScope: (() -> Void)?

    private(set) var currentScope: SearchScope = .all
    private(set) var currentIsOffline: Bool = false
    private(set) var currentCanExpandSubtree: Bool = false

    var isScopeVisible: Bool {
        !currentScope.isUnconstrained
    }

    private let contentStack = NSStackView()
    let prefixLabel = NSTextField(labelWithString: "")
    let scopeIconView = NSImageView()
    let breadcrumbStack = NSStackView()
    let offlineBadgeContainer = NSView()
    let offlineBadgeLabel = NSTextField(labelWithString: "")
    let expandSubtreeButton: NSButton = NonActivatingBarButton()
    let convertToQueryButton: NSButton = NonActivatingBarButton()
    let clearButton: NSButton = NonActivatingBarButton()
    private let separator = NSBox()

    private(set) var segmentButtons: [(target: ClickTarget, button: NSButton)] = []
    private(set) var trailingSegmentLabel: NSTextField?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setup()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
            offlineBadgeContainer.layer?.backgroundColor = NSColor.labelColor.withAlphaComponent(0.065).cgColor
            offlineBadgeContainer.layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.45).cgColor
        }
    }

    func update(scope: SearchScope, isOffline: Bool, canExpandSubtree: Bool) {
        currentScope = scope
        currentIsOffline = isOffline
        currentCanExpandSubtree = canExpandSubtree
        render()
    }

    func refreshLocalization() {
        render()
    }

    private func setup() {
        wantsLayer = true
        layer?.masksToBounds = true

        contentStack.translatesAutoresizingMaskIntoConstraints = false
        contentStack.orientation = .horizontal
        contentStack.alignment = .centerY
        contentStack.distribution = .fill
        contentStack.spacing = 6
        addSubview(contentStack)

        prefixLabel.font = .systemFont(ofSize: 11.5, weight: .regular)
        prefixLabel.textColor = .secondaryLabelColor
        prefixLabel.setContentHuggingPriority(.required, for: .horizontal)
        prefixLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        scopeIconView.setContentHuggingPriority(.required, for: .horizontal)
        scopeIconView.setContentCompressionResistancePriority(.required, for: .horizontal)
        scopeIconView.contentTintColor = .secondaryLabelColor
        scopeIconView.setAccessibilityElement(false)

        breadcrumbStack.orientation = .horizontal
        breadcrumbStack.alignment = .centerY
        breadcrumbStack.spacing = 3
        breadcrumbStack.setContentHuggingPriority(.defaultLow, for: .horizontal)
        breadcrumbStack.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        offlineBadgeContainer.wantsLayer = true
        offlineBadgeContainer.layer?.cornerRadius = 4
        offlineBadgeContainer.layer?.borderWidth = 0.5
        offlineBadgeContainer.setContentHuggingPriority(.required, for: .horizontal)
        offlineBadgeContainer.setContentCompressionResistancePriority(.required, for: .horizontal)

        offlineBadgeLabel.translatesAutoresizingMaskIntoConstraints = false
        offlineBadgeLabel.font = .systemFont(ofSize: 10.5, weight: .medium)
        offlineBadgeLabel.textColor = .secondaryLabelColor
        offlineBadgeContainer.addSubview(offlineBadgeLabel)
        NSLayoutConstraint.activate([
            offlineBadgeLabel.leadingAnchor.constraint(equalTo: offlineBadgeContainer.leadingAnchor, constant: 5),
            offlineBadgeLabel.trailingAnchor.constraint(equalTo: offlineBadgeContainer.trailingAnchor, constant: -5),
            offlineBadgeLabel.topAnchor.constraint(equalTo: offlineBadgeContainer.topAnchor, constant: 1.5),
            offlineBadgeLabel.bottomAnchor.constraint(equalTo: offlineBadgeContainer.bottomAnchor, constant: -1.5),
        ])

        let spacer = NSView()
        spacer.setContentHuggingPriority(.init(1), for: .horizontal)
        spacer.setContentCompressionResistancePriority(.init(1), for: .horizontal)

        configureActionButton(expandSubtreeButton, tint: .controlAccentColor, action: #selector(expandSubtreeClicked))
        configureActionButton(convertToQueryButton, tint: .secondaryLabelColor, action: #selector(convertToQueryClicked))

        clearButton.isBordered = false
        clearButton.refusesFirstResponder = true
        clearButton.focusRingType = .none
        clearButton.imagePosition = .imageOnly
        clearButton.contentTintColor = .secondaryLabelColor
        clearButton.target = self
        clearButton.action = #selector(clearClicked)
        clearButton.setContentHuggingPriority(.required, for: .horizontal)
        clearButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        contentStack.addArrangedSubview(prefixLabel)
        contentStack.addArrangedSubview(scopeIconView)
        contentStack.addArrangedSubview(breadcrumbStack)
        contentStack.addArrangedSubview(offlineBadgeContainer)
        contentStack.addArrangedSubview(spacer)
        contentStack.addArrangedSubview(expandSubtreeButton)
        contentStack.addArrangedSubview(convertToQueryButton)
        contentStack.addArrangedSubview(clearButton)

        contentStack.setCustomSpacing(4, after: prefixLabel)
        contentStack.setCustomSpacing(4, after: scopeIconView)
        contentStack.setCustomSpacing(6, after: breadcrumbStack)
        contentStack.setCustomSpacing(10, after: expandSubtreeButton)
        contentStack.setCustomSpacing(8, after: convertToQueryButton)

        separator.translatesAutoresizingMaskIntoConstraints = false
        separator.boxType = .separator
        addSubview(separator)

        NSLayoutConstraint.activate([
            contentStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            contentStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            contentStack.centerYAnchor.constraint(equalTo: bottomAnchor, constant: -Self.barHeight / 2),

            scopeIconView.widthAnchor.constraint(equalToConstant: 13),
            scopeIconView.heightAnchor.constraint(equalToConstant: 13),
            clearButton.widthAnchor.constraint(equalToConstant: 18),
            clearButton.heightAnchor.constraint(equalToConstant: 18),

            separator.leadingAnchor.constraint(equalTo: leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: trailingAnchor),
            separator.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        render()
    }

    private func configureActionButton(_ button: NSButton, tint: NSColor, action: Selector) {
        button.isBordered = false
        button.refusesFirstResponder = true
        button.focusRingType = .none
        button.font = .systemFont(ofSize: 11.5, weight: .medium)
        button.contentTintColor = tint
        button.target = self
        button.action = action
        button.setContentHuggingPriority(.required, for: .horizontal)
        button.setContentCompressionResistancePriority(.required, for: .horizontal)
    }

    private func render() {
        for view in breadcrumbStack.arrangedSubviews {
            breadcrumbStack.removeArrangedSubview(view)
            view.removeFromSuperview()
        }
        segmentButtons.removeAll()
        trailingSegmentLabel = nil

        prefixLabel.stringValue = "\(L("search.scopeBar.prefix")):"
        offlineBadgeLabel.stringValue = L("search.scopeBar.offlineCache")

        let expandTitle = L("search.scopeBar.expandSubtree")
        expandSubtreeButton.title = expandTitle
        expandSubtreeButton.toolTip = expandTitle
        expandSubtreeButton.setAccessibilityLabel(expandTitle)

        let convertTitle = L("search.scopeBar.convertToQuery")
        convertToQueryButton.title = convertTitle
        convertToQueryButton.toolTip = convertTitle
        convertToQueryButton.setAccessibilityLabel(convertTitle)

        let clearTitle = L("search.scopeBar.clear")
        clearButton.image = NSImage(systemSymbolName: "xmark", accessibilityDescription: clearTitle)?
            .withSymbolConfiguration(.init(pointSize: 9.5, weight: .semibold))
        clearButton.toolTip = clearTitle
        clearButton.setAccessibilityLabel(clearTitle)

        guard isScopeVisible else {
            offlineBadgeContainer.isHidden = true
            expandSubtreeButton.isHidden = true
            return
        }

        let symbolName: String
        switch currentScope.location {
        case .volume:
            symbolName = "externaldrive"
        case .localOnly:
            symbolName = "laptopcomputer"
        case .all:
            symbolName = "folder"
        }
        scopeIconView.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(pointSize: 11.5, weight: .regular))

        let focusedNormalized = currentScope.normalizedFocusedRoot
        let dirNormalized = currentScope.normalizedDirectoryPath
        let hasDeeperDirAfterFocus = currentScope.hasUnfocusedSubdirectory

        let rootTitle = currentScope.resolvedLocationTitle
        let rootIsLeaf = (focusedNormalized == nil && dirNormalized == nil)
        appendSegmentButton(title: rootTitle, target: .locationRoot, isLeaf: rootIsLeaf, toolTip: rootTitle)

        if let focused = focusedNormalized {
            appendChevron()
            let focusedTitle = SearchScope.displayName(forPath: focused)
            appendSegmentButton(title: focusedTitle, target: .focusedRoot, isLeaf: !hasDeeperDirAfterFocus, toolTip: focused)
        }

        if let dir = dirNormalized, hasDeeperDirAfterFocus {
            appendChevron()
            let label = NSTextField(labelWithString: SearchScope.displayName(forPath: dir))
            label.font = .systemFont(ofSize: 11.5, weight: .medium)
            label.textColor = .labelColor
            label.lineBreakMode = .byTruncatingMiddle
            label.maximumNumberOfLines = 1
            label.toolTip = dir
            label.setContentHuggingPriority(.defaultLow, for: .horizontal)
            label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            breadcrumbStack.addArrangedSubview(label)
            trailingSegmentLabel = label
        }

        offlineBadgeContainer.isHidden = !currentIsOffline
        expandSubtreeButton.isHidden = !currentCanExpandSubtree
    }

    private func appendSegmentButton(title: String, target: ClickTarget, isLeaf: Bool, toolTip: String) {
        let button = ScopeSegmentButton(target: target)
        button.isBordered = false
        button.refusesFirstResponder = true
        button.focusRingType = .none
        button.lineBreakMode = .byTruncatingMiddle
        let font = NSFont.systemFont(ofSize: 11.5, weight: isLeaf ? .medium : .regular)
        button.font = font
        button.title = title
        button.attributedTitle = NSAttributedString(
            string: title,
            attributes: [
                .font: font,
                .foregroundColor: isLeaf ? NSColor.labelColor : NSColor.secondaryLabelColor,
            ]
        )
        button.toolTip = toolTip
        button.target = self
        button.action = #selector(segmentClicked(_:))
        button.setContentHuggingPriority(.defaultHigh, for: .horizontal)
        button.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        breadcrumbStack.addArrangedSubview(button)
        segmentButtons.append((target: target, button: button))
    }

    private func appendChevron() {
        let chevron = NSImageView()
        chevron.image = NSImage(systemSymbolName: "chevron.right", accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(pointSize: 8.5, weight: .semibold))
        chevron.contentTintColor = .tertiaryLabelColor
        chevron.setContentHuggingPriority(.required, for: .horizontal)
        chevron.setContentCompressionResistancePriority(.required, for: .horizontal)
        chevron.setAccessibilityElement(false)
        NSLayoutConstraint.activate([
            chevron.widthAnchor.constraint(equalToConstant: 8),
            chevron.heightAnchor.constraint(equalToConstant: 10),
        ])
        breadcrumbStack.addArrangedSubview(chevron)
    }

    @objc private func segmentClicked(_ sender: NSButton) {
        guard let segmentButton = sender as? ScopeSegmentButton else { return }
        onSelectSegment?(segmentButton.targetSegment)
    }

    @objc private func expandSubtreeClicked() {
        onExpandSubtree?()
    }

    @objc private func convertToQueryClicked() {
        onConvertToQuery?()
    }

    @objc private func clearClicked() {
        onClearScope?()
    }
}
