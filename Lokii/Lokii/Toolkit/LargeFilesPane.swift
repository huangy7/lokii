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
private struct LargeFileCategoryRow: View {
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
        if isSelected {
            return Color.accentColor.opacity(colorScheme == .dark ? 0.22 : 0.12)
        }
        if isHovered {
            return Color.primary.opacity(colorScheme == .dark ? 0.06 : 0.04)
        }
        return .clear
    }
}

@MainActor
private final class LargeFileRowMenuTarget: NSObject {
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
private struct LargeFileRow: View, Equatable {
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
        if isFocused {
            return Color.accentColor.opacity(colorScheme == .dark ? 0.18 : 0.085)
        }
        if isHovered {
            return Color.primary.opacity(colorScheme == .dark ? 0.05 : 0.03)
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
private struct TableSortHeaderButton: View {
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
                    .fill(isHovered && !isDisabled ? Color.primary.opacity(colorScheme == .dark ? 0.08 : 0.05) : .clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(isDisabled)
        .onHover { isHovered = $0 }
    }
}

/// 大文件清理主面板：中栏分类空间分布 + 右栏高呼吸感文件清单 + 底部常驻汇总清理栏。
struct LargeFilesPane: View {
    struct InfoBadge: Identifiable, Equatable {
        let id: String
        let text: String
        let tint: Color
    }

    @ObservedObject var viewModel: LargeFilesViewModel
    let hostWindowProvider: @MainActor () -> NSWindow?

    @State private var isTrashing = false
    @State private var isInfoPopoverPresented = false
    @State private var focusedItemPath: String?
    @State private var refreshRotationDegrees: Double = 0
    @State private var quickLookURL: URL?
    @State private var quickLookTriggerToken: UInt64 = 0
    @State private var quickLookScrollTargetPath: String?
    @State private var actionWarningMessage: String?
    @State private var actionWarningDismissTask: Task<Void, Never>?
    @State private var localizationRevision = 0
    @Environment(\.colorScheme) private var colorScheme

    private static let byteFormatter: ByteCountFormatter = {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .file
        return formatter
    }()

    private static let dateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateFormat = "yyyy/M/d HH:mm"
        return formatter
    }()

    // MARK: - Testable Pure Helpers

    static func canQueryScope(
        includePrimary: Bool,
        selectedVolumeIds: Set<String>,
        scopePath: String?
    ) -> Bool {
        if let scopePath, !scopePath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return true
        }
        return includePrimary || !selectedVolumeIds.isEmpty
    }

    static func infoBadges(from stats: FfiLargeFilesStats) -> [InfoBadge] {
        var badges: [InfoBadge] = []
        if stats.skippedOfflineVolumes > 0 {
            badges.append(InfoBadge(
                id: "offlineVolumes",
                text: String(format: L("toolkit.largeFiles.info.offlineVolumes"), Int(clamping: stats.skippedOfflineVolumes)),
                tint: .secondary
            ))
        }
        if stats.truncatedCount > 0 {
            badges.append(InfoBadge(
                id: "truncatedCount",
                text: String(format: L("toolkit.largeFiles.info.truncatedCount"), Int(clamping: stats.truncatedCount)),
                tint: .orange
            ))
        }
        return badges
    }

    static func formatBytes(_ bytes: UInt64) -> String {
        guard bytes > 0 else {
            return L("toolkit.largeFiles.zeroBytes")
        }
        return byteFormatter.string(fromByteCount: Int64(clamping: bytes))
    }

