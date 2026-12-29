import AppKit
import Quartz
import SwiftUI
import UniformTypeIdentifiers

/// 缓存文件原生图标，避免滚动虚拟列表时反复触发 LaunchServices 查询。
/// 对外置卷或网络挂载路径仅按扩展名查内存 UTType 图标，避免失联卷在主线程阻塞。
@MainActor
final class ToolkitFileIconCache {
    static let shared = ToolkitFileIconCache()

    private let cache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 512
        return cache
    }()

    func icon(forPath path: String, isExternalOrNetwork: Bool, size: CGFloat = 32) -> NSImage {
        let ext = (path as NSString).pathExtension.lowercased()
        let baseKey = isExternalOrNetwork ? "__uttype__:\(ext)" : path
        let key = "\(Int(size)):\(baseKey)" as NSString
        if let cached = cache.object(forKey: key) {
            return cached
        }
        let rawIcon: NSImage
        if isExternalOrNetwork {
            let utType = ext.isEmpty ? .data : (UTType(filenameExtension: ext) ?? .data)
            rawIcon = NSWorkspace.shared.icon(for: utType)
        } else {
            rawIcon = NSWorkspace.shared.icon(forFile: path)
        }
        let sized = (rawIcon.copy() as? NSImage) ?? rawIcon
        sized.size = NSSize(width: size, height: size)
        cache.setObject(sized, forKey: key)
        return sized
    }
}

/// 在 SwiftUI 视图树中挂载轻量 AppKit 响应者以接管 `QLPreviewPanel`。
final class QuickLookResponderView: NSView {
    fileprivate weak var coordinator: QuickLookHost.Coordinator?

    override var acceptsFirstResponder: Bool { true }

    override func acceptsPreviewPanelControl(_ panel: QLPreviewPanel!) -> Bool {
        MainActor.assumeIsolated {
            coordinator?.previewURL != nil
        }
    }

    override func beginPreviewPanelControl(_ panel: QLPreviewPanel!) {
        MainActor.assumeIsolated {
            panel.dataSource = coordinator
            panel.delegate = coordinator
        }
    }

    override func endPreviewPanelControl(_ panel: QLPreviewPanel!) {
        MainActor.assumeIsolated {
            panel.dataSource = nil
            panel.delegate = nil
        }
    }
}

/// 桥接 `QLPreviewPanel` 生命周期与当前预览文件 URL 的宿主视图。
struct QuickLookHost: NSViewRepresentable {
    @Binding var previewURL: URL?
    @Binding var triggerToken: UInt64
    let onStepPreview: (String?, Int) -> URL?

    @MainActor
    final class Coordinator: NSObject, QLPreviewPanelDataSource, QLPreviewPanelDelegate {
        var previewURL: URL?
        weak var responderView: QuickLookResponderView?
        var lastHandledToken: UInt64 = 0
        var onStepPreview: ((String?, Int) -> URL?)?

        nonisolated func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int {
            MainActor.assumeIsolated {
                previewURL != nil ? 1 : 0
            }
        }

        nonisolated func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> (any QLPreviewItem)! {
            let resolvedURL: URL? = MainActor.assumeIsolated {
                guard index == 0 else { return nil }
                return previewURL
            }
            return resolvedURL as NSURL?
        }

        nonisolated func previewPanel(_ panel: QLPreviewPanel!, handle event: NSEvent!) -> Bool {
            guard let event, let action = QuickLookNavigation.action(for: event) else {
                return false
            }
            return MainActor.assumeIsolated {
                switch action {
                case .step(let delta):
                    guard previewURL != nil else { return false }
                    if let nextURL = onStepPreview?(previewURL?.path, delta) {
                        previewURL = nextURL
                        panel?.reloadData()
                    }
                    return true
                }
            }
        }
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> QuickLookResponderView {
        let view = QuickLookResponderView()
        view.coordinator = context.coordinator
        context.coordinator.responderView = view
        return view
    }

