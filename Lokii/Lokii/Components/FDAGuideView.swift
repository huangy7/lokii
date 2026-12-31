import SwiftUI
import AppKit

// MARK: - Pasteboard Writer for .app Bundle
final class AppBundlePasteboardWriter: NSObject, NSPasteboardWriting {
    let url: URL

    init(url: URL) {
        self.url = url
    }

    func writableTypes(for pasteboard: NSPasteboard) -> [NSPasteboard.PasteboardType] {
        [
            .fileURL,
            .URL,
            NSPasteboard.PasteboardType("NSFilenamesPboardType"),
            NSPasteboard.PasteboardType("com.apple.pasteboard.promised-file-url"),
            .string
        ]
    }

    func pasteboardPropertyList(forType type: NSPasteboard.PasteboardType) -> Any? {
        switch type {
        case .fileURL, .URL, NSPasteboard.PasteboardType("com.apple.pasteboard.promised-file-url"):
            return url.absoluteString
        case NSPasteboard.PasteboardType("NSFilenamesPboardType"):
            return [url.path]
        case .string:
            return url.path
        default:
            return nil
        }
    }
}

// MARK: - Draggable NSView (conforming to NSDraggingSource)
final class DraggableIconNSView: NSView, NSDraggingSource {
    var appURL: URL
    var size: CGFloat
    private var mouseDownPoint: NSPoint?
    private var hasBegunDragging = false

    /// 供测试验证按下、抬起及拖拽会话结束后的内部追踪状态复位
    var hasActiveDragTracking: Bool {
        mouseDownPoint != nil || hasBegunDragging
    }

    init(appURL: URL, size: CGFloat) {
        self.appURL = appURL
        self.size = size
        super.init(frame: NSRect(x: 0, y: 0, width: size, height: size))
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    // 明确禁止此区域触发窗口背景拖拽，避免 macOS 13–15 抢先劫持图标拖放手势
    override var mouseDownCanMoveWindow: Bool { false }

    // 浮窗处于非激活态（系统设置或「+」文件选择器在前台）时允许首击直接起拖
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    // 延迟窗口置前，确保从非激活浮窗直接拖出图标时不会将应用其他窗口遮挡在系统设置之上
    override func shouldDelayWindowOrdering(for event: NSEvent) -> Bool { true }

    override func resetCursorRects() {
        super.resetCursorRects()
        addCursorRect(bounds, cursor: .openHand)
    }

    override func mouseDown(with event: NSEvent) {
        mouseDownPoint = convert(event.locationInWindow, from: nil)
        hasBegunDragging = false
    }

    override func mouseDragged(with event: NSEvent) {
        guard !hasBegunDragging, let mouseDownPoint = mouseDownPoint else { return }
        let currentPoint = convert(event.locationInWindow, from: nil)
        let distance = hypot(currentPoint.x - mouseDownPoint.x, currentPoint.y - mouseDownPoint.y)
        guard distance > 3 else { return }

        hasBegunDragging = true
        beginAppDrag(with: event)
    }

    override func mouseUp(with event: NSEvent) {
        resetDragTracking()
    }

    func resetDragTracking() {
        mouseDownPoint = nil
        hasBegunDragging = false
    }

    private func beginAppDrag(with event: NSEvent) {
        let writer = AppBundlePasteboardWriter(url: appURL)
        let draggingItem = NSDraggingItem(pasteboardWriter: writer)

        let icon = dragIconImage()
        let dragPoint = convert(event.locationInWindow, from: nil)
        let dragFrame = NSRect(
            x: dragPoint.x - size / 2,
            y: dragPoint.y - size / 2,
            width: size,
            height: size
        )
        draggingItem.setDraggingFrame(dragFrame, contents: icon)

        NSApp.preventWindowOrdering()
        let session = beginDraggingSession(with: [draggingItem], event: event, source: self)
        session.animatesToStartingPositionsOnCancelOrFail = true
        session.draggingFormation = .none
    }

    private func dragIconImage() -> NSImage {
        if let customIcon = NSImage(named: "AppIcon"), customIcon.isValid,
           let copy = customIcon.copy() as? NSImage {
            copy.size = NSSize(width: size, height: size)
            return copy
        }
        let fileIcon = NSWorkspace.shared.icon(forFile: appURL.path)
        fileIcon.size = NSSize(width: size, height: size)
        return fileIcon
    }

    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
        .copy
    }

    func draggingSession(_ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
        // 系统在启动拖拽会话后会接管事件流且不再回调 mouseUp，在此统一复位追踪状态
        resetDragTracking()
    }

    func ignoreModifierKeys(for session: NSDraggingSession) -> Bool {
        true
    }
}

// MARK: - SwiftUI Representable for Drag Area
private struct DraggableAppBadgeRepresentable: NSViewRepresentable {
    let appURL: URL
    let size: CGFloat

    func makeNSView(context: Context) -> DraggableIconNSView {
        DraggableIconNSView(appURL: appURL, size: size)
    }

    func updateNSView(_ nsView: DraggableIconNSView, context: Context) {
        nsView.appURL = appURL
        nsView.size = size
    }
}

// MARK: - FDA Guide View (Apple Native White Style with Direct Drag)
struct FDAGuideView: View {
    let topInset: CGFloat
    let presentationStyle: FDAGuidePresentationStyle
    let appURL: URL
    let onRevealInFinder: () -> Void
    let onLater: (Bool) -> Void
    let onOpenSettings: (Bool) -> Void

    @State private var dontShowAgain: Bool
    @State private var isFinderHovered = false