    static func formatTimestamp(_ epochSeconds: UInt64) -> String {
        guard epochSeconds > 0 else { return "—" }
        return dateFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(epochSeconds)))
    }

    private var canQueryCurrentScope: Bool {
        Self.canQueryScope(
            includePrimary: viewModel.includePrimary,
            selectedVolumeIds: viewModel.selectedVolumeIds,
            scopePath: viewModel.scopePath
        )
    }

    private var visibleRows: [LargeFileDisplayRow] {
        viewModel.displayedRows
    }

    private var controlsLocked: Bool {
        isTrashing
    }

    var body: some View {
        let _ = localizationRevision

        VStack(spacing: 0) {
            HStack(spacing: 0) {
                categoryColumn

                Divider()

                mainDetailWorkspace
                    .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
            }
            .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)

            Divider()

            permanentBottomBar
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(nsColor: .textBackgroundColor))
        .background(
            QuickLookHost(
                previewURL: $quickLookURL,
                triggerToken: $quickLookTriggerToken,
                onStepPreview: { currentPath, delta in
                    stepQuickLook(from: currentPath, delta: delta)
                }
            )
            .frame(width: 0, height: 0)
        )
        .searchable(
            text: $viewModel.searchQuery,
            placement: .toolbar,
            prompt: L("toolkit.largeFiles.searchPlaceholder")
        )
        .toolbar {
            ToolbarItem(placement: .automatic) {
                Button {
                    triggerRefresh(animate: true)
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 13, weight: .medium))
                        .rotationEffect(.degrees(refreshRotationDegrees))
                }
                .keyboardShortcut("r", modifiers: .command)
                .help(L("toolkit.largeFiles.refreshTooltip"))
                .disabled(!canQueryCurrentScope || isTrashing)
            }
        }
        .onChange(of: viewModel.includePrimary) { _ in
            viewModel.refresh()
        }
        .onChange(of: viewModel.selectedVolumeIds) { _ in
            viewModel.refresh()
        }
        .onChange(of: viewModel.scopePath) { _ in
            viewModel.refresh()
        }
        .onChange(of: viewModel.minSizeBytes) { _ in
            viewModel.refresh()
        }
        .onDisappear {
            actionWarningDismissTask?.cancel()
            dismissQuickLook()
        }
        .onReceive(NotificationCenter.default.publisher(for: L10n.languageChangedNotification)) { _ in
            localizationRevision &+= 1
        }
        .onReceive(NotificationCenter.default.publisher(for: SearchEngine.configReloadedNotification)) { _ in
            guard !isTrashing, (hostWindowProvider()?.isVisible ?? true) else { return }
            triggerRefresh(animate: false)
        }
        .onReceive(NotificationCenter.default.publisher(for: SearchEngine.volumeStatusesChangedNotification)) { _ in
            guard !isTrashing, (hostWindowProvider()?.isVisible ?? true) else { return }
            triggerRefresh(animate: false)
        }
    }

    private func triggerRefresh(animate: Bool) {
        if animate {
            withAnimation(.easeInOut(duration: 0.42)) {
                refreshRotationDegrees += 360
            }
        }
        viewModel.refreshVolumeScopes()
        viewModel.refresh()
    }

    // MARK: - 中栏：分类空间分布

    private var categoryColumn: some View {
        VStack(spacing: 4) {
            ForEach(LargeFileCategoryFilter.allCases) { category in
                let stat = viewModel.stats.map { category.stat(in: $0.categories) }
                let bytes = stat?.bytes ?? 0
                LargeFileCategoryRow(
                    category: category,
                    title: categoryTitle(category),
                    bytesText: Self.formatBytes(bytes),
                    selectedCount: viewModel.selectedCount(in: category),
                    isEmpty: bytes == 0,
                    isSelected: viewModel.categoryFilter == category,
                    isDisabled: controlsLocked
                ) {
                    guard viewModel.categoryFilter != category else { return }
                    focusedItemPath = nil
                    viewModel.categoryFilter = category
                    if canQueryCurrentScope {
                        viewModel.refresh()
                    }
                }
            }

            Spacer(minLength: 0)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 12)
        .frame(width: 200)
        .frame(maxHeight: .infinity, alignment: .top)
        .background(Color.primary.opacity(colorScheme == .dark ? 0.03 : 0.018))
    }

    // MARK: - 右栏：标题与文件主工作区

    private var mainDetailWorkspace: some View {
        VStack(spacing: 0) {
            warningAndErrorSection

            if !canQueryCurrentScope {
                noScopeSelectedState
            } else {
                headerAndFilterSection
                    .padding(.horizontal, 16)
                    .padding(.top, 14)
                    .padding(.bottom, 10)

                if viewModel.items.isEmpty && !viewModel.isLoading && viewModel.errorMessage == nil {
                    Divider()
                    noLargeFilesState
                } else {
                    let rows = visibleRows
                    if rows.isEmpty && !viewModel.searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        Divider()
                        filteredOutEmptyView
                    } else if !rows.isEmpty {
                        tableColumnHeader
                        Divider()
                        resultsListView(rows: rows)
                    } else {
                        Divider()
                        Spacer(minLength: 0)
                    }
                }
            }
        }
        .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
    }

    private var headerAndFilterSection: some View {
        let stats = viewModel.stats
        let badges = stats.map(Self.infoBadges(from:)) ?? []
        let allSelected = viewModel.isAllDisplayedSelected()

        return VStack(alignment: .leading, spacing: 8) {
            Text(categoryTitle(viewModel.categoryFilter))
                .font(.system(size: 18, weight: .bold))
                .foregroundStyle(.primary)

            HStack(spacing: 12) {
                VolumeScopePicker(
                    includePrimary: $viewModel.includePrimary,
                    selectedVolumeIds: $viewModel.selectedVolumeIds,
                    volumeOptions: viewModel.volumeOptions,
                    scopePath: viewModel.scopePath,
                    onSelectFolder: { viewModel.scopePath = $0 },
                    onClearScopePath: { viewModel.scopePath = nil },
                    isDisabled: controlsLocked,
                    hostWindowProvider: hostWindowProvider,
                    prefixLabel: L("toolkit.largeFiles.filterLocationPrefix"),
                    useInlineStyle: true
                )

                ToolkitMinSizePicker(
                    minSizeBytes: $viewModel.minSizeBytes,
                    isDisabled: controlsLocked,
                    prefixLabel: L("toolkit.largeFiles.filterMinSizePrefix"),
                    useInlineStyle: true
                )

                if !badges.isEmpty {
                    Button {
                        isInfoPopoverPresented.toggle()
                    } label: {
                        Image(systemName: "info.circle")
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.borderless)
                    .popover(isPresented: $isInfoPopoverPresented, arrowEdge: .bottom) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(L("toolkit.largeFiles.infoDetailsTitle"))
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(.primary)

                            ForEach(badges) { badge in
                                Text(badge.text)
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(badge.tint)
                            }
                        }
                        .padding(12)
                        .frame(minWidth: 210, alignment: .leading)
                    }
                }

                Spacer(minLength: 8)

                Button(
                    allSelected
                        ? L("toolkit.largeFiles.deselectAll")
                        : L("toolkit.largeFiles.selectAll")
                ) {
                    viewModel.toggleSelectAllDisplayed()
                }
                .buttonStyle(.borderless)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Color.accentColor)
                .fixedSize()
                .disabled(isTrashing || visibleRows.isEmpty)
            }
        }
    }

    private var tableColumnHeader: some View {
        let allSelected = viewModel.isAllDisplayedSelected()
        let partialSelected = viewModel.isPartiallyDisplayedSelected()
        let headerSymbol = allSelected
            ? "checkmark.square.fill"
            : (partialSelected ? "minus.square.fill" : "square")

        return VStack(spacing: 0) {
            Divider()

            HStack(spacing: 10) {
                Button {
                    viewModel.toggleSelectAllDisplayed()
                } label: {
                    Image(systemName: headerSymbol)
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(allSelected || partialSelected ? Color.accentColor : .secondary)
                        .frame(width: 18, height: 18)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(isTrashing || visibleRows.isEmpty)

                TableSortHeaderButton(
                    title: L("toolkit.largeFiles.column.name"),
                    column: .name,
                    activeColumn: viewModel.sortColumn,
                    isAscending: viewModel.sortAscending,
                    alignment: .leading,
                    isDisabled: controlsLocked
                ) {
                    focusedItemPath = nil
                    viewModel.toggleSort(by: .name)
                }
                .frame(minWidth: 100, maxWidth: .infinity, alignment: .leading)

                TableSortHeaderButton(
                    title: L("toolkit.largeFiles.column.modified"),
                    column: .modified,
                    activeColumn: viewModel.sortColumn,
                    isAscending: viewModel.sortAscending,
                    alignment: .trailing,
                    isDisabled: controlsLocked
                ) {
                    focusedItemPath = nil
                    viewModel.toggleSort(by: .modified)
                }
                .frame(width: 118, alignment: .trailing)

                TableSortHeaderButton(
                    title: L("toolkit.largeFiles.column.size"),
                    column: .size,
                    activeColumn: viewModel.sortColumn,
                    isAscending: viewModel.sortAscending,
                    alignment: .trailing,
                    isDisabled: controlsLocked
                ) {
                    focusedItemPath = nil
                    viewModel.toggleSort(by: .size)
                }
                .frame(width: 78, alignment: .trailing)
            }
            .padding(.horizontal, 16)
            .frame(height: 32)
            .background(Color.primary.opacity(colorScheme == .dark ? 0.025 : 0.015))
        }
    }

    private func resultsListView(rows: [LargeFileDisplayRow]) -> some View {
        let resolvedFocusedPath = focusedItemPath

        return ScrollViewReader { scrollProxy in
            ScrollView(.vertical, showsIndicators: true) {
                LazyVStack(spacing: 0) {
                    ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
                        LargeFileRow(
                            row: row,
                            isSelected: viewModel.selectedPaths.contains(row.item.path),
                            isFocused: resolvedFocusedPath == row.item.path,
                            isInteractionDisabled: isTrashing,
                            onToggleSelection: { viewModel.toggleSelection(for: row.item.path) },
                            onFocus: { focusedItemPath = row.item.path },
                            onQuickLook: { triggerQuickLook(for: row.item) },
                            onOpen: { openItem(row.item) },
                            onReveal: { revealItem(row.item) },
                            onCopyPath: { copyItemPath(row.item) }
                        )
                        .equatable()
                        .id(row.id)

                        if index < rows.count - 1 {
                            Divider()
                                .opacity(0.6)
                        }
                    }
                }
            }
            .id(viewModel.categoryFilter)
            .scrollIndicators(.visible)
            .frame(minWidth: 0, maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
            .onChange(of: quickLookScrollTargetPath) { targetPath in
                guard let targetPath else { return }
                scrollProxy.scrollTo(targetPath)
            }
        }
    }

    // MARK: - 底部常驻汇总清理栏

    private var permanentBottomBar: some View {
        let selectedCount = viewModel.selectedCount
        let selectedBytes = viewModel.selectedTotalBytes
        let totalBytes = viewModel.allFilesTotalBytes

        return HStack(spacing: 16) {
            if selectedCount > 0 {
                Button(L("toolkit.largeFiles.clearSelection")) {
                    viewModel.clearSelection()
                }
                .controlSize(.regular)
                .disabled(isTrashing)
            }

            Spacer(minLength: 12)

            HStack(spacing: 16) {
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Text(Self.formatBytes(selectedBytes))
                        .font(.system(size: 16, weight: .semibold).monospacedDigit())
                        .foregroundStyle(selectedCount > 0 ? Color.accentColor : Color.primary)
                        .lineLimit(1)

                    Text(
                        selectedCount > 0
                            ? String(format: L("toolkit.largeFiles.bottomSelectedCountLabel"), selectedCount)
                            : L("toolkit.largeFiles.bottomSelectedLabel")
                    )
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                }

                Divider()
                    .frame(height: 18)

                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Text(Self.formatBytes(totalBytes))
                        .font(.system(size: 16, weight: .semibold).monospacedDigit())
                        .foregroundStyle(.primary)
                        .lineLimit(1)

                    Text(L("toolkit.largeFiles.bottomTotalLabel"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
            }

            Button {
                moveSelectedToTrash()
            } label: {
                HStack(spacing: 6) {
                    if isTrashing {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Image(systemName: "trash")
                            .font(.system(size: 12.5, weight: .medium))
                    }
                    Text(L("toolkit.largeFiles.moveToTrash"))
                        .font(.system(size: 13, weight: .semibold))
                }
                .frame(minWidth: 124, minHeight: 32)
            }
            .buttonStyle(.borderedProminent)
            .tint(.accentColor)
            .clipShape(Capsule())
            .disabled(selectedCount == 0 || isTrashing)
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 12)
        .background(.bar)
    }

    // MARK: - Banners & Empty States

    @ViewBuilder
    private var warningAndErrorSection: some View {
        if let actionWarningMessage {
            insetBanner(message: actionWarningMessage)
                .padding(.horizontal, 24)
                .padding(.top, 10)
        }
        if let errorMessage = viewModel.errorMessage {
            insetBanner(message: errorMessage)
                .padding(.horizontal, 24)
                .padding(.top, 10)
        }
    }

    private func insetBanner(message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
            Text(message)
                .font(.system(size: 12))
                .foregroundStyle(.primary)
                .fixedSize(horizontal: false, vertical: true)
            Spacer()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(Color.orange.opacity(0.10))
        )
    }

    private var noScopeSelectedState: some View {
        VStack(spacing: 12) {
            Image(systemName: "externaldrive.badge.questionmark")
                .font(.system(size: 34, weight: .light))
                .foregroundStyle(.tertiary)

            Text(L("toolkit.largeFiles.noScopeTitle"))
                .font(.system(size: 15, weight: .semibold))

            Text(L("toolkit.largeFiles.noScopeDescription"))
                .font(.system(size: 12.5))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 360)

            HStack(spacing: 8) {
                Button(L("toolkit.largeFiles.includePrimaryAction")) {
                    viewModel.includePrimary = true
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)

                Button(L("toolkit.largeFiles.quickChooseFolder")) {
                    presentQuickFolderPicker()
                }
                .controlSize(.small)
            }
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var noLargeFilesState: some View {
        VStack(spacing: 12) {
            Image(systemName: "checkmark.circle")
                .font(.system(size: 34, weight: .light))
                .foregroundStyle(.tertiary)

            Text(L("toolkit.largeFiles.summary.empty"))
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(.primary)

            Text(L("toolkit.largeFiles.emptySuggestDescription"))
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 360)

            HStack(spacing: 8) {
                if viewModel.minSizeBytes > ToolkitMinSizePreset.hundredMB.rawValue {
                    Button(L("toolkit.largeFiles.quickThresholdHundredMB")) {
                        viewModel.applyMinSizePreset(.hundredMB)
                    }
                    .controlSize(.small)
                }

                if viewModel.minSizeBytes > 0 {
                    Button(L("toolkit.largeFiles.quickThresholdAll")) {
                        viewModel.applyMinSizePreset(.all)
                    }
                    .controlSize(.small)
                }

                if viewModel.categoryFilter != .all {
                    Button(L("toolkit.largeFiles.quickResetCategory")) {
                        viewModel.categoryFilter = .all
                        viewModel.refresh()
                    }
                    .controlSize(.small)
                }

                Button(L("toolkit.largeFiles.quickChooseFolder")) {
                    presentQuickFolderPicker()
                }
                .controlSize(.small)
            }
            .padding(.top, 2)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var filteredOutEmptyView: some View {
        VStack(spacing: 10) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 28, weight: .light))
                .foregroundStyle(.tertiary)

            Text(L("toolkit.largeFiles.searchNoMatch"))
                .font(.system(size: 12.5))
                .foregroundStyle(.secondary)

            Button(L("toolkit.largeFiles.clearSearch")) {
                viewModel.searchQuery = ""
            }
            .controlSize(.small)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - 文案映射

    private func categoryTitle(_ category: LargeFileCategoryFilter) -> String {
        switch category {
        case .all:
            return L("toolkit.largeFiles.category.all")
        case .video:
            return L("toolkit.largeFiles.category.video")
        case .audio:
            return L("toolkit.largeFiles.category.audio")
        case .image:
            return L("toolkit.largeFiles.category.image")
        case .document:
            return L("toolkit.largeFiles.category.document")
        case .archive:
            return L("toolkit.largeFiles.category.archive")
        case .code:
            return L("toolkit.largeFiles.category.code")
        case .other:
            return L("toolkit.largeFiles.category.other")
        }
    }

    // MARK: - 文件交互与安全删除动作

    private func presentQuickFolderPicker() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = false
        if let scopePath = viewModel.scopePath {
            panel.directoryURL = URL(fileURLWithPath: scopePath, isDirectory: true)
        }

        let handler: @MainActor (NSApplication.ModalResponse) -> Void = { response in
            guard response == .OK, let url = panel.url else { return }
            viewModel.scopePath = url.path
        }

        if let hostWindow = hostWindowProvider() {
            panel.beginSheetModal(for: hostWindow) { response in
                Task { @MainActor in
                    handler(response)
                }
            }
        } else {
            let response = panel.runModal()
            handler(response)
        }
    }

    private func dismissQuickLook() {
        quickLookURL = nil
        quickLookScrollTargetPath = nil
        quickLookTriggerToken &+= 1
    }

    private func triggerQuickLook(for item: FfiLargeFileItem) {
        focusedItemPath = item.path
        guard requireItemOnline(item) else { return }
        quickLookScrollTargetPath = nil
        quickLookURL = URL(fileURLWithPath: item.path)
        quickLookTriggerToken &+= 1
    }

    private func stepQuickLook(from currentPath: String?, delta: Int) -> URL? {
        let rows = visibleRows
        let activePath = currentPath ?? quickLookURL?.path ?? focusedItemPath
        let currentIndex = activePath.flatMap { path in
            rows.firstIndex(where: { $0.item.path == path })
        } ?? -1
        guard let nextIndex = QuickLookNavigation.nextPreviewableIndex(
            from: currentIndex,
            delta: delta,
            count: rows.count,
            isPreviewable: { !viewModel.isItemOffline(rows[$0].item) }
        ) else {
            return nil
        }
        let nextItem = rows[nextIndex].item
        let nextURL = URL(fileURLWithPath: nextItem.path)
        // 此处仅更新状态与滚动锚点，不递增 triggerToken，避免 updateNSView 误把同一面板当成再次空格而收起。
        focusedItemPath = nextItem.path
        quickLookScrollTargetPath = nextItem.path
        quickLookURL = nextURL
        return nextURL
    }

    private func openItem(_ item: FfiLargeFileItem) {
        focusedItemPath = item.path
        guard requireItemOnline(item) else { return }
        let url = URL(fileURLWithPath: item.path)
        NSWorkspace.shared.open(url)
    }

    private func revealItem(_ item: FfiLargeFileItem) {
        focusedItemPath = item.path
        guard requireItemOnline(item) else { return }
        let url = URL(fileURLWithPath: item.path)
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    private func copyItemPath(_ item: FfiLargeFileItem) {
        focusedItemPath = item.path
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(item.path, forType: .string)
    }

    private func requireItemOnline(_ item: FfiLargeFileItem) -> Bool {
        if viewModel.isItemOffline(item) {
            showActionWarning(L("search.error.offlineVolume"))
            return false
        }
        return true
    }

    private func showActionWarning(_ message: String) {
        actionWarningMessage = message
        actionWarningDismissTask?.cancel()
        actionWarningDismissTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            guard !Task.isCancelled else { return }
            actionWarningMessage = nil
        }
    }

    private func moveSelectedToTrash() {
        let targets = viewModel.selectedItems
            .map { (item: $0, target: SafeTrashTarget(path: $0.path, name: $0.name, isDir: false)) }

        guard !targets.isEmpty else { return }
        if targets.contains(where: { viewModel.isItemOffline($0.item) }) {
            showActionWarning(L("search.error.offlineVolume"))
            return
        }

        let confirmMessage = String(
            format: L("toolkit.largeFiles.trashConfirmMessage"),
            targets.count,
            Self.formatBytes(viewModel.selectedTotalBytes)
        )

        isTrashing = true
        SafeTrashService.executeTrashBatch(
            targets: targets.map(\.target),
            in: hostWindowProvider(),
            alwaysConfirmMessage: confirmMessage
        ) { [weak viewModel] outcome in
            isTrashing = false
            applyRemovedLargeFiles(outcome.trashedPaths, viewModel: viewModel)
            if !outcome.failures.isEmpty {
                SafeTrashService.handleTrashFailures(
                    outcome.failures,
                    in: hostWindowProvider(),
                    onPermanentDeleteStarted: {
                        isTrashing = true
                    },
                    onPermanentDeleteCompleted: { [weak viewModel] fallbackOutcome in
                        isTrashing = false
                        applyRemovedLargeFiles(fallbackOutcome.trashedPaths, viewModel: viewModel)
                        if !fallbackOutcome.failures.isEmpty {
                            SafeTrashService.showPermanentDeleteErrors(
                                fallbackOutcome.failures,
                                in: hostWindowProvider()
                            )
                        }
                    }
                )
            }
        }
    }

    private func applyRemovedLargeFiles(_ removedPaths: Set<String>, viewModel: LargeFilesViewModel?) {
        guard !removedPaths.isEmpty else { return }
        SafeTrashService.playTrashSound()
        if let quickLookURL, removedPaths.contains(quickLookURL.path) {
            dismissQuickLook()
        }
        if let focusedItemPath, removedPaths.contains(focusedItemPath) {
            self.focusedItemPath = nil
        }
        viewModel?.removeTrashedPaths(removedPaths)
    }
}
