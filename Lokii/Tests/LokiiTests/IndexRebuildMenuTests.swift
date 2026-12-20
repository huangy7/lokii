import AppKit
import XCTest
@testable import LokiiAppLib

final class IndexRebuildMenuTests: XCTestCase {
    private func loadLocalization(_ lang: String) throws -> (String) -> String {
        let url = TestFixture.repoFileURL("Lokii/Lokii/Resources/\(lang).lproj/Localizable.strings")
        let dict = try XCTUnwrap(NSDictionary(contentsOf: url) as? [String: String])
        return { key in dict[key] ?? key }
    }

    func testNoMountedOrOnlyOfflineVolumesProduceSingleLeafItem() throws {
        let localizeZh = try loadLocalization("zh-Hans")
        let offline = TestFixture.volumeStatus(
            volumeId: "v-off",
            configuredPath: "/Volumes/Offline",
            displayName: "Offline",
            kind: "local_external",
            state: .offline,
            entryCount: 120
        )
        let missing = TestFixture.volumeStatus(
            volumeId: "v-miss",
            configuredPath: "/Volumes/Missing",
            displayName: "Missing",
            kind: "network",
            state: .missing
        )

        let idleModel = IndexRebuildMenuModel.make(
            indexPhase: .idle,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [offline, missing],
            baseTitleKey: "menu.rebuildIndex",
            localize: localizeZh
        )
        XCTAssertFalse(idleModel.hasMountedVolumes)
        XCTAssertTrue(idleModel.isParentEnabled)
        XCTAssertFalse(idleModel.isAnyScanning)
        XCTAssertEqual(idleModel.parentTitle, "重建索引")
        XCTAssertTrue(idleModel.volumes.isEmpty)

        let rebuildingZero = IndexRebuildMenuModel.make(
            indexPhase: .rebuilding,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [],
            localize: localizeZh
        )
        XCTAssertFalse(rebuildingZero.isParentEnabled)
        XCTAssertTrue(rebuildingZero.isAnyScanning)
        XCTAssertEqual(rebuildingZero.parentTitle, "正在重建索引…")

        let rebuildingCount = IndexRebuildMenuModel.make(
            indexPhase: .rebuilding,
            primaryScannedCount: 45210,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [],
            localize: localizeZh
        )
        XCTAssertFalse(rebuildingCount.isParentEnabled)
        XCTAssertEqual(rebuildingCount.parentTitle, "正在重建索引 · 45,210 项")

        let bgScanning = IndexRebuildMenuModel.make(
            indexPhase: .idle,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: true,
            volumeStatuses: [],
            localize: localizeZh
        )
        XCTAssertFalse(bgScanning.isParentEnabled)
        XCTAssertTrue(bgScanning.isAnyScanning)

        let initializing = IndexRebuildMenuModel.make(
            indexPhase: .initializing,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [],
            localize: localizeZh
        )
        XCTAssertFalse(initializing.isParentEnabled)

        let failed = IndexRebuildMenuModel.make(
            indexPhase: .failed,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [],
            localize: localizeZh
        )
        XCTAssertFalse(failed.isParentEnabled)

        let unsaved = IndexRebuildMenuModel.make(
            indexPhase: .idle,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [],
            isBlockedByUnsavedChanges: true,
            localize: localizeZh
        )
        XCTAssertFalse(unsaved.isParentEnabled)
    }

