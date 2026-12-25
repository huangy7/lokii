import Cocoa
import Darwin
import XCTest
@testable import LokiiAppLib

final class IndexConfigTests: XCTestCase {
    private func withIsolatedConfigDir<T>(_ body: () throws -> T) rethrows -> T {
        let fm = FileManager.default
        let tempDir = fm.temporaryDirectory.appendingPathComponent("lokii-test-config-\(UUID().uuidString)")
        try? fm.createDirectory(at: tempDir, withIntermediateDirectories: true)
        let priorValue = getenv("LOKII_CONFIG_DIR").map { String(cString: $0) }
        setenv("LOKII_CONFIG_DIR", tempDir.path, 1)
        defer {
            if let priorValue {
                setenv("LOKII_CONFIG_DIR", priorValue, 1)
            } else {
                unsetenv("LOKII_CONFIG_DIR")
            }
            try? fm.removeItem(at: tempDir)
        }
        return try body()
    }

    func testConfigDefaultsComeFromCoreAndRoundTripThroughTypedRecord() throws {
        // 遗留键迁移（show_in_dock、0 分钟重扫）与缺省回填由核心配置解析负责，并在核心测试中覆盖
        let defaultIndex = LokiiConfig.IndexConfig()
        XCTAssertEqual(defaultIndex.indexPaths, ["~"])
        XCTAssertEqual(defaultIndex.exclude, LokiiConfig.IndexConfig.defaultExclude)
        XCTAssertEqual(defaultIndex.exclude.count, 35)
        XCTAssertTrue(defaultIndex.excludeGlobs.isEmpty)
        XCTAssertEqual(defaultIndex.excludePaths.count, 25)
        XCTAssertEqual(defaultIndex.sensitiveNames.count, 12)
        XCTAssertFalse(defaultIndex.includeHidden)
        XCTAssertTrue(defaultIndex.excludeSensitive)
        XCTAssertEqual(defaultIndex.maxResults, 500)
        XCTAssertTrue(defaultIndex.networkLiveWatch)
        XCTAssertFalse(defaultIndex.networkRescanEnabled)
        XCTAssertEqual(defaultIndex.networkRescanMinutes, 1440)
        XCTAssertEqual(defaultIndex.serialScanPaths, [])

        var custom = LokiiConfig.defaultConfig
        custom.general = LokiiConfig.GeneralConfig(
            language: "en",
            dockIconMode: .never,
            showMenuBarIcon: false,
            hideResultsWhenEmpty: false,
            defaultSort: .modifiedDesc
        )
        custom.index.indexPaths = ["~", "/Volumes/Data"]
        custom.index.exclude = ["release[1]"]
        custom.index.excludeGlobs = ["*.tmp", "报告?.pdf"]
        custom.index.networkLiveWatch = false
        custom.index.networkRescanEnabled = true
        custom.index.networkRescanMinutes = 15
        custom.index.serialScanPaths = ["/Volumes/ArchiveHDD"]
        custom.window.rememberPosition = true
        XCTAssertEqual(LokiiConfig(custom.ffi), custom, "强类型 Record 往返不丢字段")
        let savedIndex = IndexSettings(custom.index).applied(to: defaultIndex)
        XCTAssertEqual(savedIndex.exclude, ["release[1]"])
        XCTAssertEqual(savedIndex.excludeGlobs, ["*.tmp", "报告?.pdf"])
        XCTAssertTrue(isValidExcludeGlob(pattern: "报告?.pdf"))
        XCTAssertFalse(isValidExcludeGlob(pattern: "backup{old"))
        XCTAssertFalse(isValidExcludeGlob(pattern: "**/cache"))

        XCTAssertEqual(PreferencesViewModel.defaultIndexPaths, LokiiConfig.IndexConfig.defaultIndexPaths)
        XCTAssertEqual(PreferencesViewModel.defaultExcludePatterns, LokiiConfig.IndexConfig.defaultExclude)
        XCTAssertEqual(PreferencesViewModel.defaultExcludePaths, LokiiConfig.IndexConfig.defaultExcludePaths)
        XCTAssertEqual(PreferencesViewModel.defaultNetworkLiveWatch, LokiiConfig.IndexConfig.defaultNetworkLiveWatch)
        XCTAssertEqual(PreferencesViewModel.defaultNetworkRescanEnabled, LokiiConfig.IndexConfig.defaultNetworkRescanEnabled)
        XCTAssertEqual(PreferencesViewModel.defaultNetworkRescanMinutes, LokiiConfig.IndexConfig.defaultNetworkRescanMinutes)
        XCTAssertTrue(PreferencesIndexPane.networkRescanPresetMinutes.contains(1440))
        XCTAssertTrue(PreferencesIndexPane.networkRescanPresetMinutes.contains(4320))
        XCTAssertTrue(PreferencesIndexPane.networkRescanPresetMinutes.contains(10080))
        XCTAssertTrue(PreferencesIndexPane.networkRescanPresetMinutes.contains(43200))
        XCTAssertFalse(PreferencesIndexPane.networkRescanIntervalLabel(minutes: 60).isEmpty)
        XCTAssertFalse(PreferencesIndexPane.networkRescanIntervalLabel(minutes: 1440).isEmpty)
        XCTAssertFalse(PreferencesIndexPane.networkRescanIntervalLabel(minutes: 4320).isEmpty)
        XCTAssertFalse(PreferencesIndexPane.networkRescanIntervalLabel(minutes: 10080).isEmpty)
        XCTAssertFalse(PreferencesIndexPane.networkRescanIntervalLabel(minutes: 43200).isEmpty)
        XCTAssertFalse(PreferencesIndexPane.networkRescanCustomIntervalLabel(minutes: 45).isEmpty)
        XCTAssertFalse(PreferencesIndexPane.networkRescanCustomIntervalLabel(minutes: 120).isEmpty)
        XCTAssertFalse(PreferencesIndexPane.networkRescanCustomIntervalLabel(minutes: 2880).isEmpty)

        // 自定义重扫间隔拆分与边界校验（1 分钟 ~ 365 天）
        let d45 = NetworkRescanIntervalUnit.decompose(minutes: 45)
        XCTAssertEqual(d45.amount, 45)
        XCTAssertEqual(d45.unit, .minutes)
        let d120 = NetworkRescanIntervalUnit.decompose(minutes: 120)
        XCTAssertEqual(d120.amount, 2)
        XCTAssertEqual(d120.unit, .hours)
        let d4320 = NetworkRescanIntervalUnit.decompose(minutes: 4320)
        XCTAssertEqual(d4320.amount, 3)
        XCTAssertEqual(d4320.unit, .days)

        XCTAssertEqual(NetworkRescanIntervalUnit.parseTotalMinutes(text: "45", unit: .minutes), 45)
        XCTAssertEqual(NetworkRescanIntervalUnit.parseTotalMinutes(text: " 12 ", unit: .hours), 720)
        XCTAssertEqual(NetworkRescanIntervalUnit.parseTotalMinutes(text: "365", unit: .days), 525_600)
        XCTAssertNil(NetworkRescanIntervalUnit.parseTotalMinutes(text: "0", unit: .minutes))
        XCTAssertNil(NetworkRescanIntervalUnit.parseTotalMinutes(text: "-5", unit: .hours))
        XCTAssertNil(NetworkRescanIntervalUnit.parseTotalMinutes(text: "366", unit: .days))
        XCTAssertNil(NetworkRescanIntervalUnit.parseTotalMinutes(text: "abc", unit: .days))

        let defaultWindow = LokiiConfig.WindowConfig()
        XCTAssertTrue(defaultWindow.hideOnBlur)
        XCTAssertFalse(defaultWindow.rememberPosition)

        XCTAssertTrue(LokiiConfig.GeneralConfig().hideResultsWhenEmpty)
        XCTAssertEqual(LokiiConfig.GeneralConfig().dockIconMode, .whenOpen)
        XCTAssertTrue(LokiiConfig.GeneralConfig().showMenuBarIcon)
        XCTAssertTrue(LokiiConfig.defaultConfig.general.showMenuBarIcon)
        XCTAssertEqual(LokiiConfig.GeneralConfig().defaultSort, .relevance)
        for mode in LokiiConfig.DockIconMode.allCases {
            XCTAssertEqual(LokiiConfig.DockIconMode(ffi: mode.ffi), mode)
        }

        XCTAssertEqual(FfiSearchSort.displayOrder.count, 7)
        XCTAssertEqual(Set(FfiSearchSort.displayOrder).count, 7)
        let zhURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let zhDict = try XCTUnwrap(NSDictionary(contentsOf: zhURL) as? [String: String])
        let enDict = try XCTUnwrap(NSDictionary(contentsOf: enURL) as? [String: String])
        let requiredGeneralKeys = [
            "prefs.defaultSort",
            "prefs.defaultSort.description",
            "prefs.showMenuBarIcon",
            "prefs.showMenuBarIcon.description.shown",
            "prefs.showMenuBarIcon.description.hidden",
            "prefs.dockIconMode.description.neverWithoutMenuBar",
        ]
            + FfiSearchSort.displayOrder.map(\.localizationKey)
        for key in requiredGeneralKeys {
            XCTAssertNotNil(zhDict[key], "zh-Hans 缺少本地化 key: \(key)")
            XCTAssertNotNil(enDict[key], "en 缺少本地化 key: \(key)")
        }
    }

