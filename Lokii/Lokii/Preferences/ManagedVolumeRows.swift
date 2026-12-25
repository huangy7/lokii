import SwiftUI
import AppKit
import UniformTypeIdentifiers


// MARK: - Volume Update Mode Choice
/// 卷行「更新方式」选择器的取值。`custom` 只是打开自定义间隔面板的菜单入口，不对应任何设置。
enum VolumeRescanChoice: Hashable {
    case inherit
    case off
    case every(minutes: Int)
    case custom

    /// 由核心推导的更新方式反推当前选择；实时更新的卷不需要重扫，没有可选项。
    init?(updateMode: FfiVolumeUpdateMode) {
        switch updateMode {
        case .live:
            return nil
        case let .periodic(minutes, explicit):
            self = explicit ? .every(minutes: Int(minutes)) : .inherit
        case let .manual(_, explicit):
            self = explicit ? .off : .inherit
        }
    }

    var setting: FfiVolumeRescanSetting? {
        switch self {
        case .inherit: return .inherit
        case .off: return .off
        case let .every(minutes): return .every(minutes: UInt64(minutes))
        case .custom: return nil
        }
    }

    /// 与全局「定时重扫」下拉使用同一套间隔文案，只多出「默认」与「关闭」两项，行内占位也短。
    func label(localize: (String) -> String = { L($0) }) -> String {
        switch self {
        case .inherit:
            return localize("prefs.volume.updateMode.inherit")
        case .off:
            return localize("prefs.networkRescan.off")
        case let .every(minutes):
            if PreferencesIndexPane.networkRescanPresetMinutes.contains(minutes) {
                return PreferencesIndexPane.networkRescanIntervalLabel(minutes: minutes)
            }
            return PreferencesIndexPane.networkRescanCustomIntervalLabel(minutes: minutes)
        case .custom:
            return localize("prefs.networkRescan.customAction")
        }
    }
}

// MARK: - Managed Volume Row
struct ManagedVolumeRow: View {
    let item: ManagedVolumeItem
    /// 已保存的全局默认重扫间隔；nil 表示默认不定时重扫
    let inheritedRescanMinutes: Int?
    let onToggle: (Bool) -> Void
    let onRescan: () -> Void
    let onConfirmScan: () -> Void
    let onCancelScan: () -> Void
    let onClearCache: () -> Void
    let onSetRescan: (FfiVolumeRescanSetting) -> Void
    var isReconnecting: Bool = false
    var onReconnect: () -> Void = {}

    @State private var isCustomRescanSheetPresented = false

    private var iconName: String {
        item.kind == "network" ? "externaldrive.connected.to.line.below" : "externaldrive"
    }

    private var iconColor: Color {
        if item.isIndexed && item.status?.state == .needsConfirmation {
            return .orange
        }
        if item.isIndexed && item.isMounted {
            return .accentColor
        }
        return .secondary
    }

    private var kindTooltip: String {
        item.kind == "network" ? L("prefs.volume.kind.network") : L("prefs.volume.kind.localExternal")
    }

