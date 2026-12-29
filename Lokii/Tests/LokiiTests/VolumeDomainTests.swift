import Foundation
import XCTest
@testable import LokiiAppLib

final class VolumeDomainTests: XCTestCase {
    private func makeVolumeStatus(
        volumeId: String = "vol-1",
        displayName: String = "Media",
        configuredPath: String = "/Volumes/Media",
        activePath: String? = "/Volumes/Media",
        kind: String = "local_external",
        state: FfiVolumeState = .online,
        entryCount: UInt64 = 10,
        scannedCount: UInt64 = 0
    ) -> FfiVolumeStatus {
        FfiVolumeStatus(
            volumeId: volumeId,
            configuredPath: configuredPath,
            activePath: activePath,
            displayName: displayName,
            kind: kind,
            state: state,
            entryCount: entryCount,
            lastSyncAt: nil,
            isRemounted: activePath != nil && activePath != configuredPath,
            hasCache: entryCount > 0,
            confirmReason: nil,
            scannedCount: scannedCount,
            supportsPersistentJournal: true,
            updateMode: .live,
            networkLiveWatchState: .disabled,
            mountUrl: nil
        )
    }

    func testVolumePathNormalizationContainmentAndMountRoot() {
        let home = NSHomeDirectory()
        XCTAssertEqual(VolumePath.normalize("~/Documents///"), "\(home)/Documents")
        XCTAssertEqual(VolumePath.normalize("/"), "/")
        XCTAssertEqual(VolumePath.normalizeTrimmed("   "), "")
        XCTAssertEqual(VolumePath.normalizeTrimmed("  /Volumes/Data/  "), "/Volumes/Data")
        XCTAssertEqual(VolumePath.canonicalKey("/Volumes/Data/"), "/volumes/data")
        XCTAssertTrue(VolumePath.isSamePath("/Volumes/Data/", "/volumes/data"))
        XCTAssertTrue(VolumePath.containsSamePath(["~/Documents/"], "\(home)/documents"))
        XCTAssertFalse(VolumePath.containsSamePath(["~/Documents"], "~/Documents/Sub"))

        XCTAssertTrue(VolumePath.isPath("/Volumes/Data/sub/file.txt", insideOrEqual: "/volumes/data"))
        XCTAssertTrue(VolumePath.isPath("/Volumes/Data", insideOrEqual: "/volumes/data"))
        XCTAssertFalse(VolumePath.isPath("/Volumes/Data2/file.txt", insideOrEqual: "/Volumes/Data"))
        XCTAssertTrue(VolumePath.isPath("/anything", insideOrEqual: "/"))

        XCTAssertTrue(VolumePath.isUnderVolumesNamespace("/Volumes/NAS/share"))
        XCTAssertTrue(VolumePath.isUnderVolumesNamespace("/volumes/NAS"))
        XCTAssertFalse(VolumePath.isUnderVolumesNamespace("/Volumes"))
        XCTAssertFalse(VolumePath.isUnderVolumesNamespace("/Volumes///"))

        XCTAssertTrue(VolumePath.isVolumeRootPath("/Volumes/Home2"))
        XCTAssertTrue(VolumePath.isVolumeRootPath("/Volumes/Home2/"))
        XCTAssertFalse(VolumePath.isVolumeRootPath("/Volumes/Home2/video"))
        XCTAssertFalse(VolumePath.isVolumeRootPath("/Users/tester"))

        XCTAssertEqual(VolumePath.volumeMountRootPrefix(from: "/Volumes/NAS/Media/Movies/"), "/Volumes/NAS")
        XCTAssertEqual(VolumePath.volumeMountRootPrefix(from: "/Volumes/NAS/"), "/Volumes/NAS")
        XCTAssertEqual(VolumePath.volumeMountRootPrefix(from: "/opt/work/"), "/opt/work")
        XCTAssertEqual(VolumePath.volumeMountRootPrefix(from: "///"), "")

        XCTAssertEqual(VolumePath.displayName(forPath: "/Volumes/Home2/"), "Home2")
        XCTAssertEqual(VolumePath.displayName(forPath: "/"), "/")
        XCTAssertEqual(VolumePath.displayName(forPath: "  "), "")

        let excludes = ["~/Library", "~/Library/Caches"]
        XCTAssertEqual(
            VolumePath.piercedExcludePath(for: "\(home)/library/caches/com.app", excludePaths: excludes),
            "~/Library/Caches"
        )
        XCTAssertNil(VolumePath.piercedExcludePath(for: "~/Library", excludePaths: excludes))
        XCTAssertNil(VolumePath.piercedExcludePath(for: "~/LibraryX/Docs", excludePaths: excludes))
    }

