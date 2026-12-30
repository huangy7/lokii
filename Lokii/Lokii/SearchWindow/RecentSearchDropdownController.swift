import AppKit

// MARK: - 共享单条移除按钮

/// 统一下拉行与首页胶囊的单条删除入口：悬停时浮现的圆形叉号，指针落在按钮上进一步加深
final class RecentSearchRemoveButton: NSButton {
    init(pointSize: CGFloat = 12.5) {
        super.init(frame: .zero)
        isBordered = false
        focusRingType = .none
        title = ""
        translatesAutoresizingMaskIntoConstraints = false
        imageScaling = .scaleProportionallyDown
        image = NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: pointSize, weight: .regular))
        contentTintColor = .tertiaryLabelColor
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for area in trackingAreas {
            removeTrackingArea(area)
        }
        addTrackingArea(NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeInActiveApp, .inVisibleRect],
            owner: self,
            userInfo: nil
        ))
    }

    override func resetCursorRects() {
        super.resetCursorRects()
        addCursorRect(bounds, cursor: .pointingHand)
    }

    override func mouseEntered(with event: NSEvent) {
        contentTintColor = .secondaryLabelColor
    }

    override func mouseExited(with event: NSEvent) {
        contentTintColor = .tertiaryLabelColor
    }
}

// MARK: - 紧贴搜索框下方展开的历史列表控制器

/// 主搜索窗与悬浮搜索条共用的玻璃历史面板控制器（基于懒创建 `GlassDropdownHost`）。
final class RecentSearchDropdownController: NSObject {
    private let contentController = RecentSearchDropdownContentViewController()
    private let dropdownHost: GlassDropdownHost

    var isShown: Bool { dropdownHost.isShown }
    var isPanelCreated: Bool { dropdownHost.isPanelCreated }
    var entries: [String] { contentController.entries }
    var selectedIndex: Int? { contentController.selectedIndex }
    var panelFrameForTesting: NSRect { dropdownHost.panelFrame }
    var rowViewsForTesting: [RecentSearchDropdownRowView] { contentController.rowViews }

    var onSelect: ((String) -> Void)?
    var onRemove: ((String) -> Void)?
    var onClear: (() -> Void)?
    var onClose: (() -> Void)?

    init(animates: Bool = true) {
        let controller = contentController
        self.dropdownHost = GlassDropdownHost(
            configuration: .init(
                cornerRadius: 16,
                animates: animates,
                fadeInDuration: 0.16,
                fadeOutDuration: 0.11,
                minAvailableWidth: 120
            ),
            contentView: { controller.view },
            measuredWidth: { controller.measuredWidth() },
            calculatedSize: { controller.calculatedSize(width: $0) }
        )
        super.init()

        contentController.onSelect = { [weak self] query in
            self?.close()
            self?.onSelect?(query)
        }
        contentController.onRemove = { [weak self] query in
            // 保持展开状态以支持连续删除多条记录
            self?.onRemove?(query)
        }
        contentController.onClear = { [weak self] in
            self?.onClear?()
        }
        dropdownHost.onClose = { [weak self] in
            self?.contentController.clearSelection()
            self?.onClose?()
        }
    }

    func toggle(
        relativeTo anchorView: NSView,
        horizontalInset: CGFloat = 0,
        entries: [String]
    ) {
        if isShown {
            close()
        } else {
            show(relativeTo: anchorView, horizontalInset: horizontalInset, entries: entries)
        }
    }

    func show(
        relativeTo anchorView: NSView,
        horizontalInset: CGFloat = 0,
        entries: [String],
        selectFirst: Bool = false
    ) {
        guard anchorView.window != nil else { return }
        contentController.update(entries: entries, preserveSelection: false)
        if selectFirst && !entries.isEmpty {
            contentController.setSelectedIndex(0)
        }
        dropdownHost.show(relativeTo: anchorView, horizontalInset: horizontalInset)
    }

    func update(entries: [String]) {
        contentController.update(entries: entries, preserveSelection: true)
        dropdownHost.reposition(animated: true)
    }

    func close() {
        dropdownHost.close()
    }

    func reloadLocalization() {
        contentController.reloadLocalization()
    }

    // MARK: - Keyboard Forwarding

    func moveSelectionDown() {
        contentController.moveSelectionDown()
    }

    func moveSelectionUp() {
        contentController.moveSelectionUp()
    }

    func clearSelection() {
        contentController.clearSelection()
    }

    func confirmSelection() {
        contentController.confirmSelection()
    }

    func removeSelection() {
        contentController.removeSelection()
    }
}

// MARK: - 下拉列表内容视图控制器

