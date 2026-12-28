import AppKit
import SwiftUI

/// 扫描范围选择器：以紧凑按钮展示当前生效的本机/外置卷/限定目录摘要，点击展开范围配置气泡。
struct VolumeScopePicker: View {
    @Binding var includePrimary: Bool
    @Binding var selectedVolumeIds: Set<String>
    let volumeOptions: [ToolkitVolumeOption]
    let scopePath: String?
    let onSelectFolder: @MainActor (String) -> Void
    let onClearScopePath: @MainActor () -> Void
    let isDisabled: Bool
    var hostWindowProvider: @MainActor () -> NSWindow? = { nil }
    var prefixLabel: String? = nil
    var useInlineStyle: Bool = false

    @State private var isPopoverPresented = false
    @State private var isHovered = false
    @State private var localizationRevision = 0
    @Environment(\.colorScheme) private var colorScheme

    /// 生成供工具栏按钮展示的当前范围摘要文案。
    static func summaryText(
        includePrimary: Bool,
        selectedVolumeIds: Set<String>,
        volumeOptions: [ToolkitVolumeOption],
        scopePath: String?
    ) -> String {
        if let scopePath, !scopePath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return String(format: L("toolkit.scope.summary.scopedPath"), scopePath)
        }

        let onlineSelectedCount = volumeOptions.filter {
            !$0.isOffline && selectedVolumeIds.contains($0.volumeId)
        }.count