    func testMountedVolumeFilteringSymbolsDisambiguationAndLocalization() throws {
        let localizeZh = try loadLocalization("zh-Hans")
        let localizeEn = try loadLocalization("en")

        let localDisk = TestFixture.volumeStatus(
            volumeId: "v-local",
            configuredPath: "/Volumes/T7",
            displayName: "T7",
            kind: "local_external",
            state: .online,
            entryCount: 500
        )
        let nasOne = TestFixture.volumeStatus(
            volumeId: "v-nas1",
            configuredPath: "/Volumes/NAS1/share",
            displayName: "share",
            kind: "network",
            state: .syncing,
            scannedCount: 12345
        )
        let nasTwo = TestFixture.volumeStatus(
            volumeId: "v-nas2",
            configuredPath: "/Volumes/NAS2/share",
            displayName: "share",
            kind: "network",
            state: .syncing,
            scannedCount: 0
        )
        let confirmDisk = TestFixture.volumeStatus(
            volumeId: "v-conf",
            configuredPath: "/Volumes/Archive",
            displayName: "Archive",
            kind: "local_external",
            state: .needsConfirmation,
            confirmReason: .initialScan
        )
        let offline = TestFixture.volumeStatus(
            volumeId: "v-off",
            configuredPath: "/Volumes/Off",
            displayName: "Off",
            kind: "network",
            state: .offline
        )

        let zhModel = IndexRebuildMenuModel.make(
            indexPhase: .idle,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [localDisk, nasOne, nasTwo, confirmDisk, offline],
            localize: localizeZh
        )
        XCTAssertTrue(zhModel.hasMountedVolumes)
        XCTAssertTrue(zhModel.isParentEnabled)
        XCTAssertTrue(zhModel.isAnyScanning)
        XCTAssertEqual(zhModel.parentTitle, "重建索引（扫描中）")
        XCTAssertEqual(zhModel.volumes.count, 4, "离线卷过滤，同步中与待扫描卷保留")

        XCTAssertEqual(zhModel.volumes[0].title, "T7")
        XCTAssertEqual(zhModel.volumes[0].symbolName, "externaldrive")
        XCTAssertTrue(zhModel.volumes[0].isEnabled)

        XCTAssertEqual(zhModel.volumes[1].title, "share (/Volumes/NAS1/share) · 正在扫描 12,345 项")
        XCTAssertEqual(zhModel.volumes[1].symbolName, "externaldrive.connected.to.line.below")
        XCTAssertFalse(zhModel.volumes[1].isEnabled)

        XCTAssertEqual(zhModel.volumes[2].title, "share (/Volumes/NAS2/share) · 正在扫描…")
        XCTAssertFalse(zhModel.volumes[2].isEnabled)

        XCTAssertEqual(zhModel.volumes[3].title, "Archive · 待扫描")
        XCTAssertEqual(zhModel.volumes[3].symbolName, "externaldrive")
        XCTAssertTrue(zhModel.volumes[3].isEnabled)

        let enModel = IndexRebuildMenuModel.make(
            indexPhase: .rebuilding,
            primaryScannedCount: 8800,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [localDisk, nasOne, nasTwo, confirmDisk],
            localize: localizeEn
        )
        XCTAssertEqual(enModel.parentTitle, "Rebuild Index (Scanning)")
        XCTAssertEqual(enModel.primary.title, "Local Index · Scanning 8,800 items")
        XCTAssertEqual(enModel.volumes[1].title, "share (/Volumes/NAS1/share) · Scanning 12,345 items")
        XCTAssertEqual(enModel.volumes[2].title, "share (/Volumes/NAS2/share) · Scanning…")
        XCTAssertEqual(enModel.volumes[3].title, "Archive · Needs Scan")
    }