private final class RecentSearchClearButton: NSButton {
    private var isHovered = false {
        didSet {
            guard oldValue != isHovered else { return }
            needsDisplay = true
        }
    }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        isBordered = false
        focusRingType = .none
        translatesAutoresizingMaskIntoConstraints = false
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        layer.cornerRadius = 6
        withEffectiveDrawingAppearance { tone in
            layer.backgroundColor = (isHovered ? AppearanceTokens.neutralHoverFill(tone: tone) : .clear).cgColor
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for area in trackingAreas {
            removeTrackingArea(area)
        }
        addTrackingArea(NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeInActiveApp, .inVisibleRect],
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
    }
}

private final class RecentSearchDropdownContentViewController: NSViewController {
    private static let headerHeight: CGFloat = 32
    fileprivate static let textLeading: CGFloat = 10
    fileprivate static let iconSize: CGFloat = 14
    fileprivate static let iconTextGap: CGFloat = 6
    private static let trailingReserve: CGFloat = 32
    private static let listVerticalPadding: CGFloat = 4
    private static let listHorizontalPadding: CGFloat = 4
    private static let rowHeight: CGFloat = 24
    private static let emptyHeight: CGFloat = 24
    private static let captionFont = NSFont.systemFont(ofSize: 12)
    private static let captionColor = AppearanceTokens.dynamic(.labelColor, alpha: 0.72)

    private(set) var entries: [String] = []
    private(set) var selectedIndex: Int?
    private(set) var rowViews: [RecentSearchDropdownRowView] = []

    var onSelect: ((String) -> Void)?
    var onRemove: ((String) -> Void)?
    var onClear: (() -> Void)?

    private let headerContainer = NSView()
    private let headerLabel = NSTextField(labelWithString: "")
    private let listStack = NSStackView()
    private let emptyContainer = NSView()
    private let emptyLabel = NSTextField(labelWithString: "")
    private let clearButton = RecentSearchClearButton()

    override func loadView() {
        let rootView = GlassDropdownContentView()
        rootView.wantsLayer = true

        let mainStack = NSStackView()
        mainStack.translatesAutoresizingMaskIntoConstraints = false
        mainStack.orientation = .vertical
        mainStack.alignment = .leading
        mainStack.spacing = 0

        headerContainer.translatesAutoresizingMaskIntoConstraints = false
        headerLabel.translatesAutoresizingMaskIntoConstraints = false
        headerLabel.font = Self.captionFont
        headerLabel.textColor = Self.captionColor
        headerLabel.lineBreakMode = .byTruncatingTail
        headerLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        headerContainer.addSubview(headerLabel)

        clearButton.target = self
        clearButton.action = #selector(clearButtonClicked)
        headerContainer.addSubview(clearButton)

        listStack.translatesAutoresizingMaskIntoConstraints = false
        listStack.orientation = .vertical
        listStack.alignment = .leading
        listStack.spacing = 0
        listStack.edgeInsets = NSEdgeInsets(
            top: Self.listVerticalPadding,
            left: Self.listHorizontalPadding,
            bottom: Self.listVerticalPadding,
            right: Self.listHorizontalPadding
        )

        emptyContainer.translatesAutoresizingMaskIntoConstraints = false
        emptyLabel.translatesAutoresizingMaskIntoConstraints = false
        emptyLabel.font = NSFont.menuFont(ofSize: 0)
        emptyLabel.textColor = Self.captionColor
        emptyContainer.addSubview(emptyLabel)

        mainStack.addArrangedSubview(headerContainer)
        mainStack.addArrangedSubview(listStack)
        mainStack.addArrangedSubview(emptyContainer)

        rootView.addSubview(mainStack)

        NSLayoutConstraint.activate([
            mainStack.leadingAnchor.constraint(equalTo: rootView.leadingAnchor),
            mainStack.trailingAnchor.constraint(equalTo: rootView.trailingAnchor),
            mainStack.topAnchor.constraint(equalTo: rootView.topAnchor),
            mainStack.bottomAnchor.constraint(equalTo: rootView.bottomAnchor),

            headerContainer.widthAnchor.constraint(equalTo: mainStack.widthAnchor),
            headerContainer.heightAnchor.constraint(equalToConstant: Self.headerHeight),
            headerLabel.leadingAnchor.constraint(equalTo: headerContainer.leadingAnchor, constant: Self.listHorizontalPadding + Self.textLeading),
            headerLabel.trailingAnchor.constraint(lessThanOrEqualTo: clearButton.leadingAnchor, constant: -8),
            headerLabel.centerYAnchor.constraint(equalTo: headerContainer.centerYAnchor),
            clearButton.trailingAnchor.constraint(equalTo: headerContainer.trailingAnchor, constant: -Self.textLeading),
            clearButton.centerYAnchor.constraint(equalTo: headerContainer.centerYAnchor),
            clearButton.heightAnchor.constraint(equalToConstant: 22),

            listStack.widthAnchor.constraint(equalTo: mainStack.widthAnchor),

            emptyContainer.widthAnchor.constraint(equalTo: mainStack.widthAnchor),
            emptyContainer.heightAnchor.constraint(equalToConstant: Self.emptyHeight),
            emptyLabel.leadingAnchor.constraint(equalTo: emptyContainer.leadingAnchor, constant: Self.textLeading),
            emptyLabel.centerYAnchor.constraint(equalTo: emptyContainer.centerYAnchor),
        ])

        self.view = rootView
        reloadLocalization()
        rebuildRows()
    }