        switch (includePrimary, onlineSelectedCount) {
        case (true, let count) where count > 0:
            return String(format: L("toolkit.scope.summary.primaryPlusVolumes"), count)
        case (true, _):
            return L("toolkit.scope.summary.primaryOnly")
        case (false, let count) where count > 0:
            return String(format: L("toolkit.scope.summary.externalOnly"), count)
        default:
            return L("toolkit.scope.summary.none")
        }
    }

    private var summaryLabel: String {
        Self.summaryText(
            includePrimary: includePrimary,
            selectedVolumeIds: selectedVolumeIds,
            volumeOptions: volumeOptions,
            scopePath: scopePath
        )
    }

    private var onlineLocalVolumes: [ToolkitVolumeOption] {
        volumeOptions.filter { !$0.isOffline && $0.isLocalExternal }
    }

    private var onlineNetworkVolumes: [ToolkitVolumeOption] {
        volumeOptions.filter { !$0.isOffline && $0.isNetwork }
    }

    private var offlineVolumes: [ToolkitVolumeOption] {
        volumeOptions.filter(\.isOffline)
    }

    var body: some View {
        let _ = localizationRevision

        Group {
            if useInlineStyle {
                Button {
                    isPopoverPresented.toggle()
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: scopePath != nil ? "folder.badge.gearshape" : "externaldrive")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(scopePath != nil ? Color.accentColor : .secondary)

                        if let prefixLabel, !prefixLabel.isEmpty {
                            Text(prefixLabel)
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                                .fixedSize()
                        }

                        if scopePath != nil {
                            Text(summaryLabel)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.primary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .frame(maxWidth: 180, alignment: .leading)
                        } else {
                            Text(summaryLabel)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.primary)
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                        }

                        Image(systemName: "chevron.down")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                    .background(
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .fill(isHovered ? Color.primary.opacity(colorScheme == .dark ? 0.08 : 0.05) : .clear)
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .onHover { isHovered = $0 }
            } else {
                Button {
                    isPopoverPresented.toggle()
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: scopePath != nil ? "folder.badge.gearshape" : "externaldrive")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(scopePath != nil ? Color.accentColor : .secondary)
                        Text(summaryLabel)
                            .font(.system(size: 12))
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Image(systemName: "chevron.down")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 3)
                    .frame(maxWidth: 170, alignment: .leading)
                }
                .buttonStyle(.bordered)
            }
        }
        .disabled(isDisabled)
        .popover(isPresented: $isPopoverPresented, arrowEdge: .bottom) {
            popoverContent
        }
        .onReceive(NotificationCenter.default.publisher(for: L10n.languageChangedNotification)) { _ in
            localizationRevision &+= 1
        }
    }

    private var popoverContent: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let scopePath, !scopePath.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    Text(L("toolkit.scope.pinnedFolder"))
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)

                    Text(scopePath)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(.primary)
                        .lineLimit(3)
                        .truncationMode(.middle)
                        .textSelection(.enabled)
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.primary.opacity(0.05))
                        .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))

                    HStack(spacing: 8) {
                        Button(L("toolkit.scope.selectFolder")) {
                            presentFolderPicker()
                        }
                        .controlSize(.regular)

                        Button(L("toolkit.scope.clearFolder")) {
                            onClearScopePath()
                        }
                        .controlSize(.regular)
                    }
                }
            } else {
                Button {
                    presentFolderPicker()
                } label: {
                    Label(L("toolkit.scope.selectFolder"), systemImage: "folder.badge.plus")
                        .font(.system(size: 12))
                }
                .buttonStyle(.bordered)
                .controlSize(.regular)
            }

            Divider()

            VStack(alignment: .leading, spacing: 8) {
                Text(L("toolkit.scope.includeLocations"))
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)

                Toggle(isOn: $includePrimary) {
                    HStack(spacing: 6) {
                        Image(systemName: "laptopcomputer")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                        Text(L("toolkit.scope.primaryLocation"))
                            .font(.system(size: 12))
                    }
                }
                .toggleStyle(.checkbox)

                ForEach(onlineLocalVolumes) { volume in
                    volumeRow(volume, isNetwork: false)
                }

                ForEach(onlineNetworkVolumes) { volume in
                    volumeRow(volume, isNetwork: true)
                }

                ForEach(offlineVolumes) { volume in
                    volumeRow(volume, isNetwork: volume.isNetwork)
                }
            }
        }
        .padding(14)
        .frame(width: 310, alignment: .leading)
    }

    @ViewBuilder
    private func volumeRow(_ volume: ToolkitVolumeOption, isNetwork: Bool) -> some View {
        let binding = Binding<Bool>(
            get: { !volume.isOffline && selectedVolumeIds.contains(volume.volumeId) },
            set: { checked in
                guard !volume.isOffline else { return }
                if checked {
                    selectedVolumeIds.insert(volume.volumeId)
                } else {
                    selectedVolumeIds.remove(volume.volumeId)
                }
            }
        )

        HStack(spacing: 6) {
            Toggle(isOn: binding) {
                HStack(spacing: 6) {
                    Image(systemName: isNetwork ? "externaldrive.connected.to.line.below" : "externaldrive")
                        .font(.system(size: 11))
                        .foregroundStyle(volume.isOffline ? Color.secondary.opacity(0.6) : .secondary)
                    Text(volume.displayName)
                        .font(.system(size: 12))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            .toggleStyle(.checkbox)
            .disabled(volume.isOffline)

            Spacer(minLength: 6)

            if isNetwork {
                statusBadge(L("toolkit.scope.networkTag"), tint: .orange)
            }

            if volume.isOffline {
                statusBadge(L("toolkit.scope.offlineTag"), tint: .secondary)
            }
        }
    }

    private func statusBadge(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(tint)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(tint.opacity(0.12))
            .clipShape(RoundedRectangle(cornerRadius: CGFloat(SonomaStyle.Radius.button), style: .continuous))
    }

    private func presentFolderPicker() {
        isPopoverPresented = false

        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false

        let targetWindow = hostWindowProvider() ?? NSApp.keyWindow
        if let targetWindow {
            panel.beginSheetModal(for: targetWindow) { response in
                guard response == .OK, let url = panel.url else { return }
                Task { @MainActor in
                    onSelectFolder(url.path)
                }
            }
        } else if panel.runModal() == .OK, let url = panel.url {
            onSelectFolder(url.path)
        }
    }
}
