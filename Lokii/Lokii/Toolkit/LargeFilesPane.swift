import AppKit
import Quartz
import SwiftUI
import UniformTypeIdentifiers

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
        .background(Color(nsColor: .windowBackgroundColor))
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
        .background(.regularMaterial)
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
                .font(.title3.bold())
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
                    useInlineStyle: false
                )

                ToolkitMinSizePicker(
                    minSizeBytes: $viewModel.minSizeBytes,
                    isDisabled: controlsLocked,
                    prefixLabel: L("toolkit.largeFiles.filterMinSizePrefix"),
                    useInlineStyle: false
                )

                if !badges.isEmpty {
                    Button {
                        isInfoPopoverPresented.toggle()
                    } label: {
                        Image(systemName: "info.circle")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.borderless)
                    .popover(isPresented: $isInfoPopoverPresented, arrowEdge: .bottom) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(L("toolkit.largeFiles.infoDetailsTitle"))
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.primary)

                            ForEach(badges) { badge in
                                Text(badge.text)
                                    .font(.system(size: 11))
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
                .buttonStyle(.bordered)
                .controlSize(.small)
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
            .frame(height: 28)
            .background(Color(nsColor: .windowBackgroundColor))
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
                        .font(.system(size: 15, weight: .semibold).monospacedDigit())
                        .foregroundStyle(.primary)
                        .lineLimit(1)

                    Text(
                        selectedCount > 0
                            ? String(format: L("toolkit.largeFiles.bottomSelectedCountLabel"), selectedCount)
                            : L("toolkit.largeFiles.bottomSelectedLabel")
                    )
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                }

                Divider()
                    .frame(height: 18)

                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Text(Self.formatBytes(totalBytes))
                        .font(.system(size: 15, weight: .semibold).monospacedDigit())
                        .foregroundStyle(.primary)
                        .lineLimit(1)

                    Text(L("toolkit.largeFiles.bottomTotalLabel"))
                        .font(.system(size: 11))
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
                            .font(.system(size: 12, weight: .medium))
                    }
                    Text(L("toolkit.largeFiles.moveToTrash"))
                        .font(.system(size: 13, weight: .semibold))
                }
                .frame(minWidth: 120, minHeight: 28)
            }
            .buttonStyle(.borderedProminent)
            .tint(.accentColor)
            .disabled(selectedCount == 0 || isTrashing)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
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
        .padding(.vertical, 8)
        .background(
            RoundedRectangle(cornerRadius: CGFloat(SonomaStyle.Radius.card), style: .continuous)
                .fill(Color(nsColor: .quaternaryLabelColor))
        )
    }

    private var noScopeSelectedState: some View {
        sonomaUnavailableState(
            title: L("toolkit.largeFiles.noScopeTitle"),
            description: L("toolkit.largeFiles.noScopeDescription"),
            systemImage: "externaldrive.badge.questionmark"
        ) {
            Button(L("toolkit.largeFiles.includePrimaryAction")) {
                viewModel.includePrimary = true
            }
            .buttonStyle(.borderedProminent)

            Button(L("toolkit.largeFiles.quickChooseFolder")) {
                presentQuickFolderPicker()
            }
            .buttonStyle(.bordered)
        }
    }

    private var noLargeFilesState: some View {
        sonomaUnavailableState(
            title: L("toolkit.largeFiles.summary.empty"),
            description: L("toolkit.largeFiles.emptySuggestDescription"),
            systemImage: "checkmark.circle"
        ) {
            if viewModel.minSizeBytes > ToolkitMinSizePreset.hundredMB.rawValue {
                Button(L("toolkit.largeFiles.quickThresholdHundredMB")) {
                    viewModel.applyMinSizePreset(.hundredMB)
                }
                .buttonStyle(.bordered)
            }
            if viewModel.minSizeBytes > 0 {
                Button(L("toolkit.largeFiles.quickThresholdAll")) {
                    viewModel.applyMinSizePreset(.all)
                }
                .buttonStyle(.bordered)
            }
            if viewModel.categoryFilter != .all {
                Button(L("toolkit.largeFiles.quickResetCategory")) {
                    viewModel.categoryFilter = .all
                    viewModel.refresh()
                }
                .buttonStyle(.bordered)
            }
            Button(L("toolkit.largeFiles.quickChooseFolder")) {
                presentQuickFolderPicker()
            }
            .buttonStyle(.bordered)
        }
    }

    private var filteredOutEmptyView: some View {
        Group {
            if #available(macOS 14.0, *) {
                ContentUnavailableView {
                    Label(L("toolkit.largeFiles.searchNoMatch"), systemImage: "magnifyingglass")
                } actions: {
                    Button(L("toolkit.largeFiles.clearSearch")) {
                        viewModel.searchQuery = ""
                    }
                    .buttonStyle(.bordered)
                }
            } else {
                VStack(spacing: 10) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 28, weight: .light))
                        .foregroundStyle(.tertiary)
                    Text(L("toolkit.largeFiles.searchNoMatch"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                    Button(L("toolkit.largeFiles.clearSearch")) {
                        viewModel.searchQuery = ""
                    }
                    .buttonStyle(.bordered)
                }
                .padding(24)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder
    private func sonomaUnavailableState<Actions: View>(
        title: String,
        description: String,
        systemImage: String,
        @ViewBuilder actions: () -> Actions
    ) -> some View {
        if #available(macOS 14.0, *) {
            ContentUnavailableView {
                Label(title, systemImage: systemImage)
            } description: {
                Text(description)
            } actions: {
                HStack(spacing: 8) {
                    actions()
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            VStack(spacing: 12) {
                Image(systemName: systemImage)
                    .font(.system(size: 34, weight: .light))
                    .foregroundStyle(.tertiary)
                Text(title)
                    .font(.system(size: 15, weight: .semibold))
                Text(description)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 360)
                HStack(spacing: 8) {
                    actions()
                }
            }
            .padding(24)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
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