    func testEnablementMatrixAcrossPhasesAndVolumeSync() throws {
        let localizeZh = try loadLocalization("zh-Hans")
        let idleVol = TestFixture.volumeStatus(
            volumeId: "v-idle",
            configuredPath: "/Volumes/Idle",
            displayName: "Idle",
            kind: "local_external",
            state: .online
        )
        let syncingVol = TestFixture.volumeStatus(
            volumeId: "v-sync",
            configuredPath: "/Volumes/Sync",
            displayName: "Sync",
            kind: "network",
            state: .syncing,
            scannedCount: 50
        )

        // 1. 全部空闲
        let allIdle = IndexRebuildMenuModel.make(
            indexPhase: .idle,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [idleVol],
            localize: localizeZh
        )
        XCTAssertTrue(allIdle.isParentEnabled)
        XCTAssertTrue(allIdle.rebuildAll.isEnabled)
        XCTAssertTrue(allIdle.primary.isEnabled)
        XCTAssertTrue(allIdle.volumes[0].isEnabled)

        // 2. 仅本地重建中：父项保持可点，全部与本地禁用，空闲卷可点
        let localOnly = IndexRebuildMenuModel.make(
            indexPhase: .rebuilding,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [idleVol],
            localize: localizeZh
        )
        XCTAssertTrue(localOnly.isParentEnabled)
        XCTAssertFalse(localOnly.rebuildAll.isEnabled)
        XCTAssertFalse(localOnly.primary.isEnabled)
        XCTAssertEqual(localOnly.primary.title, "本地索引 · 正在扫描…")
        XCTAssertTrue(localOnly.volumes[0].isEnabled)

        // 3. 仅某卷同步中：全部与该卷禁用，本地与空闲卷仍可点
        let volOnly = IndexRebuildMenuModel.make(
            indexPhase: .idle,
            primaryScannedCount: 0,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [idleVol, syncingVol],
            localize: localizeZh
        )
        XCTAssertTrue(volOnly.isParentEnabled)
        XCTAssertFalse(volOnly.rebuildAll.isEnabled)
        XCTAssertTrue(volOnly.primary.isEnabled)
        XCTAssertTrue(volOnly.volumes[0].isEnabled)
        XCTAssertFalse(volOnly.volumes[1].isEnabled)

        // 4. 本地与卷同时扫描：父项保持可点，全部/本地/同步卷禁用，空闲卷可点
        let bothScanning = IndexRebuildMenuModel.make(
            indexPhase: .rebuilding,
            primaryScannedCount: 100,
            isPrimaryBackgroundScanning: false,
            volumeStatuses: [idleVol, syncingVol],
            localize: localizeZh
        )
        XCTAssertTrue(bothScanning.isParentEnabled)
        XCTAssertFalse(bothScanning.rebuildAll.isEnabled)
        XCTAssertFalse(bothScanning.primary.isEnabled)
        XCTAssertTrue(bothScanning.volumes[0].isEnabled)
        XCTAssertFalse(bothScanning.volumes[1].isEnabled)

        // 5. 初始化中 / 失败 / 未保存更改：全部禁用
        for blockedModel in [
            IndexRebuildMenuModel.make(indexPhase: .initializing, primaryScannedCount: 0, isPrimaryBackgroundScanning: false, volumeStatuses: [idleVol], localize: localizeZh),
            IndexRebuildMenuModel.make(indexPhase: .failed, primaryScannedCount: 0, isPrimaryBackgroundScanning: false, volumeStatuses: [idleVol], localize: localizeZh),
            IndexRebuildMenuModel.make(indexPhase: .idle, primaryScannedCount: 0, isPrimaryBackgroundScanning: false, volumeStatuses: [idleVol], isBlockedByUnsavedChanges: true, localize: localizeZh),
        ] {
            XCTAssertFalse(blockedModel.isParentEnabled)
            XCTAssertFalse(blockedModel.rebuildAll.isEnabled)
            XCTAssertFalse(blockedModel.primary.isEnabled)
            XCTAssertFalse(blockedModel.volumes[0].isEnabled)
        }
    }

    func testTrayToolTipReflectsScanningAndIdleStates() throws {
        let localizeZh = try loadLocalization("zh-Hans")
        let syncingVol = TestFixture.volumeStatus(
            volumeId: "v-nas",
            configuredPath: "/Volumes/share",
            displayName: "share",
            kind: "network",
            state: .syncing,
            scannedCount: 320
        )

        XCTAssertEqual(
            IndexRebuildMenuModel.trayToolTip(
                indexPhase: .idle,
                primaryScannedCount: 0,
                volumeStatuses: [],
                localize: localizeZh
            ),
            "Lokii"
        )
        XCTAssertEqual(
            IndexRebuildMenuModel.trayToolTip(
                indexPhase: .rebuilding,
                primaryScannedCount: 1500,
                volumeStatuses: [syncingVol],
                localize: localizeZh
            ),
            "Lokii — 正在索引 1,500 个文件..."
        )
        XCTAssertEqual(
            IndexRebuildMenuModel.trayToolTip(
                indexPhase: .idle,
                primaryScannedCount: 0,
                volumeStatuses: [syncingVol],
                localize: localizeZh
            ),
            "Lokii — 正在扫描「share」· 320 项"
        )
    }

