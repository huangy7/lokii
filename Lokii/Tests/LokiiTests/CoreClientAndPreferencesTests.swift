import Combine
import Foundation
import XCTest
@testable import LokiiAppLib

final class CoreClientAndPreferencesTests: XCTestCase {
    private func waitUntil(timeout: TimeInterval = 2.0, _ predicate: () -> Bool) {
        let deadline = Date().addingTimeInterval(timeout)
        while !predicate() && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
    }

    func testInitializeOrderingAcrossHotColdAndFailedModes() {
        let hotCore = InMemoryCoreAdapter(startupIsColdStart: false, startupMode: .hotStart(cachedCount: 12))
        let hotEngine = SearchEngine.makeInMemoryForTesting(core: hotCore)
        hotEngine.initialize()
        waitUntil { hotCore.configWatcherHandler != nil && hotEngine.hasLoadedVolumeStatuses }

        XCTAssertEqual(
            Array(hotCore.callOrder.prefix(5)),
            ["startQueryServer", "peekStartupIsColdStart", "initialize", "startWatcher", "startConfigWatcher"]
        )
        XCTAssertEqual((hotCore.watcherHandler as? EngineEventHandler)?.source, .rebuild)
        XCTAssertEqual((hotCore.configWatcherHandler as? EngineEventHandler)?.source, .initialize)

        let coldCore = InMemoryCoreAdapter(startupIsColdStart: true, startupMode: .coldStart(scannedCount: 88))
        let coldEngine = SearchEngine.makeInMemoryForTesting(core: coldCore)
        var seenEffects: [IndexStatusEffect] = []
        let coldSub = coldEngine.indexStatus.effects.sink { seenEffects.append($0) }
        defer { coldSub.cancel() }
        coldEngine.initialize()
        waitUntil { coldCore.configWatcherHandler != nil && seenEffects.contains(.startup(isColdStart: true)) }
        XCTAssertTrue(seenEffects.contains(.startup(isColdStart: true)))

        let failCore = InMemoryCoreAdapter(startupIsColdStart: false, startupMode: .failed(message: "boom"))
        let failEngine = SearchEngine.makeInMemoryForTesting(core: failCore)
        var failEffects: [IndexStatusEffect] = []
        let failSub = failEngine.indexStatus.effects.sink { failEffects.append($0) }
        defer { failSub.cancel() }
        failEngine.initialize()
        waitUntil { failEffects.contains(.initializationFailed(message: "boom")) }
        XCTAssertNil(failCore.watcherHandler)
        XCTAssertNil(failCore.configWatcherHandler)
    }

    func testSingleVolumeStatusStreamAndLifecycleFiltering() {
        let core = InMemoryCoreAdapter(volumeStatuses: [])
        let suiteName = "CoreClientTests.stream.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let engine = SearchEngine.makeInMemoryForTesting(core: core, defaults: defaults)

        var updates: [SearchEngine.VolumeStatusUpdate] = []
        let sub = engine.volumeStatusUpdates.sink { updates.append($0) }
        defer { sub.cancel() }

        // Cold-start empty snapshot is suppressed
        engine.refreshVolumeStatusesSync()
        XCTAssertTrue(updates.isEmpty)
        XCTAssertTrue(engine.hasLoadedVolumeStatuses)

        let syncing1 = TestFixture.volumeStatus(
            volumeId: "vol-1",
            configuredPath: "/Volumes/Work",
            displayName: "Work",
            kind: "external",
            state: .syncing,
            scannedCount: 10
        )
        core.volumeStatuses = [syncing1]
        engine.refreshVolumeStatusesSync()
        XCTAssertEqual(updates.count, 1)
        XCTAssertTrue(updates[0].lifecycleChanged)

        // Pure scannedCount change emits lifecycleChanged == false
        var syncing2 = syncing1
        syncing2.scannedCount = 250
        core.volumeStatuses = [syncing2]
        engine.refreshVolumeStatusesSync()
        XCTAssertEqual(updates.count, 2)
        XCTAssertFalse(updates[1].lifecycleChanged)

        // includeOfflineResults toggle emits lifecycleChanged == true on the same single stream
        engine.includeOfflineResults.toggle()
        XCTAssertEqual(updates.count, 3)
        XCTAssertTrue(updates[2].lifecycleChanged)
    }

    @MainActor
    func testLargeFilesLifecycleUpdatesAndPreferencesSingleStream() {
        let core = InMemoryCoreAdapter(volumeStatuses: [])
        let engine = SearchEngine.makeInMemoryForTesting(core: core)

        let largeFilesVM = LargeFilesViewModel(engine: engine)
        var lifecycleTicks = 0
        let lfSub = largeFilesVM.volumeStatusLifecycleUpdates.sink { lifecycleTicks += 1 }
        defer { lfSub.cancel() }

        let prefsVM = PreferencesViewModel(engine: engine)

        let onlineVol = TestFixture.volumeStatus(
            volumeId: "v-1",
            configuredPath: "/Volumes/Data",
            displayName: "Data",
            kind: "external",
            state: .syncing,
            scannedCount: 1
        )
        core.volumeStatuses = [onlineVol]
        engine.refreshVolumeStatusesSync()
        XCTAssertEqual(lifecycleTicks, 1)
        XCTAssertEqual(prefsVM.volumeStatuses.count, 1)

        var progressed = onlineVol
        progressed.scannedCount = 999
        core.volumeStatuses = [progressed]
        engine.refreshVolumeStatusesSync()
        XCTAssertEqual(lifecycleTicks, 1)
        XCTAssertEqual(prefsVM.volumeStatuses.first?.scannedCount, 999)
    }