    var body: some View {
        HStack(alignment: .center, spacing: 10) {
            Image(systemName: iconName)
                .foregroundStyle(iconColor)
                .font(.system(size: 13))
                .frame(width: 18)
                .help(kindTooltip)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(item.displayName)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .layoutPriority(1)

                    statusBadge
                }

                if let status = item.status, status.isRemounted, let activePath = status.activePath, !activePath.isEmpty {
                    Text(String(format: L("prefs.volume.status.remounted"), activePath))
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                } else {
                    Text(item.configuredPath)
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }

            Spacer(minLength: 8)

            updateModeControl

            actionControl

            Toggle("", isOn: Binding(
                get: { item.isIndexed },
                set: { onToggle($0) }
            ))
            .toggleStyle(.switch)
            .labelsHidden()
            .controlSize(.small)
            .accessibilityLabel(item.displayName)
        }
        .padding(.vertical, 2)
    }

    @ViewBuilder
    private var statusBadge: some View {
        if item.isIndexed != item.isSavedIndexed {
            Text(L("prefs.volume.status.pendingSave"))
                .font(.system(size: 10))
                .foregroundStyle(.orange)
                .fixedSize()
        } else if !item.isIndexed {
            Text(L("prefs.volume.status.notIndexed"))
                .font(.system(size: 10))
                .foregroundStyle(.tertiary)
                .fixedSize()
        } else if let status = item.status {
            switch status.state {
            case .online:
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.green.opacity(0.85))
                        .frame(width: 6, height: 6)
                    Text(String(format: L("prefs.volume.status.online"), formatFileCount(status.entryCount)))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                    if status.kind == "local_external" && !status.supportsPersistentJournal {
                        Image(systemName: "info.circle")
                            .font(.system(size: 9.5))
                            .foregroundStyle(.secondary)
                            .help(L("prefs.volume.nonPersistentJournalHint"))
                    }
                    if status.kind == "network" && status.networkLiveWatchState == .active {
                        Image(systemName: "dot.radiowaves.left.and.right")
                            .font(.system(size: 9.5))
                            .foregroundStyle(.secondary)
                            .help(L("prefs.volume.networkLive.active.help"))
                            .accessibilityLabel(L("prefs.volume.networkLive.active"))
                    }
                }
            case .syncing:
                HStack(spacing: 4) {
                    ProgressView()
                        .controlSize(.mini)
                    let label = status.scannedCount > 0
                        ? String(format: L("prefs.volume.status.syncingWithCount"), formatFileCount(status.scannedCount))
                        : L("prefs.volume.status.scanning")
                    Text(label)
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                }
            case .needsConfirmation:
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.orange)
                        .frame(width: 6, height: 6)
                    Text(L("prefs.volume.status.needsConfirmation"))
                        .font(.system(size: 10))
                        .foregroundStyle(.orange)
                        .fixedSize()
                }
                .help(volumeConfirmReasonTooltip(status.confirmReason))
            case .offline:
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.secondary.opacity(status.entryCount > 0 ? 0.6 : 0.45))
                        .frame(width: 6, height: 6)
                    let label = status.entryCount > 0
                        ? String(format: L("prefs.volume.status.offline"), formatFileCount(status.entryCount))
                        : L("prefs.volume.state.offlineUncached")
                    Text(label)
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                }
            case .missing:
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.secondary.opacity(0.45))
                        .frame(width: 6, height: 6)
                    Text(L("prefs.volume.state.offlineUncached"))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                }
            }
        } else if item.isMounted {
            HStack(spacing: 4) {
                ProgressView()
                    .controlSize(.mini)
                Text(L("prefs.volume.status.scanning"))
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        } else {
            HStack(spacing: 4) {
                Circle()
                    .fill(Color.secondary.opacity(0.45))
                    .frame(width: 6, height: 6)
                Text(L("prefs.volume.state.offlineUncached"))
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        }
    }

    /// 卷离线时核心不再持有实时事件流信息（离线会重置「无事件日志」判定），此时不展示更新方式以免误报。
    private var mountedUpdateMode: FfiVolumeUpdateMode? {
        guard item.isIndexed && item.isSavedIndexed, let status = item.status,
              status.state != .offline, status.state != .missing else { return nil }
        return status.updateMode
    }

    @ViewBuilder
    private var updateModeControl: some View {
        if let mode = mountedUpdateMode {
            if let current = VolumeRescanChoice(updateMode: mode) {
                Picker("", selection: rescanChoiceBinding(current: current)) {
                    rescanChoiceOptions(current: current)
                }
                .pickerStyle(.menu)
                .labelsHidden()
                .controlSize(.small)
                .fixedSize()
                .help(updateModeHelp(mode, current: current))
                .sheet(isPresented: $isCustomRescanSheetPresented) {
                    CustomNetworkRescanSheet(initialMinutes: customSheetInitialMinutes(current)) { totalMinutes in
                        onSetRescan(.every(minutes: UInt64(totalMinutes)))
                    }
                }
            } else {
                Text(L("prefs.volume.updateMode.live"))
                    .font(.system(size: 10))
                    .foregroundStyle(.tertiary)
                    .fixedSize()
                    .help(L("prefs.volume.updateMode.live.help"))
            }
        }
    }

    private func rescanChoiceBinding(current: VolumeRescanChoice) -> Binding<VolumeRescanChoice> {
        Binding(
            get: { current },
            set: { choice in
                if let setting = choice.setting {
                    onSetRescan(setting)
                } else {
                    isCustomRescanSheetPresented = true
                }
            }
        )
    }

    @ViewBuilder
    private func rescanChoiceOptions(current: VolumeRescanChoice) -> some View {
        Text(VolumeRescanChoice.inherit.label()).tag(VolumeRescanChoice.inherit)
        Text(VolumeRescanChoice.off.label()).tag(VolumeRescanChoice.off)
        Divider()
        ForEach(PreferencesIndexPane.networkRescanPresetMinutes, id: \.self) { minutes in
            Text(VolumeRescanChoice.every(minutes: minutes).label())
                .tag(VolumeRescanChoice.every(minutes: minutes))
        }
        if case let .every(minutes) = current, !PreferencesIndexPane.networkRescanPresetMinutes.contains(minutes) {
            Text(current.label()).tag(current)
        }
        Divider()
        Text(VolumeRescanChoice.custom.label()).tag(VolumeRescanChoice.custom)
    }

    /// 「默认」在行内不写明间隔，悬停提示补上它当前实际对应的全局设置。
    private func updateModeHelp(_ mode: FfiVolumeUpdateMode, current: VolumeRescanChoice) -> String {
        let reasonHelp: String
        if item.status?.kind == "network",
           let liveState = item.status?.networkLiveWatchState,
           liveState != .disabled {
            switch liveState {
            case .active:
                reasonHelp = L("prefs.volume.updateMode.networkLiveActive.help")
            case .listening:
                reasonHelp = L("prefs.volume.updateMode.networkLiveListening.help")
            case .disabled:
                reasonHelp = L("prefs.volume.updateMode.networkShare.help")
            }
        } else if case let .manual(reason, _) = mode {
            switch reason {
            case .networkShare: reasonHelp = L("prefs.volume.updateMode.networkShare.help")
            case .noEventJournal: reasonHelp = L("prefs.volume.updateMode.noEventJournal.help")
            }
        } else {
            reasonHelp = L("prefs.volume.updateMode.periodic.help")
        }
        guard current == .inherit else { return reasonHelp }
        let inherited = inheritedRescanMinutes.map { PreferencesIndexPane.networkRescanIntervalLabel(minutes: $0) }
            ?? L("prefs.networkRescan.off")
        return String(format: L("prefs.volume.updateMode.inherit.help"), inherited) + "\n" + reasonHelp
    }

    private func customSheetInitialMinutes(_ current: VolumeRescanChoice) -> Int {
        if case let .every(minutes) = current { return minutes }
        return inheritedRescanMinutes ?? 1440
    }

    @ViewBuilder
    private var actionControl: some View {
        if item.isIndexed && item.isSavedIndexed, let status = item.status {
            switch status.state {
            case .online:
                Button(L("prefs.volume.rescan"), action: onRescan)
                    .buttonStyle(.borderless)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Color.accentColor)
                    .fixedSize()
            case .needsConfirmation:
                Button(L("prefs.volume.updateIndex"), action: onConfirmScan)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.mini)
                    .fixedSize()
            case .syncing:
                Button(L("prefs.volume.cancelScan"), action: onCancelScan)
                    .buttonStyle(.borderless)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            case .offline, .missing:
                let canReconnect = status.kind == "network"
                    && VolumeReconnectService.parseMountURL(status.mountUrl) != nil
                HStack(spacing: 8) {
                    if isReconnecting {
                        HStack(spacing: 4) {
                            ProgressView()
                                .controlSize(.mini)
                            Text(L("prefs.volume.reconnecting"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                        }
                        .fixedSize()
                    } else if canReconnect {
                        Button(L("prefs.volume.reconnect"), action: onReconnect)
                            .buttonStyle(.borderless)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(Color.accentColor)
                            .fixedSize()
                            .help(status.mountUrl ?? status.configuredPath)
                    }
                    if status.entryCount > 0 {
                        Button(L("prefs.volume.clearCache"), action: onClearCache)
                            .buttonStyle(.borderless)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                            .fixedSize()
                            .disabled(isReconnecting)
                    }
                }
            }
        }
    }
}

