import Foundation
import XCTest
@testable import LokiiAppLib

enum TestFixture {
    /// 基于编译期 `#filePath` 定位仓库根目录，避免依赖测试执行时的工作目录。
    static let repoRoot: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent() // LokiiTests
        .deletingLastPathComponent() // Tests
        .deletingLastPathComponent() // Lokii
        .deletingLastPathComponent() // repo root

    static func repoFileURL(_ relativePath: String) -> URL {
        repoRoot.appendingPathComponent(relativePath)
    }

    static func readRepoFile(
        _ relativePath: String,
        file: StaticString = #filePath,
        line: UInt = #line
    ) throws -> String {
        let url = repoFileURL(relativePath)
        XCTAssertTrue(
            FileManager.default.fileExists(atPath: url.path),
            "找不到仓库文件 \(relativePath)",
            file: file,
            line: line
        )
        return try String(contentsOf: url, encoding: .utf8)
    }

    static func readRepoFiles(
        _ relativePaths: [String],
        file: StaticString = #filePath,
        line: UInt = #line
    ) throws -> String {
        try relativePaths
            .map { try readRepoFile($0, file: file, line: line) }
            .joined(separator: "\n")
    }

    static func repoSwiftFilePaths(
        inDirectory relativeDirectory: String,
        excluding excludedFilenames: Set<String> = [],
        file: StaticString = #filePath,
        line: UInt = #line
    ) throws -> [String] {
        let dirURL = repoFileURL(relativeDirectory)
        var isDir: ObjCBool = false
        let exists = FileManager.default.fileExists(atPath: dirURL.path, isDirectory: &isDir)
        XCTAssertTrue(
            exists && isDir.boolValue,
            "找不到源码目录 \(relativeDirectory)",
            file: file,
            line: line
        )
        let entries = try FileManager.default.contentsOfDirectory(atPath: dirURL.path)
            .filter { $0.hasSuffix(".swift") && !excludedFilenames.contains($0) }
            .sorted()
        XCTAssertFalse(
            entries.isEmpty,
            "目录 \(relativeDirectory) 下未找到任何 .swift 文件",
            file: file,
            line: line
        )
        return entries.map { "\(relativeDirectory)/\($0)" }
    }

    static func readRepoSwiftFiles(
        inDirectory relativeDirectory: String,
        excluding excludedFilenames: Set<String> = [],
        file: StaticString = #filePath,
        line: UInt = #line
    ) throws -> String {
        let paths = try repoSwiftFilePaths(
            inDirectory: relativeDirectory,
            excluding: excludedFilenames,
            file: file,
            line: line
        )
        return try readRepoFiles(paths, file: file, line: line)
    }

    static func searchResult(
        name: String,
        path: String,
        extension ext: String = "",
        isDir: Bool = false,
        size: UInt64 = 0,
        created: UInt64 = 0,
        modified: UInt64 = 0,
        score: Double = 0,
        matchPositions: [FfiMatchRange] = [],
        parentMatchPositions: [FfiMatchRange] = [],
        searchMode: FfiSearchMode = .auto,
        isOffline: Bool = false,
        volumeName: String? = nil,
        displayName: String? = nil,
        displayMatchPositions: [FfiMatchRange] = []
    ) -> FfiSearchResult {
        FfiSearchResult(
            name: name,
            path: path,
            isDir: isDir,
            size: size,
            modified: modified,
            created: created,
            extension: ext,
            score: score,
            matchPositions: matchPositions,
            parentMatchPositions: parentMatchPositions,
            searchMode: searchMode,
            isOffline: isOffline,
            volumeName: volumeName,
            displayName: displayName,
            displayMatchPositions: displayMatchPositions
        )
    }

    static func volumeStatus(
        volumeId: String = "vol-1",
        configuredPath: String,
        activePath: String? = nil,
        displayName: String = "Disk",
        kind: String = "network",
        state: FfiVolumeState,
        entryCount: UInt64 = 0,
        lastSyncAt: UInt64? = nil,
        isRemounted: Bool = false,
        hasCache: Bool = false,
        confirmReason: FfiVolumeConfirmReason? = nil,
        scannedCount: UInt64 = 0,
        supportsPersistentJournal: Bool = true,
        updateMode: FfiVolumeUpdateMode = .live,
        networkLiveWatchState: FfiNetworkLiveWatchState = .disabled,
        mountUrl: String? = nil
    ) -> FfiVolumeStatus {
        FfiVolumeStatus(
            volumeId: volumeId,
            configuredPath: configuredPath,
            activePath: activePath,
            displayName: displayName,
            kind: kind,
            state: state,
            entryCount: entryCount,
            lastSyncAt: lastSyncAt,
            isRemounted: isRemounted,
            hasCache: hasCache,
            confirmReason: confirmReason,
            scannedCount: scannedCount,
            supportsPersistentJournal: supportsPersistentJournal,
            updateMode: updateMode,
            networkLiveWatchState: networkLiveWatchState,
            mountUrl: mountUrl
        )
    }
}
