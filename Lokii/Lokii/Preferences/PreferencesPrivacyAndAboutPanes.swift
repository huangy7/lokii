import SwiftUI
import AppKit

// MARK: - Privacy Preferences Pane
struct PreferencesPrivacyPane: View {
    @ObservedObject var viewModel: PreferencesViewModel
    var onShowFDAGuide: () -> Void = { FDAGuideWindowController.show() }

    @State private var isIndividualFoldersExpanded = false
    @State private var hasUserToggledIndividualFolders = false

    /// 仅当用户已针对桌面、文稿或下载中的任一目录做过授权或拒绝决定时默认展开单目录区，
    /// 避免在尚未操作时占据半屏视觉空间、遮蔽下方的快捷键权限状态。
    static func shouldAutoExpandIndividualFolders(entries: [FfiFolderAccessEntry]) -> Bool {
        entries.contains { $0.status != .notDetermined }
    }

    static func allIndividualFoldersGranted(entries: [FfiFolderAccessEntry]) -> Bool {
        !entries.isEmpty && entries.allSatisfy { $0.status == .granted }
    }

    /// 仅在已配置双击修饰键全局快捷键且尚未获输入监控授权时轮询系统权限变更，
    /// 普通组合键无需每 2 秒后台唤醒探测。
    static func shouldPollInputMonitoring(for status: InputMonitoringPrivacyStatus) -> Bool {
        status == .requiredMissing
    }

    private var individualFoldersExpandedBinding: Binding<Bool> {
        Binding(
            get: { isIndividualFoldersExpanded },
            set: { newValue in
                hasUserToggledIndividualFolders = true
                withAnimation(.easeInOut(duration: 0.18)) {
                    isIndividualFoldersExpanded = newValue
                }
            }
        )
    }

