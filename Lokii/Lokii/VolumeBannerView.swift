import AppKit

/// 点击时不抢占搜索框 First Responder 的按钮：用户在提示条上做选择后可以继续直接输入。
private final class NonActivatingButton: NSButton {
    override var acceptsFirstResponder: Bool { false }
}

/// 搜索栏下方、表头上方的内嵌提示条。参与布局：展开时把结果列表整体下推，绝不遮挡任何一行结果。
/// 所有卷提示共用同一套布局（彩色小图标、一句话说明、次按钮、唯一主按钮、关闭），只替换图标与文案；
/// 背景沿用系统窗口底色并以分隔线收边，不用彩色底、阴影或圆角，与路径栏等系统附属条同一视觉层级。
final class VolumeBannerView: NSView {
    static let barHeight: CGFloat = 36

    private let stack = NSStackView()
    private let icon = NSImageView()
    private let separator = NSBox()
    let messageLabel = NSTextField(labelWithString: "")
    let primaryButton: NSButton = NonActivatingButton()
    let secondaryButton: NSButton = NonActivatingButton()
    let closeButton: NSButton = NonActivatingButton()

    var onPrimary: (() -> Void)?
    var onSecondary: (() -> Void)?
    var onClose: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setup()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    /// 系统动态色在 updateLayer 中按当前外观重新解析，深浅色切换无需额外处理
    override func updateLayer() {
        layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
    }

    private func setup() {
        wantsLayer = true
        // 高度动画收起过程中裁掉内容，避免按钮在条外露出
        layer?.masksToBounds = true

        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.orientation = .horizontal
        stack.alignment = .centerY
        // 填充式排布：抗拉伸最低的说明文字吃掉剩余宽度，把操作按钮推到最右侧
        stack.distribution = .fill
        stack.spacing = 8
        addSubview(stack)

        icon.setContentHuggingPriority(.required, for: .horizontal)
        icon.setAccessibilityElement(false)

        messageLabel.font = .systemFont(ofSize: 12)
        messageLabel.textColor = .labelColor
        messageLabel.lineBreakMode = .byTruncatingTail
        messageLabel.maximumNumberOfLines = 1
        messageLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        messageLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)

        for button in [primaryButton, secondaryButton, closeButton] {
            button.refusesFirstResponder = true
            button.focusRingType = .none
            button.setContentHuggingPriority(.required, for: .horizontal)
            button.setContentCompressionResistancePriority(.required, for: .horizontal)
        }
        // 唯一的主操作用小号强调色按钮；次操作退为无边框灰色文字按钮，层级一眼可辨
        primaryButton.bezelStyle = .push
        primaryButton.controlSize = .small
        primaryButton.font = .systemFont(ofSize: 11.5, weight: .medium)
        primaryButton.bezelColor = .controlAccentColor
        primaryButton.target = self
        primaryButton.action = #selector(primaryClicked)

        secondaryButton.isBordered = false
        secondaryButton.font = .systemFont(ofSize: 11.5)
        secondaryButton.contentTintColor = .secondaryLabelColor
        secondaryButton.target = self
        secondaryButton.action = #selector(secondaryClicked)

        closeButton.isBordered = false
        closeButton.imagePosition = .imageOnly
        closeButton.image = NSImage(systemSymbolName: "xmark", accessibilityDescription: L("volume.banner.action.close"))?
            .withSymbolConfiguration(.init(pointSize: 9.5, weight: .semibold))
        closeButton.contentTintColor = .secondaryLabelColor
        closeButton.toolTip = L("volume.banner.action.close")
        closeButton.target = self
        closeButton.action = #selector(closeClicked)

        stack.addArrangedSubview(icon)
        stack.addArrangedSubview(messageLabel)
        stack.addArrangedSubview(secondaryButton)
        stack.addArrangedSubview(primaryButton)
        stack.addArrangedSubview(closeButton)
        stack.setCustomSpacing(16, after: messageLabel)
        stack.setCustomSpacing(12, after: secondaryButton)
        stack.setCustomSpacing(10, after: primaryButton)

        separator.translatesAutoresizingMaskIntoConstraints = false
        separator.boxType = .separator
        addSubview(separator)

        // 固定在条底部而非随高度居中：收起动画时内容自下而上被裁掉，而不是挤压变形
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            stack.centerYAnchor.constraint(equalTo: bottomAnchor, constant: -Self.barHeight / 2),

            icon.widthAnchor.constraint(equalToConstant: 15),
            icon.heightAnchor.constraint(equalToConstant: 15),
            closeButton.widthAnchor.constraint(equalToConstant: 18),
            closeButton.heightAnchor.constraint(equalToConstant: 18),

            separator.leadingAnchor.constraint(equalTo: leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: trailingAnchor),
            separator.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    func render(_ state: VolumeBannerState) {
        let message = VolumeBannerResolver.message(for: state)
        messageLabel.stringValue = message
        messageLabel.toolTip = message.isEmpty ? nil : message

        switch state {
        case .hidden:
            break
        case .needsConfirmation:
            setIcon("exclamationmark.circle.fill", tint: .systemOrange)
            primaryButton.title = L("volume.banner.action.updateNow")
            secondaryButton.isHidden = true
        case .manualUpdate:
            setIcon("info.circle.fill", tint: .controlAccentColor)
            primaryButton.title = L("volume.banner.action.configure")
            secondaryButton.title = L("volume.banner.action.keepManual")
            secondaryButton.isHidden = false
        }
    }

    private func setIcon(_ symbol: String, tint: NSColor) {
        icon.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(pointSize: 13, weight: .regular))
        icon.contentTintColor = tint
    }

    @objc private func primaryClicked() { onPrimary?() }
    @objc private func secondaryClicked() { onSecondary?() }
    @objc private func closeClicked() { onClose?() }
}
