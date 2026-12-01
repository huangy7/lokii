import SwiftUI
import AppKit
import UniformTypeIdentifiers


// MARK: - Path Normalization Helper
enum PreferencesPathNormalizer {
    static func normalize(_ raw: String) -> String {
        var path = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let home = NSHomeDirectory()
        if path.hasPrefix("~/") {
            // 保持波浪号缩写
        } else if path == home {
            path = "~"
        } else if path.hasPrefix(home + "/") {
            path = "~" + path.dropFirst(home.count)
        }
        while path.count > 1 && path.hasSuffix("/") {
            path.removeLast()
        }
        return path
    }

    static func directoryExists(at path: String) -> Bool {
        var isDir: ObjCBool = false
        let expanded = (path as NSString).expandingTildeInPath
        return FileManager.default.fileExists(atPath: expanded, isDirectory: &isDir) && isDir.boolValue
    }
}

func volumeConfirmReasonTooltip(_ reason: FfiVolumeConfirmReason?) -> String {
    switch reason ?? .initialScan {
    case .initialScan:
        return L("prefs.volume.confirmReason.initialScan")
    case .filterWidened:
        return L("prefs.volume.confirmReason.filterWidened")
    case .journalInvalidated:
        return L("prefs.volume.confirmReason.journalInvalidated")
    case .schemaUpgrade:
        return L("prefs.volume.confirmReason.schemaUpgrade")
    }
}

// MARK: - Interactive Path Row (Non-Blocking Volume & Local Status)
struct SettingsPathRow: View {
    let icon: String
    let path: String
    let availabilityState: SettingsPathAvailabilityState
    var showVolumeMetrics: Bool = true
    var onRescan: (() -> Void)? = nil
    var onConfirmScan: (() -> Void)? = nil
    var onCancelScan: (() -> Void)? = nil
    var onClearCache: (() -> Void)? = nil
    var conflict: (label: String, help: String)? = nil
    var piercedRule: (label: String, help: String)? = nil
    var isHighlighted: Bool = false
    let onRemove: () -> Void

    @State private var isHovered = false

    private var rowIconName: String {
        switch availabilityState {
        case let .volumeOnline(_, _, _, kind, _),
             let .volumeSyncing(kind, _),
             let .volumeNeedsConfirmation(_, _, _, kind, _),
             let .volumeOffline(_, kind):
            if kind == "network" {
                return "externaldrive.connected.to.line.below"
            } else if kind == "local_external" {
                return "externaldrive"
            }
            return icon
        case .volumeUncachedOffline:
            return "externaldrive"
        case .localAvailable, .localChecking, .localMissing:
            return icon
        }
    }

    private var iconColor: Color {
        switch availabilityState {
        case .volumeOnline, .volumeSyncing, .localAvailable:
            return .accentColor
        case .volumeNeedsConfirmation:
            return .orange
        case .volumeOffline, .volumeUncachedOffline, .localChecking, .localMissing:
            return .secondary
        }
    }

    private var rowIconHelp: String? {
        switch availabilityState {
        case let .volumeOnline(_, _, _, kind, _),
             let .volumeSyncing(kind, _),
             let .volumeNeedsConfirmation(_, _, _, kind, _),
             let .volumeOffline(_, kind):
            if kind == "network" {
                return L("prefs.volume.kind.network")
            } else if kind == "local_external" {
                return L("prefs.volume.kind.localExternal")
            }
            return nil
        case .volumeUncachedOffline, .localAvailable, .localChecking, .localMissing:
            return nil
        }
    }

