import SwiftUI
import AppKit
import UniformTypeIdentifiers


// MARK: - Index Preferences Pane
struct PreferencesIndexPane: View {
    private static let customNetworkRescanTag = -1
    /// 重扫间隔最短 1 分钟，0 不会与任何真实间隔冲突，用作下拉中的「关闭」
    private static let networkRescanOffTag = 0
    static let networkRescanPresetMinutes: [Int] = [30, 60, 180, 360, 720, 1440, 4320, 10080, 43200]

    static func networkRescanIntervalLabel(minutes: Int) -> String {
        if minutes == 1440 {
            return L("prefs.networkRescan.daySingular")
        }
        if minutes > 1440 && minutes % 1440 == 0 {
            return String(format: L("prefs.networkRescan.days"), minutes / 1440)
        }
        if minutes == 60 {
            return L("prefs.networkRescan.hourSingular")
        }
        if minutes >= 60 && minutes % 60 == 0 {
            return String(format: L("prefs.networkRescan.hours"), minutes / 60)
        }
        return String(format: L("prefs.networkRescan.minutes"), minutes)
    }

    static func networkRescanCustomIntervalLabel(minutes: Int) -> String {
        if minutes >= 1440 && minutes % 1440 == 0 {
            return String(format: L("prefs.networkRescan.customDays"), minutes / 1440)
        }
        if minutes >= 60 && minutes % 60 == 0 {
            return String(format: L("prefs.networkRescan.customHours"), minutes / 60)
        }
        return String(format: L("prefs.networkRescan.customMinutes"), minutes)
    }

    @ObservedObject var viewModel: PreferencesViewModel
    @State private var isPresetsExpanded = false
    @State private var isPatternPresetsExpanded = false
    @State private var activeInputSheet: IndexInputSheetMode?
    @State private var isCustomRescanSheetPresented = false
    private enum IndexVolumeAlert {
        case clearCache(path: String)
        case reconnect(ManagedVolumeItem)
    }

    @State private var activeVolumeAlert: IndexVolumeAlert? = nil

