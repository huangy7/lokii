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

private final class RecentSearchDropdownPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

/// 主搜索窗与悬浮搜索条共用的玻璃历史面板控制器
final class RecentSearchDropdownController: NSObject {
    private static let cornerRadius: CGFloat = 16

    private let panel: RecentSearchDropdownPanel
    private let contentController = RecentSearchDropdownContentViewController()
    private let animates: Bool

    private weak var anchorView: NSView?
    private var horizontalInset: CGFloat = 0
    private var mouseMonitor: Any?
    private var windowObservers: [NSObjectProtocol] = []
    private var animationToken: UInt64 = 0
    private var isOpen = false

    var isShown: Bool { isOpen }
    var entries: [String] { contentController.entries }
    var selectedIndex: Int? { contentController.selectedIndex }
    var panelFrameForTesting: NSRect { panel.frame }
    var rowViewsForTesting: [RecentSearchDropdownRowView] { contentController.rowViews }

    var onSelect: ((String) -> Void)?
    var onRemove: ((String) -> Void)?
    var onClear: (() -> Void)?
    var onClose: (() -> Void)?

    init(animates: Bool = true) {
        self.animates = animates
        self.panel = RecentSearchDropdownPanel(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 120),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        super.init()
        setupPanel()
    }

    deinit {
        removeMonitorsAndObservers()
    }

    private func setupPanel() {
        panel.isFloatingPanel = true
        panel.level = .floating
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary, .ignoresCycle]