    func updateNSView(_ nsView: QuickLookResponderView, context: Context) {
        let coordinator = context.coordinator
        coordinator.responderView = nsView
        coordinator.onStepPreview = onStepPreview

        if previewURL == nil {
            coordinator.previewURL = nil
            coordinator.lastHandledToken = triggerToken
            if QLPreviewPanel.sharedPreviewPanelExists() {
                let panel = QLPreviewPanel.shared()
                let ownsPanel = (panel?.currentController as AnyObject?) === nsView
                    || (panel?.dataSource as AnyObject?) === coordinator
                if panel?.isVisible == true && ownsPanel {
                    panel?.orderOut(nil)
                }
            }
            return
        }

        guard triggerToken != coordinator.lastHandledToken else {
            return
        }
        coordinator.lastHandledToken = triggerToken

        let previousURL = coordinator.previewURL
        coordinator.previewURL = previewURL

        guard let url = previewURL else {
            return
        }

        let panel = QLPreviewPanel.shared()
        let ownsPanel = (panel?.currentController as AnyObject?) === nsView
            || (panel?.dataSource as AnyObject?) === coordinator
        if QLPreviewPanel.sharedPreviewPanelExists() && panel?.isVisible == true && ownsPanel && previousURL == url {
            panel?.orderOut(nil)
            return
        }

        nsView.window?.makeFirstResponder(nsView)
        panel?.makeKeyAndOrderFront(nil)
        panel?.reloadData()
    }

    static func dismantleNSView(_ nsView: QuickLookResponderView, coordinator: Coordinator) {
        coordinator.previewURL = nil
        if QLPreviewPanel.sharedPreviewPanelExists() {
            let panel = QLPreviewPanel.shared()
            let ownsPanel = (panel?.currentController as AnyObject?) === nsView
                || (panel?.dataSource as AnyObject?) === coordinator
            if ownsPanel {
                if panel?.isVisible == true {
                    panel?.orderOut(nil)
                }
                panel?.dataSource = nil
                panel?.delegate = nil
            }
        }
    }
}

/// 中栏分类空间分布单行：彩色方标图标 + 分类名 + 可选跨分类已选圆点 + 右侧等宽总字节占比。
struct LargeFileCategoryRow: View {
    let category: LargeFileCategoryFilter
    let title: String
    let bytesText: String
    let selectedCount: Int
    let isEmpty: Bool
    let isSelected: Bool
    let isDisabled: Bool
    let onSelect: () -> Void

    @State private var isHovered = false
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        Button(action: onSelect) {
            HStack(spacing: 10) {
                ToolkitSquircleIcon(
                    symbol: category.iconName,
                    topColor: category.iconGradientColors.top,
                    bottomColor: category.iconGradientColors.bottom,
                    size: 24,
                    iconSize: 12,
                    cornerRadius: 6.5,
                    isDimmed: isEmpty && !isSelected
                )

                Text(title)
                    .font(.system(size: 13, weight: isSelected ? .semibold : .medium))
                    .foregroundStyle(titleForeground)
                    .lineLimit(1)

                Spacer(minLength: 6)

                if category != .all && selectedCount > 0 {
                    Circle()
                        .fill(Color.accentColor)
                        .frame(width: 5, height: 5)
                }

                Text(bytesText)
                    .font(.system(size: 12, weight: isSelected ? .medium : .regular).monospacedDigit())
                    .foregroundStyle(bytesForeground)
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(rowBackground)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(isDisabled)
        .onHover { hovering in
            isHovered = hovering
        }
    }

    private var titleForeground: AnyShapeStyle {
        if isSelected {
            return AnyShapeStyle(Color.accentColor)
        }
        if isEmpty {
            return AnyShapeStyle(.secondary)
        }
        return AnyShapeStyle(.primary)
    }

    private var bytesForeground: AnyShapeStyle {
        if isSelected {
            return AnyShapeStyle(Color.accentColor)
        }
        if isEmpty {
            return AnyShapeStyle(.tertiary)
        }
        return AnyShapeStyle(.secondary)
    }

    private var rowBackground: Color {
        let palette = AppearanceTokens.SwiftUISurface(colorScheme: colorScheme)
        if isSelected {
            return palette.accentSelectionFill(strong: true)
        }
        if isHovered {
            return palette.rowHoverFill(subtle: false)
        }
        return .clear
    }
}

@MainActor
final class LargeFileRowMenuTarget: NSObject {
    let onQuickLook: () -> Void
    let onOpen: () -> Void
    let onReveal: () -> Void
    let onCopyPath: () -> Void

    init(
        onQuickLook: @escaping () -> Void,
        onOpen: @escaping () -> Void,
        onReveal: @escaping () -> Void,
        onCopyPath: @escaping () -> Void
    ) {
        self.onQuickLook = onQuickLook
        self.onOpen = onOpen
        self.onReveal = onReveal
        self.onCopyPath = onCopyPath
    }

