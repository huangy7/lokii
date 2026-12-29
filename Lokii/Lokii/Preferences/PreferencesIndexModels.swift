import SwiftUI
import AppKit
import Combine
import ServiceManagement


// MARK: - CLI Tool Install State
enum CliInstallState: Equatable {
    case notInstalled
    case installing
    case installed
    case failed(message: String, detail: String)
}

// MARK: - Path & Volume Availability State

/// Resolved display status for a configured index or exclude path.
enum SettingsPathAvailabilityState: Equatable {
    case volumeOnline(
        entryCount: UInt64,
        activePath: String?,
        isRemounted: Bool,
        kind: String,
        supportsPersistentJournal: Bool = true
    )
    case volumeSyncing(kind: String, scannedCount: UInt64 = 0)
    case volumeNeedsConfirmation(
        entryCount: UInt64,
        activePath: String?,
        isRemounted: Bool,
        kind: String,
        confirmReason: FfiVolumeConfirmReason?
    )
    case volumeOffline(entryCount: UInt64, kind: String)
    case volumeUncachedOffline
    case localAvailable
    case localChecking
    case localMissing
}

/// Pure status resolver mapping a path against cached volume statuses and background local probes.
enum SettingsPathStatusResolver {
    typealias VolumeStatusMatcher = VolumePath.VolumeStatusMatcher

    static func normalizePath(_ path: String) -> String {
        VolumePath.normalize(path)
    }

    static func containsSamePath(_ paths: [String], _ path: String) -> Bool {
        VolumePath.containsSamePath(paths, path)
    }

    static func isUnderVolumesNamespace(_ path: String) -> Bool {
        VolumePath.isUnderVolumesNamespace(path)
    }

    static func resolve(
        path: String,
        volumeStatuses: [FfiVolumeStatus],
        localAvailabilityCache: [String: Bool]
    ) -> SettingsPathAvailabilityState {
        let normalizedTarget = normalizePath(path)

        if let matched = matchVolumeStatus(normalizedTarget: normalizedTarget, volumeStatuses: volumeStatuses) {
            switch matched.state {
            case .online:
                return .volumeOnline(
                    entryCount: matched.entryCount,
                    activePath: matched.activePath,
                    isRemounted: matched.isRemounted,
                    kind: matched.kind,
                    supportsPersistentJournal: matched.supportsPersistentJournal
                )
            case .syncing:
                return .volumeSyncing(kind: matched.kind, scannedCount: matched.scannedCount)
            case .needsConfirmation:
                return .volumeNeedsConfirmation(
                    entryCount: matched.entryCount,
                    activePath: matched.activePath,
                    isRemounted: matched.isRemounted,
                    kind: matched.kind,
                    confirmReason: matched.confirmReason
                )
            case .offline:
                // 仅当内存与磁盘缓存确有条目时才视作“索引已保留”；PendingPath 或缓存已删除（entryCount == 0）归类为未缓存离线
                if matched.entryCount == 0 {
                    return .volumeUncachedOffline
                }
                return .volumeOffline(entryCount: matched.entryCount, kind: matched.kind)
            case .missing:
                if let activePath = matched.activePath, !activePath.isEmpty {
                    return .localMissing
                }
                return isUnderVolumesNamespace(normalizedTarget) ? .volumeUncachedOffline : .localMissing
            }
        }

        if isUnderVolumesNamespace(normalizedTarget) {
            return .volumeUncachedOffline
        }

        if let cached = localAvailabilityCache[normalizedTarget] ?? localAvailabilityCache[path] {
            return cached ? .localAvailable : .localMissing
        }
        return .localChecking
    }

    static func matchVolumeStatus(
        forPath path: String,
        in volumeStatuses: [FfiVolumeStatus]
    ) -> FfiVolumeStatus? {
        VolumePath.matchVolumeStatus(forPath: path, in: volumeStatuses)
    }

    static func matchVolumeStatus(
        normalizedTarget: String,
        volumeStatuses: [FfiVolumeStatus]
    ) -> FfiVolumeStatus? {
        VolumePath.matchVolumeStatus(normalizedTarget: normalizedTarget, volumeStatuses: volumeStatuses)
    }

    static func isPath(_ target: String, insideOrEqual root: String) -> Bool {
        VolumePath.isPath(target, insideOrEqual: root)
    }

    static func isVolumeRootPath(_ path: String) -> Bool {
        VolumePath.isVolumeRootPath(path)
    }

    static func piercedExcludePath(for path: String, excludePaths: [String]) -> String? {
        VolumePath.piercedExcludePath(for: path, excludePaths: excludePaths)
    }

    static func isDiskImageVolume(
        ancestorIOKitClasses: [String],
        deviceModel: String?,
        deviceProtocol: String?
    ) -> Bool {
        SystemVolumeDiscovery.isDiskImageVolume(
            ancestorIOKitClasses: ancestorIOKitClasses,
            deviceModel: deviceModel,
            deviceProtocol: deviceProtocol
        )
    }
}

/// 设置页「外置磁盘与网络卷」分组的统一展示条目（融合在线挂载卷、后端卷状态与用户草稿配置）
struct ManagedVolumeItem: Identifiable, Equatable {
    let id: String
    let configuredPath: String
    let activePath: String?
    let displayName: String
    let kind: String
    let isIndexed: Bool
    let isSavedIndexed: Bool
    let isMounted: Bool
    let status: FfiVolumeStatus?
}

/// 后台发现的本机云盘根目录（`~/Library/CloudStorage/*` 与非空 iCloud Drive）
struct CloudDriveEntry: Equatable, Identifiable {
    var id: String { path.lowercased() }
    let path: String
    let displayName: String
    let providerHint: String
    let existsOnDisk: Bool
}