// MARK: - Managed Cloud Drive Row
struct ManagedCloudDriveRow: View {
    let item: ManagedCloudDriveItem
    let onToggle: (Bool) -> Void

    private var iconName: String {
        if item.providerHint == "icloud" {
            return (item.isAvailableOnDisk || item.isIndexed) ? "icloud" : "icloud.slash"
        }
        return "cloud"
    }

    private var iconColor: Color {
        (item.isIndexed && item.isAvailableOnDisk) ? Color.accentColor : .secondary
    }

    var body: some View {
        HStack(alignment: .center, spacing: 10) {
            Image(systemName: iconName)
                .foregroundStyle(iconColor)
                .font(.system(size: 13))
                .frame(width: 18)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(item.displayName)
                        .lineLimit(1)
                        .truncationMode(.middle)

                    statusBadge
                }

                Text(item.path)
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }

            Spacer(minLength: 8)

            Toggle("", isOn: Binding(
                get: { item.isIndexed },
                set: { onToggle($0) }
            ))
            .toggleStyle(.switch)
            .labelsHidden()
            .controlSize(.small)
            .accessibilityLabel(item.displayName)
        }
        .padding(.vertical, 2)
    }

    @ViewBuilder
    private var statusBadge: some View {
        if item.isIndexed != item.isSavedIndexed {
            Text(L("prefs.volume.status.pendingSave"))
                .font(.system(size: 10))
                .foregroundStyle(.orange)
                .fixedSize()
        } else if !item.isIndexed {
            Text(L("prefs.volume.status.notIndexed"))
                .font(.system(size: 10))
                .foregroundStyle(.tertiary)
                .fixedSize()
        } else if let status = item.volumeStatus {
            switch status.state {
            case .online:
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.green.opacity(0.85))
                        .frame(width: 6, height: 6)
                    Text(String(format: L("prefs.volume.status.online"), formatFileCount(status.entryCount)))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                }
            case .syncing:
                HStack(spacing: 4) {
                    ProgressView()
                        .controlSize(.mini)
                    Text(L("prefs.volume.status.scanning"))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                }
            case .needsConfirmation:
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.orange)
                        .frame(width: 6, height: 6)
                    Text(L("prefs.volume.status.needsConfirmation"))
                        .font(.system(size: 10))
                        .foregroundStyle(.orange)
                        .fixedSize()
                }
            case .offline, .missing:
                HStack(spacing: 3) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 9))
                        .foregroundStyle(.orange)
                    Text(L("prefs.index.pathNotFound"))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                }
            }
        } else if !item.isAvailableOnDisk {
            HStack(spacing: 3) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.system(size: 9))
                    .foregroundStyle(.orange)
                Text(L("prefs.index.pathNotFound"))
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        } else {
            HStack(spacing: 4) {
                Circle()
                    .fill(Color.green.opacity(0.85))
                    .frame(width: 6, height: 6)
                Text(L("prefs.cloudDrive.status.indexed"))
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        }
    }
}

