import SwiftUI
import AppKit

// MARK: - Privacy Preferences Pane
struct PreferencesPrivacyPane: View {
    @ObservedObject var viewModel: PreferencesViewModel
    var onShowFDAGuide: () -> Void = { FDAGuideWindowController.show() }

    var body: some View {
        Form {
            Section(L("prefs.privacy.fullDiskAccess")) {
                LabeledContent {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(viewModel.hasFullDiskAccess ? Color.green : Color.orange)
                            .frame(width: 8, height: 8)
                        Text(viewModel.hasFullDiskAccess ? L("prefs.privacy.badge.granted") : L("prefs.privacy.badge.missing"))
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(viewModel.hasFullDiskAccess ? .green : .orange)
                    }
                } label: {
                    SettingsRowLabel(
                        viewModel.hasFullDiskAccess ? L("prefs.privacy.status.granted") : L("prefs.privacy.status.missing")
                    )
                }

                VStack(alignment: .leading, spacing: 10) {
                    Text(viewModel.hasFullDiskAccess ? L("prefs.privacy.status.granted.description") : L("prefs.privacy.status.missing.description"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)

                    if !viewModel.hasFullDiskAccess {
                        HStack(spacing: 10) {
                            Button(L("prefs.privacy.viewGuide")) {
                                onShowFDAGuide()
                            }
                            .buttonStyle(.bordered)

                            Button(L("prefs.privacy.openSettings")) {
                                FDAGuideWindowController.openSystemSettingsPage()
                            }
                            .buttonStyle(.borderedProminent)
                        }
                    } else {
                        Text(L("prefs.privacy.rebuildHint"))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(.vertical, 4)
            }

            if !viewModel.hasFullDiskAccess {
                Section {
                    ForEach(viewModel.folderAccessEntries, id: \.kind) { entry in
                        folderAccessRow(entry)
                    }
                } header: {
                    Text(L("prefs.privacy.folders.sectionTitle"))
                } footer: {
                    Text(L("prefs.privacy.folders.footer"))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            inputMonitoringSection
        }
        .formStyle(.grouped)
        .onAppear {
            viewModel.updateFDAStatus()
            viewModel.refreshInputMonitoringStatus()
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
        .task(id: viewModel.hasInputMonitoringAccess) {
            // 用户并排打开系统设置切换输入监控开关时实时更新状态；已授权或离开隐私页后自动停止轮询。
            guard !viewModel.hasInputMonitoringAccess else { return }
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                guard !Task.isCancelled else { break }
                viewModel.refreshInputMonitoringStatus()
            }
        }
    }

    private var inputMonitoringSection: some View {
        let status = viewModel.inputMonitoringStatus
        let badgeColor: Color
        let badgeTitle: String
        let statusTitle: String
        let descriptionText: String

        switch status {
        case .granted:
            badgeColor = .green
            badgeTitle = L("prefs.privacy.badge.granted")
            statusTitle = L("prefs.privacy.inputMonitoring.status.granted")
            descriptionText = L("prefs.privacy.inputMonitoring.status.granted.description")
        case .requiredMissing:
            badgeColor = .orange
            badgeTitle = L("prefs.privacy.inputMonitoring.badge.required")
            statusTitle = L("prefs.privacy.inputMonitoring.status.missing")
            descriptionText = L("prefs.privacy.inputMonitoring.status.required.description")
        case .optionalMissing:
            badgeColor = .secondary
            badgeTitle = L("prefs.privacy.inputMonitoring.badge.optional")
            statusTitle = L("prefs.privacy.inputMonitoring.status.missing")
            descriptionText = L("prefs.privacy.inputMonitoring.status.optional.description")
        }

        return Section(L("prefs.privacy.inputMonitoring.section")) {
            LabeledContent {
                HStack(spacing: 6) {
                    Circle()
                        .fill(badgeColor)
                        .frame(width: 8, height: 8)
                    Text(badgeTitle)
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(badgeColor)
                }
            } label: {
                SettingsRowLabel(statusTitle)
            }

            VStack(alignment: .leading, spacing: 10) {
                Text(descriptionText)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)

                switch status {
                case .requiredMissing:
                    HStack(spacing: 10) {
                        Button(L("prefs.privacy.openSettings")) {
                            InputMonitoringPermission.openSystemSettings()
                        }
                        .buttonStyle(.bordered)

                        Button(L("prefs.shortcuts.inputMonitoring.action")) {
                            viewModel.requestInputMonitoringAccess()
                        }
                        .buttonStyle(.borderedProminent)
                    }
                case .optionalMissing:
                    Button(L("prefs.privacy.openSettings")) {
                        InputMonitoringPermission.openSystemSettings()
                    }
                    .buttonStyle(.bordered)
                case .granted:
                    EmptyView()
                }
            }
            .padding(.vertical, 4)
        }
    }

    @ViewBuilder
    private func folderAccessRow(_ entry: FfiFolderAccessEntry) -> some View {
        let isRequesting = viewModel.requestingFolders.contains(entry.kind)
        LabeledContent {
            switch entry.status {
            case .granted:
                HStack(spacing: 6) {
                    Circle()
                        .fill(Color.green)
                        .frame(width: 8, height: 8)
                    Text(L("prefs.privacy.badge.granted"))
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.green)
                }
            case .notDetermined:
                Button {
                    viewModel.requestFolderAccess(entry.kind)
                } label: {
                    HStack(spacing: 6) {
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
                    HStack(spacing: 5) {
                        Circle()
                            .fill(Color.orange)
                            .frame(width: 8, height: 8)
                        Text(L("prefs.privacy.folders.denied"))
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.orange)
                    }
                    Button(L("prefs.privacy.openSettings")) {
                        FDAGuideWindowController.openFilesAndFoldersSettingsPage()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: folderSymbol(entry.kind))
                    .foregroundStyle(.secondary)
                    .font(.system(size: 14))
                    .frame(width: 20)
                VStack(alignment: .leading, spacing: 2) {
                    Text(folderTitle(entry.kind))
                        .font(.system(size: 13))
                    Text(folderDisplayPath(entry.kind))
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
            }
        }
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