    private var remountedActivePath: String? {
        switch availabilityState {
        case let .volumeOnline(_, activePath, isRemounted, _, _),
             let .volumeNeedsConfirmation(_, activePath, isRemounted, _, _):
            return isRemounted ? activePath : nil
        default:
            return nil
        }
    }

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: rowIconName)
                .foregroundStyle(iconColor)
                .font(.system(size: 12))
                .help(rowIconHelp ?? "")

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(path)
                        .font(.system(size: 11, design: .monospaced))
                        .lineLimit(1)
                        .truncationMode(.middle)

                    statusBadge

                    if let conflict {
                        HStack(spacing: 3) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .font(.system(size: 9))
                                .foregroundStyle(.orange)
                            Text(conflict.label)
                                .font(.system(size: 10))
                                .foregroundStyle(.secondary)
                                .fixedSize()
                        }
                        .help(conflict.help)
                    } else if let piercedRule {
                        HStack(spacing: 3) {
                            Image(systemName: "checkmark.shield.fill")
                                .font(.system(size: 9))
                                .foregroundStyle(.green)
                            Text(piercedRule.label)
                                .font(.system(size: 10))
                                .foregroundStyle(.secondary)
                                .fixedSize()
                        }
                        .help(piercedRule.help)
                    }
                }

                if let activePath = remountedActivePath, !activePath.isEmpty {
                    Text(String(format: L("prefs.volume.status.remounted"), activePath))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }

            Spacer(minLength: 6)

            actionControl

            Button(action: onRemove) {
                Image(systemName: "xmark.circle.fill")
                    .foregroundStyle(isHovered ? Color.red.opacity(0.85) : Color.secondary.opacity(0.35))
                    .font(.system(size: 13))
            }
            .buttonStyle(.plain)
            .opacity(isHovered ? 1.0 : 0.25)
            .animation(.easeInOut(duration: 0.15), value: isHovered)
        }
        .padding(.vertical, 2)
        .padding(.horizontal, isHighlighted ? 6 : 0)
        .background(isHighlighted ? Color.accentColor.opacity(0.10) : Color.clear)
        .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .strokeBorder(isHighlighted ? Color.accentColor.opacity(0.55) : Color.clear, lineWidth: 1)
        )
        .contentShape(Rectangle())
        .onHover { hovering in
            isHovered = hovering
        }
    }

    @ViewBuilder
    private var statusBadge: some View {
        switch availabilityState {
        case let .volumeOnline(entryCount, _, _, kind, supportsPersistentJournal):
            if showVolumeMetrics {
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.green.opacity(0.85))
                        .frame(width: 6, height: 6)
                    Text(String(format: L("prefs.volume.status.online"), formatFileCount(entryCount)))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                    if kind == "local_external" && !supportsPersistentJournal {
                        Image(systemName: "info.circle")
                            .font(.system(size: 9.5))
                            .foregroundStyle(.secondary)
                            .help(L("prefs.volume.nonPersistentJournalHint"))
                    }
                }
            }
        case let .volumeSyncing(_, scannedCount):
            if showVolumeMetrics {
                HStack(spacing: 4) {
                    ProgressView()
                        .controlSize(.mini)
                    let label = scannedCount > 0
                        ? String(format: L("prefs.volume.status.syncingWithCount"), formatFileCount(scannedCount))
                        : L("prefs.volume.status.scanning")
                    Text(label)
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .fixedSize()
                }
            }
        case let .volumeNeedsConfirmation(_, _, _, _, confirmReason):
            if showVolumeMetrics {
                HStack(spacing: 4) {
                    Circle()
                        .fill(Color.orange)
                        .frame(width: 6, height: 6)
                    Text(L("prefs.volume.status.needsConfirmation"))
                        .font(.system(size: 10))
                        .foregroundStyle(.orange)
                        .fixedSize()
                }
                .help(volumeConfirmReasonTooltip(confirmReason))
            }
        case let .volumeOffline(entryCount, _):
            HStack(spacing: 4) {
                Circle()
                    .fill(Color.secondary.opacity(entryCount > 0 ? 0.6 : 0.45))
                    .frame(width: 6, height: 6)
                let label: String = {
                    if entryCount == 0 {
                        return L("prefs.volume.state.offlineUncached")
                    }
                    return showVolumeMetrics
                        ? String(format: L("prefs.volume.status.offline"), formatFileCount(entryCount))
                        : L("prefs.volume.status.offlineNoCount")
                }()
                Text(label)
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        case .volumeUncachedOffline:
            HStack(spacing: 4) {
                Circle()
                    .fill(Color.secondary.opacity(0.45))
                    .frame(width: 6, height: 6)
                Text(L("prefs.volume.state.offlineUncached"))
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        case .localMissing:
            HStack(spacing: 3) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.system(size: 9))
                    .foregroundStyle(.orange)
                Text(L("prefs.index.pathNotFound"))
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
            .help(L("prefs.index.pathNotFound.help"))
        case .localChecking:
            Text(L("prefs.index.pathChecking"))
                .font(.system(size: 10))
                .foregroundStyle(.tertiary)
                .fixedSize()
        case .localAvailable:
            EmptyView()
        }
    }

    @ViewBuilder
    private var actionControl: some View {
        switch availabilityState {
        case .volumeOnline:
            if let onRescan {
                Button(L("prefs.volume.rescan"), action: onRescan)
                    .buttonStyle(.borderless)
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(Color.accentColor)
                    .fixedSize()
            }
        case .volumeNeedsConfirmation:
            if let onConfirmScan {
                Button(L("prefs.volume.updateIndex"), action: onConfirmScan)
                    .buttonStyle(.borderless)
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(Color.accentColor)
                    .fixedSize()
            }
        case .volumeSyncing:
            if let onCancelScan {
                Button(L("prefs.volume.cancelScan"), action: onCancelScan)
                    .buttonStyle(.borderless)
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        case let .volumeOffline(entryCount, _):
            if entryCount > 0, let onClearCache {
                Button(L("prefs.volume.clearCache"), action: onClearCache)
                    .buttonStyle(.borderless)
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        case .volumeUncachedOffline, .localAvailable, .localChecking, .localMissing:
            EmptyView()
        }
    }
}

