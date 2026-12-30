import AppKit

private final class GlassDropdownPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

private final class GlassDropdownRimView: NSView {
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

    @available(*, unavailable)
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
        withEffectiveDrawingAppearance { tone in
            gradient.colors = AppearanceTokens.dropdownRimGradientColors(tone: tone).map(\.cgColor)
        }
    }
}

/// 玻璃下拉面板内容容器底衬，随深浅外观即时刷新半透明色温。
final class GlassDropdownContentView: NSView {
    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        withEffectiveDrawingAppearance { tone in
            layer?.backgroundColor = AppearanceTokens.dropdownContentTint(tone: tone).cgColor
        }
    }
}

/// 玻璃下拉面板行视图共享基类，统一处理圆角底衬、悬停跟踪与手型光标。
class GlassDropdownRowView: NSView {
    var isKeyboardSelected: Bool = false {
        didSet {
            guard oldValue != isKeyboardSelected else { return }
            selectionOrHoverDidChange()
            needsDisplay = true
        }
    }

    fileprivate(set) var isMouseHovered: Bool = false {
        didSet {
            guard oldValue != isMouseHovered else { return }
            selectionOrHoverDidChange()
            needsDisplay = true
        }
    }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        layer.cornerRadius = 6
        withEffectiveDrawingAppearance { tone in
            layer.backgroundColor = AppearanceTokens.dropdownRowFill(
                isSelected: isKeyboardSelected,
                isHovered: isMouseHovered,
                tone: tone
            ).cgColor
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

    func setMouseHoveredForTesting(_ hovered: Bool) {
        isMouseHovered = hovered
    }

    func selectionOrHoverDidChange() {}
}

/// 懒创建的非抢焦玻璃下拉面板宿主：
/// 首次 `show` 前不分配 `NSPanel` 或玻璃表面；统一负责多屏上下翻转定位、外部点击收起与淡入淡出动画。
final class GlassDropdownHost: NSObject {
    struct Configuration {
        let cornerRadius: CGFloat
        let animates: Bool
        let fadeInDuration: TimeInterval
        let fadeOutDuration: TimeInterval
        let minAvailableWidth: CGFloat
        let gap: CGFloat

        init(
            cornerRadius: CGFloat,
            animates: Bool,
            fadeInDuration: TimeInterval,
            fadeOutDuration: TimeInterval,
            minAvailableWidth: CGFloat,
            gap: CGFloat = 4
        ) {
            self.cornerRadius = cornerRadius
            self.animates = animates
            self.fadeInDuration = fadeInDuration
            self.fadeOutDuration = fadeOutDuration
            self.minAvailableWidth = minAvailableWidth
            self.gap = gap
        }
    }

    private let configuration: Configuration
    private let contentViewProvider: () -> NSView
    private let measuredWidthProvider: () -> CGFloat
    private let calculatedSizeProvider: (CGFloat) -> NSSize

    private var panel: GlassDropdownPanel?
    private weak var anchorView: NSView?
    private var horizontalInset: CGFloat = 0
    private var mouseMonitor: Any?
    private var windowObservers: [NSObjectProtocol] = []
    private var animationToken: UInt64 = 0
    private var isOpen = false

    var isShown: Bool { isOpen }
    var isPanelCreated: Bool { panel != nil }
    var panelFrame: NSRect { panel?.frame ?? .zero }

    /// 面板完全收起（淡出动画结束或无动画立即隐藏）后回调，供内容适配器释放行视图而不造成淡出闪白。
    var onDidHide: (() -> Void)?
    /// 调用方主动或外部事件触发关闭时立即回调。
    var onClose: (() -> Void)?

    init(
        configuration: Configuration,
        contentView: @escaping () -> NSView,
        measuredWidth: @escaping () -> CGFloat,
        calculatedSize: @escaping (CGFloat) -> NSSize
    ) {
        self.configuration = configuration
        self.contentViewProvider = contentView
        self.measuredWidthProvider = measuredWidth
        self.calculatedSizeProvider = calculatedSize
        super.init()
    }

    deinit {
        removeMonitorsAndObservers()
    }