        setupPanelSurface()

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
    }

    private func setupPanelSurface() {
        let hostView = NSView(frame: panel.contentLayoutRect)
        hostView.autoresizingMask = [.width, .height]
        hostView.wantsLayer = true
        // 裁去玻璃在圆角外的溢色，保留面板的窗口阴影。
        hostView.layer?.cornerCurve = .continuous
        hostView.layer?.cornerRadius = Self.cornerRadius
        hostView.layer?.masksToBounds = true
        panel.contentView = hostView

        let contentView = contentController.view
        contentView.translatesAutoresizingMaskIntoConstraints = false

        let effectView: NSView
        if #available(macOS 26.0, *) {
            let glassView = NSGlassEffectView(frame: hostView.bounds)
            glassView.style = .regular
            glassView.cornerRadius = Self.cornerRadius
            glassView.contentView = contentView
            effectView = glassView
        } else {
            let blurView = NSVisualEffectView(frame: hostView.bounds)
            blurView.material = .popover
            blurView.blendingMode = .behindWindow
            blurView.state = .active
            blurView.addSubview(contentView)
            effectView = blurView
        }
        effectView.autoresizingMask = [.width, .height]
        hostView.addSubview(effectView)
        let rimView = RecentSearchDropdownRimView(frame: hostView.bounds, cornerRadius: Self.cornerRadius)
        rimView.autoresizingMask = [.width, .height]
        hostView.addSubview(rimView)

        NSLayoutConstraint.activate([
            contentView.leadingAnchor.constraint(equalTo: effectView.leadingAnchor),
            contentView.trailingAnchor.constraint(equalTo: effectView.trailingAnchor),
            contentView.topAnchor.constraint(equalTo: effectView.topAnchor),
            contentView.bottomAnchor.constraint(equalTo: effectView.bottomAnchor),
        ])
    }

    func toggle(
        relativeTo anchorView: NSView,
        horizontalInset: CGFloat = 0,
        entries: [String]
    ) {
        if isOpen {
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
        guard let parentWindow = anchorView.window else { return }
        self.anchorView = anchorView
        self.horizontalInset = horizontalInset

        animationToken &+= 1
        isOpen = true

        contentController.update(entries: entries, preserveSelection: false)
        if selectFirst && !entries.isEmpty {
            contentController.setSelectedIndex(0)
        }

        let targetFrame = computedPanelFrame(for: anchorView, in: parentWindow)
        panel.setFrame(targetFrame, display: true)
        if panel.parent !== parentWindow {
            panel.parent?.removeChildWindow(panel)
            parentWindow.addChildWindow(panel, ordered: .above)
        }

        installMonitorsAndObservers(on: parentWindow)

        if animates && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            panel.alphaValue = 0.0
            panel.orderFront(nil)
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.16
                ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.2, 0.8, 0.2, 1.0)
                panel.animator().alphaValue = 1.0
            }
        } else {
            panel.alphaValue = 1.0
            panel.orderFront(nil)
        }
    }

    func update(entries: [String]) {
        contentController.update(entries: entries, preserveSelection: true)
        guard isOpen, let anchorView, let parentWindow = anchorView.window else { return }
        let targetFrame = computedPanelFrame(for: anchorView, in: parentWindow)
        if animates && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.14
                ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.2, 0.8, 0.2, 1.0)
                panel.animator().setFrame(targetFrame, display: true)
            }
        } else {
            panel.setFrame(targetFrame, display: true)
        }
    }

    func close() {
        guard isOpen else { return }
        isOpen = false
        removeMonitorsAndObservers()
        contentController.clearSelection()

        animationToken &+= 1
        let token = animationToken

        panel.parent?.removeChildWindow(panel)
        if animates && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion && panel.isVisible {
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.11
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                panel.animator().alphaValue = 0.0
            }, completionHandler: { [weak self] in
                guard let self, self.animationToken == token else { return }
                self.panel.orderOut(nil)
                self.panel.alphaValue = 1.0
            })
        } else {
            panel.orderOut(nil)
            panel.alphaValue = 1.0
        }

        onClose?()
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

    // MARK: - Geometry & Window Tracking

    private func computedPanelFrame(for anchorView: NSView, in parentWindow: NSWindow) -> NSRect {
        let anchorInWindow = anchorView.convert(anchorView.bounds, to: nil)
        let anchorScreen = parentWindow.convertToScreen(anchorInWindow)
        let screen = WindowFrameManager.bestScreen(for: anchorScreen, in: NSScreen.screens.map(ScreenMetrics.init(screen:)))
        let visibleFrame = screen?.visibleFrame ?? parentWindow.screen?.visibleFrame
        let availableWidth = max(anchorScreen.width - horizontalInset * 2, 120)
        let width = min(contentController.measuredWidth(), availableWidth, visibleFrame?.width ?? availableWidth)
        let size = contentController.calculatedSize(width: width)
        let gap: CGFloat = 4
        var frame = NSRect(
            x: anchorScreen.minX + horizontalInset,
            y: anchorScreen.minY - size.height - gap,
            width: size.width,
            height: size.height
        )
        guard let visibleFrame else { return frame }

        let spaceBelow = anchorScreen.minY - visibleFrame.minY - gap
        let spaceAbove = visibleFrame.maxY - anchorScreen.maxY - gap
        if spaceBelow < size.height && spaceAbove > spaceBelow {
            frame.origin.y = anchorScreen.maxY + gap
        }
        frame.origin.x = min(max(frame.minX, visibleFrame.minX), visibleFrame.maxX - size.width)
        let maxY = max(visibleFrame.minY, visibleFrame.maxY - size.height)
        frame.origin.y = min(max(frame.minY, visibleFrame.minY), maxY)
        return frame
    }

    private func installMonitorsAndObservers(on parentWindow: NSWindow) {
        removeMonitorsAndObservers()

        mouseMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] event in
            guard let self, self.isOpen else { return event }
            if event.window === self.panel {
                return event
            }
            if let anchor = self.anchorView, event.window === anchor.window {
                let pointInAnchor = anchor.convert(event.locationInWindow, from: nil)
                if anchor.bounds.contains(pointInAnchor) {
                    return event
                }
            }
            self.close()
            return event
        }

        let nc = NotificationCenter.default
        let resizeObserver = nc.addObserver(
            forName: NSWindow.didResizeNotification,
            object: parentWindow,
            queue: .main
        ) { [weak self] _ in
            guard let self, self.isOpen, let anchor = self.anchorView,
                  let parentWindow = anchor.window else { return }
            let updatedFrame = self.computedPanelFrame(for: anchor, in: parentWindow)
            self.panel.setFrame(updatedFrame, display: true)
        }
        let resignObserver = nc.addObserver(
            forName: NSWindow.didResignKeyNotification,
            object: parentWindow,
            queue: .main
        ) { [weak self] _ in
            self?.close()
        }
        windowObservers = [resizeObserver, resignObserver]
    }

    private func removeMonitorsAndObservers() {
        if let mouseMonitor {
            NSEvent.removeMonitor(mouseMonitor)
            self.mouseMonitor = nil
        }
        for observer in windowObservers {
            NotificationCenter.default.removeObserver(observer)
        }
        windowObservers.removeAll()
    }
}