    var body: some View {
        Form {
            fileAccessSection
            shortcutAccessSection
        }
        .formStyle(.grouped)
        .onAppear {
            viewModel.updateFDAStatus()
            viewModel.refreshInputMonitoringStatus()
            syncIndividualFoldersExpansionIfNeeded()
        }
        .onChange(of: viewModel.folderAccessEntries) { _ in
            syncIndividualFoldersExpansionIfNeeded()
        }
        .task(id: viewModel.hasFullDiskAccess) {
            // 用户常将系统设置并排打开切换开关而暂未切回 Lokii；仅在隐私页可见且未获完全磁盘访问权限时每 2 秒轮询一次刷新状态。
            guard !viewModel.hasFullDiskAccess else { return }
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                guard !Task.isCancelled else { break }
                if viewModel.requestingFolders.isEmpty {
                    viewModel.updateFDAStatus()
                }
            }
        }
        .task(id: Self.shouldPollInputMonitoring(for: viewModel.inputMonitoringStatus)) {
            // 用户并排打开系统设置切换输入监控开关时实时更新状态；未启用双击快捷键或已授权后停止轮询。
            guard Self.shouldPollInputMonitoring(for: viewModel.inputMonitoringStatus) else { return }
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                guard !Task.isCancelled else { break }
                viewModel.refreshInputMonitoringStatus()
            }
        }
    }

    private func syncIndividualFoldersExpansionIfNeeded() {
        guard !hasUserToggledIndividualFolders else { return }
        isIndividualFoldersExpanded = Self.shouldAutoExpandIndividualFolders(entries: viewModel.folderAccessEntries)
    }

    private var fileAccessSection: some View {
        Section(L("prefs.privacy.fileAccess.section")) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .center, spacing: 10) {
                    Text(L("prefs.privacy.fullDiskAccess"))
                        .font(.system(size: 13, weight: .medium))
                    Spacer(minLength: 8)
                    statusBadge(
                        color: viewModel.hasFullDiskAccess ? .green : .orange,
                        title: viewModel.hasFullDiskAccess
                            ? L("prefs.privacy.badge.granted")
                            : L("prefs.privacy.badge.missing")
                    )
                }

                Text(fdaDescriptionText)
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

                if viewModel.hasFullDiskAccess {
                    Text(L("prefs.privacy.rebuildHint"))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                } else {
                    HStack(spacing: 8) {
                        Button(L("prefs.privacy.viewGuide")) {
                            onShowFDAGuide()
                        }
                        .buttonStyle(.bordered)

                        Button(L("prefs.privacy.openSettings")) {
                            SystemPrivacySettings.open(.fullDiskAccess)
                        }
                        .buttonStyle(.borderedProminent)
                    }
                    .padding(.top, 2)
                }
            }
            .padding(.vertical, 4)

            if !viewModel.hasFullDiskAccess {
                DisclosureGroup(isExpanded: individualFoldersExpandedBinding) {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(viewModel.folderAccessEntries.enumerated()), id: \.element.kind) { index, entry in
                            if index > 0 {
                                Divider().padding(.vertical, 6)
                            }
                            folderAccessRow(entry)
                        }

                        Divider().padding(.vertical, 8)

                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            Text(L("prefs.privacy.folders.footer"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true)

                            Spacer(minLength: 8)

                            Button {
                                SystemPrivacySettings.open(.filesAndFolders)
                            } label: {
                                HStack(spacing: 3) {
                                    Text(L("prefs.privacy.folders.manageInSettings"))
                                    Image(systemName: "arrow.up.forward")
                                        .font(.system(size: 9.5, weight: .semibold))
                                }
                                .font(.system(size: 11, weight: .medium))
                            }
                            .buttonStyle(.link)
                            .fixedSize()
                        }
                    }
                    .padding(.top, 8)
                } label: {
                    HStack(spacing: 8) {
                        Text(L("prefs.privacy.folders.disclosureTitle"))
                            .font(.system(size: 12.5, weight: .medium))
                        Spacer(minLength: 8)
                        folderDisclosureSummary
                    }
                }
            }
        }
    }

    private var fdaDescriptionText: String {
        if viewModel.hasFullDiskAccess {
            return L("prefs.privacy.status.granted.description")
        }
        if Self.allIndividualFoldersGranted(entries: viewModel.folderAccessEntries) {
            return L("prefs.privacy.status.missingWithFolders.description")
        }
        return L("prefs.privacy.status.missing.description")
    }

    private var folderDisclosureSummary: some View {
        let entries = viewModel.folderAccessEntries
        let grantedCount = entries.filter { $0.status == .granted }.count
        let hasDenied = entries.contains { $0.status == .denied }
        let summaryText = grantedCount > 0
            ? String(format: L("prefs.privacy.folders.grantedCount"), grantedCount, entries.count)
            : L("prefs.privacy.folders.summary")
        let summaryColor: Color = (grantedCount > 0 && !hasDenied) ? .green : .secondary
        return Text(summaryText)
            .font(.system(size: 11))
            .foregroundStyle(summaryColor)
    }

    @ViewBuilder
    private var shortcutAccessSection: some View {
        Section(L("prefs.privacy.shortcuts.section")) {
            switch viewModel.inputMonitoringStatus {
            case .optionalMissing:
                HStack(alignment: .center, spacing: 12) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(L("prefs.privacy.inputMonitoring.section"))
                            .font(.system(size: 13, weight: .medium))
                        Text(L("prefs.privacy.inputMonitoring.status.optional.compact"))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 8)
                    statusBadge(
                        color: .secondary.opacity(0.65),
                        title: L("prefs.privacy.inputMonitoring.badge.optional"),
                        textColor: .secondary,
                        dotSize: 7
                    )
                }
                .padding(.vertical, 3)

            case .granted:
                HStack(alignment: .center, spacing: 12) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(L("prefs.privacy.inputMonitoring.section"))
                            .font(.system(size: 13, weight: .medium))
                        Text(L("prefs.privacy.inputMonitoring.status.granted.description"))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 8)
                    statusBadge(color: .green, title: L("prefs.privacy.badge.granted"))
                }
                .padding(.vertical, 3)

            case .requiredMissing:
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .center, spacing: 10) {
                        Text(L("prefs.privacy.inputMonitoring.section"))
                            .font(.system(size: 13, weight: .medium))
                        Spacer(minLength: 8)
                        statusBadge(color: .orange, title: L("prefs.privacy.inputMonitoring.badge.required"))
                    }

                    Text(L("prefs.privacy.inputMonitoring.status.required.description"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)

                    HStack(spacing: 8) {
                        Button(L("prefs.shortcuts.inputMonitoring.action")) {
                            viewModel.requestInputMonitoringAccess()
                        }
                        .buttonStyle(.borderedProminent)

                        Button(L("prefs.privacy.openSettings")) {
                            SystemPrivacySettings.open(.inputMonitoring)
                        }
                        .buttonStyle(.bordered)
                    }
                    .padding(.top, 2)
                }
                .padding(.vertical, 4)
            }
        }
    }

    private func statusBadge(
        color: Color,
        title: String,
        textColor: Color? = nil,
        dotSize: CGFloat = 7.5
    ) -> some View {
        HStack(spacing: 5) {
            Circle()
                .fill(color)
                .frame(width: dotSize, height: dotSize)
            Text(title)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(textColor ?? color)
        }
    }

    @ViewBuilder
    private func folderAccessRow(_ entry: FfiFolderAccessEntry) -> some View {
        let isRequesting = viewModel.requestingFolders.contains(entry.kind)
        HStack(spacing: 10) {
            Image(systemName: folderSymbol(entry.kind))
                .foregroundStyle(.secondary)
                .font(.system(size: 13))
                .frame(width: 18)

            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(folderTitle(entry.kind))
                    .font(.system(size: 12.5))
                Text(folderDisplayPath(entry.kind))
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
            }

            Spacer(minLength: 8)

            switch entry.status {
            case .granted:
                statusBadge(color: .green, title: L("prefs.privacy.badge.granted"))
            case .notDetermined:
                Button {
                    viewModel.requestFolderAccess(entry.kind)
                } label: {
                    HStack(spacing: 5) {
                        if isRequesting {
                            ProgressView()
                                .controlSize(.mini)
                        }
                        Text(L("prefs.privacy.folders.request"))
                    }
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(isRequesting)
            case .denied:
                HStack(spacing: 8) {
                    statusBadge(color: .orange, title: L("prefs.privacy.folders.denied"))
                    Button(L("prefs.privacy.openSettingsShort")) {
                        SystemPrivacySettings.open(.filesAndFolders)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
        }
        .padding(.vertical, 2)
    }

    private func folderSymbol(_ kind: FfiProtectedFolderKind) -> String {
        switch kind {
        case .desktop: return "menubar.dock.rectangle"
        case .documents: return "doc.text"
        case .downloads: return "arrow.down.circle"
        }
    }

    private func folderTitle(_ kind: FfiProtectedFolderKind) -> String {
        switch kind {
        case .desktop: return L("prefs.privacy.folder.desktop")
        case .documents: return L("prefs.privacy.folder.documents")
        case .downloads: return L("prefs.privacy.folder.downloads")
        }
    }

    private func folderDisplayPath(_ kind: FfiProtectedFolderKind) -> String {
        switch kind {
        case .desktop: return "~/Desktop"
        case .documents: return "~/Documents"
        case .downloads: return "~/Downloads"
        }
    }
}

// MARK: - About Preferences Pane
struct PreferencesAboutPane: View {
    @ObservedObject private var updater = AppUpdater.shared

    var body: some View {
        Form {
            // Header
            Section {
                VStack(spacing: 8) {
                    if let appIcon = NSImage(named: "AppIcon") ?? NSApp.applicationIconImage {
                        Image(nsImage: appIcon)
                            .resizable()
                            .scaledToFit()
                            .frame(width: 76, height: 76)
                    } else {
                        Image(systemName: "magnifyingglass.circle.fill")
                            .resizable()
                            .scaledToFit()
                            .frame(width: 76, height: 76)
                            .foregroundStyle(Color.accentColor)
                            .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                    }

                    Text("Lokii")
                        .font(.title2)
                        .bold()

                    let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? ""
                    if !version.isEmpty {
                        Text("v\(version)")
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(.secondary)
                    }

                    Text(L("about.tagline"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 8)
            }
            .listRowBackground(Color.clear)

            // Update Section
            Section(L("prefs.about.update.section")) {
                SettingsToggleRow(
                    L("prefs.about.update.automatic"),
                    isOn: Binding(
                        get: { updater.automaticallyChecksForUpdates },
                        set: { updater.automaticallyChecksForUpdates = $0 }
                    )
                )

                LabeledContent {
                    HStack(spacing: 8) {
                        if updater.isChecking {
                            ProgressView()
                                .controlSize(.small)
                            Text(L("prefs.about.update.checking"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                        } else if let error = updater.errorMessage {
                            Text(error)
                                .font(.system(size: 11))
                                .foregroundStyle(.red)
                                .lineLimit(1)
                        } else if updater.lastCheckTime != nil {
                            Text(L(updater.hasNewVersion ? "prefs.about.update.found" : "prefs.about.update.latest"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                        }

                        Button(L("prefs.about.update.checkNow")) {
                            updater.checkForUpdates(isUserInitiated: true)
                        }
                        .disabled(updater.isChecking)
                    }
                } label: {
                    SettingsRowLabel(L("prefs.about.update.status"))
                }

                if updater.errorMessage != nil {
                    LabeledContent {
                        Button(L("prefs.about.update.download")) {
                            updater.openDownloadPage()
                        }
                    } label: {
                        SettingsRowLabel(L("prefs.about.update.manualDownload"))
                    }
                }
            }

            // Info Section
            Section {
                LabeledContent(L("prefs.about.architecture")) {
                    Text(L("prefs.about.architecture.value"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }

                LabeledContent(L("prefs.about.license")) {
                    Text(L("prefs.about.license.value"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }

                LabeledContent(L("prefs.about.source")) {
                    Button(L("prefs.about.source.action")) {
                        if let url = URL(string: "https://github.com/huangy7/lokii") {
                            NSWorkspace.shared.open(url)
                        }
                    }
                    .buttonStyle(.link)
                }
            }
        }
        .formStyle(.grouped)
    }
}