    var body: some View {
        VStack(spacing: 0) {
            if let errorMessage = viewModel.volumeActionErrorMessage {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                        .font(.system(size: 12))
                    Text("\(L("prefs.volume.errorTitle")): \(errorMessage)")
                        .font(.system(size: 11))
                        .foregroundStyle(.primary)
                        .lineLimit(2)
                    Spacer()
                    Button {
                        viewModel.volumeActionErrorMessage = nil
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.secondary)
                            .font(.system(size: 12))
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(Color.orange.opacity(0.12))
                Divider()
            }

            ScrollViewReader { scrollProxy in
                Form {
                    // Section 0: 路径诊断与规则反查
                    Section {
                        IndexPathDiagnosticSection(
                            viewModel: viewModel,
                            onLocateExcludeRule: { rule, mode in
                                locateExcludeRule(rule, mode: mode, scrollProxy: scrollProxy)
                            },
                            onChooseTarget: {
                                chooseDiagnosticTarget()
                            }
                        )
                    } header: {
                        SettingsSectionHeader(
                            L("prefs.diagnostic.sectionTitle"),
                            description: L("prefs.diagnostic.sectionDescription")
                        )
                    }

                    // Section 1: 索引目录 (Index Paths)
                    Section {
                        if viewModel.regularIndexPaths.isEmpty {
                            Text(L("prefs.indexPaths.empty"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                                .frame(maxWidth: .infinity, alignment: .center)
                                .padding(.vertical, 4)
                        } else {
                            ForEach(viewModel.regularIndexPaths, id: \.self) { path in
                                let exactStatus = viewModel.exactSavedVolumeStatus(for: path)
                                let pierced = SettingsPathStatusResolver.piercedExcludePath(
                                    for: path,
                                    excludePaths: viewModel.indexDraft.excludePaths
                                )
                                SettingsPathRow(
                                    icon: "folder.fill",
                                    path: path,
                                    availabilityState: viewModel.availabilityState(for: path),
                                    onRescan: exactStatus.map { status in
                                        { viewModel.rescanVolume(path: status.volumeId) }
                                    },
                                    onConfirmScan: exactStatus.map { status in
                                        { viewModel.confirmVolumeScan(path: status.volumeId) }
                                    },
                                    onCancelScan: exactStatus.map { status in
                                        { viewModel.cancelVolumeScan(path: status.volumeId) }
                                    },
                                    onClearCache: exactStatus.map { status in
                                        { activeVolumeAlert = .clearCache(path: status.volumeId) }
                                    },
                                    conflict: SettingsPathStatusResolver.containsSamePath(viewModel.indexDraft.excludePaths, path)
                                        ? (L("prefs.index.pathConflict.badge"), L("prefs.index.indexPaths.alsoExcluded")) : nil,
                                    piercedRule: pierced.map { rule in
                                        (
                                            String(format: L("prefs.index.piercedExclude.badge"), rule),
                                            String(format: L("prefs.index.piercedExclude.help"), rule)
                                        )
                                    },
                                    onRemove: {
                                        viewModel.indexDraft.indexPaths.removeAll(where: { $0 == path })
                                    }
                                )
                            }
                        }
                    } header: {
                        SettingsSectionHeader(L("prefs.index.group.paths")) {
                            Menu {
                                Button {
                                    chooseDirectories { normalized in
                                        let normalizedKey = SettingsPathStatusResolver.normalizePath(normalized).lowercased()
                                        if !viewModel.indexDraft.indexPaths.contains(where: { SettingsPathStatusResolver.normalizePath($0).lowercased() == normalizedKey }) {
                                            viewModel.indexDraft.indexPaths.append(normalized)
                                        }
                                    }
                                } label: {
                                    Label(L("prefs.index.excludePaths.chooseFolder"), systemImage: "folder.badge.plus")
                                }
                                Button {
                                    activeInputSheet = .indexPath
                                } label: {
                                    Label(L("prefs.index.excludePaths.manualInput"), systemImage: "character.cursor.ibeam")
                                }
                            } label: {
                                Label(L("prefs.index.addPath"), systemImage: "plus")
                            }
                            .menuStyle(.borderedButton)
                            .menuIndicator(.hidden)
                            .controlSize(.small)
                        }
                    }

                    // Section 2: 本机云盘（仅当检测到可用或已配置云盘时展示）
                    if !viewModel.managedCloudDrives.isEmpty {
                        Section {
                            ForEach(viewModel.managedCloudDrives) { drive in
                                ManagedCloudDriveRow(item: drive) { enabled in
                                    viewModel.setCloudDriveIndexed(drive, enabled: enabled)
                                }
                            }
                        } header: {
                            SettingsSectionHeader(
                                L("prefs.cloudDrive.group.title"),
                                description: L("prefs.cloudDrive.group.description")
                            )
                        }
                    }

                    // Section 3: 外置磁盘与网络卷 (Mounted & Offline Volumes)
                    Section {
                        if viewModel.managedVolumes.isEmpty {
                            HStack(spacing: 6) {
                                Image(systemName: "externaldrive")
                                    .foregroundStyle(.secondary.opacity(0.6))
                                    .font(.system(size: 12))
                                Text(L("prefs.volume.empty"))
                                    .font(.system(size: 11))
                                    .foregroundStyle(.secondary)
                            }
                        } else {
                            ForEach(viewModel.managedVolumes) { volume in
                                ManagedVolumeRow(
                                    item: volume,
                                    inheritedRescanMinutes: viewModel.savedIndex.networkRescanEnabled
                                        ? viewModel.savedIndex.networkRescanMinutes : nil,
                                    onToggle: { enabled in
                                        viewModel.setVolumeIndexed(volume, enabled: enabled)
                                    },
                                    onRescan: {
                                        viewModel.rescanVolume(path: volume.configuredPath)
                                    },
                                    onConfirmScan: {
                                        viewModel.confirmVolumeScan(path: volume.status?.volumeId ?? volume.configuredPath)
                                    },
                                    onCancelScan: {
                                        viewModel.cancelVolumeScan(path: volume.status?.volumeId ?? volume.configuredPath)
                                    },
                                    onClearCache: {
                                        activeVolumeAlert = .clearCache(path: volume.configuredPath)
                                    },
                                    onSetRescan: { setting in
                                        // 规则按核心槽位的配置路径匹配，优先使用槽位回传的路径
                                        viewModel.setVolumeRescan(
                                            path: volume.status?.configuredPath ?? volume.configuredPath,
                                            setting: setting
                                        )
                                    },
                                    isReconnecting: viewModel.reconnectingVolumeIds.contains(volume.id),
                                    onReconnect: {
                                        activeVolumeAlert = .reconnect(volume)
                                    }
                                )
                            }
                        }

                        SettingsToggleRow(
                            L("prefs.volume.includeOffline"),
                            description: L("prefs.volume.includeOffline.description"),
                            isOn: $viewModel.includeOfflineResults
                        )

                        SettingsToggleRow(
                            L("prefs.networkLiveWatch"),
                            description: L("prefs.networkLiveWatch.description"),
                            tip: L("prefs.networkLiveWatch.tip"),
                            isOn: $viewModel.indexDraft.networkLiveWatch
                        )

                        HStack(alignment: .center, spacing: 14) {
                            SettingsRowLabel(
                                L("prefs.networkRescan"),
                                description: L("prefs.networkRescan.description"),
                                tip: L("prefs.networkRescan.tip")
                            )
                            Spacer(minLength: 12)
                            Picker("", selection: Binding(
                                get: {
                                    viewModel.indexDraft.networkRescanEnabled
                                        ? viewModel.indexDraft.networkRescanMinutes : Self.networkRescanOffTag
                                },
                                set: { newValue in
                                    switch newValue {
                                    case Self.customNetworkRescanTag:
                                        isCustomRescanSheetPresented = true
                                    case Self.networkRescanOffTag:
                                        // 只关闭不清空间隔：重新开启或横幅「开启定时重扫」时沿用上次选择
                                        viewModel.indexDraft.networkRescanEnabled = false
                                    default:
                                        viewModel.indexDraft.networkRescanMinutes = newValue
                                        viewModel.indexDraft.networkRescanEnabled = true
                                    }
                                }
                            )) {
                                Text(L("prefs.networkRescan.off"))
                                    .tag(Self.networkRescanOffTag)
                                Divider()
                                ForEach(Self.networkRescanPresetMinutes, id: \.self) { minutes in
                                    Text(Self.networkRescanIntervalLabel(minutes: minutes))
                                        .tag(minutes)
                                }
                                if viewModel.indexDraft.networkRescanEnabled,
                                   !Self.networkRescanPresetMinutes.contains(viewModel.indexDraft.networkRescanMinutes) {
                                    Text(Self.networkRescanCustomIntervalLabel(minutes: viewModel.indexDraft.networkRescanMinutes))
                                        .tag(viewModel.indexDraft.networkRescanMinutes)
                                }
                                Divider()
                                Text(L("prefs.networkRescan.customAction"))
                                    .tag(Self.customNetworkRescanTag)
                            }
                            .pickerStyle(.menu)
                            .labelsHidden()
                            .fixedSize()
                        }
                        .padding(.vertical, 2)
                    } header: {
                        SettingsSectionHeader(
                            L("prefs.index.group.volumes"),
                            description: L("prefs.index.group.volumes.description")
                        )
                    }

                    // Section 4: 排除路径 (Exclude Paths)
                    Section {
                        if viewModel.customExcludePaths.isEmpty {
                            HStack(spacing: 6) {
                                Image(systemName: "folder")
                                    .foregroundStyle(.secondary.opacity(0.6))
                                    .font(.system(size: 12))
                                Text(L("prefs.index.excludePaths.empty"))
                                    .font(.system(size: 11))
                                    .foregroundStyle(.secondary)
                            }
                        } else {
                            ForEach(viewModel.customExcludePaths, id: \.self) { path in
                                SettingsPathRow(
                                    icon: "folder.badge.minus",
                                    path: path,
                                    availabilityState: viewModel.availabilityState(for: path),
                                    showVolumeMetrics: false,
                                    conflict: SettingsPathStatusResolver.containsSamePath(viewModel.indexDraft.indexPaths, path)
                                        ? (L("prefs.index.pathConflict.badge"), L("prefs.index.excludePaths.alsoIndexed")) : nil,
                                    isHighlighted: isRuleHighlighted(viewModel.highlightedRule, target: path),
                                    onRemove: {
                                        viewModel.indexDraft.excludePaths.removeAll(where: { $0 == path })
                                    }
                                )
                            }
                        }

                        if !viewModel.presetExcludePaths.isEmpty {
                            DisclosureGroup(isExpanded: $isPresetsExpanded) {
                                FlowLayout(spacing: 6) {
                                    ForEach(viewModel.presetExcludePaths, id: \.self) { path in
                                        PillTagView(
                                            title: path,
                                            isHighlighted: isRuleHighlighted(viewModel.highlightedRule, target: path)
                                        ) {
                                            viewModel.indexDraft.excludePaths.removeAll(where: { $0 == path })
                                        }
                                    }
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.top, 6)
                                .padding(.bottom, 2)
                            } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "shield.lefthalf.filled")
                                        .foregroundStyle(Color.accentColor)
                                        .font(.system(size: 11))
                                    Text(String(format: L("prefs.index.excludePaths.systemPresets.count"), viewModel.presetExcludePaths.count))
                                        .font(.system(size: 11, weight: .medium))
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                    } header: {
                        SettingsSectionHeader(
                            L("prefs.index.group.excludePaths"),
                            description: L("prefs.index.group.excludePaths.description")
                        ) {
                            Menu {
                                Button {
                                    chooseDirectories { normalized in
                                        let normalizedKey = SettingsPathStatusResolver.normalizePath(normalized).lowercased()
                                        if !viewModel.indexDraft.excludePaths.contains(where: { SettingsPathStatusResolver.normalizePath($0).lowercased() == normalizedKey }) {
                                            viewModel.indexDraft.excludePaths.append(normalized)
                                        }
                                    }
                                } label: {
                                    Label(L("prefs.index.excludePaths.chooseFolder"), systemImage: "folder.badge.plus")
                                }
                                Button {
                                    activeInputSheet = .excludePath
                                } label: {
                                    Label(L("prefs.index.excludePaths.manualInput"), systemImage: "character.cursor.ibeam")
                                }
                            } label: {
                                Label(L("prefs.index.addExcludePath"), systemImage: "plus")
                            }
                            .menuStyle(.borderedButton)
                            .menuIndicator(.hidden)
                            .controlSize(.small)
                        }
                        .id("excludePathsSection")
                    }

                    // Section 5: 排除名称规则 (Exclude Patterns - Pill Tags)
                    Section {
                        if viewModel.customExcludePatterns.isEmpty && viewModel.indexDraft.excludeGlobs.isEmpty {
                            HStack(spacing: 6) {
                                Image(systemName: "tag")
                                    .foregroundStyle(.secondary.opacity(0.6))
                                    .font(.system(size: 12))
                                Text(L("prefs.index.excludePatterns.empty"))
                                    .font(.system(size: 11))
                                    .foregroundStyle(.secondary)
                            }
                        }

                        if !viewModel.customExcludePatterns.isEmpty {
                            FlowLayout(spacing: 6) {
                                ForEach(viewModel.customExcludePatterns, id: \.self) { pattern in
                                    PillTagView(
                                        title: pattern,
                                        isHighlighted: viewModel.highlightedRule == pattern
                                    ) {
                                        viewModel.indexDraft.excludePatterns.removeAll(where: { $0 == pattern })
                                    }
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.vertical, 2)
                        }

                        if !viewModel.indexDraft.excludeGlobs.isEmpty {
                            VStack(alignment: .leading, spacing: 6) {
                                Text(L("prefs.excludeGlobs.title"))
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(.secondary)
                                FlowLayout(spacing: 6) {
                                    ForEach(viewModel.indexDraft.excludeGlobs, id: \.self) { pattern in
                                        PillTagView(
                                            title: pattern,
                                            isHighlighted: viewModel.highlightedRule == pattern
                                        ) {
                                            viewModel.removeExcludeGlob(pattern)
                                        }
                                    }
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.vertical, 2)
                            .id("excludeGlobsSection")
                        }

                        if !viewModel.presetExcludePatterns.isEmpty {
                            DisclosureGroup(isExpanded: $isPatternPresetsExpanded) {
                                FlowLayout(spacing: 6) {
                                    ForEach(viewModel.presetExcludePatterns, id: \.self) { pattern in
                                        PillTagView(
                                            title: pattern,
                                            isHighlighted: viewModel.highlightedRule == pattern
                                        ) {
                                            viewModel.indexDraft.excludePatterns.removeAll(where: { $0 == pattern })
                                        }
                                    }
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.top, 6)
                                .padding(.bottom, 2)
                            } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "shield.lefthalf.filled")
                                        .foregroundStyle(Color.accentColor)
                                        .font(.system(size: 11))
                                    Text(String(format: L("prefs.index.excludePatterns.systemPresets.count"), viewModel.presetExcludePatterns.count))
                                        .font(.system(size: 11, weight: .medium))
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                    } header: {
                        SettingsSectionHeader(
                            L("prefs.index.group.excludes"),
                            description: L("prefs.excludePatterns.description")
                        ) {
                            Menu {
                                Button(L("prefs.excludePatterns.editor.addTitle")) {
                                    activeInputSheet = .excludePattern
                                }
                                Button(L("prefs.excludeGlobs.editor.addTitle")) {
                                    activeInputSheet = .excludeGlob
                                }
                            } label: {
                                Label(L("prefs.index.excludePatterns.add"), systemImage: "plus")
                            }
                            .menuStyle(.borderedButton)
                            .menuIndicator(.hidden)
                            .controlSize(.small)
                        }
                        .id("excludePatternsSection")
                    }

                    // Section 6: 扫描选项
                    Section(L("prefs.index.group.options")) {
                        SettingsToggleRow(
                            L("prefs.index.applications"),
                            description: viewModel.appIndexConflicted
                                ? L("prefs.index.applications.conflict")
                                : L("prefs.index.applications.description"),
                            isOn: $viewModel.indexDraft.indexApps
                        )

                        SettingsToggleRow(
                            L("prefs.includeHidden"),
                            description: L("prefs.includeHidden.description"),
                            isOn: $viewModel.indexDraft.includeHidden.animation(.easeInOut(duration: 0.15))
                        )

                        if viewModel.indexDraft.includeHidden {
                            SettingsToggleRow(
                                L("prefs.excludeSensitive"),
                                description: L("prefs.excludeSensitive.description"),
                                isOn: $viewModel.indexDraft.excludeSensitive
                            )
                            .padding(.leading, 16)
                        }
                    }
                }
                .formStyle(.grouped)
            }
            .sheet(isPresented: $isCustomRescanSheetPresented) {
                CustomNetworkRescanSheet(initialMinutes: viewModel.indexDraft.networkRescanMinutes) { totalMinutes in
                    viewModel.indexDraft.networkRescanMinutes = totalMinutes
                    viewModel.indexDraft.networkRescanEnabled = true
                }
            }

            indexActionBar
        }
        .sheet(item: $activeInputSheet) { mode in
            PreferencesTextInputSheet(
                mode: mode,
                isPathOffline: { expanded in
                    viewModel.engine.isPathOffline(expanded)
                },
                isConflicting: { value in
                    switch mode {
                    case .indexPath:
                        return SettingsPathStatusResolver.containsSamePath(viewModel.indexDraft.excludePaths, value)
                    case .excludePath:
                        return SettingsPathStatusResolver.containsSamePath(viewModel.indexDraft.indexPaths, value)
                    case .excludePattern, .excludeGlob:
                        return false
                    }
                }
            ) { value in
                switch mode {
                case .indexPath:
                    let key = SettingsPathStatusResolver.normalizePath(value).lowercased()
                    if !viewModel.indexDraft.indexPaths.contains(where: { SettingsPathStatusResolver.normalizePath($0).lowercased() == key }) {
                        viewModel.indexDraft.indexPaths.append(value)
                    }
                case .excludePath:
                    let key = SettingsPathStatusResolver.normalizePath(value).lowercased()
                    if !viewModel.indexDraft.excludePaths.contains(where: { SettingsPathStatusResolver.normalizePath($0).lowercased() == key }) {
                        viewModel.indexDraft.excludePaths.append(value)
                    }
                case .excludePattern:
                    if !viewModel.indexDraft.excludePatterns.contains(value) {
                        viewModel.indexDraft.excludePatterns.append(value)
                    }
                case .excludeGlob:
                    if !viewModel.indexDraft.excludeGlobs.contains(value) {
                        viewModel.indexDraft.excludeGlobs.append(value)
                    }
                }
            }
        }
        .onChange(of: viewModel.volumeStatuses) { statuses in
            guard case .reconnect(let volume) = activeVolumeAlert else { return }
            let targetKey = SettingsPathStatusResolver.normalizePath(volume.configuredPath).lowercased()
            let live = statuses.first {
                SettingsPathStatusResolver.normalizePath($0.configuredPath).lowercased() == targetKey
            }
            if let live, live.state != .offline && live.state != .missing {
                activeVolumeAlert = nil
            }
        }
        .alert(
            volumeAlertTitle(for: activeVolumeAlert),
            isPresented: Binding(
                get: { activeVolumeAlert != nil },
                set: { if !$0 { activeVolumeAlert = nil } }
            ),
            presenting: activeVolumeAlert
        ) { alert in
            switch alert {
            case .clearCache(let targetPath):
                Button(L("prefs.volume.clearCacheConfirm.confirm"), role: .destructive) {
                    viewModel.clearVolumeCache(path: targetPath)
                    activeVolumeAlert = nil
                }
                Button(L("prefs.index.pathConfirm.cancel"), role: .cancel) {
                    activeVolumeAlert = nil
                }
            case .reconnect(let volume):
                Button(L("search.offline.reconnect.confirmButton")) {
                    viewModel.reconnectVolume(volume)
                    activeVolumeAlert = nil
                }
                Button(L("search.offline.reconnect.cancelButton"), role: .cancel) {
                    activeVolumeAlert = nil
                }
            }
        } message: { alert in
            switch alert {
            case .clearCache(let targetPath):
                Text(String(format: L("prefs.volume.clearCacheConfirm.message"), targetPath))
            case .reconnect(let volume):
                let address = volume.status?.mountUrl?.trimmingCharacters(in: .whitespacesAndNewlines)
                let locationText = (address?.isEmpty == false) ? address! : volume.configuredPath
                Text(String(format: L("prefs.volume.reconnectConfirm.message"), locationText))
            }
        }
    }

    private func volumeAlertTitle(for alert: IndexVolumeAlert?) -> String {
        switch alert {
        case .clearCache:
            return L("prefs.volume.clearCacheConfirm.title")
        case .reconnect(let volume):
            return String(format: L("search.offline.reconnect.confirmTitle"), volume.displayName)
        case .none:
            return ""
        }
    }

    // MARK: - Bottom Action Bar
    private var indexActionBar: some View {
        VStack(spacing: 0) {
            Divider()
            HStack(spacing: 10) {
                // 维护性次要动作放左侧弱化；重建中由紧随其后的进度指示占位，避免与进度文字挤在一起
                if !viewModel.isRebuildingIndex {
                    let menuModel = viewModel.rebuildMenuModel
                    if menuModel.hasMountedVolumes {
                        Menu {
                            Button {
                                viewModel.performRebuild(menuModel.rebuildAll.target)
                            } label: {
                                Label(menuModel.rebuildAll.title, systemImage: menuModel.rebuildAll.symbolName)
                            }
                            .disabled(!menuModel.rebuildAll.isEnabled)

                            Divider()

                            Button {
                                viewModel.performRebuild(menuModel.primary.target)
                            } label: {
                                Label(menuModel.primary.title, systemImage: menuModel.primary.symbolName)
                            }
                            .disabled(!menuModel.primary.isEnabled)

                            Divider()

                            ForEach(menuModel.volumes) { item in
                                Button {
                                    viewModel.performRebuild(item.target)
                                } label: {
                                    Label(item.title, systemImage: item.symbolName)
                                }
                                .disabled(!item.isEnabled)
                            }
                        } label: {
                            Label(L("prefs.index.rebuildNow"), systemImage: "arrow.clockwise")
                        }
                        .menuStyle(.borderlessButton)
                        .font(.system(size: 11, weight: .medium))
                        // 显式着色的无边框控件禁用时不会自动变灰
                        .foregroundStyle(viewModel.isIndexDirty ? Color.secondary : Color.accentColor)
                        .fixedSize()
                        .disabled(viewModel.isIndexDirty || !menuModel.isParentEnabled)
                        .help(L("prefs.index.rebuildNow.help"))
                    } else {
                        Button {
                            viewModel.performRebuild(.primaryOnly)
                        } label: {
                            Label(L("prefs.index.rebuildNow"), systemImage: "arrow.clockwise")
                        }
                        .buttonStyle(.borderless)
                        .font(.system(size: 11, weight: .medium))
                        // 显式着色的无边框按钮禁用时不会自动变灰
                        .foregroundStyle(viewModel.isIndexDirty ? Color.secondary : Color.accentColor)
                        .fixedSize()
                        .disabled(viewModel.isIndexDirty || !menuModel.primary.isEnabled)
                        .help(L("prefs.index.rebuildNow.help"))
                    }
                }

                if viewModel.isIndexDirty {
                    HStack(spacing: 4) {
                        Image(systemName: "exclamationmark.circle.fill")
                            .foregroundStyle(.orange)
                            .font(.system(size: 11))
                        Text(L("prefs.index.unsaved"))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                } else if let errorMessage = viewModel.indexSaveErrorMessage {
                    HStack(spacing: 4) {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.red)
                            .font(.system(size: 11))
                        Text(errorMessage)
                            .font(.system(size: 11))
                            .foregroundStyle(.red)
                    }
                } else if viewModel.isRebuildingIndex {
                    HStack(spacing: 6) {
                        ProgressView()
                            .controlSize(.small)
                        Text(
                            viewModel.rebuildScannedCount > 0
                                ? String(format: L("search.indexingCount"), formatFileCount(viewModel.rebuildScannedCount))
                                : L("search.indexing")
                        )
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    }
                }
                Spacer()

                Button(L("prefs.resetToDefaults")) {
                    viewModel.restoreIndexDefaults()
                }
                .buttonStyle(.bordered)
                .disabled(!viewModel.isIndexDirty && viewModel.isDefaultIndexState)

                Button(viewModel.pendingSaveRequiresRebuild ? L("prefs.saveAndRebuild") : L("prefs.save")) {
                    _ = viewModel.saveIndexChanges()
                }
                .buttonStyle(.borderedProminent)
                .disabled(!viewModel.isIndexDirty)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 10)
            .background(.bar)
        }
    }

    // MARK: - Diagnostic Helpers & Directory Panel
    private func isRuleHighlighted(_ highlighted: String?, target: String) -> Bool {
        guard let highlighted, !highlighted.isEmpty else { return false }
        return SettingsPathStatusResolver.normalizePath(highlighted)
            .caseInsensitiveCompare(SettingsPathStatusResolver.normalizePath(target)) == .orderedSame
    }

    private func locateExcludeRule(_ rule: String, mode: IndexInputSheetMode, scrollProxy: ScrollViewProxy) {
        let section: String
        switch mode {
        case .excludePath:
            if SettingsPathStatusResolver.containsSamePath(viewModel.presetExcludePaths, rule) {
                isPresetsExpanded = true
            }
            section = "excludePathsSection"
        case .excludePattern:
            if viewModel.presetExcludePatterns.contains(rule) {
                isPatternPresetsExpanded = true
            }
            section = "excludePatternsSection"
        case .excludeGlob:
            section = "excludeGlobsSection"
        case .indexPath:
            return
        }
        viewModel.highlightRuleTemporarily(rule)
        withAnimation(.easeInOut(duration: 0.2)) {
            scrollProxy.scrollTo(section, anchor: .top)
        }
    }

    private func chooseDiagnosticTarget() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = true
        panel.allowsMultipleSelection = false

        let handleSelection = { (urls: [URL]) in
            guard let url = urls.first else { return }
            viewModel.diagnosticInput = PreferencesPathNormalizer.normalize(url.path)
        }

        if let hostWindow = NSApp.keyWindow {
            panel.beginSheetModal(for: hostWindow) { response in
                guard response == .OK else { return }
                handleSelection(panel.urls)
            }
        } else if panel.runModal() == .OK {
            handleSelection(panel.urls)
        }
    }

    private func chooseDirectories(onSelect: @escaping (String) -> Void) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = true

        let handleURLs = { (urls: [URL]) in
            for url in urls {
                onSelect(PreferencesPathNormalizer.normalize(url.path))
            }
        }

        if let hostWindow = NSApp.keyWindow {
            panel.beginSheetModal(for: hostWindow) { response in
                guard response == .OK else { return }
                handleURLs(panel.urls)
            }
        } else if panel.runModal() == .OK {
            handleURLs(panel.urls)
        }
    }
}
