import AppKit

/// 悬浮搜索条内联范围胶囊：在单行输入栏中以紧凑圆角胶囊回显当前生效的位置或子目录作用域。
///
/// 当作用域无约束时完全隐藏并收缩至 0 pt；长度超过 `maxWidth` 时对标题执行中间省略，
/// 完整路径与离线缓存状态保留于 `toolTip` 中。`.all` 与 `.localOnly` 文案始终按当前语言动态解析。
final class FloatingScopePillView: NSView {
    static let maxWidth: CGFloat = 180
    static let pillHeight: CGFloat = 26

    var onClearScope: (() -> Void)?

    let iconView = NSImageView()
    let titleLabel = NSTextField(labelWithString: "")
    let clearButton: NSButton = NonActivatingBarButton()

    private let contentStack = NSStackView()
    private var zeroWidthConstraint: NSLayoutConstraint!
    private var maxWidthConstraint: NSLayoutConstraint!
    private var activeContentConstraints: [NSLayoutConstraint] = []

    private(set) var currentScope: SearchScope = .all
    private(set) var isOffline: Bool = false

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupViews()
        update(scope: .all, isOffline: false)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    static func displayContent(
        for scope: SearchScope,
        isOffline: Bool
    ) -> (symbolName: String, title: String, toolTip: String) {
        let symbolName: String
        switch scope.location {
        case .volume:
            symbolName = "externaldrive"
        case .localOnly:
            symbolName = "laptopcomputer"
        case .all:
            symbolName = "folder"
        }

        let locationTitle = scope.resolvedLocationTitle
        let normalizedDir = scope.normalizedDirectoryPath ?? scope.normalizedFocusedRoot

        let title: String
        if let dir = normalizedDir {
            let dirName = SearchScope.displayName(forPath: dir)
            if scope.location == .all || dirName == locationTitle {
                title = dirName
            } else {
                title = "\(locationTitle)/\(dirName)"
            }
        } else {
            title = locationTitle
        }

        let baseTip = normalizedDir ?? locationTitle
        let toolTip = isOffline ? "\(baseTip) · \(L("search.scopeBar.offlineCache"))" : baseTip
        return (symbolName, title, toolTip)
    }

    func update(scope: SearchScope, isOffline: Bool) {
        currentScope = scope
        self.isOffline = isOffline

        let clearDesc = L("search.scopeBar.clear")
        clearButton.image = NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: clearDesc)?
            .withSymbolConfiguration(.init(pointSize: 11.5, weight: .regular))
        clearButton.toolTip = clearDesc
        clearButton.setAccessibilityLabel(clearDesc)

        guard !scope.isUnconstrained else {
            isHidden = true
            titleLabel.stringValue = ""
            toolTip = nil
            setAccessibilityLabel(nil)
            NSLayoutConstraint.deactivate(activeContentConstraints)
            maxWidthConstraint.isActive = false
            zeroWidthConstraint.isActive = true
            needsDisplay = true
            return
        }

        let content = Self.displayContent(for: scope, isOffline: isOffline)
        iconView.image = NSImage(systemSymbolName: content.symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(pointSize: 11, weight: .medium))
        titleLabel.stringValue = content.title
        toolTip = content.toolTip
        setAccessibilityLabel(content.title)

        zeroWidthConstraint.isActive = false
        maxWidthConstraint.isActive = true
        NSLayoutConstraint.activate(activeContentConstraints)
        isHidden = false
        updateAppearance()
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateAppearance()
    }

    override func draw(_ dirtyRect: NSRect) {
        guard !isHidden else { return }
        let pillRect = bounds.insetBy(dx: 0.5, dy: 0.5)
        guard pillRect.width > 0, pillRect.height > 0 else { return }
        let radius = pillRect.height / 2.0
        let path = NSBezierPath(roundedRect: pillRect, xRadius: radius, yRadius: radius)
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua

        let fillColor: NSColor
        let borderColor: NSColor
        if isOffline {
            if isDark {
                fillColor = NSColor.white.withAlphaComponent(0.065)
                borderColor = NSColor.white.withAlphaComponent(0.11)
            } else {
                fillColor = NSColor.black.withAlphaComponent(0.038)
                borderColor = NSColor.black.withAlphaComponent(0.06)
            }
        } else {
            if isDark {
                fillColor = NSColor.white.withAlphaComponent(0.14)
                borderColor = NSColor.white.withAlphaComponent(0.20)
            } else {
                fillColor = NSColor.black.withAlphaComponent(0.08)
                borderColor = NSColor.black.withAlphaComponent(0.11)
            }
        }

        fillColor.setFill()
        path.fill()
        borderColor.setStroke()
        path.lineWidth = 0.75
        path.stroke()
    }

    private func setupViews() {
        wantsLayer = true
        setContentHuggingPriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.defaultHigh, for: .horizontal)
        setAccessibilityRole(.group)

        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.imageScaling = .scaleProportionallyDown
        iconView.setContentHuggingPriority(.required, for: .horizontal)
        iconView.setContentCompressionResistancePriority(.required, for: .horizontal)
        iconView.setAccessibilityElement(false)

        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.font = .systemFont(ofSize: 12, weight: .medium)
        titleLabel.lineBreakMode = .byTruncatingMiddle
        titleLabel.maximumNumberOfLines = 1
        titleLabel.setContentHuggingPriority(.defaultHigh, for: .horizontal)
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        clearButton.translatesAutoresizingMaskIntoConstraints = false
        clearButton.isBordered = false
        clearButton.refusesFirstResponder = true
        clearButton.focusRingType = .none
        clearButton.imagePosition = .imageOnly
        clearButton.target = self
        clearButton.action = #selector(clearClicked)
        clearButton.setContentHuggingPriority(.required, for: .horizontal)
        clearButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        contentStack.translatesAutoresizingMaskIntoConstraints = false
        contentStack.orientation = .horizontal
        contentStack.alignment = .centerY
        contentStack.spacing = 4
        contentStack.addArrangedSubview(iconView)
        contentStack.addArrangedSubview(titleLabel)
        contentStack.addArrangedSubview(clearButton)
        addSubview(contentStack)

        zeroWidthConstraint = widthAnchor.constraint(equalToConstant: 0)
        maxWidthConstraint = widthAnchor.constraint(lessThanOrEqualToConstant: Self.maxWidth)
        let heightConstraint = heightAnchor.constraint(equalToConstant: Self.pillHeight)
        heightConstraint.isActive = true

        // 将内容区横向约束独立分组并在隐藏时停用，防止 0 宽折叠态产生 Auto Layout 约束冲突
        activeContentConstraints = [
            contentStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            contentStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -5),
            contentStack.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 12),
            iconView.heightAnchor.constraint(equalToConstant: 12),
            clearButton.widthAnchor.constraint(equalToConstant: 15),
            clearButton.heightAnchor.constraint(equalToConstant: 15),
        ]
    }

    private func updateAppearance() {
        if isOffline {
            titleLabel.textColor = .secondaryLabelColor
            iconView.contentTintColor = .tertiaryLabelColor
            clearButton.contentTintColor = .tertiaryLabelColor
        } else {
            titleLabel.textColor = .labelColor
            iconView.contentTintColor = .secondaryLabelColor
            clearButton.contentTintColor = .secondaryLabelColor
        }
        needsDisplay = true
    }

    @objc private func clearClicked() {
        onClearScope?()
    }
}
