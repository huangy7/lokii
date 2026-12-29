import SwiftUI
import AppKit
import Combine
import ServiceManagement

extension PreferencesViewModel {
    func setCloudDriveIndexed(_ item: ManagedCloudDriveItem, enabled: Bool) {
        let targetKey = SettingsPathStatusResolver.normalizePath(item.path).lowercased()
        if enabled {
            if !indexDraft.indexPaths.contains(where: { SettingsPathStatusResolver.normalizePath($0).lowercased() == targetKey }) {
                indexDraft.indexPaths.append(item.path)
            }
        } else {
            indexDraft.indexPaths.removeAll { SettingsPathStatusResolver.normalizePath($0).lowercased() == targetKey }
        }
    }

    func refreshCloudDrives() {
        mountedVolumeProbeQueue.async { [weak self] in
            let entries = CloudDriveDiscovery.discover()
            DispatchQueue.main.async {
                guard let self else { return }
                if self.discoveredCloudDrives != entries {
                    self.discoveredCloudDrives = entries
                    if !self.diagnosticInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        self.refreshDiagnostic()
                    }
                }
            }
        }
    }

    /// 供「外置磁盘与网络卷」分组展示的统一卷清单（合并本机已挂载卷、后端追踪卷与草稿中的整卷路径）
    var managedVolumes: [ManagedVolumeItem] {
        var items: [ManagedVolumeItem] = []
        var coveredMountedKeys: Set<String> = []
        var seenConfiguredKeys: Set<String> = []

        let indexedSet = Set(indexDraft.indexPaths.map { SettingsPathStatusResolver.normalizePath($0).lowercased() })
        let savedIndexedSet = Set(savedIndex.indexPaths.map { SettingsPathStatusResolver.normalizePath($0).lowercased() })
        let mountedByKey = Dictionary(
            mountedVolumes.map { ($0.path.lowercased(), $0) },
            uniquingKeysWith: { first, _ in first }
        )

        // 1. 先纳入后端已知的外部卷状态（涵盖在线、重挂载漂移与离线保留缓存的卷）
        for status in volumeStatuses {
            let normalizedConfig = SettingsPathStatusResolver.normalizePath(status.configuredPath)
            guard SettingsPathStatusResolver.isVolumeRootPath(normalizedConfig) else { continue }
            let key = normalizedConfig.lowercased()
            guard seenConfiguredKeys.insert(key).inserted else { continue }

            let normalizedActive = status.activePath.map(SettingsPathStatusResolver.normalizePath)
            let activeKey = normalizedActive?.lowercased()
            let mountedMatch = activeKey.flatMap { mountedByKey[$0] } ?? mountedByKey[key]
            if let mountedMatch {
                coveredMountedKeys.insert(mountedMatch.path.lowercased())
            }
            if let activeKey {
                coveredMountedKeys.insert(activeKey)
            }
            coveredMountedKeys.insert(key)

            items.append(ManagedVolumeItem(
                id: key,
                configuredPath: normalizedConfig,
                activePath: normalizedActive,
                displayName: status.resolvedDisplayName,
                kind: status.kind,
                isIndexed: indexedSet.contains(key),
                isSavedIndexed: savedIndexedSet.contains(key),
                isMounted: mountedMatch != nil
                    || status.state == .online
                    || status.state == .syncing
                    || status.state == .needsConfirmation,
                status: status
            ))
        }

        // 2. 纳入草稿 indexPaths 中尚未被后端追踪的整卷路径（例如手动输入了一个离线卷路径）
        for rawPath in indexDraft.indexPaths {
            let normalized = SettingsPathStatusResolver.normalizePath(rawPath)
            guard SettingsPathStatusResolver.isVolumeRootPath(normalized) else { continue }
            let key = normalized.lowercased()
            guard seenConfiguredKeys.insert(key).inserted else { continue }

            let mountedMatch = mountedByKey[key]
            if let mountedMatch {
                coveredMountedKeys.insert(mountedMatch.path.lowercased())
            }
            items.append(ManagedVolumeItem(
                id: key,
                configuredPath: normalized,
                activePath: mountedMatch?.path,
                displayName: mountedMatch?.displayName ?? (normalized as NSString).lastPathComponent,
                kind: mountedMatch?.kind ?? "local_external",
                isIndexed: true,
                isSavedIndexed: savedIndexedSet.contains(key),
                isMounted: mountedMatch != nil,
                status: nil
            ))
        }

        // 3. 纳入本机当前已挂载、尚未加入索引的真实外置磁盘或网络卷（自动过滤临时挂载的 DMG/ISO 磁盘映像）
        for mounted in mountedVolumes where !mounted.isDiskImage {
            let key = mounted.path.lowercased()
            guard !coveredMountedKeys.contains(key),
                  seenConfiguredKeys.insert(key).inserted else { continue }
            items.append(ManagedVolumeItem(
                id: key,
                configuredPath: mounted.path,
                activePath: mounted.path,
                displayName: mounted.displayName,
                kind: mounted.kind,
                isIndexed: indexedSet.contains(key),
                isSavedIndexed: savedIndexedSet.contains(key),
                isMounted: true,
                status: nil
            ))
        }

        return items.sorted { lhs, rhs in
            if lhs.isIndexed != rhs.isIndexed {
                return lhs.isIndexed && !rhs.isIndexed
            }
            if lhs.isMounted != rhs.isMounted {
                return lhs.isMounted && !rhs.isMounted
            }
            return lhs.displayName.localizedStandardCompare(rhs.displayName) == .orderedAscending
        }
    }

    func setVolumeIndexed(_ volume: ManagedVolumeItem, enabled: Bool) {
        let targetKey = SettingsPathStatusResolver.normalizePath(volume.configuredPath).lowercased()
        if enabled {
            if !indexDraft.indexPaths.contains(where: { SettingsPathStatusResolver.normalizePath($0).lowercased() == targetKey }) {
                indexDraft.indexPaths.append(volume.configuredPath)
            }
        } else {
            indexDraft.indexPaths.removeAll { SettingsPathStatusResolver.normalizePath($0).lowercased() == targetKey }
        }
    }

    /// 在独立后台串行队列查询系统已挂载的外部卷与网络卷，与本地路径探活队列隔离且绝不在主线程访问挂载点元数据
    func refreshMountedVolumes() {
        mountedVolumeProbeQueue.async { [weak self] in
            let entries = SystemVolumeDiscovery.discoverMountedVolumes()
            DispatchQueue.main.async {
                guard let self else { return }
                if self.mountedVolumes != entries {
                    self.mountedVolumes = entries
                }
            }
        }
    }

    /// 精确匹配已保存索引路径对应的后端卷槽位，用于安全绑定行级「重新扫描 / 清除缓存」动作
    func exactSavedVolumeStatus(for path: String) -> FfiVolumeStatus? {
        let normalized = SettingsPathStatusResolver.normalizePath(path)
        let isSaved = savedIndex.indexPaths.contains {
            SettingsPathStatusResolver.normalizePath($0).caseInsensitiveCompare(normalized) == .orderedSame
        }
        guard isSaved else { return nil }
        return volumeStatuses.first { status in
            if SettingsPathStatusResolver.normalizePath(status.configuredPath)
                .caseInsensitiveCompare(normalized) == .orderedSame {
                return true
            }
            if let active = status.activePath, !active.isEmpty,
               SettingsPathStatusResolver.normalizePath(active)
                .caseInsensitiveCompare(normalized) == .orderedSame {
                return true
            }
            return false
        }
    }

    func availabilityState(for path: String) -> SettingsPathAvailabilityState {
        SettingsPathStatusResolver.resolve(
            path: path,
            volumeStatuses: volumeStatuses,
            localAvailabilityCache: localPathAvailability
        )
    }

    func rescanVolume(path: String) {
        volumeActionErrorMessage = nil
        engine.rescanVolume(pathOrId: path) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            self.volumeActionErrorMessage = outcome.errorMessage ?? L("prefs.volume.actionFailed")
        }
    }

    func confirmVolumeScan(path: String) {
        volumeActionErrorMessage = nil
        engine.confirmVolumeScan(pathOrId: path) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            self.volumeActionErrorMessage = outcome.errorMessage ?? L("prefs.volume.actionFailed")
        }
    }

    func cancelVolumeScan(path: String) {
        volumeActionErrorMessage = nil
        engine.cancelVolumeScan(pathOrId: path) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            self.volumeActionErrorMessage = outcome.errorMessage ?? L("prefs.volume.actionFailed")
        }
    }

    /// 卷级更新方式与其他卷动作一样即时生效，不进入「保存」草稿：它只影响后台重扫节奏，不改变索引范围。
    func setVolumeRescan(path: String, setting: FfiVolumeRescanSetting) {
        volumeActionErrorMessage = nil
        engine.setVolumeRescan(configuredPath: path, setting: setting) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            self.volumeActionErrorMessage = outcome.errorMessage ?? L("prefs.volume.actionFailed")
        }
    }

    func clearVolumeCache(path: String) {
        volumeActionErrorMessage = nil
        engine.clearVolumeCache(pathOrId: path) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            self.volumeActionErrorMessage = outcome.errorMessage ?? L("prefs.volume.actionFailed")
        }
    }

    func reconnectVolume(_ volume: ManagedVolumeItem) {
        let targetKey = SettingsPathStatusResolver.normalizePath(volume.configuredPath).lowercased()
        let liveStatus = volumeStatuses.first {
            SettingsPathStatusResolver.normalizePath($0.configuredPath).lowercased() == targetKey
        } ?? volume.status
        guard let status = liveStatus,
              status.isOfflineOrMissing,
              status.kind == "network",
              let rawURL = status.mountUrl?.trimmingCharacters(in: .whitespacesAndNewlines),
              VolumeReconnectService.parseMountURL(rawURL) != nil,
              !volumeReconnectService.isReconnecting(configuredPath: status.configuredPath) else {
            return
        }

        let displayName = status.displayName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? volume.displayName
            : status.resolvedDisplayName
        let descriptor = OfflineVolumeDescriptor(
            displayName: displayName,
            configuredPath: status.configuredPath,
            kind: status.kind,
            mountUrl: rawURL
        )
        volumeActionErrorMessage = nil

        volumeReconnectService.reconnect(
            descriptor: descriptor,
            targetPath: status.configuredPath
        ) { [weak self] result in
            guard let self else { return }
            switch result {
            case .mounted(let mountPoint, _):
                self.engine.notifyVolumeMounted(mountPath: mountPoint)
                self.refreshMountedVolumes()
            case .cancelled:
                break
            case .failed(let message):
                self.volumeActionErrorMessage = message
            }
        }
    }

    /// 后台探测非卷本地目录存在性，避免失联挂载点阻塞 SwiftUI 布局线程
    func refreshLocalPathChecks() {
        let currentVolumes = volumeStatuses
        let candidatePaths = Set(indexDraft.indexPaths + indexDraft.excludePaths)
        let nonVolumeTargets = candidatePaths.compactMap { raw -> String? in
            let normalized = SettingsPathStatusResolver.normalizePath(raw)
            if SettingsPathStatusResolver.isUnderVolumesNamespace(normalized) {
                return nil
            }
            let isTrackedVolume = SettingsPathStatusResolver.matchVolumeStatus(
                normalizedTarget: normalized,
                volumeStatuses: currentVolumes
            ) != nil
            return isTrackedVolume ? nil : normalized
        }

        let validLocalKeySet = Set(nonVolumeTargets)
        for existingKey in Array(localPathAvailability.keys) where !validLocalKeySet.contains(existingKey) {
            localPathAvailability.removeValue(forKey: existingKey)
        }

        guard !nonVolumeTargets.isEmpty else { return }

        localProbeGeneration &+= 1
        let generation = localProbeGeneration
        let hasFDA = self.hasFullDiskAccess
        let folderEntries = self.folderAccessEntries

        pathProbeQueue.async { [weak self] in
            var results: [String: Bool] = [:]
            let fm = FileManager.default
            for normalized in nonVolumeTargets {
                if Self.isUnderBlockedProtectedFolder(
                    normalized,
                    hasFullDiskAccess: hasFDA,
                    folderAccessEntries: folderEntries
                ) {
                    continue
                }
                var isDir: ObjCBool = false
                let exists = fm.fileExists(atPath: normalized, isDirectory: &isDir) && isDir.boolValue
                results[normalized] = exists
            }
            DispatchQueue.main.async {
                guard let self, self.localProbeGeneration == generation else { return }
                let currentValidKeys = Set((self.indexDraft.indexPaths + self.indexDraft.excludePaths).map(SettingsPathStatusResolver.normalizePath))
                for (path, available) in results where currentValidKeys.contains(path) {
                    self.localPathAvailability[path] = available
                }
            }
        }
    }
}