    @objc func quickLookAction(_ sender: Any?) { onQuickLook() }
    @objc func openAction(_ sender: Any?) { onOpen() }
    @objc func revealAction(_ sender: Any?) { onReveal() }
    @objc func copyPathAction(_ sender: Any?) { onCopyPath() }
}

/// 表格对齐型大文件单行：`28x28` 原生图标、文件名与缩写路径、悬浮快捷操作、独立修改时间列与大小列。
struct LargeFileRow: View, Equatable {
    let row: LargeFileDisplayRow
    let isSelected: Bool
    let isFocused: Bool
    let isInteractionDisabled: Bool
    let onToggleSelection: () -> Void
    let onFocus: () -> Void
    let onQuickLook: () -> Void
    let onOpen: () -> Void
    let onReveal: () -> Void
    let onCopyPath: () -> Void

    @State private var isHovered = false
    @State private var lastClickUptime: TimeInterval = 0
    @Environment(\.colorScheme) private var colorScheme

    static func == (lhs: LargeFileRow, rhs: LargeFileRow) -> Bool {
        lhs.row == rhs.row
            && lhs.isSelected == rhs.isSelected
            && lhs.isFocused == rhs.isFocused
            && lhs.isInteractionDisabled == rhs.isInteractionDisabled
    }