    private func ensurePanel() -> GlassDropdownPanel {
        if let panel {
            return panel
        }

        let created = GlassDropdownPanel(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 120),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        created.isFloatingPanel = true
        created.level = .floating
        created.isOpaque = false
        created.backgroundColor = .clear
        created.hasShadow = true
        created.hidesOnDeactivate = false
        created.isReleasedWhenClosed = false
        created.collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary, .ignoresCycle]

        let hostView = GlassMaterialHostView(
            frame: created.contentLayoutRect,
            configuration: .init(
                cornerRadius: configuration.cornerRadius,
                fallbackMaterial: .popover,
                addsFallbackSpecularRim: false
            )
        )
        hostView.autoresizingMask = [.width, .height]
        created.contentView = hostView

        let contentView = contentViewProvider()
        contentView.translatesAutoresizingMaskIntoConstraints = false
        hostView.installContentView(contentView)

        let rimView = GlassDropdownRimView(frame: hostView.bounds, cornerRadius: configuration.cornerRadius)
        rimView.autoresizingMask = [.width, .height]
        hostView.addSubview(rimView)

        self.panel = created
        return created
    }

    func show(relativeTo anchorView: NSView, horizontalInset: CGFloat = 0) {
        guard let parentWindow = anchorView.window else { return }
        self.anchorView = anchorView
        self.horizontalInset = horizontalInset

        let panel = ensurePanel()
        animationToken &+= 1
        let wasOpen = isOpen
        isOpen = true

        let targetFrame = computedPanelFrame(for: anchorView, in: parentWindow)
        panel.setFrame(targetFrame, display: true)
        if panel.parent !== parentWindow {
            panel.parent?.removeChildWindow(panel)
            parentWindow.addChildWindow(panel, ordered: .above)
        }

        if !wasOpen {
            installMonitorsAndObservers(on: parentWindow)
            if configuration.animates && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
                panel.alphaValue = 0.0
                panel.orderFront(nil)
                NSAnimationContext.runAnimationGroup { ctx in
                    ctx.duration = configuration.fadeInDuration
                    ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.2, 0.8, 0.2, 1.0)
                    panel.animator().alphaValue = 1.0
                }
            } else {
                panel.alphaValue = 1.0
                panel.orderFront(nil)
            }
        }
    }

    func reposition(animated: Bool) {
        guard isOpen,
              let panel,
              let anchorView,
              let parentWindow = anchorView.window else {
            return
        }
        let targetFrame = computedPanelFrame(for: anchorView, in: parentWindow)
        if animated && configuration.animates && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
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

        animationToken &+= 1
        let token = animationToken

        if let panel {
            panel.parent?.removeChildWindow(panel)
            if configuration.animates && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion && panel.isVisible {
                NSAnimationContext.runAnimationGroup({ ctx in
                    ctx.duration = configuration.fadeOutDuration
                    ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                    panel.animator().alphaValue = 0.0
                }, completionHandler: { [weak self] in
                    guard let self, self.animationToken == token, !self.isOpen else { return }
                    self.panel?.orderOut(nil)
                    self.panel?.alphaValue = 1.0
                    self.onDidHide?()
                })
            } else {
                panel.orderOut(nil)
                panel.alphaValue = 1.0
                onDidHide?()
            }
        } else {
            onDidHide?()
        }

        onClose?()
    }

    private func computedPanelFrame(for anchorView: NSView, in parentWindow: NSWindow) -> NSRect {
        let anchorInWindow = anchorView.convert(anchorView.bounds, to: nil)
        let anchorScreen = parentWindow.convertToScreen(anchorInWindow)
        let screen = WindowFrameManager.bestScreen(
            for: anchorScreen,
            in: NSScreen.screens.map(ScreenMetrics.init(screen:))
        )
        let visibleFrame = screen?.visibleFrame ?? parentWindow.screen?.visibleFrame
        let availableWidth = max(anchorScreen.width - horizontalInset * 2, configuration.minAvailableWidth)
        let width = min(measuredWidthProvider(), availableWidth, visibleFrame?.width ?? availableWidth)
        let size = calculatedSizeProvider(width)
        let gap = configuration.gap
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
            if let panel = self.panel, event.window === panel {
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
            self?.reposition(animated: false)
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