    func testCoordinatorDispatchesAndGuardsByTargetGranularity() {
        let onlineVol = TestFixture.volumeStatus(
            volumeId: "v-on",
            configuredPath: "/Volumes/On",
            displayName: "On",
            kind: "network",
            state: .online
        )
        let syncingVol = TestFixture.volumeStatus(
            volumeId: "v-sync",
            configuredPath: "/Volumes/Sync",
            displayName: "Sync",
            kind: "network",
            state: .syncing
        )
        let offlineVol = TestFixture.volumeStatus(
            volumeId: "v-off",
            configuredPath: "/Volumes/Off",
            displayName: "Off",
            kind: "network",
            state: .offline
        )

        var allCount = 0
        var primaryCount = 0
        var rescannedIds: [String] = []

        func run(
            _ target: IndexRebuildTarget,
            phase: IndexPhase = .idle,
            statuses: [FfiVolumeStatus] = [onlineVol, offlineVol],
            isScanning: Bool = false,
            beginSuccess: Bool = true
        ) -> IndexRebuildExecutionResult {
            IndexRebuildCoordinator.execute(
                target,
                indexPhase: phase,
                volumeStatuses: statuses,
                isEngineScanning: { isScanning },
                beginRebuild: { beginSuccess },
                rebuildAll: { allCount += 1 },
                rebuildPrimary: { primaryCount += 1 },
                rescanVolume: { id, _ in rescannedIds.append(id) }
            )
        }

        // 正常分派
        XCTAssertEqual(run(.all), .started)
        XCTAssertEqual(run(.primaryOnly), .started)
        XCTAssertEqual(run(.volume(volumeId: "v-on")), .started)
        XCTAssertEqual(allCount, 1)
        XCTAssertEqual(primaryCount, 1)
        XCTAssertEqual(rescannedIds, ["v-on"])

        // 卷在同步时拒绝 .all，但允许并发触发 .primaryOnly 与其他在线卷
        XCTAssertEqual(run(.all, statuses: [onlineVol, syncingVol], isScanning: true), .rejectedBusy)
        XCTAssertEqual(run(.primaryOnly, statuses: [onlineVol, syncingVol], isScanning: true), .started)
        XCTAssertEqual(run(.volume(volumeId: "v-on"), statuses: [onlineVol, syncingVol], isScanning: true), .started)
        XCTAssertEqual(primaryCount, 2)
        XCTAssertEqual(rescannedIds, ["v-on", "v-on"])

        // 无卷同步但底层持有扫描锁（后台主索引全量对账）时拦截 .primaryOnly
        XCTAssertEqual(run(.primaryOnly, statuses: [onlineVol], isScanning: true), .rejectedBusy)

        // 目标卷正在同步或离线/不存在时的结果
        XCTAssertEqual(run(.volume(volumeId: "v-sync"), statuses: [syncingVol]), .rejectedBusy)
        XCTAssertEqual(run(.volume(volumeId: "v-off"), statuses: [offlineVol]), .unavailable)
        XCTAssertEqual(run(.volume(volumeId: "v-missing"), statuses: [onlineVol]), .unavailable)

        // 本地重建中允许单卷扫描，但初始化/失败阶段禁止触发单卷扫描
        XCTAssertEqual(run(.volume(volumeId: "v-on"), phase: .rebuilding), .started)
        XCTAssertEqual(run(.volume(volumeId: "v-on"), phase: .initializing), .rejectedBusy)
        XCTAssertEqual(run(.volume(volumeId: "v-on"), phase: .failed), .rejectedBusy)
    }