    func update(entries: [String], preserveSelection: Bool) {
        if preserveSelection, let previous = selectedIndex, !entries.isEmpty {
            let selectedQuery = self.entries[previous]
            selectedIndex = entries.firstIndex(of: selectedQuery) ?? min(previous, entries.count - 1)
        } else {
            selectedIndex = nil
        }
        self.entries = entries
        rebuildRows()
    }

    private func rebuildRows() {
        for subview in listStack.arrangedSubviews {
            listStack.removeArrangedSubview(subview)
            subview.removeFromSuperview()
        }
        rowViews.removeAll()

        let isEmpty = entries.isEmpty
        listStack.isHidden = isEmpty
        emptyContainer.isHidden = !isEmpty
        clearButton.isHidden = isEmpty

        for (index, query) in entries.enumerated() {
            let row = RecentSearchDropdownRowView(query: query)
            row.isKeyboardSelected = (selectedIndex == index)
            row.onSelect = { [weak self] selected in
                self?.onSelect?(selected)
            }
            row.onRemove = { [weak self] removed in
                self?.onRemove?(removed)
            }
            listStack.addArrangedSubview(row)
            row.widthAnchor.constraint(equalTo: listStack.widthAnchor, constant: -Self.listHorizontalPadding * 2).isActive = true
            row.heightAnchor.constraint(equalToConstant: Self.rowHeight).isActive = true
            rowViews.append(row)
        }
    }

    func calculatedSize(width: CGFloat) -> NSSize {
        let listHeight = CGFloat(entries.count) * Self.rowHeight + Self.listVerticalPadding * 2
        let contentHeight = entries.isEmpty ? Self.emptyHeight : listHeight
        return NSSize(width: width, height: Self.headerHeight + contentHeight)
    }

    /// 面板宽度按最长一条内容收窄，保持紧凑菜单比例。
    func measuredWidth() -> CGFloat {
        let font = NSFont.menuFont(ofSize: 0)
        func textWidth(_ text: String) -> CGFloat {
            ceil((text as NSString).size(withAttributes: [.font: font]).width)
        }
        var content = max(
            textWidth(L("search.history.title")),
            textWidth(L("search.history.clear"))
        )
        if entries.isEmpty {
            content = max(content, textWidth(L("search.history.empty")))
        } else {
            let rowChrome = Self.listHorizontalPadding * 2 + Self.textLeading + Self.iconSize
                + Self.iconTextGap + Self.trailingReserve
            for query in entries {
                content = max(content, textWidth(RecentSearchHistory.truncatedDisplayTitle(query)) + rowChrome)
            }
        }
        return min(max(content + Self.textLeading * 2, 180), 900)
    }

    func reloadLocalization() {
        headerLabel.stringValue = L("search.history.title")
        emptyLabel.stringValue = L("search.history.empty")
        let clearTitle = L("search.history.clear")
        clearButton.attributedTitle = NSAttributedString(
            string: L("search.history.clear.short"),
            attributes: [.font: Self.captionFont, .foregroundColor: Self.captionColor]
        )
        clearButton.toolTip = clearTitle
        clearButton.setAccessibilityLabel(clearTitle)
        for row in rowViews {
            row.reloadLocalization()
        }
    }

    func setSelectedIndex(_ newIndex: Int?) {
        selectedIndex = newIndex
        for (idx, row) in rowViews.enumerated() {
            row.isKeyboardSelected = (idx == newIndex)
        }
    }

    func clearSelection() {
        setSelectedIndex(nil)
    }

    func moveSelectionDown() {
        guard !entries.isEmpty else { return }
        if let current = selectedIndex {
            setSelectedIndex(min(current + 1, entries.count - 1))
        } else {
            setSelectedIndex(0)
        }
    }