/// 设置页「本机云盘」分组的统一展示条目
struct ManagedCloudDriveItem: Identifiable, Equatable {
    let id: String
    let path: String
    let displayName: String
    let providerHint: String
    let isIndexed: Bool
    let isSavedIndexed: Bool
    let isAvailableOnDisk: Bool
    let volumeStatus: FfiVolumeStatus?
}

/// 本机云盘探测与根路径归类纯函数集（仅一级目录浅层枚举，绝不触发云端文件下载）
enum CloudDriveDiscovery {
    static func expandPath(_ path: String, homeDirectory: String) -> String {
        var normHome = homeDirectory
        while normHome.count > 1 && normHome.hasSuffix("/") {
            normHome.removeLast()
        }
        let expanded: String
        if path == "~" {
            expanded = normHome
        } else if path.hasPrefix("~/") {
            expanded = normHome + "/" + path.dropFirst(2)
        } else {
            expanded = path
        }
        var trimmed = expanded
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        return trimmed
    }

    static func isCloudDriveRootPath(_ path: String, homeDirectory: String = NSHomeDirectory()) -> Bool {
        let normalized = expandPath(path, homeDirectory: homeDirectory)
        let normHome = expandPath("~", homeDirectory: homeDirectory)
        let cloudStorageRoot = normHome + "/Library/CloudStorage"
        let cloudPrefixLower = cloudStorageRoot.lowercased() + "/"
        if normalized.lowercased().hasPrefix(cloudPrefixLower) {
            let remainder = String(normalized.dropFirst(cloudPrefixLower.count))
            return !remainder.isEmpty && !remainder.contains("/") && !remainder.hasPrefix(".")
        }
        let icloudRoot = normHome + "/Library/Mobile Documents/com~apple~CloudDocs"
        return normalized.caseInsensitiveCompare(icloudRoot) == .orderedSame
    }

    static func discover(
        homeDirectory: String = NSHomeDirectory(),
        fileManager: FileManager = .default,
        icloudDisplayName: String = L("prefs.cloudDrive.icloudName")
    ) -> [CloudDriveEntry] {
        let normHome = expandPath("~", homeDirectory: homeDirectory)
        var entries: [CloudDriveEntry] = []

        let cloudStorageURL = URL(fileURLWithPath: normHome, isDirectory: true)
            .appendingPathComponent("Library/CloudStorage", isDirectory: true)
        if let children = try? fileManager.contentsOfDirectory(
            at: cloudStorageURL,
            includingPropertiesForKeys: [.isDirectoryKey, .localizedNameKey],
            options: [.skipsHiddenFiles]
        ) {
            for child in children {
                let name = child.lastPathComponent
                guard !name.isEmpty, !name.hasPrefix(".") else { continue }
                let values = try? child.resourceValues(forKeys: [.isDirectoryKey, .localizedNameKey])
                guard values?.isDirectory == true else { continue }
                let localized = values?.localizedName?.trimmingCharacters(in: .whitespacesAndNewlines)
                let displayName = (localized?.isEmpty == false) ? localized! : name
                entries.append(CloudDriveEntry(
                    path: "~/Library/CloudStorage/\(name)",
                    displayName: displayName,
                    providerHint: "cloud_storage",
                    existsOnDisk: true
                ))
            }
        }

        let icloudURL = URL(fileURLWithPath: normHome, isDirectory: true)
            .appendingPathComponent("Library/Mobile Documents/com~apple~CloudDocs", isDirectory: true)
        var icloudIsDir: ObjCBool = false
        if fileManager.fileExists(atPath: icloudURL.path, isDirectory: &icloudIsDir), icloudIsDir.boolValue {
            if let children = try? fileManager.contentsOfDirectory(
                at: icloudURL,
                includingPropertiesForKeys: nil,
                options: [.skipsHiddenFiles]
            ), children.contains(where: { !$0.lastPathComponent.hasPrefix(".") }) {
                entries.append(CloudDriveEntry(
                    path: "~/Library/Mobile Documents/com~apple~CloudDocs",
                    displayName: icloudDisplayName,
                    providerHint: "icloud",
                    existsOnDisk: true
                ))
            }
        }

        return entries.sorted {
            $0.displayName.localizedStandardCompare($1.displayName) == .orderedAscending
        }
    }
}

/// 路径诊断输入分类
enum DiagnosticInputKind: Equatable {
    case empty
    case path(String)
    case keyword(String)
}

/// 关键词反查命中的规则项
struct MatchedExcludeRule: Hashable, Identifiable {
    let value: String
    let isPreset: Bool
    var isGlob = false
    var id: Self { self }
}

/// 非路径关键词匹配结果
struct KeywordRuleMatchResult: Equatable {
    let query: String
    let matchedCloudDrives: [ManagedCloudDriveItem]
    let matchedExcludePaths: [MatchedExcludeRule]
    let matchedExcludePatterns: [MatchedExcludeRule]
    let matchedIndexPaths: [String]

    var isEmpty: Bool {
        matchedCloudDrives.isEmpty
            && matchedExcludePaths.isEmpty
            && matchedExcludePatterns.isEmpty
            && matchedIndexPaths.isEmpty
    }
}

/// 设置页顶部诊断条的统一输出状态
enum IndexDiagnosticResult: Equatable {
    case empty
    case path(draft: FfiPathDiagnosis, saved: FfiPathDiagnosis?)
    case keyword(KeywordRuleMatchResult)
}

