import AppKit

/// 轻量级行内语法补全玻璃浮层（基于懒创建 `GlassDropdownHost`）：
/// 不触发语法补全时永不分配面板与行视图；收起后清空行视图引用以保持零闲置内存。
final class QuerySyntaxCompletionController: NSObject {
    private let contentController = SyntaxCompletionContentViewController()
    private let dropdownHost: GlassDropdownHost

    var isShown: Bool { dropdownHost.isShown }
    var isPanelCreated: Bool { dropdownHost.isPanelCreated }
    var items: [SyntaxCompletionItem] { contentController.items }
    var selectedIndex: Int? { contentController.selectedIndex }
    var rowCountForTesting: Int { contentController.rowViews.count }

    var onSelect: ((SyntaxCompletionItem) -> Void)?

    init(animates: Bool = true) {
        let controller = contentController
        self.dropdownHost = GlassDropdownHost(
            configuration: .init(
                cornerRadius: 14,
                animates: animates,
                fadeInDuration: 0.12,
                fadeOutDuration: 0.08,
                minAvailableWidth: 180
            ),
            contentView: { controller.view },
            measuredWidth: { controller.measuredWidth() },
            calculatedSize: { controller.calculatedSize(width: $0) }
        )
        super.init()

        contentController.onSelect = { [weak self] item in
            self?.close()
            self?.onSelect?(item)
        }
        dropdownHost.onDidHide = { [weak self] in
            self?.contentController.clearAll()
        }
    }

    func showOrUpdate(
        items: [SyntaxCompletionItem],
        relativeTo anchorView: NSView,
        horizontalInset: CGFloat = 0
    ) {
        guard !items.isEmpty, anchorView.window != nil else {
            close()
            return
        }
        contentController.update(items: items)
        dropdownHost.show(relativeTo: anchorView, horizontalInset: horizontalInset)
    }

    func close() {
        dropdownHost.close()
    }

    func moveSelectionDown() {
        contentController.moveSelectionDown()
    }

    func moveSelectionUp() {
        contentController.moveSelectionUp()
    }

    func confirmSelection() {
        contentController.confirmSelection()
    }
}

private final class SyntaxCompletionContentViewController: NSViewController {
    private static let listPadding: CGFloat = 4
    private static let rowHeight: CGFloat = 26
    private static let tokenFont = NSFont.monospacedSystemFont(ofSize: 12, weight: .medium)
    private static let subtitleFont = NSFont.systemFont(ofSize: 11.5)
    private static let hintFont = NSFont.systemFont(ofSize: 10, weight: .medium)

    private(set) var items: [SyntaxCompletionItem] = []
    private(set) var selectedIndex: Int?
    private(set) var rowViews: [SyntaxCompletionRowView] = []
    var onSelect: ((SyntaxCompletionItem) -> Void)?

    private let listStack = NSStackView()

    override func loadView() {
        let rootView = GlassDropdownContentView()
        rootView.wantsLayer = true

        listStack.translatesAutoresizingMaskIntoConstraints = false
        listStack.orientation = .vertical
        listStack.alignment = .leading
        listStack.spacing = 0
        listStack.edgeInsets = NSEdgeInsets(
            top: Self.listPadding,
            left: Self.listPadding,
            bottom: Self.listPadding,
            right: Self.listPadding
        )
        rootView.addSubview(listStack)

        NSLayoutConstraint.activate([
            listStack.leadingAnchor.constraint(equalTo: rootView.leadingAnchor),
            listStack.trailingAnchor.constraint(equalTo: rootView.trailingAnchor),
            listStack.topAnchor.constraint(equalTo: rootView.topAnchor),
            listStack.bottomAnchor.constraint(equalTo: rootView.bottomAnchor),
        ])

        self.view = rootView
    }

    func update(items: [SyntaxCompletionItem]) {
        self.items = items
        removeAllRows()
        selectedIndex = items.isEmpty ? nil : 0

        for (index, item) in items.enumerated() {
            let row = SyntaxCompletionRowView(
                item: item,
                tokenFont: Self.tokenFont,
                subtitleFont: Self.subtitleFont,
                hintFont: Self.hintFont
            )
            row.isKeyboardSelected = (index == selectedIndex)
            row.onSelect = { [weak self] chosen in
                self?.onSelect?(chosen)
            }
            listStack.addArrangedSubview(row)
            row.widthAnchor.constraint(equalTo: listStack.widthAnchor, constant: -Self.listPadding * 2).isActive = true
            row.heightAnchor.constraint(equalToConstant: Self.rowHeight).isActive = true
            rowViews.append(row)
        }
    }

    func clearAll() {
        items.removeAll()
        selectedIndex = nil
        removeAllRows()
    }