    func testVolumeStatusMatcherLongestPrefixAndRemountedActivePath() {
        let base = makeVolumeStatus(volumeId: "base", configuredPath: "/Volumes/Disk", activePath: "/Volumes/Disk")
        let nested = makeVolumeStatus(volumeId: "nested", configuredPath: "/Volumes/Disk/Sub", activePath: "/Volumes/Disk-1/Sub")
        let matcher = VolumePath.VolumeStatusMatcher(volumeStatuses: [base, nested])

        XCTAssertEqual(matcher.match(path: "/Volumes/Disk/file.txt")?.volumeId, "base")
        XCTAssertEqual(matcher.match(path: "/volumes/disk/sub/deep.log")?.volumeId, "nested")
        XCTAssertEqual(matcher.match(path: "/volumes/disk-1/sub/deep.log")?.volumeId, "nested")
        XCTAssertNil(matcher.match(path: "/Volumes/Other/file.txt"))
    }

    func testResultDirectoryTreeCaseInsensitiveVolumeContainment() {
        let clip = TestFixture.searchResult(
            name: "clip.mp4",
            path: "/Volumes/home2/video/clip.mp4",
            isDir: false
        )
        let other = TestFixture.searchResult(
            name: "other.mp4",
            path: "/Volumes/home20/video/other.mp4",
            isDir: false
        )

        let filtered = ResultDirectoryTree.filter(results: [clip, other], byDirectoryPrefix: "/Volumes/Home2")
        XCTAssertEqual(filtered.map(\.path), [clip.path])

        let tree = ResultDirectoryTree.build(from: [clip, other], rootPrefix: "/Volumes/Home2")
        XCTAssertEqual(tree.totalMatchCount, 1)
        XCTAssertEqual(tree.rootNodes.first?.component, "video")
        XCTAssertEqual(tree.rootNodes.first?.fullPath, "/Volumes/Home2/video")
    }

    func testVolumeKindPresentationAndCanonicalDisplayName() {
        XCTAssertEqual(VolumeKind(rawKind: "network"), .network)
        XCTAssertEqual(VolumeKind(rawKind: "local_external"), .localExternal)
        XCTAssertEqual(VolumeKind.symbolName(forRawKind: "network"), "externaldrive.connected.to.line.below")
        XCTAssertEqual(VolumeKind.symbolName(forRawKind: "local_external"), "externaldrive")
        XCTAssertEqual(VolumeKind.localizedTitle(forRawKind: "network"), L("prefs.volume.kind.network"))
        XCTAssertEqual(VolumeKind.localizedTitle(forRawKind: "local_external"), L("prefs.volume.kind.localExternal"))

        let driftedUnnamed = makeVolumeStatus(
            volumeId: "vol-drift",
            displayName: "   ",
            configuredPath: "/Volumes/Media",
            activePath: "/Volumes/Media-1",
            kind: "network"
        )
        XCTAssertEqual(driftedUnnamed.resolvedDisplayName, "Media-1")
        XCTAssertEqual(VolumeBannerResolver.displayName(for: driftedUnnamed), driftedUnnamed.resolvedDisplayName)
        XCTAssertEqual(driftedUnnamed.symbolName, "externaldrive.connected.to.line.below")

        let onlineZ = makeVolumeStatus(volumeId: "z", displayName: "Zeta", state: .online)
        let onlineA = makeVolumeStatus(volumeId: "a", displayName: "Alpha", state: .online)
        let offlineA = makeVolumeStatus(volumeId: "o", displayName: "AAAOffline", state: .offline, entryCount: 5)
        let pendingEmpty = makeVolumeStatus(volumeId: "p", displayName: "AAAPending", state: .needsConfirmation, entryCount: 0)

        let sorted = [pendingEmpty, offlineA, onlineZ, onlineA].sorted(by: FfiVolumeStatus.compareCanonical)
        XCTAssertEqual(sorted.map(\.volumeId), ["a", "z", "o", "p"])
    }

    func testCoreLayerHasNoUpwardPreferencesDependency() throws {
        let coreSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii/Core")
        XCTAssertFalse(coreSource.contains("SettingsPathStatusResolver"), "Core 层不得反向依赖 Preferences/SettingsPathStatusResolver")
        XCTAssertFalse(coreSource.contains("PreferencesPathNormalizer"), "Core 层不得反向依赖 Preferences/PreferencesPathNormalizer")
    }
}