    init(
        topInset: CGFloat = 32,
        presentationStyle: FDAGuidePresentationStyle = .current,
        appURL: URL = FDAGuideEnvironment.live.resolvedAppURL,
        initialDontShowAgain: Bool = false,
        onRevealInFinder: @escaping () -> Void = {},
        onLater: @escaping (Bool) -> Void,
        onOpenSettings: @escaping (Bool) -> Void
    ) {
        self.topInset = topInset
        self.presentationStyle = presentationStyle
        self.appURL = appURL
        self._dontShowAgain = State(initialValue: initialDontShowAgain)
        self.onRevealInFinder = onRevealInFinder
        self.onLater = onLater
        self.onOpenSettings = onOpenSettings
    }

    var body: some View {
        VStack(spacing: 0) {
            // Main Alert Lockup (Horizontal: Left Draggable Icon + Right Texts)
            HStack(alignment: .top, spacing: 18) {
                // Left: Draggable App Icon Lockup (macOS 13–27.2 拖入列表，macOS 27.3+ 可拖入「+」文件选择器)
                VStack(spacing: 6) {
                    appIconBadge(size: 54)

                    HStack(spacing: 3) {
                        Image(systemName: "hand.draw.fill")
                            .font(.system(size: 8.5))
                        Text(L("fda.drag.badge"))
                            .font(.system(size: 10, weight: .medium))
                    }
                    .foregroundColor(.secondary)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(
                        Capsule()
                            .fill(Color(nsColor: .quaternaryLabelColor).opacity(0.35))
                    )
                }
                .contentShape(Rectangle())
                // 将原生拖拽手势层覆盖整个图标与“可拖拽”胶囊组合，避免拖到胶囊时失效
                .overlay {
                    DraggableAppBadgeRepresentable(appURL: appURL, size: 54)
                }

                // Right: Text info & Finder reveal link
                VStack(alignment: .leading, spacing: 6) {
                    Text(L("fda.title"))
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundColor(.primary)

                    Text(L(presentationStyle.descriptionKey))
                        .font(.system(size: 12))
                        .foregroundColor(.secondary)
                        .lineSpacing(3)
                        .fixedSize(horizontal: false, vertical: true)

                    Button {
                        onRevealInFinder()
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "folder")
                                .font(.system(size: 10.5))
                            Text(L("fda.showInFinder"))
                                .font(.system(size: 11))
                        }
                        .foregroundColor(.accentColor)
                    }
                    .buttonStyle(.plain)
                    .padding(.top, 2)
                    .onHover { isHovered in
                        setPointingHandHover(isHovered)
                    }
                }
            }
            .padding(.top, topInset)

            Spacer(minLength: 14)

            // Bottom Actions Bar
            bottomBar
        }
        .padding(.horizontal, 22)
        .padding(.bottom, 16)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(nsColor: .windowBackgroundColor))
        // 忽略顶部容器安全区使背景与 topInset 精确对齐窗口顶边，配合控制器固定内容尺寸杜绝底部多余留白
        .ignoresSafeArea(.container, edges: .top)
        .onDisappear {
            setPointingHandHover(false)
        }
    }

    private func setPointingHandHover(_ hovering: Bool) {
        if hovering && !isFinderHovered {
            isFinderHovered = true
            NSCursor.pointingHand.push()
        } else if !hovering && isFinderHovered {
            isFinderHovered = false
            NSCursor.pop()
        }
    }

    // MARK: - Bottom Actions Bar
    private var bottomBar: some View {
        HStack(alignment: .center) {
            Toggle(L("fda.dontShowAgain"), isOn: $dontShowAgain)
                .toggleStyle(.checkbox)
                .font(.system(size: 11.5))
                .foregroundColor(.secondary)

            Spacer()

            HStack(spacing: 10) {
                Button(L("fda.later")) {
                    onLater(dontShowAgain)
                }
                .keyboardShortcut(.cancelAction)
                .buttonStyle(.bordered)
                .controlSize(.regular)

                Button {
                    onOpenSettings(dontShowAgain)
                } label: {
                    HStack(spacing: 4) {
                        Text(L("fda.openSystemSettings"))
                            .font(.system(size: 12, weight: .medium))
                        Image(systemName: "arrow.up.forward.app")
                            .font(.system(size: 10, weight: .semibold))
                    }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .controlSize(.regular)
            }
        }
    }

    // MARK: - App Icon Badge
    private func appIconBadge(size: CGFloat) -> some View {
        Group {
            if let customIcon = NSImage(named: "AppIcon"), customIcon.isValid {
                Image(nsImage: customIcon)
                    .resizable()
                    .scaledToFit()
                    .frame(width: size, height: size)
                    .clipShape(RoundedRectangle(cornerRadius: 13.5, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 13.5, style: .continuous)
                            .strokeBorder(Color(nsColor: .separatorColor).opacity(0.35), lineWidth: 0.5)
                    )
                    .shadow(color: Color.black.opacity(0.12), radius: 6, x: 0, y: 3)
            } else {
                ZStack {
                    RoundedRectangle(cornerRadius: 13.5, style: .continuous)
                        .fill(
                            LinearGradient(
                                colors: [Color.accentColor, Color(nsColor: .systemIndigo)],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            )
                        )
                        .frame(width: size, height: size)
                        .overlay(
                            RoundedRectangle(cornerRadius: 13.5, style: .continuous)
                                .strokeBorder(Color.white.opacity(0.24), lineWidth: 1)
                        )
                        .shadow(color: Color.black.opacity(0.14), radius: 6, x: 0, y: 3)

                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 24, weight: .bold))
                        .foregroundColor(.white)
                }
            }
        }
    }
}