    private func removeAllRows() {
        for subview in listStack.arrangedSubviews {
            listStack.removeArrangedSubview(subview)
            subview.removeFromSuperview()
        }
        rowViews.removeAll()
    }

    func calculatedSize(width: CGFloat) -> NSSize {
        let height = CGFloat(items.count) * Self.rowHeight + Self.listPadding * 2
        return NSSize(width: width, height: max(height, Self.rowHeight))
    }

    func measuredWidth() -> CGFloat {
        let hintWidth = ceil((L("syntax.completion.hint.accept") as NSString).size(withAttributes: [.font: Self.hintFont]).width) + 14
        var maxRowWidth: CGFloat = 220
        for item in items {
            let tokenW = ceil((item.displayToken as NSString).size(withAttributes: [.font: Self.tokenFont]).width)
            let subW = ceil((item.subtitle as NSString).size(withAttributes: [.font: Self.subtitleFont]).width)
            let rowW = 48 + tokenW + 10 + subW + 16 + hintWidth
            if rowW > maxRowWidth {
                maxRowWidth = rowW
            }
        }
        return min(maxRowWidth, 460)
    }

    func setSelectedIndex(_ newIndex: Int?) {
        selectedIndex = newIndex
        for (idx, row) in rowViews.enumerated() {
            row.isKeyboardSelected = (idx == newIndex)
        }
    }

    func moveSelectionDown() {
        guard !items.isEmpty else { return }
        if let current = selectedIndex {
            setSelectedIndex((current + 1) % items.count)
        } else {
            setSelectedIndex(0)
        }
    }

    func moveSelectionUp() {
        guard !items.isEmpty else { return }
        if let current = selectedIndex {
            setSelectedIndex((current - 1 + items.count) % items.count)
        } else {
            setSelectedIndex(items.count - 1)
        }
    }

    func confirmSelection() {
        guard let index = selectedIndex, items.indices.contains(index) else { return }
        onSelect?(items[index])
    }
}

private final class SyntaxCompletionRowView: GlassDropdownRowView {
    private let item: SyntaxCompletionItem
    var onSelect: ((SyntaxCompletionItem) -> Void)?

    private let iconView = NSImageView()
    private let tokenLabel = NSTextField(labelWithString: "")
    private let subtitleLabel = NSTextField(labelWithString: "")
    private let hintLabel = NSTextField(labelWithString: "")

    init(item: SyntaxCompletionItem, tokenFont: NSFont, subtitleFont: NSFont, hintFont: NSFont) {
        self.item = item
        super.init(frame: .zero)

        iconView.translatesAutoresizingMaskIntoConstraints = false
        let config = NSImage.SymbolConfiguration(pointSize: 12, weight: .medium)
        iconView.image = NSImage(systemSymbolName: item.symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(config)
        iconView.contentTintColor = .secondaryLabelColor
        addSubview(iconView)

        tokenLabel.translatesAutoresizingMaskIntoConstraints = false
        tokenLabel.font = tokenFont
        tokenLabel.textColor = .labelColor
        tokenLabel.stringValue = item.displayToken
        tokenLabel.lineBreakMode = .byTruncatingMiddle
        addSubview(tokenLabel)

        subtitleLabel.translatesAutoresizingMaskIntoConstraints = false
        subtitleLabel.font = subtitleFont
        subtitleLabel.textColor = .secondaryLabelColor
        subtitleLabel.stringValue = item.subtitle
        subtitleLabel.lineBreakMode = .byTruncatingTail
        addSubview(subtitleLabel)

        hintLabel.translatesAutoresizingMaskIntoConstraints = false
        hintLabel.font = hintFont
        hintLabel.textColor = .tertiaryLabelColor
        hintLabel.stringValue = L("syntax.completion.hint.accept")
        hintLabel.isHidden = true
        addSubview(hintLabel)

        NSLayoutConstraint.activate([
            iconView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            iconView.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 15),
            iconView.heightAnchor.constraint(equalToConstant: 15),

            tokenLabel.leadingAnchor.constraint(equalTo: iconView.trailingAnchor, constant: 8),
            tokenLabel.centerYAnchor.constraint(equalTo: centerYAnchor),

            subtitleLabel.leadingAnchor.constraint(equalTo: tokenLabel.trailingAnchor, constant: 10),
            subtitleLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            subtitleLabel.trailingAnchor.constraint(lessThanOrEqualTo: hintLabel.leadingAnchor, constant: -10),

            hintLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            hintLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    override func selectionOrHoverDidChange() {
        hintLabel.isHidden = !isKeyboardSelected
    }

    override func mouseUp(with event: NSEvent) {
        let location = convert(event.locationInWindow, from: nil)
        guard bounds.contains(location) else { return }
        onSelect?(item)
    }
}