// MARK: - 下拉列表内容视图控制器

private final class RecentSearchDropdownRimView: NSView {
    private let gradient = CAGradientLayer()
    private let rimMask = CALayer()

    init(frame: NSRect, cornerRadius: CGFloat) {
        super.init(frame: frame)
        // 描边遮罩使用与面板相同的连续圆角，缩放时高光始终贴着玻璃边缘。
        rimMask.frame = bounds
        rimMask.cornerCurve = .continuous
        rimMask.cornerRadius = cornerRadius
        rimMask.borderWidth = 1
        rimMask.borderColor = NSColor.black.cgColor
        rimMask.actions = ["bounds": NSNull(), "position": NSNull()]
        gradient.mask = rimMask
        gradient.startPoint = CGPoint(x: 0.1, y: 1)
        gradient.endPoint = CGPoint(x: 0.9, y: 0)
        gradient.locations = [0, 0.48, 1]
        // 直接托管渐变图层，避免视图重绘时丢失描边遮罩。
        layer = gradient
        wantsLayer = true
        updateRimColors()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func layout() {
        super.layout()
        rimMask.frame = bounds
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateRimColors()
    }

    private func updateRimColors() {
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        gradient.colors = [
            NSColor.white.withAlphaComponent(isDark ? 0.46 : 0.98).cgColor,
            NSColor.white.withAlphaComponent(isDark ? 0.15 : 0.48).cgColor,
            (isDark ? NSColor.white.withAlphaComponent(0.08) : NSColor.black.withAlphaComponent(0.12)).cgColor,
        ]
    }
}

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
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        layer.cornerRadius = 6
        layer.backgroundColor = isHovered
            ? NSColor.labelColor.withAlphaComponent(isDark ? 0.10 : 0.055).cgColor
            : NSColor.clear.cgColor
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

private final class RecentSearchDropdownContentView: NSView {
    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        // 半透明白色底衬提亮浅色菜单，同时保留可见的背景色。
        layer?.backgroundColor = (isDark ? NSColor.clear : NSColor.white.withAlphaComponent(0.46)).cgColor
    }
}

private final class RecentSearchDropdownContentViewController: NSViewController {
    // 行高与字号照原生菜单：13pt 菜单字体、24pt 行高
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
    private static let captionColor = NSColor.labelColor.withAlphaComponent(0.72)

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
        let rootView = RecentSearchDropdownContentView()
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
        update(entries: entries, preserveSelection: false)
    }

    func update(entries: [String], preserveSelection: Bool) {
        if preserveSelection, let previous = selectedIndex, !entries.isEmpty {
            let selectedQuery = self.entries[previous]
            selectedIndex = entries.firstIndex(of: selectedQuery) ?? min(previous, entries.count - 1)
        } else {
            selectedIndex = nil
        }
        self.entries = entries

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

    /// 面板宽度按最长一条内容收窄，跟原生菜单一样不铺满搜索框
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
final class RecentSearchDropdownRowView: NSView {
    private let query: String
    var onSelect: ((String) -> Void)?
    var onRemove: ((String) -> Void)?

    var isKeyboardSelected: Bool = false {
        didSet {
            guard oldValue != isKeyboardSelected else { return }
            syncVisualState()
        }
    }

    private var isMouseHovered = false {
        didSet {
            guard oldValue != isMouseHovered else { return }
            syncVisualState()
        }
    }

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

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        layer.cornerRadius = 6
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        if isKeyboardSelected {
            layer.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(isDark ? 0.26 : 0.14).cgColor
        } else if isMouseHovered {
            layer.backgroundColor = NSColor.labelColor.withAlphaComponent(isDark ? 0.10 : 0.055).cgColor
        } else {
            layer.backgroundColor = NSColor.clear.cgColor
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
        isMouseHovered = true
    }

    override func mouseExited(with event: NSEvent) {
        isMouseHovered = false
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
        isMouseHovered = hovered
    }

    func reloadLocalization() {
        let displayTitle = RecentSearchHistory.truncatedDisplayTitle(query)
        removeButton.toolTip = String(format: L("search.history.removeItem"), displayTitle)
        removeButton.setAccessibilityLabel(String(format: L("search.history.removeItem"), query))
    }

    private func syncVisualState() {
        removeButton.isHidden = !(isKeyboardSelected || isMouseHovered)
        needsDisplay = true
    }

    private func setupView() {
        wantsLayer = true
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