    func moveSelectionUp() {
        guard !entries.isEmpty else { return }
        if let current = selectedIndex {
            setSelectedIndex(max(current - 1, 0))
        } else {
            setSelectedIndex(entries.count - 1)
        }
    }

    func confirmSelection() {
        guard let index = selectedIndex, entries.indices.contains(index) else { return }
        onSelect?(entries[index])
    }

    func removeSelection() {
        guard let index = selectedIndex, entries.indices.contains(index) else { return }
        onRemove?(entries[index])
    }

    @objc private func clearButtonClicked() {
        onClear?()
    }
}

// MARK: - 下拉列表单行视图

/// 下拉列表单行视图：悬停或键盘选中时右端浮现移除按钮，点击文本区回填检索
final class RecentSearchDropdownRowView: GlassDropdownRowView {
    private let query: String
    var onSelect: ((String) -> Void)?
    var onRemove: ((String) -> Void)?

    var isRemoveIconActive: Bool {
        !removeButton.isHidden
    }

    private let iconView = NSImageView()
    private let titleLabel = NSTextField(labelWithString: "")
    private let removeButton = RecentSearchRemoveButton()

    init(query: String) {
        self.query = query
        super.init(frame: .zero)
        setupView()
        reloadLocalization()
        syncVisualState()
    }

    override func selectionOrHoverDidChange() {
        syncVisualState()
    }

    override func mouseUp(with event: NSEvent) {
        let location = convert(event.locationInWindow, from: nil)
        guard bounds.contains(location) else { return }
        // 删除按钮占用的区域不触发回填检索
        if !removeButton.isHidden && removeButton.frame.contains(location) {
            return
        }
        onSelect?(query)
    }

    /// 右键菜单提供与悬停叉号等价的单条删除入口
    override func menu(for event: NSEvent) -> NSMenu? {
        let menu = NSMenu()
        let item = NSMenuItem(
            title: String(format: L("search.history.removeItem"), RecentSearchHistory.truncatedDisplayTitle(query)),
            action: #selector(removeButtonClicked),
            keyEquivalent: ""
        )
        item.target = self
        menu.addItem(item)
        return menu
    }

    override func accessibilityPerformPress() -> Bool {
        onSelect?(query)
        return true
    }

    func simulateRemove() {
        onRemove?(query)
    }

    func setHoveredForTesting(_ hovered: Bool) {
        setMouseHoveredForTesting(hovered)
    }

    func reloadLocalization() {
        let displayTitle = RecentSearchHistory.truncatedDisplayTitle(query)
        removeButton.toolTip = String(format: L("search.history.removeItem"), displayTitle)
        removeButton.setAccessibilityLabel(String(format: L("search.history.removeItem"), query))
    }

    private func syncVisualState() {
        removeButton.isHidden = !(isKeyboardSelected || isMouseHovered)
    }

    private func setupView() {
        translatesAutoresizingMaskIntoConstraints = false
        toolTip = query
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityLabel(query)

        removeButton.target = self
        removeButton.action = #selector(removeButtonClicked)

        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.imageScaling = .scaleProportionallyDown
        iconView.contentTintColor = .secondaryLabelColor
        iconView.image = NSImage(systemSymbolName: "clock", accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 12, weight: .regular))

        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.stringValue = RecentSearchHistory.truncatedDisplayTitle(query)
        titleLabel.font = NSFont.menuFont(ofSize: 0)
        titleLabel.textColor = .labelColor
        titleLabel.lineBreakMode = .byTruncatingMiddle
        titleLabel.maximumNumberOfLines = 1
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        addSubview(iconView)
        addSubview(titleLabel)
        addSubview(removeButton)

        NSLayoutConstraint.activate([
            iconView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: RecentSearchDropdownContentViewController.textLeading),
            iconView.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: RecentSearchDropdownContentViewController.iconSize),
            iconView.heightAnchor.constraint(equalToConstant: RecentSearchDropdownContentViewController.iconSize),

            titleLabel.leadingAnchor.constraint(equalTo: iconView.trailingAnchor, constant: RecentSearchDropdownContentViewController.iconTextGap),
            titleLabel.trailingAnchor.constraint(equalTo: removeButton.leadingAnchor, constant: -6),
            titleLabel.centerYAnchor.constraint(equalTo: centerYAnchor),

            removeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            removeButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            removeButton.widthAnchor.constraint(equalToConstant: 20),
            removeButton.heightAnchor.constraint(equalToConstant: 20),
        ])
    }

    @objc private func removeButtonClicked() {
        onRemove?(query)
    }
}