    func testDeduplicatedVolumeAndFileActionsErrorMapping() {
        let core = InMemoryCoreAdapter()
        let engine = SearchEngine.makeInMemoryForTesting(core: core)

        core.rescanVolumeResult = .success(false)
        var rescanOutcome: FileActionOutcome?
        engine.rescanVolume(pathOrId: "vol-1") { rescanOutcome = $0 }
        waitUntil { rescanOutcome != nil }
        XCTAssertEqual(rescanOutcome?.succeeded, false)
        XCTAssertEqual(rescanOutcome?.errorMessage, L("prefs.volume.actionFailed"))

        core.clearVolumeCacheResult = .failure(FfiError.IoError(message: "disk busy"))
        var clearOutcome: FileActionOutcome?
        engine.clearVolumeCache(pathOrId: "vol-1") { clearOutcome = $0 }
        waitUntil { clearOutcome != nil }
        XCTAssertEqual(clearOutcome?.succeeded, false)
        XCTAssertEqual(clearOutcome?.errorMessage, "disk busy")

        core.openFileResult = .failure(FfiError.IoError(message: "offline mount"))
        XCTAssertEqual(engine.openFile(path: "/Volumes/Off/a.txt").errorMessage, "offline mount")

        core.revealInFinderResult = .success(false)
        XCTAssertEqual(engine.revealInFinder(path: "/Volumes/Off/a.txt").errorMessage, L("search.offline.actionBlocked"))
    }

    func testPreferencesSingleIndexDraftAndSaveIsolation() {
        let core = InMemoryCoreAdapter(
            scopeActionProvider: { draft in
                draft.index.includeHidden ? .fullRebuild : .pruneOnly
            }
        )
        let engine = SearchEngine.makeInMemoryForTesting(core: core)
        let vm = PreferencesViewModel(engine: engine)

        XCTAssertFalse(vm.isIndexDirty)
        XCTAssertFalse(vm.pendingSaveRequiresRebuild)

        vm.indexDraft.includeHidden = true
        XCTAssertTrue(vm.isIndexDirty)
        XCTAssertTrue(vm.pendingSaveRequiresRebuild)

        // Saving general settings must keep savedIndex and must not leak unsaved indexDraft
        vm.hideOnBlur.toggle()
        XCTAssertEqual(core.updateConfigCalls.count, 1)
        XCTAssertEqual(core.updateConfigCalls[0].index.includeHidden, vm.savedIndex.includeHidden)

        // Saving index changes writes indexDraft via updateConfig only (no manual rebuild calls)
        XCTAssertTrue(vm.saveIndexChanges())
        XCTAssertEqual(core.updateConfigCalls.count, 2)
        XCTAssertTrue(core.updateConfigCalls[1].index.includeHidden)
        XCTAssertEqual(core.rebuildIndexCallCount, 0)
        XCTAssertEqual(core.rebuildPrimaryIndexCallCount, 0)
        XCTAssertFalse(vm.isIndexDirty)
        XCTAssertFalse(vm.pendingSaveRequiresRebuild)

        vm.restoreIndexDefaults()
        XCTAssertEqual(vm.indexDraft, IndexSettings.defaults)
    }

    func testCandidate05ArchitectureInvariants() throws {
        let allSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii")
        XCTAssertFalse(allSource.contains("volumeStatusesChangedNotification"))
        XCTAssertFalse(allSource.contains("setVolumeStatusesForTesting"))

        let searchWindowSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii/SearchWindow")
        XCTAssertFalse(searchWindowSource.contains("func onVolumeStatusesChanged()"))
        let floatingSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii/FloatingBar")
        XCTAssertFalse(floatingSource.contains("func onVolumeStatusesChanged()"))

        let engineSource = try TestFixture.readRepoFile("Lokii/Lokii/Core/SearchEngine.swift")
        XCTAssertFalse(engineSource.contains("LokiiCore()"))

        let vmSource = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/PreferencesViewModel.swift")
        for mirroredProperty in [
            "@Published var indexPaths:",
            "@Published var indexApps:",
            "@Published var excludePatterns:",
            "@Published var excludeGlobs:",
            "@Published var excludePaths:",
            "@Published var includeHidden:",
            "@Published var excludeSensitive:",
            "@Published var networkLiveWatch:",
            "@Published var networkRescanEnabled:",
            "@Published var networkRescanMinutes:",
        ] {
            XCTAssertFalse(vmSource.contains(mirroredProperty), "PreferencesViewModel 不应保留镜像字段 \(mirroredProperty)")
        }
    }

    func testSearchEngineCachesConfigSnapshotAndRefreshesOnUpdate() {
        let core = InMemoryCoreAdapter()
        let engine = SearchEngine.makeInMemoryForTesting(core: core)

        XCTAssertEqual(core.getConfigCallCount, 0)
        let first = engine.getConfig()
        let second = engine.getConfig()
        XCTAssertEqual(first?.index.maxResults, second?.index.maxResults)
        XCTAssertEqual(core.getConfigCallCount, 1)

        var updated = try! XCTUnwrap(first)
        updated.index.maxResults = 777
        XCTAssertTrue(engine.updateConfig(updated))
        XCTAssertEqual(core.getConfigCallCount, 2)
        XCTAssertEqual(engine.getConfig()?.index.maxResults, 777)
        XCTAssertEqual(core.getConfigCallCount, 2)
    }
}