    func testMenuControllerMainMenuAndInPlaceLiveUpdates() throws {
        let localizeZh = try loadLocalization("zh-Hans")
        var currentPhase: IndexPhase = .idle
        var currentCount: UInt64 = 0
        var currentVolumes: [FfiVolumeStatus] = []
        var triggeredTargets: [IndexRebuildTarget] = []

        let controller = IndexRebuildMenuController(
            modelProvider: { baseKey in
                IndexRebuildMenuModel.make(
                    indexPhase: currentPhase,
                    primaryScannedCount: currentCount,
                    isPrimaryBackgroundScanning: false,
                    volumeStatuses: currentVolumes,
                    baseTitleKey: baseKey,
                    localize: localizeZh
                )
            },
            executeTarget: { target in
                triggeredTargets.append(target)
                return .started
            }
        )

        let mainItem = controller.makeMainMenuItem()
        XCTAssertNil(mainItem.submenu)
        XCTAssertEqual(mainItem.keyEquivalent, "")
        XCTAssertEqual(mainItem.keyEquivalentModifierMask, [])
        XCTAssertTrue(controller.validateMenuItem(mainItem))
        XCTAssertEqual(IndexRebuildMenuController.target(of: mainItem), .primaryOnly)

        // 点击叶节点触发本地重建
        _ = mainItem.target?.perform(mainItem.action, with: mainItem)
        XCTAssertEqual(triggeredTargets, [.primaryOnly])

        // 挂载外置卷后：主项变成子菜单，且不绑定快捷键
        currentVolumes = [
            TestFixture.volumeStatus(
                volumeId: "v-nas",
                configuredPath: "/Volumes/share",
                displayName: "share",
                kind: "network",
                state: .syncing,
                scannedCount: 100
            )
        ]
        controller.refreshAll()

        let submenu = try XCTUnwrap(mainItem.submenu)
        XCTAssertFalse(submenu.autoenablesItems)
        XCTAssertEqual(mainItem.keyEquivalent, "")
        XCTAssertTrue(mainItem.target !== controller)
        XCTAssertEqual(submenu.items.count, 5, "重建全部 + 分隔线 + 本地索引 + 分隔线 + 1 个卷")
        XCTAssertTrue(submenu.items[1].isSeparatorItem)
        XCTAssertTrue(submenu.items[3].isSeparatorItem)

        let allItem = submenu.items[0]
        let localItem = submenu.items[2]
        let nasItem = submenu.items[4]
        XCTAssertEqual(allItem.title, "重建全部")
        XCTAssertFalse(allItem.isEnabled)
        XCTAssertEqual(localItem.title, "本地索引")
        XCTAssertTrue(localItem.isEnabled)
        XCTAssertEqual(localItem.keyEquivalent, "")
        XCTAssertEqual(localItem.keyEquivalentModifierMask, [])
        XCTAssertEqual(nasItem.title, "share · 正在扫描 100 项")
        XCTAssertFalse(nasItem.isEnabled)

        // 扫描计数更新时就地修改已有 NSMenuItem，不重建对象实例
        currentVolumes[0].scannedCount = 5000
        currentPhase = .rebuilding
        currentCount = 2500
        controller.refreshAll()
        XCTAssertTrue(submenu.items[2] === localItem, "本地扫描刷新不得重建 NSMenuItem 实例")
        XCTAssertTrue(submenu.items[4] === nasItem, "卷计数刷新不得重建 NSMenuItem 实例")
        XCTAssertEqual(mainItem.title, "重建索引（扫描中）")
        XCTAssertEqual(localItem.title, "本地索引 · 正在扫描 2,500 项")
        XCTAssertFalse(localItem.isEnabled)
        XCTAssertEqual(nasItem.title, "share · 正在扫描 5,000 项")

        // 本地与卷扫描全部完成后恢复空闲，点击触发单卷重扫
        currentPhase = .idle
        currentCount = 0
        currentVolumes[0].state = .online
        currentVolumes[0].scannedCount = 0
        controller.refreshAll()
        XCTAssertEqual(mainItem.title, "重建索引")
        XCTAssertEqual(localItem.title, "本地索引")
        XCTAssertTrue(localItem.isEnabled)
        XCTAssertTrue(allItem.isEnabled)
        XCTAssertTrue(nasItem.isEnabled)
        XCTAssertEqual(nasItem.title, "share")
        _ = nasItem.target?.perform(nasItem.action, with: nasItem)
        XCTAssertEqual(triggeredTargets, [.primaryOnly, .volume(volumeId: "v-nas")])

        // 拔出所有外置卷后恢复单层菜单项
        currentVolumes = []
        controller.refreshAll()
        XCTAssertNil(mainItem.submenu)
        XCTAssertEqual(mainItem.keyEquivalent, "")
        XCTAssertEqual(mainItem.keyEquivalentModifierMask, [])
    }
}
