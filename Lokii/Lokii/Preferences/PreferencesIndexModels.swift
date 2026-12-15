import SwiftUI
import AppKit
import Combine
import DiskArbitration
import IOKit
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
    static func normalizePath(_ path: String) -> String {
        let expanded = path.hasPrefix("~") ? (path as NSString).expandingTildeInPath : path
        guard expanded.count > 1 else { return expanded }
        var trimmed = expanded
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        return trimmed
    }

    /// 规范化后大小写无关地判断 `paths` 中是否有与 `path` 相同的路径（祖先/子孙不算）。
    static func containsSamePath(_ paths: [String], _ path: String) -> Bool {
        let key = normalizePath(path).lowercased()
        return paths.contains { normalizePath($0).lowercased() == key }
    }

    static func isUnderVolumesNamespace(_ path: String) -> Bool {
        let normalized = normalizePath(path)
        let prefix = "/volumes/"
        guard normalized.lowercased().hasPrefix(prefix) else { return false }
        let remainder = normalized.dropFirst(prefix.count)
        return !remainder.isEmpty && !remainder.allSatisfy { $0 == "/" }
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
        guard !volumeStatuses.isEmpty else { return nil }
        return matchVolumeStatus(
            normalizedTarget: normalizePath(path),
            volumeStatuses: volumeStatuses
        )
    }

    static func matchVolumeStatus(
        normalizedTarget: String,
        volumeStatuses: [FfiVolumeStatus]
    ) -> FfiVolumeStatus? {
        var bestMatch: (length: Int, status: FfiVolumeStatus)?
        for status in volumeStatuses {
            var roots = [normalizePath(status.configuredPath)]
            if let activePath = status.activePath, !activePath.isEmpty {
                roots.append(normalizePath(activePath))
            }
            for root in roots where !root.isEmpty {
                if isPath(normalizedTarget, insideOrEqual: root) {
                    if bestMatch == nil || root.count > bestMatch!.length {
                        bestMatch = (root.count, status)
                    }
                }
            }
        }
        return bestMatch?.status
    }

    /// 预归一化卷状态匹配器：在高频批处理循环外一次性完成卷路径规范化与小写化，消除逐条结果重复展开开销
    struct VolumeStatusMatcher {
        private struct Entry {
            let rootLower: String
            let rootWithSlashLower: String
            let length: Int
            let status: FfiVolumeStatus
        }

        private let entries: [Entry]

        init(volumeStatuses: [FfiVolumeStatus]) {
            var built: [Entry] = []
            built.reserveCapacity(volumeStatuses.count * 2)
            for status in volumeStatuses {
                var roots = [SettingsPathStatusResolver.normalizePath(status.configuredPath)]
                if let activePath = status.activePath, !activePath.isEmpty {
                    roots.append(SettingsPathStatusResolver.normalizePath(activePath))
                }
                for root in roots where !root.isEmpty {
                    let lower = root.lowercased()
                    let withSlash = lower == "/" ? "/" : lower + "/"
                    built.append(Entry(
                        rootLower: lower,
                        rootWithSlashLower: withSlash,
                        length: root.count,
                        status: status
                    ))
                }
            }
            self.entries = built
        }

        var isEmpty: Bool { entries.isEmpty }

        func match(path: String) -> FfiVolumeStatus? {
            guard !entries.isEmpty else { return nil }
            let normalized = SettingsPathStatusResolver.normalizePath(path)
            let targetLower = normalized.lowercased()
            var bestMatch: (length: Int, status: FfiVolumeStatus)?
            for entry in entries {
                let matched: Bool
                if entry.rootLower == "/" {
                    matched = targetLower.hasPrefix("/")
                } else {
                    matched = targetLower == entry.rootLower || targetLower.hasPrefix(entry.rootWithSlashLower)
                }
                if matched, bestMatch == nil || entry.length > bestMatch!.length {
                    bestMatch = (entry.length, entry.status)
                }
            }
            return bestMatch?.status
        }
    }

    static func isPath(_ target: String, insideOrEqual root: String) -> Bool {
        if root == "/" {
            return target.hasPrefix("/")
        }
        if target.caseInsensitiveCompare(root) == .orderedSame {
            return true
        }
        return target.lowercased().hasPrefix(root.lowercased() + "/")
    }

    /// 判定路径是否为 `/Volumes/<卷名>` 形式的整卷根挂载点（不含更深层子目录）
    static func isVolumeRootPath(_ path: String) -> Bool {
        let normalized = normalizePath(path)
        let components = (normalized as NSString).pathComponents
        return components.count == 3
            && components[0] == "/"
            && components[1].caseInsensitiveCompare("Volumes") == .orderedSame
            && !components[2].isEmpty
    }

    /// 若 `path` 严格位于某条排除路径前缀之下（不含同路径冲突），返回最深被穿透的排除路径原串。
    static func piercedExcludePath(for path: String, excludePaths: [String]) -> String? {
        if containsSamePath(excludePaths, path) {
            return nil
        }
        let normalizedTarget = normalizePath(path)
        var bestMatch: (length: Int, raw: String)?
        for rawEx in excludePaths {
            let normalizedEx = normalizePath(rawEx)
            guard !normalizedEx.isEmpty,
                  normalizedTarget.caseInsensitiveCompare(normalizedEx) != .orderedSame,
                  isPath(normalizedTarget, insideOrEqual: normalizedEx) else {
                continue
            }
            if bestMatch == nil || normalizedEx.count > bestMatch!.length {
                bestMatch = (normalizedEx.count, rawEx)
            }
        }
        return bestMatch?.raw
    }

    /// 根据内核 IOKit 驱动祖先链与 DiskArbitration 设备元数据，精确判定挂载卷是否为磁盘映像（DMG / ISO / SparseImage）。
    ///
    /// 判定优先级：
    /// 1. 祖先链命中磁盘映像内核驱动（DiskImages2 的 AppleDiskImageDevice/AppleDiskImagesController
    ///    或传统 IOHDIXHDDrive/IOHDIXController）直接判为 true；
    /// 2. 祖先链命中真实物理总线（USB / Thunderbolt / NVMe / SATA / SCSI / SD / FireWire）直接判为 false，
    ///    杜绝外接 APFS 硬盘盒固件误报 Virtual Interface 时被误杀；
    /// 3. 仅在 IOKit 祖先链为空时保守回退至 DiskArbitration 显式声明的 `Disk Image` 型号或协议。
    static func isDiskImageVolume(
        ancestorIOKitClasses: [String],
        deviceModel: String?,
        deviceProtocol: String?
    ) -> Bool {
        let diskImageClassMarkers = [
            "AppleDiskImageDevice",
            "AppleDiskImagesController",
            "IOHDIXHDDrive",
            "IOHDIXController",
        ]
        if ancestorIOKitClasses.contains(where: { cls in
            diskImageClassMarkers.contains { cls == $0 || cls.hasPrefix($0) }
        }) {
            return true
        }

        let physicalBusClassMarkers = [
            "IOUSB",
            "AppleUSB",
            "IOThunderbolt",
            "AppleThunderbolt",
            "IONVMe",
            "IOEmbeddedNVMe",
            "IOAHCI",
            "IOSCSI",
            "AppleSDXC",
            "IOSDHost",
            "IOFireWire",
        ]
        if ancestorIOKitClasses.contains(where: { cls in
            physicalBusClassMarkers.contains { cls.hasPrefix($0) }
        }) {
            return false
        }

        let model = deviceModel?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        let proto = deviceProtocol?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        return model == "disk image" || proto == "disk image"
    }
}

/// 后台从内核挂载表探测到的当前在线外部卷或网络卷摘要
struct MountedVolumeEntry: Equatable {
    let path: String
    let displayName: String
    let kind: String
    let isDiskImage: Bool

    init(path: String, displayName: String, kind: String, isDiskImage: Bool = false) {
        self.path = path
        self.displayName = displayName
        self.kind = kind
        self.isDiskImage = isDiskImage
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

