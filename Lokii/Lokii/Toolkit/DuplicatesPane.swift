import AppKit
import Quartz
import SwiftUI
import UniformTypeIdentifiers

/// 缓存文件原生图标，避免滚动虚拟列表时反复触发 LaunchServices 查询。
/// 对外置卷或网络挂载路径仅按扩展名查内存 UTType 图标，避免失联卷在主线程阻塞。
@MainActor
private final class DuplicateFileIconCache {
    static let shared = DuplicateFileIconCache()

    private let cache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 512
        return cache
    }()

    func icon(forPath path: String, isExternalOrNetwork: Bool) -> NSImage {
        let ext = (path as NSString).pathExtension.lowercased()
        let key: NSString = isExternalOrNetwork ? ("__uttype__:\(ext)" as NSString) : (path as NSString)
        if let cached = cache.object(forKey: key) {
            return cached
        }
        let loaded: NSImage
        if isExternalOrNetwork {
            let utType = ext.isEmpty ? .data : (UTType(filenameExtension: ext) ?? .data)
            loaded = NSWorkspace.shared.icon(for: utType)
        } else {
            loaded = NSWorkspace.shared.icon(forFile: path)
        }
        loaded.size = NSSize(width: 18, height: 18)
        cache.setObject(loaded, forKey: key)
        return loaded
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
fileprivate struct QuickLookHost: NSViewRepresentable {
    @Binding var previewURL: URL?
    @Binding var triggerToken: UInt64

    @MainActor
    final class Coordinator: NSObject, QLPreviewPanelDataSource, QLPreviewPanelDelegate {
        var previewURL: URL?
        weak var responderView: QuickLookResponderView?
        var lastHandledToken: UInt64 = 0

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

/// 单个重复文件组卡片视图：展示组头摘要并在展开后列出各副本条目。
private struct DuplicateGroupCard: View {
    let group: FfiDuplicateGroup
    let isExpanded: Bool
    let isInteractionDisabled: Bool
    @ObservedObject var viewModel: DuplicatesViewModel
    let onToggleExpand: () -> Void
    let onQuickLook: (FfiDuplicateItem) -> Void
    let onOpen: (FfiDuplicateItem) -> Void
    let onReveal: (FfiDuplicateItem) -> Void
    let onCopyPath: (FfiDuplicateItem) -> Void

    var body: some View {
        let selectedInGroup = group.items.filter { viewModel.selectedPaths.contains($0.path) }.count

        VStack(spacing: 0) {
            Button(action: onToggleExpand) {
                HStack(spacing: 10) {
                    Image(systemName: isExpanded ? "chevron.down" : "chevron.right")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 12)

                    Text(group.items.first?.name ?? group.contentHash)
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .truncationMode(.middle)

                    Text(DuplicatesPane.formatBytes(group.fileSize))
                        .font(.system(size: 11.5).monospacedDigit())
                        .foregroundStyle(.secondary)

                    Spacer(minLength: 8)

                    if selectedInGroup > 0 {
                        pillBadge(
                            String(format: L("toolkit.duplicates.selectedInGroupBadge"), selectedInGroup),
                            foreground: .red,
                            background: Color.red.opacity(0.10)
                        )
                    }

                    pillBadge(
                        String(format: L("toolkit.duplicates.copyCountBadge"), group.items.count),
                        foreground: .secondary,
                        background: Color.primary.opacity(0.07)
                    )

                    pillBadge(
                        String(format: L("toolkit.duplicates.reclaimableBadge"), DuplicatesPane.formatBytes(group.reclaimableBytes)),
                        foreground: Color.accentColor,
                        background: Color.accentColor.opacity(0.12)
                    )
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if isExpanded {
                Divider()
                    .padding(.leading, 12)

                VStack(spacing: 0) {
                    ForEach(Array(group.items.enumerated()), id: \.element.path) { index, item in
                        if index > 0 {
                            Divider()
                                .padding(.leading, 38)
                        }
                        DuplicateItemRow(
                            item: item,
                            group: group,
                            isInteractionDisabled: isInteractionDisabled,
                            viewModel: viewModel,
                            onQuickLook: { onQuickLook(item) },
                            onOpen: { onOpen(item) },
                            onReveal: { onReveal(item) },
                            onCopyPath: { onCopyPath(item) }
                        )
                    }
                }
            }
        }
        .background(Color(nsColor: .controlBackgroundColor))
        .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
        )
    }

    private func pillBadge(_ text: String, foreground: Color, background: Color) -> some View {
        Text(text)
            .font(.system(size: 10.5, weight: .medium).monospacedDigit())
            .foregroundStyle(foreground)
            .padding(.horizontal, 7)
            .padding(.vertical, 2.5)
            .background(background)
            .clipShape(Capsule())
    }
}

/// 重复组内的单条文件行：提供勾选框（受最少保留 1 份硬守卫保护）、文件信息及快速操作。
private struct DuplicateItemRow: View {
    let item: FfiDuplicateItem
    let group: FfiDuplicateGroup
    let isInteractionDisabled: Bool
    @ObservedObject var viewModel: DuplicatesViewModel
    let onQuickLook: () -> Void
    let onOpen: () -> Void
    let onReveal: () -> Void
    let onCopyPath: () -> Void

    var body: some View {
        let isSelected = viewModel.selectedPaths.contains(item.path)
        let canToggle = !isInteractionDisabled && (isSelected || viewModel.canToggleSelection(path: item.path, inGroup: group))

        let selectionBinding = Binding<Bool>(
            get: { viewModel.selectedPaths.contains(item.path) },
            set: { _ in
                guard !isInteractionDisabled else { return }
                viewModel.toggleSelection(path: item.path, inGroup: group)
            }
        )

        return HStack(spacing: 10) {
            Toggle("", isOn: selectionBinding)
                .toggleStyle(.checkbox)
                .labelsHidden()
                .disabled(!canToggle)
                .help(L("toolkit.duplicates.keepAtLeastOneTip"))

            HStack(spacing: 8) {
                let isExternalOrNetwork = item.volumeId != nil
                    || SearchResultsViewController.isUnderVolumesNamespace(item.path)
                Image(nsImage: DuplicateFileIconCache.shared.icon(
                    forPath: item.path,
                    isExternalOrNetwork: isExternalOrNetwork
                ))
                    .resizable()
                    .scaledToFit()
                    .frame(width: 18, height: 18)

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(item.name)
                            .font(.system(size: 12, weight: .medium))
                            .lineLimit(1)
                            .truncationMode(.middle)

                        if let volumeName = item.volumeName, !volumeName.isEmpty {
                            Text(volumeName)
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background(Color.primary.opacity(0.06))
                                .clipShape(Capsule())
                        }
                    }

                    Text(item.parent)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }

                Spacer(minLength: 8)

                Text(DuplicatesPane.formatTimestamp(item.modified))
                    .font(.system(size: 11).monospacedDigit())
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
            .contentShape(Rectangle())
            .onTapGesture(count: 2, perform: onOpen)

            HStack(spacing: 4) {
                rowActionButton(symbol: "eye", helpText: L("toolkit.duplicates.action.quickLook"), action: onQuickLook)
                rowActionButton(symbol: "arrow.up.forward.square", helpText: L("toolkit.duplicates.action.open"), action: onOpen)
                rowActionButton(symbol: "folder", helpText: L("toolkit.duplicates.action.revealInFinder"), action: onReveal)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .contextMenu {
            Button(L("toolkit.duplicates.action.open"), action: onOpen)
            Button(L("toolkit.duplicates.action.quickLook"), action: onQuickLook)
            Button(L("toolkit.duplicates.action.revealInFinder"), action: onReveal)
            Divider()
            Button(L("toolkit.duplicates.action.copyPath"), action: onCopyPath)
        }
    }

    private func rowActionButton(symbol: String, helpText: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
                .frame(width: 22, height: 22)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .help(helpText)
    }
}

/// 重复文件清理主面板：包含过滤与范围栏、扫描进度与跳过统计、分组卡片列表、智能保留及安全删除底栏。
struct DuplicatesPane: View {
    struct SkipStatBadge: Identifiable, Equatable {
        let id: String
        let text: String
        let tint: Color
    }

    @ObservedObject var viewModel: DuplicatesViewModel
    let hostWindowProvider: @MainActor () -> NSWindow?

    @State private var isTrashing = false
    @State private var quickLookURL: URL?
    @State private var quickLookTriggerToken: UInt64 = 0
    @State private var actionWarningMessage: String?
    @State private var actionWarningDismissTask: Task<Void, Never>?
    @State private var localizationRevision = 0

    private static let autoExpandAllThreshold = 30
    private static let autoExpandInitialLimit = 10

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

    static func canStartScan(
        includePrimary: Bool,
        selectedVolumeIds: Set<String>,
        scopePath: String?
    ) -> Bool {
        if let scopePath, !scopePath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return true
        }
        return includePrimary || !selectedVolumeIds.isEmpty
    }

    static func defaultExpandedHashes(for groups: [FfiDuplicateGroup]) -> Set<String> {
        guard !groups.isEmpty else { return [] }
        if groups.count <= autoExpandAllThreshold {
            return Set(groups.map(\.contentHash))
        }
        return Set(groups.prefix(autoExpandInitialLimit).map(\.contentHash))
    }

    static func skipStatBadges(from stats: FfiDuplicateScanStats) -> [SkipStatBadge] {
        var badges: [SkipStatBadge] = []
        if stats.skippedOfflineVolumes > 0 {
            badges.append(SkipStatBadge(
                id: "offlineVolumes",
                text: String(format: L("toolkit.duplicates.skip.offlineVolumes"), Int(clamping: stats.skippedOfflineVolumes)),
                tint: .secondary
            ))
        }
        if stats.skippedDatalessFiles > 0 {
            badges.append(SkipStatBadge(
                id: "datalessFiles",
                text: String(format: L("toolkit.duplicates.skip.datalessFiles"), Int(clamping: stats.skippedDatalessFiles)),
                tint: .blue
            ))
        }
        if stats.skippedHardlinkAliases > 0 {
            badges.append(SkipStatBadge(
                id: "hardlinkAliases",
                text: String(format: L("toolkit.duplicates.skip.hardlinkAliases"), Int(clamping: stats.skippedHardlinkAliases)),
                tint: .secondary
            ))
        }
        if stats.skippedSymlinks > 0 {
            badges.append(SkipStatBadge(
                id: "symlinks",
                text: String(format: L("toolkit.duplicates.skip.symlinks"), Int(clamping: stats.skippedSymlinks)),
                tint: .secondary
            ))
        }
        if stats.skippedUnreadableFiles > 0 {
            badges.append(SkipStatBadge(
                id: "unreadableFiles",
                text: String(format: L("toolkit.duplicates.skip.unreadableFiles"), Int(clamping: stats.skippedUnreadableFiles)),
                tint: .orange
            ))
        }
        if stats.skippedMissingOrChanged > 0 {
            badges.append(SkipStatBadge(
                id: "missingOrChanged",
                text: String(format: L("toolkit.duplicates.skip.missingOrChanged"), Int(clamping: stats.skippedMissingOrChanged)),
                tint: .orange
            ))
        }
        if stats.truncatedGroupCount > 0 {
            badges.append(SkipStatBadge(
                id: "truncatedGroups",
                text: String(format: L("toolkit.duplicates.skip.truncatedGroups"), Int(clamping: stats.truncatedGroupCount)),
                tint: .orange
            ))
        }
        return badges
    }

    static func formatBytes(_ bytes: UInt64) -> String {
        byteFormatter.string(fromByteCount: Int64(clamping: bytes))
    }

    static func formatTimestamp(_ epochSeconds: UInt64) -> String {
        guard epochSeconds > 0 else { return "—" }
        return dateFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(epochSeconds)))
    }

    private var canStartCurrentScan: Bool {
        Self.canStartScan(
            includePrimary: viewModel.includePrimary,
            selectedVolumeIds: viewModel.selectedVolumeIds,
            scopePath: viewModel.scopePath
        )
    }

    private var allGroupsExpanded: Bool {
        !viewModel.groups.isEmpty && viewModel.expandedGroupHashes.count == viewModel.groups.count
    }

    var body: some View {
        let _ = localizationRevision

        VStack(spacing: 0) {
            controlBar
            Divider()

            statusSection

            mainContent
                .frame(maxWidth: .infinity, maxHeight: .infinity)

            Divider()
            bottomCleanupBar
        }
        .background(
            QuickLookHost(previewURL: $quickLookURL, triggerToken: $quickLookTriggerToken)
                .frame(width: 0, height: 0)
        )
        .onChange(of: viewModel.isScanning) { scanning in
            if scanning {
                dismissQuickLook()
            } else if !viewModel.groups.isEmpty && viewModel.expandedGroupHashes.isEmpty {
                viewModel.expandedGroupHashes = Self.defaultExpandedHashes(for: viewModel.groups)
            }
        }
        .onDisappear {
            actionWarningDismissTask?.cancel()
            dismissQuickLook()
        }
        .onReceive(NotificationCenter.default.publisher(for: L10n.languageChangedNotification)) { _ in
            localizationRevision &+= 1
        }
    }

    // MARK: - Top Control Bar

    private var controlBar: some View {
        let controlsLocked = viewModel.isScanning || isTrashing

        return HStack(spacing: 10) {
            VolumeScopePicker(
                includePrimary: $viewModel.includePrimary,
                selectedVolumeIds: $viewModel.selectedVolumeIds,
                volumeOptions: viewModel.volumeOptions,
                scopePath: viewModel.scopePath,
                onSelectFolder: { viewModel.scopePath = $0 },
                onClearScopePath: { viewModel.scopePath = nil },
                isDisabled: controlsLocked,
                hostWindowProvider: hostWindowProvider
            )

            Picker(L("toolkit.duplicates.minSizeLabel"), selection: $viewModel.minSizePreset) {
                ForEach(DuplicateMinSizePreset.allCases) { preset in
                    Text(minSizeTitle(preset)).tag(preset)
                }
            }
            .pickerStyle(.menu)
            .labelsHidden()
            .fixedSize()
            .disabled(controlsLocked)

            Picker(L("toolkit.duplicates.categoryLabel"), selection: $viewModel.categoryFilter) {
                ForEach(DuplicateCategoryFilter.allCases) { category in
                    Text(categoryTitle(category)).tag(category)
                }
            }
            .pickerStyle(.menu)
            .labelsHidden()
            .fixedSize()
            .disabled(controlsLocked)

            Spacer(minLength: 8)

            if viewModel.isScanning {
                Button(L("toolkit.duplicates.cancelScan")) {
                    viewModel.cancelScan()
                }
                .buttonStyle(.bordered)
            } else {
                Button(viewModel.stats == nil ? L("toolkit.duplicates.startScan") : L("toolkit.duplicates.rescan")) {
                    viewModel.startScan()
                }
                .buttonStyle(.borderedProminent)
                .disabled(!canStartCurrentScan || isTrashing)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
    }

    // MARK: - Progress / Error / Summary Section

    @ViewBuilder
    private var statusSection: some View {
        if let actionWarningMessage {
            errorBanner(actionWarningMessage)
            Divider()
        }
        if viewModel.isScanning {
            scanningBanner
            Divider()
        } else if let errorMessage = viewModel.errorMessage {
            errorBanner(errorMessage)
            Divider()
        } else if let stats = viewModel.stats {
            summaryBanner(stats)
            Divider()
        }
    }

    private var scanningBanner: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                if let progress = viewModel.progress {
                    Text(phaseTitle(progress.phase))
                        .font(.system(size: 12, weight: .medium))
                    Spacer()
                    Text(progressCountersText(progress))
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle(.secondary)
                } else {
                    Text(L("toolkit.duplicates.phase.collecting"))
                        .font(.system(size: 12, weight: .medium))
                    Spacer()
                }
            }

            if let progress = viewModel.progress, let fraction = progressFraction(progress) {
                ProgressView(value: fraction, total: 1.0)
                    .progressViewStyle(.linear)
            } else {
                ProgressView()
                    .progressViewStyle(.linear)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(Color.accentColor.opacity(0.05))
    }

    private func errorBanner(_ message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
            Text(message)
                .font(.system(size: 12))
                .foregroundStyle(.primary)
                .fixedSize(horizontal: false, vertical: true)
            Spacer()
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(Color.orange.opacity(0.08))
    }

    private func summaryBanner(_ stats: FfiDuplicateScanStats) -> some View {
        let badges = Self.skipStatBadges(from: stats)
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Image(systemName: viewModel.groups.isEmpty ? "checkmark.circle" : "doc.on.doc.fill")
                    .font(.system(size: 12.5))
                    .foregroundStyle(viewModel.groups.isEmpty ? Color.secondary : Color.accentColor)

                Text(
                    viewModel.groups.isEmpty
                        ? L("toolkit.duplicates.summary.empty")
                        : String(
                            format: L("toolkit.duplicates.summary.found"),
                            viewModel.groups.count,
                            Self.formatBytes(stats.totalReclaimableBytes)
                        )
                )
                .font(.system(size: 12.5, weight: .medium))

                Spacer()
            }

            if !badges.isEmpty {
                FlowLayout(spacing: 6) {
                    ForEach(badges) { badge in
                        Text(badge.text)
                            .font(.system(size: 10.5))
                            .foregroundStyle(badge.tint)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2.5)
                            .background(badge.tint.opacity(0.10))
                            .clipShape(Capsule())
                    }
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(Color.primary.opacity(0.03))
    }

    // MARK: - Main Content

    @ViewBuilder
    private var mainContent: some View {
        if !viewModel.isScanning && viewModel.stats == nil && viewModel.errorMessage == nil {
            initialEmptyState
        } else if !viewModel.isScanning && viewModel.groups.isEmpty {
            noDuplicatesState
        } else {
            VStack(spacing: 0) {
                if !viewModel.groups.isEmpty {
                    groupActionsToolbar
                    Divider()
                }

                ScrollView {
                    LazyVStack(spacing: 10) {
                        ForEach(viewModel.groups, id: \.contentHash) { group in
                            DuplicateGroupCard(
                                group: group,
                                isExpanded: viewModel.expandedGroupHashes.contains(group.contentHash),
                                isInteractionDisabled: isTrashing,
                                viewModel: viewModel,
                                onToggleExpand: { toggleGroupExpansion(group.contentHash) },
                                onQuickLook: { triggerQuickLook(for: $0) },
                                onOpen: { openItem($0) },
                                onReveal: { revealItem($0) },
                                onCopyPath: { copyItemPath($0) }
                            )
                        }
                    }
                    .padding(16)
                }
            }
        }
    }

    private var initialEmptyState: some View {
        VStack(spacing: 12) {
            Image(systemName: "doc.on.doc")
                .font(.system(size: 36, weight: .light))
                .foregroundStyle(.secondary)
            Text(L("toolkit.duplicates.emptyTitle"))
                .font(.system(size: 15, weight: .semibold))
            Text(L("toolkit.duplicates.emptyDescription"))
                .font(.system(size: 12.5))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 420)

            Button(L("toolkit.duplicates.scanNow")) {
                viewModel.startScan()
            }
            .buttonStyle(.borderedProminent)
            .disabled(!canStartCurrentScan || isTrashing)
            .padding(.top, 4)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var noDuplicatesState: some View {
        VStack(spacing: 10) {
            Image(systemName: "sparkles")
                .font(.system(size: 32, weight: .light))
                .foregroundStyle(.secondary)
            Text(L("toolkit.duplicates.summary.empty"))
                .font(.system(size: 13.5, weight: .medium))
                .foregroundStyle(.secondary)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Smart Retention & Group Toolbar

    private var groupActionsToolbar: some View {
        HStack(spacing: 8) {
            Button(L("toolkit.duplicates.retainNewest")) {
                viewModel.applyRetentionPolicy(.keepNewestModified)
            }
            .controlSize(.small)
            .disabled(isTrashing)

            Button(L("toolkit.duplicates.retainOldest")) {
                viewModel.applyRetentionPolicy(.keepOldestCreated)
            }
            .controlSize(.small)
            .disabled(isTrashing)

            Button(L("toolkit.duplicates.retainShortestPath")) {
                viewModel.applyRetentionPolicy(.keepShortestPath)
            }
            .controlSize(.small)
            .disabled(isTrashing)

            Button(L("toolkit.duplicates.clearSelection")) {
                viewModel.clearSelection()
            }
            .controlSize(.small)
            .disabled(isTrashing || viewModel.selectedPaths.isEmpty)

            Spacer()

            Button(allGroupsExpanded ? L("toolkit.duplicates.collapseAll") : L("toolkit.duplicates.expandAll")) {
                if allGroupsExpanded {
                    viewModel.expandedGroupHashes.removeAll()
                } else {
                    viewModel.expandedGroupHashes = Set(viewModel.groups.map(\.contentHash))
                }
            }
            .controlSize(.small)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .background(Color(nsColor: .windowBackgroundColor))
    }

    // MARK: - Bottom Cleanup Bar

    private var bottomCleanupBar: some View {
        let selectedCount = viewModel.selectedCount
        let reclaimable = viewModel.selectedReclaimableBytes

        return HStack(spacing: 12) {
            Text(
                selectedCount > 0
                    ? String(format: L("toolkit.duplicates.selectedSummary"), selectedCount, Self.formatBytes(reclaimable))
                    : L("toolkit.duplicates.noneSelected")
            )
            .font(.system(size: 12.5))
            .foregroundStyle(selectedCount > 0 ? .primary : .secondary)

            Spacer()

            Button(role: .destructive) {
                trashSelected(reclaimableBytes: reclaimable)
            } label: {
                HStack(spacing: 5) {
                    if isTrashing {
                        ProgressView()
                            .controlSize(.small)
                    }
                    Text(L("toolkit.duplicates.moveToTrash"))
                }
            }
            .buttonStyle(.borderedProminent)
            .tint(.red)
            .disabled(selectedCount == 0 || viewModel.isScanning || isTrashing)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 11)
        .background(Color(nsColor: .windowBackgroundColor))
    }

    // MARK: - Actions & Formatting

    private func toggleGroupExpansion(_ hash: String) {
        if viewModel.expandedGroupHashes.contains(hash) {
            viewModel.expandedGroupHashes.remove(hash)
        } else {
            viewModel.expandedGroupHashes.insert(hash)
        }
    }

    private func openItem(_ item: FfiDuplicateItem) {
        guard !viewModel.isItemOffline(item) else {
            showActionWarning(L("search.offline.actionBlocked"))
            return
        }
        NSWorkspace.shared.open(URL(fileURLWithPath: item.path))
    }

    private func revealItem(_ item: FfiDuplicateItem) {
        guard !viewModel.isItemOffline(item) else {
            showActionWarning(L("search.offline.actionBlocked"))
            return
        }
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: item.path)])
    }

    private func copyItemPath(_ item: FfiDuplicateItem) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(item.path, forType: .string)
    }

    private func triggerQuickLook(for item: FfiDuplicateItem) {
        guard !viewModel.isItemOffline(item) else {
            showActionWarning(L("search.offline.actionBlocked"))
            return
        }
        quickLookURL = URL(fileURLWithPath: item.path)
        quickLookTriggerToken &+= 1
    }

    private func showActionWarning(_ message: String) {
        actionWarningDismissTask?.cancel()
        actionWarningMessage = message
        actionWarningDismissTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            guard !Task.isCancelled else { return }
            actionWarningMessage = nil
        }
    }

    private func dismissQuickLook() {
        quickLookURL = nil
        quickLookTriggerToken &+= 1
        if QLPreviewPanel.sharedPreviewPanelExists() {
            let panel = QLPreviewPanel.shared()
            // 仅在面板归属工具箱预览宿主或工具箱窗口时收起，避免误关搜索窗口的快速预览面板
            let belongsToToolkitWindow = hostWindowProvider().map {
                (panel?.currentController as? NSView)?.window === $0
            } ?? false
            if panel?.isVisible == true,
               panel?.currentController is QuickLookResponderView || belongsToToolkitWindow {
                panel?.orderOut(nil)
            }
        }
    }

    private func trashSelected(reclaimableBytes: UInt64) {
        let targets = viewModel.safeTrashTargets()
        guard !targets.isEmpty, !isTrashing else { return }
        isTrashing = true

        let hostWindow = hostWindowProvider()
        let confirmMessage = String(
            format: L("toolkit.duplicates.trashConfirmMessage"),
            targets.count,
            Self.formatBytes(reclaimableBytes)
        )

        SafeTrashService.executeTrashBatch(
            targets: targets,
            in: hostWindow,
            alwaysConfirmMessage: confirmMessage
        ) { outcome in
            isTrashing = false
            if !outcome.trashedPaths.isEmpty {
                if let currentURL = quickLookURL, outcome.trashedPaths.contains(currentURL.path) {
                    dismissQuickLook()
                }
                viewModel.applyTrashedPaths(outcome.trashedPaths)
                SafeTrashService.playTrashSound()
            }
            SafeTrashService.showTrashErrors(outcome.failures, in: hostWindowProvider())
        }
    }

    private func minSizeTitle(_ preset: DuplicateMinSizePreset) -> String {
        switch preset {
        case .all:
            return L("toolkit.duplicates.minSize.all")
        case .oneMB:
            return L("toolkit.duplicates.minSize.oneMB")
        case .tenMB:
            return L("toolkit.duplicates.minSize.tenMB")
        case .hundredMB:
            return L("toolkit.duplicates.minSize.hundredMB")
        }
    }

    private func categoryTitle(_ filter: DuplicateCategoryFilter) -> String {
        switch filter {
        case .all:
            return L("toolkit.duplicates.category.all")
        case .image:
            return L("toolkit.duplicates.category.image")
        case .media:
            return L("toolkit.duplicates.category.media")
        case .document:
            return L("toolkit.duplicates.category.document")
        case .archive:
            return L("toolkit.duplicates.category.archive")
        case .code:
            return L("toolkit.duplicates.category.code")
        }
    }

    private func phaseTitle(_ phase: FfiDuplicateScanPhase) -> String {
        switch phase {
        case .collecting:
            return L("toolkit.duplicates.phase.collecting")
        case .sampling:
            return L("toolkit.duplicates.phase.sampling")
        case .hashing:
            return L("toolkit.duplicates.phase.hashing")
        }
    }

    private func progressFraction(_ progress: FfiDuplicateScanProgress) -> Double? {
        if progress.phase == .hashing && progress.totalBytes > 0 {
            return Double(min(progress.processedBytes, progress.totalBytes)) / Double(progress.totalBytes)
        }
        if progress.totalItems > 0 {
            return Double(min(progress.processedItems, progress.totalItems)) / Double(progress.totalItems)
        }
        return nil
    }

    private func progressCountersText(_ progress: FfiDuplicateScanProgress) -> String {
        let itemsText: String
        if progress.totalItems > 0 {
            itemsText = String(
                format: L("toolkit.duplicates.progress.items"),
                formatFileCount(progress.processedItems),
                formatFileCount(progress.totalItems)
            )
        } else {
            itemsText = String(
                format: L("toolkit.duplicates.progress.itemsCountOnly"),
                formatFileCount(progress.processedItems)
            )
        }

        if progress.totalBytes > 0 {
            return "\(itemsText) · \(Self.formatBytes(progress.processedBytes)) / \(Self.formatBytes(progress.totalBytes))"
        }
        if progress.processedBytes > 0 {
            return "\(itemsText) · \(Self.formatBytes(progress.processedBytes))"
        }
        return itemsText
    }
}
