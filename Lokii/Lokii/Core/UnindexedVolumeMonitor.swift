import AppKit
import Combine
import Foundation

/// 监听外部卷与网络卷挂载变化，在后台零阻塞识别尚未纳入索引的真实卷（自动排除 DMG 磁盘映像）。
final class UnindexedVolumeMonitor {
    private let engine: SearchEngine
    private let onChange: ([MountedVolumeEntry]) -> Void
    private let queue = DispatchQueue(label: "com.lokii.unindexedVolumeMonitor", qos: .utility)
    private var cancellables: Set<AnyCancellable> = []
    private var pendingWorkItem: DispatchWorkItem?
    private var lastVolumes: [MountedVolumeEntry] = []

    init(engine: SearchEngine, onChange: @escaping ([MountedVolumeEntry]) -> Void) {
        self.engine = engine
        self.onChange = onChange

        let wsCenter = NSWorkspace.shared.notificationCenter
        wsCenter.addObserver(
            self,
            selector: #selector(handleVolumeEvent),
            name: NSWorkspace.didMountNotification,
            object: nil
        )
        wsCenter.addObserver(
            self,
            selector: #selector(handleVolumeEvent),
            name: NSWorkspace.didUnmountNotification,
            object: nil
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleVolumeEvent),
            name: SearchEngine.configReloadedNotification,
            object: nil
        )
        engine.volumeStatusUpdates
            .filter(\.lifecycleChanged)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                self?.scheduleRefresh()
            }
            .store(in: &cancellables)

        scheduleRefresh()
    }

    deinit {
        pendingWorkItem?.cancel()
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        NotificationCenter.default.removeObserver(self)
    }

    /// 纯筛选逻辑：排除磁盘映像及已被配置根或活跃卷跟踪覆盖的挂载卷。
    static func filterUnindexedVolumes(
        mounted: [MountedVolumeEntry],
        configuredIndexPaths: [String],
        trackedVolumePaths: [String]
    ) -> [MountedVolumeEntry] {
        let indexedRoots = (configuredIndexPaths + trackedVolumePaths)
            .map { SettingsPathStatusResolver.normalizePath($0).lowercased() }
            .filter { SettingsPathStatusResolver.isVolumeRootPath($0) }

        return mounted.filter { entry in
            guard !entry.isDiskImage else { return false }
            let normalized = SettingsPathStatusResolver.normalizePath(entry.path).lowercased()
            return !indexedRoots.contains { root in
                normalized == root || normalized.hasPrefix(root + "/")
            }
        }
    }

    @objc private func handleVolumeEvent() {
        scheduleRefresh()
    }

    func scheduleRefresh() {
        pendingWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            let mounted = SystemVolumeDiscovery.discoverMountedVolumes()
            let configPaths = self.engine.getConfig()?.index.indexPaths ?? []
            let trackedPaths = self.engine.getVolumeStatuses().flatMap { status -> [String] in
                var paths = [status.configuredPath]
                if let active = status.activePath, !active.isEmpty {
                    paths.append(active)
                }
                return paths
            }
            let unindexed = Self.filterUnindexedVolumes(
                mounted: mounted,
                configuredIndexPaths: configPaths,
                trackedVolumePaths: trackedPaths
            )
            DispatchQueue.main.async { [weak self] in
                guard let self, unindexed != self.lastVolumes else { return }
                self.lastVolumes = unindexed
                self.onChange(unindexed)
            }
        }
        pendingWorkItem = work
        queue.asyncAfter(deadline: .now() + 0.15, execute: work)
    }
}