    var body: some View {
        let item = row.item

        HStack(spacing: 10) {
            Button {
                onToggleSelection()
                onFocus()
            } label: {
                Image(systemName: isSelected ? "checkmark.square.fill" : "square")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(isSelected ? Color.accentColor : .secondary)
                    .frame(width: 18, height: 18)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(isInteractionDisabled)

            Image(nsImage: ToolkitFileIconCache.shared.icon(
                forPath: item.path,
                isExternalOrNetwork: row.isExternalOrNetwork,
                size: 28
            ))
            .resizable()
            .scaledToFit()
            .frame(width: 28, height: 28)

            VStack(alignment: .leading, spacing: 2.5) {
                HStack(spacing: 6) {
                    Text(item.name)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .truncationMode(.middle)

                    if let volumeName = item.volumeName, !volumeName.isEmpty {
                        Text(volumeName)
                            .font(.system(size: 10))
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(Color.primary.opacity(0.06))
                            .clipShape(Capsule())
                            .lineLimit(1)
                    }
                }

                Text(row.displayParent)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            .frame(minWidth: 100, maxWidth: .infinity, alignment: .leading)
            .layoutPriority(1)

            if isHovered || isFocused {
                HStack(spacing: 2) {
                    hoverIconButton(symbol: "eye", help: L("toolkit.largeFiles.action.quickLook"), action: onQuickLook)
                    hoverIconButton(symbol: "folder", help: L("toolkit.largeFiles.action.revealInFinder"), action: onReveal)
                    hoverIconButton(symbol: "arrow.up.forward.square", help: L("toolkit.largeFiles.action.open"), action: onOpen)
                    hoverIconButton(symbol: "ellipsis", help: L("toolkit.largeFiles.action.more"), action: presentMoreMenu)
                }
            }

            Text(row.formattedModified)
                .font(.system(size: 12).monospacedDigit())
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .frame(width: 118, alignment: .trailing)

            Text(row.formattedSize)
                .font(.system(size: 13, weight: .semibold).monospacedDigit())
                .foregroundStyle(.primary)
                .lineLimit(1)
                .frame(width: 78, alignment: .trailing)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 9)
        .frame(maxWidth: .infinity, minHeight: 54, alignment: .leading)
        .background(rowBackground)
        .clipped()
        .contentShape(Rectangle())
        .onTapGesture {
            let now = ProcessInfo.processInfo.systemUptime
            if isFocused && (now - lastClickUptime) <= NSEvent.doubleClickInterval {
                lastClickUptime = 0
                onQuickLook()
            } else {
                lastClickUptime = now
                onFocus()
            }
        }
        .onHover { hovering in
            isHovered = hovering
        }
        .contextMenu {
            Button(L("toolkit.largeFiles.action.quickLook"), action: onQuickLook)
                .disabled(isInteractionDisabled)
            Button(L("toolkit.largeFiles.action.open"), action: onOpen)
                .disabled(isInteractionDisabled)
            Button(L("toolkit.largeFiles.action.revealInFinder"), action: onReveal)
                .disabled(isInteractionDisabled)
            Divider()
            Button(L("toolkit.largeFiles.action.copyPath"), action: onCopyPath)
        }
    }

    private func presentMoreMenu() {
        let target = LargeFileRowMenuTarget(
            onQuickLook: onQuickLook,
            onOpen: onOpen,
            onReveal: onReveal,
            onCopyPath: onCopyPath
        )
        let menu = NSMenu()
        let quickLookItem = NSMenuItem(
            title: L("toolkit.largeFiles.action.quickLook"),
            action: #selector(LargeFileRowMenuTarget.quickLookAction(_:)),
            keyEquivalent: ""
        )
        quickLookItem.target = target
        quickLookItem.isEnabled = !isInteractionDisabled
        menu.addItem(quickLookItem)

        let openItem = NSMenuItem(
            title: L("toolkit.largeFiles.action.open"),
            action: #selector(LargeFileRowMenuTarget.openAction(_:)),
            keyEquivalent: ""
        )
        openItem.target = target
        openItem.isEnabled = !isInteractionDisabled
        menu.addItem(openItem)

        let revealItem = NSMenuItem(
            title: L("toolkit.largeFiles.action.revealInFinder"),
            action: #selector(LargeFileRowMenuTarget.revealAction(_:)),
            keyEquivalent: ""
        )
        revealItem.target = target
        revealItem.isEnabled = !isInteractionDisabled
        menu.addItem(revealItem)

        menu.addItem(.separator())

        let copyItem = NSMenuItem(
            title: L("toolkit.largeFiles.action.copyPath"),
            action: #selector(LargeFileRowMenuTarget.copyPathAction(_:)),
            keyEquivalent: ""
        )
        copyItem.target = target
        menu.addItem(copyItem)

        withExtendedLifetime(target) {
            let app: NSApplication? = NSApp
            if let event = app?.currentEvent, let view = event.window?.contentView {
                NSMenu.popUpContextMenu(menu, with: event, for: view)
            } else {
                menu.popUp(positioning: nil, at: NSEvent.mouseLocation, in: nil)
            }
        }
    }

    private var rowBackground: Color {
        let palette = AppearanceTokens.SwiftUISurface(colorScheme: colorScheme)
        if isFocused {
            return palette.accentSelectionFill(strong: false)
        }
        if isHovered {
            return palette.rowHoverFill(subtle: true)
        }
        return .clear
    }

    private func hoverIconButton(symbol: String, help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .frame(width: 24, height: 24)
                .background(Color.primary.opacity(isHovered ? 0.06 : 0.03))
                .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
        .buttonStyle(.plain)
        .help(help)
        .disabled(isInteractionDisabled)
    }
}

/// 可点击的表头排序按钮：展示列标题与当前激活排序方向箭头，贴合原生表格排序习惯。
struct TableSortHeaderButton: View {
    let title: String
    let column: LargeFileSortColumn
    let activeColumn: LargeFileSortColumn
    let isAscending: Bool
    let alignment: Alignment
    let isDisabled: Bool
    let onTap: () -> Void

    @State private var isHovered = false
    @Environment(\.colorScheme) private var colorScheme

    private var isActive: Bool {
        column == activeColumn
    }

    var body: some View {
        Button(action: onTap) {
            HStack(spacing: 4) {
                if alignment == .trailing {
                    Spacer(minLength: 0)
                }

                Text(title)
                    .font(.system(size: 11.5, weight: isActive ? .semibold : .medium))
                    .foregroundStyle(isActive ? .primary : .secondary)
                    .lineLimit(1)

                if isActive {
                    Image(systemName: isAscending ? "chevron.up" : "chevron.down")
                        .font(.system(size: 8.5, weight: .semibold))
                        .foregroundStyle(.secondary)
                }

                if alignment == .leading {
                    Spacer(minLength: 0)
                }
            }
            .padding(.horizontal, 4)
            .padding(.vertical, 3)
            .background(
                RoundedRectangle(cornerRadius: 4, style: .continuous)
                    .fill(isHovered && !isDisabled ? AppearanceTokens.SwiftUISurface(colorScheme: colorScheme).controlHoverFill : .clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(isDisabled)
        .onHover { isHovered = $0 }
    }
}