    func testSettingsPathStatusResolverAndVolumeLifecycle() {
        let offlineNas = TestFixture.volumeStatus(
            configuredPath: "/Volumes/NAS",
            activePath: nil,
            displayName: "NAS",
            kind: "network",
            state: .offline,
            entryCount: 4200
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/NAS", volumeStatuses: [offlineNas], localAvailabilityCache: [:]),
            .volumeOffline(entryCount: 4200, kind: "network")
        )

        let missingLocal = "/tmp/nonexistent_lokii_dir"
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: missingLocal, volumeStatuses: [offlineNas], localAvailabilityCache: [:]),
            .localChecking
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: missingLocal, volumeStatuses: [offlineNas], localAvailabilityCache: [missingLocal: false]),
            .localMissing
        )

        let localOk = "/tmp/existing_lokii_dir"
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: localOk, volumeStatuses: [offlineNas], localAvailabilityCache: [localOk: true]),
            .localAvailable
        )

        let remountedVol = TestFixture.volumeStatus(
            configuredPath: "/Volumes/Media",
            activePath: "/Volumes/Media-1",
            displayName: "Media",
            kind: "local_external",
            state: .online,
            entryCount: 980,
            isRemounted: true
        )
        let syncingVol = TestFixture.volumeStatus(
            configuredPath: "/Volumes/Work",
            activePath: "/Volumes/Work",
            displayName: "Work",
            kind: "local_external",
            state: .syncing,
            entryCount: 100,
            scannedCount: 450
        )
        let confirmVol = TestFixture.volumeStatus(
            volumeId: "vol-confirm",
            configuredPath: "/Volumes/Archive",
            activePath: "/Volumes/Archive-1",
            displayName: "Archive",
            kind: "local_external",
            state: .needsConfirmation,
            entryCount: 2500,
            isRemounted: true,
            hasCache: true,
            confirmReason: .filterWidened
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/Media", volumeStatuses: [remountedVol], localAvailabilityCache: [:]),
            .volumeOnline(entryCount: 980, activePath: "/Volumes/Media-1", isRemounted: true, kind: "local_external", supportsPersistentJournal: true)
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/Media-1", volumeStatuses: [remountedVol], localAvailabilityCache: [:]),
            .volumeOnline(entryCount: 980, activePath: "/Volumes/Media-1", isRemounted: true, kind: "local_external", supportsPersistentJournal: true)
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/Work", volumeStatuses: [syncingVol], localAvailabilityCache: [:]),
            .volumeSyncing(kind: "local_external", scannedCount: 450)
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/Archive", volumeStatuses: [confirmVol], localAvailabilityCache: [:]),
            .volumeNeedsConfirmation(
                entryCount: 2500,
                activePath: "/Volumes/Archive-1",
                isRemounted: true,
                kind: "local_external",
                confirmReason: .filterWidened
            )
        )

        let diskSlot = TestFixture.volumeStatus(configuredPath: "/Volumes/Disk/", activePath: nil, displayName: "Disk", kind: "local_external", state: .offline, entryCount: 50)
        let disk2Slot = TestFixture.volumeStatus(configuredPath: "/Volumes/Disk2", activePath: "/Volumes/Disk2", displayName: "Disk2", kind: "local_external", state: .online, entryCount: 120)
        let nestedSlot = TestFixture.volumeStatus(configuredPath: "/Volumes/Disk/Sub", activePath: "/Volumes/Disk/Sub", displayName: "DiskSub", kind: "local_external", state: .online, entryCount: 10)
        let homeSlot = TestFixture.volumeStatus(configuredPath: "~/ExternalLink", activePath: nil, displayName: "HomeMount", kind: "local_external", state: .offline, entryCount: 5)
        let allVols = [diskSlot, disk2Slot, nestedSlot, homeSlot]

        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/Disk2/file.txt", volumeStatuses: allVols, localAvailabilityCache: [:]),
            .volumeOnline(entryCount: 120, activePath: "/Volumes/Disk2", isRemounted: false, kind: "local_external")
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/volumes/disk/sub/deep.log", volumeStatuses: allVols, localAvailabilityCache: [:]),
            .volumeOnline(entryCount: 10, activePath: "/Volumes/Disk/Sub", isRemounted: false, kind: "local_external")
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/volumes/disk/other/doc.txt", volumeStatuses: allVols, localAvailabilityCache: [:]),
            .volumeOffline(entryCount: 50, kind: "local_external")
        )
        let expandedHomeTarget = ("~/ExternalLink/item" as NSString).expandingTildeInPath
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: expandedHomeTarget, volumeStatuses: allVols, localAvailabilityCache: [:]),
            .volumeOffline(entryCount: 5, kind: "local_external")
        )

        let uncachedOfflineSlot = TestFixture.volumeStatus(
            configuredPath: "/Volumes/Home1",
            activePath: nil,
            displayName: "Home1",
            kind: "network",
            state: .offline,
            entryCount: 0,
            lastSyncAt: nil
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/Home1", volumeStatuses: [uncachedOfflineSlot], localAvailabilityCache: [:]),
            .volumeUncachedOffline
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/ExtDrive", volumeStatuses: [], localAvailabilityCache: ["/Volumes/ExtDrive": false]),
            .volumeUncachedOffline
        )

        let mountedMissingSubpathSlot = TestFixture.volumeStatus(
            configuredPath: "/Volumes/NAS/MissingSub",
            activePath: "/Volumes/NAS/MissingSub",
            displayName: "NAS",
            kind: "network",
            state: .missing,
            entryCount: 0
        )
        XCTAssertEqual(
            SettingsPathStatusResolver.resolve(path: "/Volumes/NAS/MissingSub", volumeStatuses: [mountedMissingSubpathSlot], localAvailabilityCache: [:]),
            .localMissing
        )
        XCTAssertTrue(SettingsPathStatusResolver.isUnderVolumesNamespace("/Volumes/ExtDrive/Sub"))
        XCTAssertFalse(SettingsPathStatusResolver.isUnderVolumesNamespace("/Volumes"))

        let conflictHome = NSHomeDirectory()
        XCTAssertTrue(SettingsPathStatusResolver.containsSamePath(["~/Library/"], conflictHome + "/library"))
        XCTAssertFalse(SettingsPathStatusResolver.containsSamePath(["~/Library"], "~/Library/xxx"))
        XCTAssertFalse(SettingsPathStatusResolver.containsSamePath(["~/Library/xxx"], "~/Library"))
        XCTAssertFalse(SettingsPathStatusResolver.containsSamePath(["~/Library", "/opt"], "~/LibraryX"))

        var updatedStatus = disk2Slot
        updatedStatus.entryCount += 1
        XCTAssertNotEqual(updatedStatus, disk2Slot)
        XCTAssertTrue(updatedStatus.hasSameLifecycle(as: disk2Slot))
        updatedStatus.scannedCount = 12_345
        XCTAssertNotEqual(updatedStatus, disk2Slot)
        XCTAssertTrue(
            updatedStatus.hasSameLifecycle(as: disk2Slot),
            "150ms 节流推送的 scannedCount 变化不得触发 volumeStatusesChangedNotification 生命周期变更"
        )
        updatedStatus.state = .syncing
        XCTAssertFalse(updatedStatus.hasSameLifecycle(as: disk2Slot))
        updatedStatus = disk2Slot
        updatedStatus.state = .needsConfirmation
        updatedStatus.confirmReason = .filterWidened
        var upgradedReason = updatedStatus
        upgradedReason.confirmReason = .journalInvalidated
        XCTAssertFalse(
            upgradedReason.hasSameLifecycle(as: updatedStatus),
            "confirmReason 变化必须判定为生命周期变更"
        )
        updatedStatus = disk2Slot
        updatedStatus.activePath = "/Volumes/Disk2-1"
        XCTAssertFalse(updatedStatus.hasSameLifecycle(as: disk2Slot))
        updatedStatus = disk2Slot
        updatedStatus.lastSyncAt = 123
        XCTAssertFalse(updatedStatus.hasSameLifecycle(as: disk2Slot))

        let liveListening = TestFixture.volumeStatus(
            volumeId: "nas",
            configuredPath: "/Volumes/NAS",
            kind: "network",
            state: .online,
            networkLiveWatchState: .listening
        )
        var liveActive = liveListening
        liveActive.networkLiveWatchState = .active
        XCTAssertFalse(liveActive.hasSameLifecycle(as: liveListening))

        let batchMatcher = SettingsPathStatusResolver.VolumeStatusMatcher(volumeStatuses: allVols)
        XCTAssertEqual(batchMatcher.match(path: "/Volumes/Disk2/file.txt")?.displayName, "Disk2")
        XCTAssertEqual(batchMatcher.match(path: "/volumes/disk/sub/deep.log")?.displayName, "DiskSub")
        XCTAssertEqual(batchMatcher.match(path: expandedHomeTarget)?.displayName, "HomeMount")
        XCTAssertNil(batchMatcher.match(path: "/Users/local/file.txt"))
    }

    func testPendingSaveRequiresRebuildDelegatesToRustAndSingleDriverContract() throws {
        let engine = SearchEngine()
        let viewModel = PreferencesViewModel(engine: engine)
        let saved = try XCTUnwrap(engine.getConfig())

        // 1. 未修改时无需重建
        XCTAssertFalse(viewModel.pendingSaveRequiresRebuild)

        // 1a. 切换网络卷实时监听开关：标脏且不触发主索引重建，放弃更改可恢复
        let initialLiveWatch = viewModel.networkLiveWatch
        viewModel.networkLiveWatch = !initialLiveWatch
        XCTAssertTrue(viewModel.isIndexDirty)
        XCTAssertFalse(viewModel.pendingSaveRequiresRebuild)
        XCTAssertEqual(viewModel.draftIndexConfig(base: saved).index.networkLiveWatch, !initialLiveWatch)
        viewModel.discardIndexChanges()
        XCTAssertFalse(viewModel.isIndexDirty)
        XCTAssertEqual(viewModel.networkLiveWatch, initialLiveWatch)

        // 1b. 切换网络卷定时重扫开关/间隔：标脏且不触发主索引重建，放弃更改可恢复
        let initialEnabled = viewModel.networkRescanEnabled
        let initialMinutes = viewModel.networkRescanMinutes
        viewModel.networkRescanEnabled = !initialEnabled
        viewModel.networkRescanMinutes = initialMinutes == 360 ? 720 : 360
        XCTAssertTrue(viewModel.isIndexDirty)
        XCTAssertFalse(viewModel.pendingSaveRequiresRebuild)
        XCTAssertEqual(viewModel.draftIndexConfig(base: saved).index.networkRescanEnabled, !initialEnabled)
        XCTAssertEqual(
            viewModel.draftIndexConfig(base: saved).index.networkRescanMinutes,
            initialMinutes == 360 ? 720 : 360
        )
        viewModel.discardIndexChanges()
        XCTAssertFalse(viewModel.isIndexDirty)
        XCTAssertEqual(viewModel.networkRescanEnabled, initialEnabled)
        XCTAssertEqual(viewModel.networkRescanMinutes, initialMinutes)

        // 2. 纯收窄（新增排除路径）-> Rust 返回 PruneOnly -> pendingSaveRequiresRebuild == false
        viewModel.excludePaths.append("/tmp/__lokii_swift_test_narrow__")
        XCTAssertEqual(engine.previewPrimaryScopeAction(viewModel.draftIndexConfig(base: saved)), .pruneOnly)
        XCTAssertFalse(viewModel.pendingSaveRequiresRebuild)
        viewModel.discardIndexChanges()

        // 3. 新增未覆盖且真实存在的本地根 -> Rust 返回 IncrementalUpdate -> pendingSaveRequiresRebuild == false
        // 注意：Foundation 的 URL.resolvingSymlinksInPath() 会把 /private/var 规约回 /var；
        // 这里显式保留 /private/var 前缀，确保无论本机配置索引 "~" 还是 "/"（默认排除 /private），该目录都未被旧范围覆盖。
        let rawTempDir = FileManager.default.temporaryDirectory.path
        let privateTempBase = rawTempDir.hasPrefix("/var/") ? "/private" + rawTempDir : rawTempDir
        let addedRootPath = (privateTempBase as NSString).appendingPathComponent("lokii-preview-root-\(UUID().uuidString)")
        let addedRootURL = URL(fileURLWithPath: addedRootPath, isDirectory: true)
        try FileManager.default.createDirectory(at: addedRootURL, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: addedRootURL) }
        viewModel.indexPaths.append(addedRootPath)
        XCTAssertEqual(engine.previewPrimaryScopeAction(viewModel.draftIndexConfig(base: saved)), .incrementalUpdate)
        XCTAssertFalse(viewModel.pendingSaveRequiresRebuild)
        viewModel.discardIndexChanges()

        // 4. 宽化（开启 includeHidden，或移除已有排除规则/关闭 excludeSensitive）-> FullRebuild -> true
        if !viewModel.includeHidden {
            viewModel.includeHidden = true
        } else if !viewModel.excludePatterns.isEmpty {
            viewModel.excludePatterns.removeFirst()
        } else if viewModel.excludeSensitive {
            viewModel.excludeSensitive = false
        }
        XCTAssertEqual(engine.previewPrimaryScopeAction(viewModel.draftIndexConfig(base: saved)), .fullRebuild)
        XCTAssertTrue(viewModel.pendingSaveRequiresRebuild)
        viewModel.discardIndexChanges()

        // 5. 验证 startWatcher 专用 handler：以重建来源送出类型化事件，同时保留卷状态刷新
        let watcherHandler = engine.makeEventHandler(source: .rebuild)
        XCTAssertEqual(watcherHandler.source, .rebuild)

        final class Recorder: @unchecked Sendable {
            var events: [IndexEvent] = []
            var volumeChanges = 0
        }
        let recorder = Recorder()
        let capturing = EngineEventHandler(
            source: .rebuild,
            onEvent: { recorder.events.append($0) },
            onVolumeChanged: { recorder.volumeChanges += 1 }
        )
        capturing.onVolumeStatusesChanged()
        capturing.onIndexProgress(phase: "rebuilding", scannedFiles: 321)
        capturing.onIndexReady(total: 654)
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertEqual(recorder.volumeChanges, 2, "卷状态变化与就绪都应触发卷状态刷新")
        XCTAssertEqual(recorder.events, [
            .progress(scanned: 321, source: .rebuild),
            .ready(total: 654, source: .rebuild),
        ])

        // 6. 静态契约：saveIndexChanges 单一路径仅调 updateConfig；startWatcher/startConfigWatcher 分离 handler
        let vmSource = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/PreferencesViewModel.swift")
        let saveStart = try XCTUnwrap(vmSource.range(of: "func saveIndexChanges() -> Bool {"))
        let discardStart = try XCTUnwrap(vmSource.range(of: "func discardIndexChanges() {"))
        let saveBody = String(vmSource[saveStart.lowerBound..<discardStart.lowerBound])
        XCTAssertTrue(saveBody.contains("engine.updateConfig("))
        XCTAssertFalse(saveBody.contains("engine.rebuildIndex("), "saveIndexChanges 不得额外调用 rebuildIndex 造成双扫")
        XCTAssertFalse(saveBody.contains("engine.rebuildPrimaryIndex("), "saveIndexChanges 不得额外调用 rebuildPrimaryIndex 造成双扫")

        let engineSource = try TestFixture.readRepoFile("Lokii/Lokii/Core/SearchEngine.swift")
        XCTAssertTrue(engineSource.contains("core.startWatcher(eventHandler: watcherHandler)"))
        XCTAssertTrue(engineSource.contains("core.startConfigWatcher(eventHandler: initHandler)"))
    }

    func testVolumeBannerResolverStateMachineAndCopy() throws {
        let zhURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let zhDict = try XCTUnwrap(NSDictionary(contentsOf: zhURL) as? [String: String])
        let enDict = try XCTUnwrap(NSDictionary(contentsOf: enURL) as? [String: String])
        let localizeZh: (String) -> String = { key in zhDict[key] ?? key }
        let localizeEn: (String) -> String = { key in enDict[key] ?? key }

        let requiredKeys = [
            "volume.scanProgress.single",
            "volume.scanProgress.singleNoCount",
            "volume.scanProgress.multi",
            "volume.scanProgress.multiNoCount",
            "volume.scanProgress.popoverTitle",
            "volume.scanProgress.tooltip",
            "volume.banner.confirm.initialScan",
            "volume.banner.confirm.filterWidened",
            "volume.banner.confirm.journalInvalidated",
            "volume.banner.confirm.schemaUpgrade",
            "volume.banner.confirm.multi",
            "volume.banner.action.updateNow",
            "prefs.volume.status.scanning",
            "prefs.volume.status.syncingWithCount",
            "prefs.volume.status.needsConfirmation",
            "prefs.volume.updateIndex",
            "prefs.volume.cancelScan",
            "prefs.volume.nonPersistentJournalHint",
            "rebuild.menu.all",
            "rebuild.menu.local",
            "rebuild.menu.parentScanning",
            "rebuild.menu.leafScanning",
            "rebuild.menu.leafScanningNoCount",
            "rebuild.menu.localScanning",
            "rebuild.menu.localScanningNoCount",
            "rebuild.menu.volumeScanning",
            "rebuild.menu.volumeScanningNoCount",
            "rebuild.menu.volumeNeedsScan",
            "tray.tooltip.scanning",
        ]
        for key in requiredKeys {
            XCTAssertNotNil(zhDict[key], "zh-Hans 缺少本地化 key: \(key)")
            XCTAssertNotNil(enDict[key], "en 缺少本地化 key: \(key)")
        }

        let onlineVol = TestFixture.volumeStatus(
            volumeId: "vol-online",
            configuredPath: "/Volumes/Online",
            activePath: "/Volumes/Online",
            displayName: "OnlineDisk",
            kind: "local_external",
            state: .online,
            entryCount: 100
        )
        let pendingA = TestFixture.volumeStatus(
            volumeId: "vol-a",
            configuredPath: "/Volumes/Archive",
            activePath: "/Volumes/Archive",
            displayName: "Archive22TB",
            kind: "local_external",
            state: .needsConfirmation,
            entryCount: 5000,
            hasCache: true,
            confirmReason: .filterWidened
        )
        let pendingB = TestFixture.volumeStatus(
            volumeId: "vol-b",
            configuredPath: "/Volumes/Backup",
            activePath: "/Volumes/Backup",
            displayName: "BackupDrive",
            kind: "local_external",
            state: .needsConfirmation,
            entryCount: 0,
            hasCache: false,
            confirmReason: .initialScan
        )
        let syncingA = TestFixture.volumeStatus(
            volumeId: "vol-a",
            configuredPath: "/Volumes/Archive",
            activePath: "/Volumes/Archive",
            displayName: "Archive22TB",
            kind: "local_external",
            state: .syncing,
            entryCount: 5000,
            hasCache: true,
            scannedCount: 12_345
        )
        let syncingB = TestFixture.volumeStatus(
            volumeId: "vol-b",
            configuredPath: "/Volumes/Backup",
            activePath: "/Volumes/Backup",
            displayName: "BackupDrive",
            kind: "local_external",
            state: .syncing,
            entryCount: 0,
            hasCache: false,
            scannedCount: 555
        )

        // 无待确认且无扫描中 -> 隐藏
        XCTAssertEqual(VolumeBannerResolver.resolve(statuses: [onlineVol], dismissals: VolumeBannerDismissals()), .hidden)

        // 扫描进度不进横幅：只有扫描中的卷时横幅隐藏，同时有待确认的卷则提示待确认
        XCTAssertEqual(
            VolumeBannerResolver.resolve(statuses: [syncingA, syncingB], dismissals: VolumeBannerDismissals()),
            .hidden
        )
        XCTAssertEqual(
            VolumeBannerResolver.resolve(statuses: [onlineVol, pendingB, syncingA], dismissals: VolumeBannerDismissals()),
            .needsConfirmation(volumes: [pendingB])
        )

        // 扫描进度汇总到底栏：单卷显示卷名，多卷显示卷数，计数累加
        XCTAssertNil(VolumeScanProgress.summary(for: VolumeScanProgress.syncingVolumes(in: [onlineVol, pendingB])))
        let singleSyncMsg = try XCTUnwrap(VolumeScanProgress.summary(for: [syncingA], localize: localizeZh))
        XCTAssertTrue(singleSyncMsg.contains("Archive22TB"))
        XCTAssertTrue(singleSyncMsg.contains(formatFileCount(12_345)))
        XCTAssertTrue(try XCTUnwrap(VolumeScanProgress.summary(for: [syncingA], localize: localizeEn)).contains("Archive22TB"))
        let multiSyncMsg = try XCTUnwrap(VolumeScanProgress.summary(for: [syncingA, syncingB], localize: localizeZh))
        XCTAssertTrue(multiSyncMsg.contains("2"))
        XCTAssertTrue(multiSyncMsg.contains(formatFileCount(12_900)))
        var quietSync = syncingA
        quietSync.scannedCount = 0
        XCTAssertEqual(VolumeScanProgress.summary(for: [quietSync], localize: localizeZh), "正在扫描「Archive22TB」…")

        // 优先级 2：needsConfirmation 单卷覆盖全部四种原因
        for reason: FfiVolumeConfirmReason in [.initialScan, .filterWidened, .journalInvalidated, .schemaUpgrade] {
            var v = pendingA
            v.confirmReason = reason
            let state = VolumeBannerResolver.resolve(statuses: [v], dismissals: VolumeBannerDismissals())
            XCTAssertEqual(state, .needsConfirmation(volumes: [v]))
            let msgZh = VolumeBannerResolver.message(for: state, localize: localizeZh)
            let msgEn = VolumeBannerResolver.message(for: state, localize: localizeEn)
            XCTAssertTrue(msgZh.contains("Archive22TB"), "zh 原因 \(reason) 文案应包含卷名称: \(msgZh)")
            XCTAssertTrue(msgEn.contains("Archive22TB"), "en 原因 \(reason) 文案应包含卷名称: \(msgEn)")
        }

        // 点「稍后再说」按 volumeId 集合静默收起
        XCTAssertEqual(
            VolumeBannerResolver.resolve(statuses: [pendingA], dismissals: VolumeBannerDismissals(confirmation: ["vol-a"])),
            .hidden
        )

        // 新增另一块待确认卷时横幅重新弹出，并展示多卷合并文案
        let reShown = VolumeBannerResolver.resolve(
            statuses: [pendingA, pendingB],
            dismissals: VolumeBannerDismissals(confirmation: ["vol-a"])
        )
        XCTAssertEqual(reShown, .needsConfirmation(volumes: [pendingA, pendingB]))
        let multiConfirmMsg = VolumeBannerResolver.message(for: reShown, localize: localizeZh)
        XCTAssertTrue(multiConfirmMsg.contains("Archive22TB"))
        XCTAssertTrue(multiConfirmMsg.contains("2"))

        // 取消扫描后状态从 syncing 回退到 needsConfirmation(initialScan)
        let postCancel = VolumeBannerResolver.resolve(statuses: [pendingB], dismissals: VolumeBannerDismissals())
        XCTAssertEqual(postCancel, .needsConfirmation(volumes: [pendingB]))
        XCTAssertTrue(VolumeBannerResolver.message(for: postCancel, localize: localizeZh).contains("BackupDrive"))
    }

    func testManualUpdateBannerAndVolumeRescanChoice() throws {
        let zhURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let zhDict = try XCTUnwrap(NSDictionary(contentsOf: zhURL) as? [String: String])
        let enDict = try XCTUnwrap(NSDictionary(contentsOf: enURL) as? [String: String])
        let localizeZh: (String) -> String = { key in zhDict[key] ?? key }
        let localizeEn: (String) -> String = { key in enDict[key] ?? key }
        for key in [
            "volume.banner.manual.networkShare",
            "volume.banner.manual.noEventJournal",
            "volume.banner.manual.multi",
            "volume.banner.action.configure",
            "prefs.networkRescan.off",
            "prefs.networkRescan.tip",
            "volume.banner.action.keepManual",
            "volume.banner.action.close",
            "prefs.volume.updateMode.live",
            "prefs.volume.updateMode.live.help",
            "prefs.volume.updateMode.inherit",
            "prefs.volume.updateMode.inherit.help",
            "prefs.volume.updateMode.periodic.help",
            "prefs.volume.updateMode.networkShare.help",
            "prefs.volume.updateMode.noEventJournal.help",
            "prefs.networkLiveWatch",
            "prefs.networkLiveWatch.description",
            "prefs.networkLiveWatch.tip",
            "volume.banner.manual.networkShare.liveWatch",
            "volume.banner.manual.multi.liveWatch",
            "volume.banner.manual.multi.mixed",
            "prefs.volume.networkLive.active",
            "prefs.volume.networkLive.active.help",
            "prefs.volume.updateMode.networkLiveActive.help",
            "prefs.volume.updateMode.networkLiveListening.help",
        ] {
            XCTAssertNotNil(zhDict[key], "zh-Hans 缺少本地化 key: \(key)")
            XCTAssertNotNil(enDict[key], "en 缺少本地化 key: \(key)")
        }

        let nas = TestFixture.volumeStatus(
            volumeId: "nas",
            configuredPath: "/Volumes/NAS",
            displayName: "NAS",
            kind: "network",
            state: .online,
            updateMode: .manual(reason: .networkShare, explicit: false)
        )
        let image = TestFixture.volumeStatus(
            volumeId: "img",
            configuredPath: "/Volumes/Image",
            displayName: "Image",
            kind: "local_external",
            state: .online,
            updateMode: .manual(reason: .noEventJournal, explicit: false)
        )
        var chosenOff = nas
        chosenOff.updateMode = .manual(reason: .networkShare, explicit: true)
        var periodic = nas
        periodic.updateMode = .periodic(minutes: 720, explicit: false)
        var nasSyncing = nas
        nasSyncing.state = .syncing
        var nasOffline = nas
        nasOffline.state = .offline

        // 只有在线、无法实时更新且仍跟随默认（默认未开启）的卷才提示
        XCTAssertTrue(nas.awaitsUpdateModeChoice)
        XCTAssertFalse(chosenOff.awaitsUpdateModeChoice, "用户已选择保持不自动更新")
        XCTAssertFalse(periodic.awaitsUpdateModeChoice, "已定时重扫")
        XCTAssertFalse(nasOffline.awaitsUpdateModeChoice)
        XCTAssertFalse(TestFixture.volumeStatus(configuredPath: "/Volumes/Live", state: .online).awaitsUpdateModeChoice)

        let none = VolumeBannerDismissals()
        XCTAssertEqual(VolumeBannerResolver.resolve(statuses: [chosenOff, periodic], dismissals: none), .hidden)
        let single = VolumeBannerResolver.resolve(statuses: [nas], dismissals: none)
        XCTAssertEqual(single, .manualUpdate(volumes: [nas]))
        XCTAssertTrue(VolumeBannerResolver.message(for: single, localize: localizeZh).contains("网络共享"))
        XCTAssertTrue(VolumeBannerResolver.message(for: single, localize: localizeEn).contains("\"NAS\""))
        var nasListening = nas
        nasListening.networkLiveWatchState = .listening
        let listeningBanner = VolumeBannerResolver.resolve(statuses: [nasListening], dismissals: none)
        XCTAssertEqual(listeningBanner, .manualUpdate(volumes: [nasListening]))
        let listeningZh = VolumeBannerResolver.message(for: listeningBanner, localize: localizeZh)
        let listeningEn = VolumeBannerResolver.message(for: listeningBanner, localize: localizeEn)
        XCTAssertTrue(listeningZh.contains("已开启实时监听") && listeningZh.contains("NAS"), listeningZh)
        XCTAssertTrue(listeningEn.contains("live watching enabled") && listeningEn.contains("\"NAS\""), listeningEn)
        let imageMsg = VolumeBannerResolver.message(for: .manualUpdate(volumes: [image]), localize: localizeZh)
        XCTAssertTrue(imageMsg.contains("Image") && imageMsg.contains("事件日志"), imageMsg)
        let multi = VolumeBannerResolver.resolve(statuses: [nas, image], dismissals: none)
        XCTAssertEqual(multi, .manualUpdate(volumes: [nas, image]))
        let multiMsg = VolumeBannerResolver.message(for: multi, localize: localizeZh)
        XCTAssertTrue(multiMsg.contains("NAS") && multiMsg.contains("2"), multiMsg)
        var nas2Listening = nasListening
        nas2Listening.volumeId = "nas2"
        nas2Listening.configuredPath = "/Volumes/NAS2"
        nas2Listening.displayName = "NAS2"
        let multiLiveMsgZh = VolumeBannerResolver.message(
            for: .manualUpdate(volumes: [nasListening, nas2Listening]),
            localize: localizeZh
        )
        let multiLiveMsgEn = VolumeBannerResolver.message(
            for: .manualUpdate(volumes: [nasListening, nas2Listening]),
            localize: localizeEn
        )
        XCTAssertTrue(multiLiveMsgZh.contains("已开启实时监听") && multiLiveMsgZh.contains("2"), multiLiveMsgZh)
        XCTAssertTrue(multiLiveMsgEn.contains("live watching enabled") && multiLiveMsgEn.contains("2"), multiLiveMsgEn)
        let multiMixedZh = VolumeBannerResolver.message(
            for: .manualUpdate(volumes: [nasListening, image]),
            localize: localizeZh
        )
        let multiMixedEn = VolumeBannerResolver.message(
            for: .manualUpdate(volumes: [nasListening, image]),
            localize: localizeEn
        )
        XCTAssertTrue(multiMixedZh.contains("可能无法自动同步全部改动") && multiMixedZh.contains("2"), multiMixedZh)
        XCTAssertTrue(multiMixedEn.contains("may not sync all changes automatically") && multiMixedEn.contains("2"), multiMixedEn)

        // 优先级最低：待确认优先
        let pending = TestFixture.volumeStatus(volumeId: "p", configuredPath: "/Volumes/P", state: .needsConfirmation)
        XCTAssertEqual(
            VolumeBannerResolver.resolve(statuses: [nas, pending], dismissals: none),
            .needsConfirmation(volumes: [pending])
        )

        // 收起只隐藏当时列出的卷；手动重扫期间仍记得收起，离线或做出选择后遗忘
        var dismissals = VolumeBannerDismissals()
        dismissals.dismiss(single)
        XCTAssertEqual(VolumeBannerResolver.resolve(statuses: [nas], dismissals: dismissals), .hidden)
        XCTAssertEqual(
            VolumeBannerResolver.resolve(statuses: [nas, image], dismissals: dismissals),
            .manualUpdate(volumes: [image]),
            "横幅按钮作用于列出的卷，已收起的卷不能被连带设置"
        )
        dismissals.prune(against: [nasSyncing])
        XCTAssertEqual(dismissals.manualUpdate, ["nas"])
        dismissals.prune(against: [nasOffline])
        XCTAssertTrue(dismissals.manualUpdate.isEmpty)
        dismissals.dismiss(single)
        dismissals.prune(against: [chosenOff])
        XCTAssertTrue(dismissals.manualUpdate.isEmpty)

        // 待确认与不会自动更新分开记，收起一类不影响另一类
        var both = VolumeBannerDismissals()
        both.dismiss(.needsConfirmation(volumes: [nas]))
        XCTAssertEqual(VolumeBannerResolver.resolve(statuses: [nas], dismissals: both), .manualUpdate(volumes: [nas]))

        // 设置页更新方式选择：由核心推导的更新方式反推当前选项，并回写为对应设置
        XCTAssertNil(VolumeRescanChoice(updateMode: .live))
        XCTAssertEqual(VolumeRescanChoice(updateMode: .manual(reason: .networkShare, explicit: false)), .inherit)
        XCTAssertEqual(VolumeRescanChoice(updateMode: .manual(reason: .noEventJournal, explicit: true)), .off)
        XCTAssertEqual(VolumeRescanChoice(updateMode: .periodic(minutes: 720, explicit: false)), .inherit)
        XCTAssertEqual(VolumeRescanChoice(updateMode: .periodic(minutes: 2880, explicit: true)), .every(minutes: 2880))
        XCTAssertEqual(VolumeRescanChoice.inherit.setting, .inherit)
        XCTAssertEqual(VolumeRescanChoice.off.setting, .off)
        XCTAssertEqual(VolumeRescanChoice.every(minutes: 1440).setting, .every(minutes: 1440))
        XCTAssertNil(VolumeRescanChoice.custom.setting, "自定义只打开面板")
        // 卷行下拉与全局下拉共用间隔文案，只多出「默认」与「关闭」
        XCTAssertEqual(VolumeRescanChoice.inherit.label(localize: localizeZh), "默认")
        XCTAssertEqual(VolumeRescanChoice.off.label(localize: localizeZh), "关闭")
        XCTAssertEqual(
            VolumeRescanChoice.every(minutes: 1440).label(localize: localizeZh),
            PreferencesIndexPane.networkRescanIntervalLabel(minutes: 1440)
        )
        XCTAssertEqual(
            VolumeRescanChoice.every(minutes: 2 * 1440 + 60).label(localize: localizeZh),
            PreferencesIndexPane.networkRescanCustomIntervalLabel(minutes: 2 * 1440 + 60),
            "非预设间隔与全局下拉一样显示为自定义"
        )
    }

    func testAppIndexConflictedMatchesExactRootsOnly() {
        let defaultExcludes = LokiiConfig.IndexConfig.defaultExcludePaths
        XCTAssertTrue(defaultExcludes.contains("/System"), "默认排除路径应包含 /System")

        // 默认排除 /System 与名称排除 Applications 均不误报冲突
        XCTAssertFalse(
            PreferencesViewModel.isAppIndexConflicted(indexApps: true, excludePaths: defaultExcludes)
        )
        XCTAssertFalse(
            PreferencesViewModel.isAppIndexConflicted(indexApps: false, excludePaths: ["/Applications"])
        )
        XCTAssertFalse(
            PreferencesViewModel.isAppIndexConflicted(indexApps: true, excludePaths: ["/Applications/Utilities"])
        )

        // 仅精确同路径命中自动应用根（大小写无关、忽略尾随斜杠）时才返回 true
        XCTAssertTrue(
            PreferencesViewModel.isAppIndexConflicted(indexApps: true, excludePaths: defaultExcludes + ["/Applications"])
        )
        XCTAssertTrue(
            PreferencesViewModel.isAppIndexConflicted(indexApps: true, excludePaths: ["/applications/"])
        )
        XCTAssertTrue(
            PreferencesViewModel.isAppIndexConflicted(indexApps: true, excludePaths: ["/System/Applications/"])
        )

        // ViewModel 实例层面确认 excludePatterns 含 "Applications" 不会误报冲突
        let engine = SearchEngine()
        let vm = PreferencesViewModel(engine: engine)
        vm.indexApps = true
        vm.excludePaths = defaultExcludes
        vm.excludePatterns = ["Applications"]
        XCTAssertFalse(vm.appIndexConflicted)
        vm.excludePaths.append("/Applications")
        XCTAssertTrue(vm.appIndexConflicted)
    }

    func testDiskImageDetection() {

        XCTAssertTrue(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: ["AppleDiskImageDevice", "AppleDiskImagesController"],
                deviceModel: "Disk Image",
                deviceProtocol: "Virtual Interface"
            )
        )
        XCTAssertTrue(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: ["AppleAPFSVolume", "AppleAPFSContainer", "AppleAPFSMedia", "AppleDiskImageDevice", "AppleDiskImagesController"],
                deviceModel: "Disk Image",
                deviceProtocol: "Disk Image"
            )
        )
        XCTAssertTrue(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: ["IOHDIXHDDriveOutKernel", "IOHDIXController"],
                deviceModel: nil,
                deviceProtocol: nil
            )
        )
        XCTAssertFalse(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: ["IOSCSIPeripheralDeviceNub", "IOUSBMassStorageInterfaceNub", "IOUSBHostDevice"],
                deviceModel: "SanDisk Ultra",
                deviceProtocol: "USB"
            )
        )
        XCTAssertFalse(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: ["AppleAPFSVolume", "AppleAPFSContainer", "IOUSBMassStorageDriver", "AppleUSBXHCI"],
                deviceModel: "Disk Image",
                deviceProtocol: "Virtual Interface"
            )
        )
        XCTAssertFalse(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: ["AppleAPFSVolume", "AppleAPFSContainer", "IONVMeController", "IOThunderboltSwitch"],
                deviceModel: "Samsung SSD 980 PRO",
                deviceProtocol: "PCI-Express"
            )
        )
        XCTAssertFalse(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: ["AppleSDXCBlockStorageDevice"],
                deviceModel: "SD Card Reader",
                deviceProtocol: "Secure Digital"
            )
        )
        XCTAssertTrue(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: [],
                deviceModel: "Disk Image",
                deviceProtocol: "Virtual Interface"
            )
        )
        XCTAssertFalse(
            SettingsPathStatusResolver.isDiskImageVolume(
                ancestorIOKitClasses: [],
                deviceModel: "External SSD",
                deviceProtocol: "Virtual Interface"
            )
        )

        let dmgEntry = MountedVolumeEntry(path: "/Volumes/Lokii", displayName: "Lokii", kind: "local_external", isDiskImage: true)
        XCTAssertTrue(dmgEntry.isDiskImage)
        let usbEntry = MountedVolumeEntry(path: "/Volumes/MyUSB", displayName: "MyUSB", kind: "local_external")
        XCTAssertFalse(usbEntry.isDiskImage)
    }

    func testSingleInstanceGuardLockLifecycle() throws {
        let lockTmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("lokii-lock-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: lockTmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: lockTmpDir) }
        let testLockPath = lockTmpDir.appendingPathComponent("lokii.lock").path

        var heldGuard: SingleInstanceGuard?
        switch SingleInstanceGuard.tryAcquire(at: testLockPath) {
        case .acquired(let g):
            let fdFlags = Darwin.fcntl(g.fileDescriptor, F_GETFD)
            XCTAssertNotEqual(fdFlags & FD_CLOEXEC, 0, "单实例锁文件描述符必须设置 FD_CLOEXEC")
            heldGuard = g
        case .alreadyHeld, .ioError:
            XCTFail("首次获取测试单实例锁应成功")
        }

        withExtendedLifetime(heldGuard) {
            switch SingleInstanceGuard.tryAcquire(at: testLockPath) {
            case .alreadyHeld(let holderPid):
                XCTAssertEqual(holderPid, Darwin.getpid())
            case .acquired, .ioError:
                XCTFail("持有单实例锁期间二次 tryAcquire 必须返回 alreadyHeld")
            }
        }

        heldGuard = nil
        switch SingleInstanceGuard.tryAcquire(at: testLockPath) {
        case .acquired(let reacquired):
            _ = reacquired
        case .alreadyHeld, .ioError:
            XCTFail("释放锁句柄后应可重新获取单实例锁")
        }

        XCTAssertTrue(
            SingleInstanceGuard.matchesExistingInstance(
                candidateBundleId: "com.lokii.app",
                candidateName: "Lokii",
                currentBundleId: "com.lokii.app"
            )
        )
        XCTAssertFalse(
            SingleInstanceGuard.matchesExistingInstance(
                candidateBundleId: "com.apple.Safari",
                candidateName: "Safari",
                currentBundleId: "com.lokii.app"
            )
        )
        XCTAssertTrue(
            SingleInstanceGuard.matchesExistingInstance(
                candidateBundleId: nil,
                candidateName: "Lokii",
                currentBundleId: nil
            )
        )
        XCTAssertFalse(
            SingleInstanceGuard.matchesExistingInstance(
                candidateBundleId: nil,
                candidateName: "OtherTool",
                currentBundleId: nil
            )
        )

        XCTAssertEqual(
            SingleInstanceGuard.lockPath(
                environment: ["LOKII_CONFIG_DIR": "/tmp/lokii-isolated"],
                homeDirectory: "/Users/tester"
            ),
            "/tmp/lokii-isolated/lokii.lock"
        )
        XCTAssertEqual(
            SingleInstanceGuard.lockPath(
                environment: ["LOKII_CONFIG_DIR": "   "],
                homeDirectory: "/Users/tester"
            ),
            "/Users/tester/.config/lokii/lokii.lock"
        )
        XCTAssertEqual(
            SingleInstanceGuard.lockPath(
                environment: [:],
                homeDirectory: "/Users/tester"
            ),
            "/Users/tester/.config/lokii/lokii.lock"
        )
    }

    func testStaticWiringInvariants() throws {
        let entryMainSource = try TestFixture.readRepoFile("Lokii/LokiiEntry/main.swift")
        XCTAssertTrue(entryMainSource.contains("LokiiApplication.main()"))

        let appDelegateSource = try TestFixture.readRepoFile("Lokii/Lokii/App/AppDelegate.swift")
        XCTAssertTrue(appDelegateSource.contains("private lazy var engine = SearchEngine()"))
        let lockRange = try XCTUnwrap(appDelegateSource.range(of: "SingleInstanceGuard.acquireOrActivateExistingAndExit()"))
        let delegateInitRange = try XCTUnwrap(appDelegateSource.range(of: "let delegate = AppDelegate()"))
        XCTAssertTrue(lockRange.lowerBound < delegateInitRange.lowerBound, "单实例锁必须在创建 AppDelegate 前执行")

        let settingsPathRowSource = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/SettingsPathRow.swift")
        let rowStart = try XCTUnwrap(settingsPathRowSource.range(of: "struct SettingsPathRow: View {"))
        let rowBody = String(settingsPathRowSource[rowStart.lowerBound...])
        XCTAssertFalse(rowBody.contains("FileManager.default.fileExists"))

        let managedVolumeRowsSource = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/ManagedVolumeRows.swift")
        let managedRowStart = try XCTUnwrap(managedVolumeRowsSource.range(of: "struct ManagedVolumeRow: View {"))
        let cloudSectionStart = try XCTUnwrap(managedVolumeRowsSource.range(of: "// MARK: - Managed Cloud Drive Row"))
        let managedRowBody = String(managedVolumeRowsSource[managedRowStart.lowerBound..<cloudSectionStart.lowerBound])
        XCTAssertFalse(managedRowBody.contains("prefs.volume.status.offlineNoCount"))

        let indexPaneSource = try TestFixture.readRepoFiles([
            "Lokii/Lokii/Preferences/PreferencesIndexPane.swift",
            "Lokii/Lokii/Preferences/ManagedVolumeRows.swift",
            "Lokii/Lokii/Preferences/SettingsPathRow.swift",
            "Lokii/Lokii/Preferences/IndexInputSheets.swift",
        ])

        let searchEngineSource = try TestFixture.readRepoFile("Lokii/Lokii/Core/SearchEngine.swift")
        for requiredSymbol in [
            "peekStartupIsColdStart",
            "didMountNotification",
            "willUnmountNotification",
            "didUnmountNotification",
            "func onVolumeStatusesChanged()",
            "volumeEventQueue",
            "statusRefreshQueue",
            "statusSequence",
            "catch let FfiError.IoError(message)",
        ] {
            XCTAssertTrue(searchEngineSource.contains(requiredSymbol), "SearchEngine.swift 缺少 \(requiredSymbol)")
        }

        for requiredPrefsSymbol in [
            "prefs.volume.clearCacheConfirm.title",
            "prefs.volume.clearCacheConfirm.message",
            "prefs.volume.clearCacheConfirm.confirm",
            "prefs.volume.state.offlineUncached",
            "prefs.index.group.volumes",
            "prefs.volume.includeOffline",
        ] {
            XCTAssertTrue(indexPaneSource.contains(requiredPrefsSymbol), "PreferencesIndexPane 缺少 \(requiredPrefsSymbol)")
        }

        let preferencesSource = try TestFixture.readRepoFiles([
            "Lokii/Lokii/Preferences/PreferencesViewModel.swift",
            "Lokii/Lokii/Preferences/PreferencesViewModel+Volumes.swift",
            "Lokii/Lokii/Preferences/PreferencesViewModel+System.swift",
            "Lokii/Lokii/Preferences/PreferencesViewModel+Diagnostics.swift",
            "Lokii/Lokii/Preferences/PreferencesIndexModels.swift",
            "Lokii/Lokii/Preferences/SystemVolumeDiscovery.swift",
        ])
        for requiredViewModelSymbol in [
            "import DiskArbitration",
            "import IOKit",
            "probeIsDiskImage",
            "where !mounted.isDiskImage",
        ] {
            XCTAssertTrue(preferencesSource.contains(requiredViewModelSymbol), "PreferencesViewModel 缺少 \(requiredViewModelSymbol)")
        }

        let searchWindowSource = try TestFixture.readRepoFiles([
            "Lokii/Lokii/SearchWindow/SearchWindow.swift",
            "Lokii/Lokii/SearchWindow/SearchWindow+Search.swift",
            "Lokii/Lokii/SearchWindow/SearchWindow+Delegates.swift",
            "Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift",
        ])
        for requiredWindowSymbol in [
            "isPathOfflineHandler",
            "volumeStatusesChangedNotification",
            "openResultWithFeedback",
            "refreshOfflineStates",
            "FilterQuerySyncCoordinator.deserialize(query: searchField.stringValue)",
            "!window.isZoomed",
            "styleMask.contains(.fullScreen)",
            "isApplyingIdleEmptyState",
            "CGEventSource.buttonState(.combinedSessionState, button: .left)",
            "clampedFrameForScreenOverflow",
            "resetScreenOverflowDebounce",
            "!window.isOnActiveSpace",
        ] {
            XCTAssertTrue(searchWindowSource.contains(requiredWindowSymbol), "SearchWindow 缺少 \(requiredWindowSymbol)")
        }
        for forbiddenWindowSymbol in [
            "NSEvent.pressedMouseButtons",
            "titlebarAppearsTransparent = true",
            "collectionBehavior = [.moveToActiveSpace]",
        ] {
            XCTAssertFalse(searchWindowSource.contains(forbiddenWindowSymbol), "SearchWindow 不得包含 \(forbiddenWindowSymbol)")
        }

        let resultsVCSource = try TestFixture.readRepoFiles([
            "Lokii/Lokii/Results/SearchResultsViewController.swift",
            "Lokii/Lokii/Results/SearchResultsViewController+Actions.swift",
            "Lokii/Lokii/Results/SearchResultsViewController+Delegates.swift",
            "Lokii/Lokii/Results/SearchResultsViewController+EmptyState.swift",
            "Lokii/Lokii/Results/SearchResultsViewController+Columns.swift",
            "Lokii/Lokii/Results/SearchResultsViewController+BottomBar.swift",
            "Lokii/Lokii/Results/BreadcrumbPathControl.swift",
        ])
        for requiredVCSymbol in [
            "func setOfflineItems(",
            "requireAllOnline",
            "areAllContextualTargetsOnline",
            "func refreshOfflineStates()",
        ] {
            XCTAssertTrue(resultsVCSource.contains(requiredVCSymbol), "SearchResultsViewController.swift 缺少 \(requiredVCSymbol)")
        }
    }

    func testCachedPendingSaveRequiresRebuildAndWatcherErrorResetsRebuilding() {
        let engine = SearchEngine()
        let vm = PreferencesViewModel(engine: engine)
        XCTAssertFalse(vm.isIndexDirty)
        XCTAssertFalse(vm.pendingSaveRequiresRebuild)

        // 宽化草稿（开启隐藏文件或移除排除目录名）应立即刷新缓存的 pendingSaveRequiresRebuild
        if !vm.savedIndex.includeHidden {
            vm.includeHidden = true
            XCTAssertTrue(vm.pendingSaveRequiresRebuild)
        } else if !vm.savedIndex.excludePatterns.isEmpty {
            vm.excludePatterns.removeLast()
            XCTAssertTrue(vm.pendingSaveRequiresRebuild)
        }

        vm.discardIndexChanges()
        XCTAssertFalse(vm.isIndexDirty)
        XCTAssertFalse(vm.pendingSaveRequiresRebuild)

        // 重建错误必须复位 isRebuildingIndex 并透传错误信息，非重建来源不误清
        engine.indexStatus.send(.ready(total: 0, source: .initialize))
        XCTAssertTrue(engine.indexStatus.beginRebuild())
        engine.indexStatus.send(.progress(scanned: 4200, source: .rebuild))
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertTrue(vm.isRebuildingIndex)
        XCTAssertEqual(vm.rebuildScannedCount, 4200)
        vm.indexSaveErrorMessage = nil

        engine.indexStatus.send(.watcherError(message: "ignore me", source: .initialize))
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertTrue(vm.isRebuildingIndex)

        engine.indexStatus.send(.watcherError(message: "full reconciliation failed: limit", source: .rebuild))
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertFalse(vm.isRebuildingIndex)
        XCTAssertEqual(vm.rebuildScannedCount, 0)
        XCTAssertEqual(vm.indexSaveErrorMessage, "full reconciliation failed: limit")
    }

    func testEnglishMultiVolumeBannerCopyUsesInclusiveCount() throws {
        let enPath = TestFixture.repoFileURL("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let enDict = try XCTUnwrap(NSDictionary(contentsOf: enPath) as? [String: String])
        let localize: (String) -> String = { key in enDict[key] ?? key }

        let d1 = TestFixture.volumeStatus(
            volumeId: "v1",
            configuredPath: "/Volumes/Disk1",
            displayName: "Disk1",
            kind: "local_external",
            state: .syncing,
            scannedCount: 500
        )
        let d2 = TestFixture.volumeStatus(
            volumeId: "v2",
            configuredPath: "/Volumes/Disk2",
            displayName: "Disk2",
            kind: "local_external",
            state: .syncing,
            scannedCount: 700
        )
        let syncingMsg = try XCTUnwrap(VolumeScanProgress.summary(for: [d1, d2], localize: localize))
        XCTAssertEqual(syncingMsg, "Scanning 2 volumes · \(formatFileCount(1200)) items")

        let confirmMsg = VolumeBannerResolver.message(
            for: .needsConfirmation(volumes: [d1, d2]),
            localize: localize
        )
        XCTAssertTrue(confirmMsg.contains("2 volumes including \"Disk1\""), "unexpected: \(confirmMsg)")
        XCTAssertFalse(confirmMsg.contains("and 2 volumes"))
    }

    func testCloudDriveDiscoveryAndPiercedExcludeResolution() throws {
        let fm = FileManager.default
        let fakeHome = fm.temporaryDirectory.appendingPathComponent("lokii-cloud-home-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: fakeHome, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: fakeHome) }

        let cloudStorage = fakeHome.appendingPathComponent("Library/CloudStorage", isDirectory: true)
        let synology = cloudStorage.appendingPathComponent("SynologyDrive-NAS", isDirectory: true)
        let icloud = fakeHome.appendingPathComponent("Library/Mobile Documents/com~apple~CloudDocs", isDirectory: true)
        try fm.createDirectory(at: synology, withIntermediateDirectories: true)
        try fm.createDirectory(at: icloud, withIntermediateDirectories: true)
        // CloudStorage 内的普通文件或隐藏目录不应被当作云盘根
        try Data("x".utf8).write(to: cloudStorage.appendingPathComponent("readme.txt"))
        try fm.createDirectory(at: cloudStorage.appendingPathComponent(".hidden"), withIntermediateDirectories: true)

        // 空 iCloud 目录应被忽略，仅返回 SynologyDrive-NAS
        let firstPass = CloudDriveDiscovery.discover(
            homeDirectory: fakeHome.path,
            fileManager: fm,
            icloudDisplayName: "iCloud Drive"
        )
        XCTAssertEqual(firstPass.map(\.path), ["~/Library/CloudStorage/SynologyDrive-NAS"])
        XCTAssertEqual(firstPass.first?.providerHint, "cloud_storage")

        // iCloud 出现可见条目后纳入发现清单
        try Data("doc".utf8).write(to: icloud.appendingPathComponent("Notes.txt"))
        let secondPass = CloudDriveDiscovery.discover(
            homeDirectory: fakeHome.path,
            fileManager: fm,
            icloudDisplayName: "iCloud Drive"
        )
        XCTAssertEqual(Set(secondPass.map(\.path)), [
            "~/Library/CloudStorage/SynologyDrive-NAS",
            "~/Library/Mobile Documents/com~apple~CloudDocs",
        ])

        // 根路径与深层子目录区分
        XCTAssertTrue(CloudDriveDiscovery.isCloudDriveRootPath("~/Library/CloudStorage/SynologyDrive-NAS", homeDirectory: fakeHome.path))
        XCTAssertTrue(CloudDriveDiscovery.isCloudDriveRootPath(synology.path + "/", homeDirectory: fakeHome.path))
        XCTAssertTrue(CloudDriveDiscovery.isCloudDriveRootPath("~/Library/Mobile Documents/com~apple~CloudDocs", homeDirectory: fakeHome.path))
        XCTAssertFalse(CloudDriveDiscovery.isCloudDriveRootPath("~/Library/CloudStorage/SynologyDrive-NAS/Sub", homeDirectory: fakeHome.path))
        XCTAssertFalse(CloudDriveDiscovery.isCloudDriveRootPath("~/Library/CloudStorage", homeDirectory: fakeHome.path))

        // 穿透检测纯函数
        let excludes = ["~/Library", "~/Library/CloudStorage", "/opt"]
        XCTAssertEqual(
            SettingsPathStatusResolver.piercedExcludePath(
                for: "~/Library/CloudStorage/SynologyDrive-NAS",
                excludePaths: excludes
            ),
            "~/Library/CloudStorage"
        )
        XCTAssertNil(SettingsPathStatusResolver.piercedExcludePath(for: "~/Library", excludePaths: excludes))
        XCTAssertNil(SettingsPathStatusResolver.piercedExcludePath(for: "~/LibraryX/Docs", excludePaths: excludes))
    }

    func testDiagnosticInputCloudDriveToggleAndFfiDiagnosis() throws {
        // 1. 输入分类与搜索词路径提取
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("   "), .empty)
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("synology"), .keyword("synology"))
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("~/Library/CloudStorage/SynologyDrive"), .path("~/Library/CloudStorage/SynologyDrive"))
        XCTAssertEqual(
            PreferencesViewModel.classifyDiagnosticInput("\"file:///Users/demo/My%20Drive/doc.pdf\""),
            .path("/Users/demo/My Drive/doc.pdf")
        )
        XCTAssertEqual(
            PreferencesViewModel.classifyDiagnosticInput(#"~/Library/Mobile\ Documents/com~apple~CloudDocs"#),
            .path("~/Library/Mobile Documents/com~apple~CloudDocs")
        )
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("\"node_modules\""), .keyword("node_modules"))
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("\"\""), .empty)
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("\"~\""), .path("~"))
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("\"/\""), .path("/"))
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput("\"foo/bar\""), .path("foo/bar"))
        XCTAssertEqual(PreferencesViewModel.classifyDiagnosticInput(#"my\ file.txt"#), .keyword("my file.txt"))
        XCTAssertEqual(
            PreferencesViewModel.classifyDiagnosticInput("file://Users/alice/doc.pdf"),
            .path("/Users/alice/doc.pdf")
        )
        XCTAssertEqual(
            SearchSession.diagnosticPathCandidate(from: "in:\"~/Library/CloudStorage/My Drive\" report"),
            "~/Library/CloudStorage/My Drive"
        )
        XCTAssertNil(SearchSession.diagnosticPathCandidate(from: "report.pdf"))

        // 2. 云盘去重、增量穿透、恢复默认与 FFI 诊断联动（隔离宿主机 ~/.config/lokii）
        try withIsolatedConfigDir {
            let engine = SearchEngine()
            let vm = PreferencesViewModel(engine: engine)
            let saved = try XCTUnwrap(engine.getConfig())
            let realCloudName = "LokiiTestDrive-\(UUID().uuidString)"
            let cloudStorageParent = (NSHomeDirectory() as NSString).appendingPathComponent("Library/CloudStorage")
            let parentExisted = FileManager.default.fileExists(atPath: cloudStorageParent)
            let realCloudDir = (cloudStorageParent as NSString).appendingPathComponent(realCloudName)
            try FileManager.default.createDirectory(atPath: realCloudDir, withIntermediateDirectories: true)
            defer {
                try? FileManager.default.removeItem(atPath: realCloudDir)
                if !parentExisted {
                    try? FileManager.default.removeItem(atPath: cloudStorageParent)
                }
            }
            let testCloudPath = "~/Library/CloudStorage/\(realCloudName)"

            vm.discoveredCloudDrives = [
                CloudDriveEntry(
                    path: testCloudPath,
                    displayName: realCloudName,
                    providerHint: "cloud_storage",
                    existsOnDisk: true
                )
            ]

            let targetDrive = try XCTUnwrap(vm.managedCloudDrives.first { $0.path == testCloudPath })
            XCTAssertFalse(targetDrive.isIndexed)
            XCTAssertFalse(vm.regularIndexPaths.contains(testCloudPath))

            let beforeDiag = try XCTUnwrap(
                engine.diagnosePath(testCloudPath + "/doc.pdf", draftConfig: vm.draftIndexConfig(base: saved))
            )
            XCTAssertEqual(beforeDiag.status, .excludedByPathPrefix)
            XCTAssertEqual(beforeDiag.matchedRule, "~/Library")
            XCTAssertEqual(beforeDiag.suggestedIndexPath, testCloudPath)

            // 打开本机云盘开关 -> 仅纳入 indexPaths 且走增量更新（不触发全量重建）
            vm.setCloudDriveIndexed(targetDrive, enabled: true)
            XCTAssertTrue(vm.managedCloudDrives.first { $0.path == testCloudPath }?.isIndexed == true)
            XCTAssertFalse(vm.regularIndexPaths.contains(testCloudPath))
            XCTAssertEqual(engine.previewPrimaryScopeAction(vm.draftIndexConfig(base: saved)), .incrementalUpdate)
            XCTAssertFalse(vm.pendingSaveRequiresRebuild)

            let afterDiag = try XCTUnwrap(
                engine.diagnosePath(testCloudPath + "/doc.pdf", draftConfig: vm.draftIndexConfig(base: saved))
            )
            XCTAssertEqual(afterDiag.status, .indexed)
            XCTAssertEqual(afterDiag.piercedExcludePath, "~/Library")

            let pkgInnerDiag = try XCTUnwrap(
                engine.diagnosePath("~/Documents/Deck.pages/Index/Document.iwa", draftConfig: vm.draftIndexConfig(base: saved))
            )
            XCTAssertEqual(pkgInnerDiag.status, .excludedByPackageBundle)
            XCTAssertEqual(pkgInnerDiag.matchedRule, "~/Documents/Deck.pages")
            XCTAssertNil(pkgInnerDiag.suggestedIndexPath)

            // 恢复默认后自动关闭
            vm.restoreIndexDefaults()
            XCTAssertFalse(vm.managedCloudDrives.first { $0.path == testCloudPath }?.isIndexed ?? true)
        }

        // 3. 双语本地化 key 完整对齐校验
        let zhURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enURL = TestFixture.repoFileURL("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let zhDict = try XCTUnwrap(NSDictionary(contentsOf: zhURL) as? [String: String])
        let enDict = try XCTUnwrap(NSDictionary(contentsOf: enURL) as? [String: String])
        let newKeys = [
            "prefs.diagnostic.sectionTitle",
            "prefs.diagnostic.sectionDescription",
            "prefs.diagnostic.placeholder",
            "prefs.diagnostic.clear",
            "prefs.diagnostic.chooseButton",
            "prefs.diagnostic.chooseHelp",
            "prefs.diagnostic.dropHint",
            "prefs.diagnostic.presetBadge",
            "prefs.diagnostic.presetShort",
            "prefs.diagnostic.customShort",
            "prefs.diagnostic.locateRule",
            "prefs.diagnostic.symlinkTargetNote",
            "prefs.diagnostic.alsoRequiresFda",
            "prefs.diagnostic.notFoundOnDisk",
            "prefs.diagnostic.status.indexedTitle",
            "prefs.diagnostic.status.indexedSubtitle",
            "prefs.diagnostic.status.indexedPiercedSubtitle",
            "prefs.diagnostic.status.pendingSaveTitle",
            "prefs.diagnostic.status.pendingSaveSubtitle",
            "prefs.diagnostic.status.outsideTitle",
            "prefs.diagnostic.status.outsideSubtitle",
            "prefs.diagnostic.status.excludedPathTitle",
            "prefs.diagnostic.status.excludedPathSubtitle",
            "prefs.diagnostic.status.excludedNameTitle",
            "prefs.diagnostic.status.excludedNameSubtitle",
            "prefs.diagnostic.status.excludedHiddenTitle",
            "prefs.diagnostic.status.excludedHiddenSubtitle",
            "prefs.diagnostic.status.excludedSensitiveTitle",
            "prefs.diagnostic.status.excludedSensitiveSubtitle",
            "prefs.diagnostic.status.excludedAppTitle",
            "prefs.diagnostic.status.excludedAppSubtitle",
            "prefs.diagnostic.status.excludedPackageTitle",
            "prefs.diagnostic.status.excludedPackageSubtitle",
            "prefs.diagnostic.status.protectedFdaTitle",
            "prefs.diagnostic.status.protectedFdaSubtitle",
            "prefs.diagnostic.status.symlinkTitle",
            "prefs.diagnostic.status.symlinkSubtitle",
            "prefs.diagnostic.fix.piercePath",
            "prefs.diagnostic.fix.pierceNote",
            "prefs.diagnostic.fix.addSymlinkTarget",
            "prefs.diagnostic.fix.addIndexPath",
            "prefs.diagnostic.fix.removeRule",
            "prefs.diagnostic.fix.removeExcludePath",
            "prefs.diagnostic.fix.enableHidden",
            "prefs.diagnostic.fix.openPrivacy",
            "prefs.diagnostic.keyword.noMatches",
            "prefs.diagnostic.keyword.cloudDrives",
            "prefs.diagnostic.keyword.excludePaths",
            "prefs.diagnostic.keyword.excludePatterns",
            "prefs.diagnostic.keyword.indexPaths",
            "prefs.index.piercedExclude.badge",
            "prefs.index.piercedExclude.help",
            "prefs.cloudDrive.group.title",
            "prefs.cloudDrive.group.description",
            "prefs.cloudDrive.icloudName",
            "prefs.cloudDrive.status.indexed",
        ]
        for key in newKeys {
            XCTAssertNotNil(zhDict[key], "zh-Hans 缺少本地化 key: \(key)")
            XCTAssertNotNil(enDict[key], "en 缺少本地化 key: \(key)")
        }

        // 4. 诊断输入框必须显式隐藏标签并使用 prompt，避免 macOS 分组表单左侧渲染占位标签
        let diagSource = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/IndexPathDiagnosticSection.swift")
        let diagStart = try XCTUnwrap(diagSource.range(of: "struct IndexPathDiagnosticSection: View {"))
        let diagBody = String(diagSource[diagStart.lowerBound...])
        XCTAssertTrue(diagBody.contains(".labelsHidden()"), "分组表单中的诊断 TextField 必须调用 .labelsHidden()")
        XCTAssertTrue(diagBody.contains("prompt: Text(L(\"prefs.diagnostic.placeholder\"))"))
    }
}
