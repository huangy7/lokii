import Cocoa
import XCTest
@testable import LokiiAppLib

final class SafeTrashServiceTests: XCTestCase {
    private final class LockedTrashRecorder: @unchecked Sendable {
        private let lock = NSLock()
        private var urls: [URL] = []
        private var failingPaths: Set<String>

        init(failingPaths: Set<String> = []) {
            self.failingPaths = failingPaths
        }

        func recordAndTrash(_ url: URL) throws -> URL {
            lock.lock()
            urls.append(url)
            let shouldFail = failingPaths.contains(url.path)
            lock.unlock()

            if shouldFail {
                throw NSError(
                    domain: NSCocoaErrorDomain,
                    code: NSFileWriteNoPermissionError,
                    userInfo: [NSLocalizedDescriptionKey: "Mock permission denied"]
                )
            }
            return try SafeTrashService.defaultTrashItem(at: url)
        }

        func recordOnly(_ url: URL) throws -> URL {
            lock.lock()
            urls.append(url)
            lock.unlock()
            return url
        }

        var recordedPaths: [String] {
            lock.lock()
            defer { lock.unlock() }
            return urls.map(\.path)
        }
    }

    func testIsCloudDatalessFileSafeOnLocalDirAndMissing() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("lokii-safetrash-dataless-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let localFile = tempDir.appendingPathComponent("local.txt")
        try Data("hello".utf8).write(to: localFile)

        XCTAssertFalse(SafeTrashService.isCloudDatalessFile(atPath: localFile.path))
        XCTAssertFalse(SafeTrashService.isCloudDatalessFile(atPath: tempDir.path))
        XCTAssertFalse(SafeTrashService.isCloudDatalessFile(atPath: tempDir.appendingPathComponent("missing.txt").path))
    }

    func testCountDatalessFiles() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("lokii-safetrash-count-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let localFile = tempDir.appendingPathComponent("local.bin")
        try Data("ok".utf8).write(to: localFile)

        let targets = [
            SafeTrashTarget(path: "/cloud/placeholder-a.pdf", name: "placeholder-a.pdf", isDir: false),
            SafeTrashTarget(path: "/cloud/folder-flagged", name: "folder-flagged", isDir: true),
            SafeTrashTarget(path: localFile.path, name: "local.bin", isDir: false),
            SafeTrashTarget(path: "/cloud/placeholder-b.mov", name: "placeholder-b.mov", isDir: false),
        ]

        // 仅统计非目录的云端占位文件，目录即使路径命中检测条件也应跳过
        let mockedCount = SafeTrashService.countDatalessFiles(targets) { path in
            path.hasPrefix("/cloud/")
        }
        XCTAssertEqual(mockedCount, 2)

        // 默认 lstat(2) 检测在真实本地路径、目录与不存在路径上均返回 0
        let realTargets = [
            SafeTrashTarget(path: localFile.path, name: "local.bin", isDir: false),
            SafeTrashTarget(path: tempDir.path, name: tempDir.lastPathComponent, isDir: true),
            SafeTrashTarget(path: tempDir.appendingPathComponent("absent.bin").path, name: "absent.bin", isDir: false),
        ]
        XCTAssertEqual(SafeTrashService.countDatalessFiles(realTargets), 0)
    }

    func testPerformMoveToTrashTreatsMissingFilesAsTrashedAndCollectsFailures() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("lokii-safetrash-batch-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let fileA = tempDir.appendingPathComponent("a.txt")
        let fileB = tempDir.appendingPathComponent("b-fail.txt")
        let fileMissing = tempDir.appendingPathComponent("c-missing.txt")
        let fileD = tempDir.appendingPathComponent("d.txt")

        try Data("a".utf8).write(to: fileA)
        try Data("b".utf8).write(to: fileB)
        try Data("d".utf8).write(to: fileD)

        var trashedCopyURLs: [URL] = []
        defer {
            for url in trashedCopyURLs {
                try? FileManager.default.removeItem(at: url)
            }
        }

        let recorder = LockedTrashRecorder(failingPaths: [fileB.path])
        let targets = [
            SafeTrashTarget(path: fileA.path, name: "a.txt"),
            SafeTrashTarget(path: fileB.path, name: "b-fail.txt"),
            SafeTrashTarget(path: fileMissing.path, name: "c-missing.txt"),
            SafeTrashTarget(path: fileD.path, name: "d.txt"),
        ]

        let outcome = SafeTrashService.performMoveToTrash(targets) { url in
            let resulting = try recorder.recordAndTrash(url)
            if resulting.path != url.path {
                trashedCopyURLs.append(resulting)
            }
            return resulting
        }

        XCTAssertEqual(recorder.recordedPaths.count, 4)
        XCTAssertEqual(
            outcome.trashedPaths,
            Set([fileA.path, fileMissing.path, fileD.path])
        )
        XCTAssertEqual(outcome.failures.count, 1)
        XCTAssertEqual(outcome.failures.first?.0, "b-fail.txt")
        XCTAssertFalse(FileManager.default.fileExists(atPath: fileA.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: fileB.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: fileD.path))
    }

    @MainActor
    func testExecuteTrashBatchRunsPreflightAndConfirmationPaths() {
        let twoTargets = [
            SafeTrashTarget(path: "/tmp/one.txt", name: "one.txt"),
            SafeTrashTarget(path: "/tmp/two.txt", name: "two.txt"),
        ]
        let fiveTargets = (1...5).map { index in
            SafeTrashTarget(path: "/tmp/exact5-\(index).txt", name: "exact5-\(index).txt")
        }
        let sixTargets = (1...6).map { index in
            SafeTrashTarget(path: "/tmp/item-\(index).txt", name: "item-\(index).txt")
        }

        // 0) 空目标数组：立即完成预检与回调，不触发任何检测、确认或删除操作
        do {
            let recorder = LockedTrashRecorder()
            let datalessChecked = LockedTrashRecorder()
            var standardCalls = 0
            var datalessCalls = 0
            var preflightCompleted = false
            let exp = expectation(description: "empty-targets")

            SafeTrashService.executeTrashBatch(
                targets: [],
                in: nil,
                alwaysConfirmMessage: "Should not prompt for empty batch",
                datalessCounter: { _ in
                    _ = try? datalessChecked.recordOnly(URL(fileURLWithPath: "/tmp/called"))
                    return 0
                },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { _, _, completion in
                    standardCalls += 1
                    completion(true)
                },
                confirmDataless: { _, _, completion in
                    datalessCalls += 1
                    completion(true)
                },
                onPreflightCompleted: {
                    preflightCompleted = true
                },
                completion: { outcome in
                    XCTAssertTrue(outcome.trashedPaths.isEmpty)
                    XCTAssertTrue(outcome.failures.isEmpty)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertTrue(preflightCompleted)
            XCTAssertTrue(datalessChecked.recordedPaths.isEmpty)
            XCTAssertEqual(standardCalls, 0)
            XCTAssertEqual(datalessCalls, 0)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
        }

        // 1) 云端占位文件：走 dataless 确认弹窗；用户取消时跳过 trashHandler
        do {
            let recorder = LockedTrashRecorder()
            var standardCalls = 0
            var datalessCalls: [(Int, Int)] = []
            var preflightCompleted = false
            let exp = expectation(description: "dataless-cancel")
            var capturedOutcome: SafeTrashOutcome?

            SafeTrashService.executeTrashBatch(
                targets: twoTargets,
                in: nil,
                datalessCounter: { _ in 1 },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { _, _, completion in
                    standardCalls += 1
                    completion(true)
                },
                confirmDataless: { total, dataless, completion in
                    XCTAssertTrue(preflightCompleted)
                    datalessCalls.append((total, dataless))
                    completion(false)
                },
                onPreflightCompleted: {
                    preflightCompleted = true
                },
                completion: { outcome in
                    capturedOutcome = outcome
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(datalessCalls.count, 1)
            XCTAssertEqual(datalessCalls.first?.0, 2)
            XCTAssertEqual(datalessCalls.first?.1, 1)
            XCTAssertEqual(standardCalls, 0)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
            XCTAssertEqual(capturedOutcome?.trashedPaths, [])
        }

        // 2) 云端占位文件：用户确认后执行 trashHandler
        do {
            let recorder = LockedTrashRecorder()
            var standardCalls = 0
            var datalessCalls = 0
            let exp = expectation(description: "dataless-confirm")
            var capturedOutcome: SafeTrashOutcome?

            SafeTrashService.executeTrashBatch(
                targets: twoTargets,
                in: nil,
                datalessCounter: { _ in 2 },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { _, _, completion in
                    standardCalls += 1
                    completion(true)
                },
                confirmDataless: { _, _, completion in
                    datalessCalls += 1
                    completion(true)
                },
                completion: { outcome in
                    capturedOutcome = outcome
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(datalessCalls, 1)
            XCTAssertEqual(standardCalls, 0)
            XCTAssertEqual(recorder.recordedPaths, twoTargets.map(\.path))
            XCTAssertEqual(capturedOutcome?.trashedPaths, Set(twoTargets.map(\.path)))
        }

        // 3) 超过 5 项且无云端占位文件：走标准确认弹窗，取消跳过，确认执行
        do {
            let recorder = LockedTrashRecorder()
            var standardCalls: [(Int, String?)] = []
            var datalessCalls = 0
            let cancelExp = expectation(description: "gt5-cancel")

            SafeTrashService.executeTrashBatch(
                targets: sixTargets,
                in: nil,
                datalessCounter: { _ in 0 },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { count, message, completion in
                    standardCalls.append((count, message))
                    completion(false)
                },
                confirmDataless: { _, _, completion in
                    datalessCalls += 1
                    completion(true)
                },
                completion: { outcome in
                    XCTAssertTrue(outcome.trashedPaths.isEmpty)
                    cancelExp.fulfill()
                }
            )

            wait(for: [cancelExp], timeout: 2.0)
            XCTAssertEqual(standardCalls.count, 1)
            XCTAssertEqual(standardCalls.first?.0, 6)
            XCTAssertNil(standardCalls.first?.1)
            XCTAssertEqual(datalessCalls, 0)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)

            let confirmExp = expectation(description: "gt5-confirm")
            SafeTrashService.executeTrashBatch(
                targets: sixTargets,
                in: nil,
                datalessCounter: { _ in 0 },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { count, message, completion in
                    standardCalls.append((count, message))
                    completion(true)
                },
                confirmDataless: { _, _, completion in
                    datalessCalls += 1
                    completion(true)
                },
                completion: { outcome in
                    XCTAssertEqual(outcome.trashedPaths, Set(sixTargets.map(\.path)))
                    confirmExp.fulfill()
                }
            )

            wait(for: [confirmExp], timeout: 2.0)
            XCTAssertEqual(standardCalls.count, 2)
            XCTAssertEqual(datalessCalls, 0)
            XCTAssertEqual(recorder.recordedPaths.count, 6)
        }

        // 4) <= 5 项且未传 alwaysConfirmMessage：跳过确认直接移入废纸篓
        do {
            let recorder = LockedTrashRecorder()
            var standardCalls = 0
            var datalessCalls = 0
            let exp = expectation(description: "le5-no-confirm")

            SafeTrashService.executeTrashBatch(
                targets: twoTargets,
                in: nil,
                datalessCounter: { _ in 0 },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { _, _, completion in
                    standardCalls += 1
                    completion(true)
                },
                confirmDataless: { _, _, completion in
                    datalessCalls += 1
                    completion(true)
                },
                completion: { outcome in
                    XCTAssertEqual(outcome.trashedPaths, Set(twoTargets.map(\.path)))
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(standardCalls, 0)
            XCTAssertEqual(datalessCalls, 0)
            XCTAssertEqual(recorder.recordedPaths, twoTargets.map(\.path))
        }

        // 5) <= 5 项但传了 alwaysConfirmMessage：强制触发标准确认弹窗
        do {
            let recorder = LockedTrashRecorder()
            var standardCalls: [(Int, String?)] = []
            let exp = expectation(description: "le5-always-confirm")

            SafeTrashService.executeTrashBatch(
                targets: twoTargets,
                in: nil,
                alwaysConfirmMessage: "Confirm deleting duplicate copies",
                datalessCounter: { _ in 0 },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { count, message, completion in
                    standardCalls.append((count, message))
                    completion(false)
                },
                completion: { outcome in
                    XCTAssertTrue(outcome.trashedPaths.isEmpty)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(standardCalls.count, 1)
            XCTAssertEqual(standardCalls.first?.0, 2)
            XCTAssertEqual(standardCalls.first?.1, "Confirm deleting duplicate copies")
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
        }

        // 6) 恰好等于阈值 5 项且无云端占位文件与 alwaysConfirmMessage：不触发确认直接删除
        do {
            let recorder = LockedTrashRecorder()
            var standardCalls = 0
            var datalessCalls = 0
            let exp = expectation(description: "exact5-no-confirm")

            SafeTrashService.executeTrashBatch(
                targets: fiveTargets,
                in: nil,
                datalessCounter: { _ in 0 },
                trashHandler: { try recorder.recordOnly($0) },
                confirmStandard: { _, _, completion in
                    standardCalls += 1
                    completion(true)
                },
                confirmDataless: { _, _, completion in
                    datalessCalls += 1
                    completion(true)
                },
                completion: { outcome in
                    XCTAssertEqual(outcome.trashedPaths, Set(fiveTargets.map(\.path)))
                    XCTAssertTrue(outcome.failures.isEmpty)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(standardCalls, 0)
            XCTAssertEqual(datalessCalls, 0)
            XCTAssertEqual(recorder.recordedPaths, fiveTargets.map(\.path))
        }

        // 7) 失败透传：executeTrashBatch 应将部分失败项完整回传至 completion(outcome.failures)
        do {
            let failingTarget = SafeTrashTarget(path: "/tmp/fail-item.txt", name: "fail-item.txt")
            let okTarget = SafeTrashTarget(path: "/tmp/ok-item.txt", name: "ok-item.txt")
            let exp = expectation(description: "execute-failure-propagation")

            SafeTrashService.executeTrashBatch(
                targets: [failingTarget, okTarget],
                in: nil,
                datalessCounter: { _ in 0 },
                trashHandler: { url in
                    if url.path == failingTarget.path {
                        throw NSError(
                            domain: NSCocoaErrorDomain,
                            code: NSFileWriteNoPermissionError,
                            userInfo: [NSLocalizedDescriptionKey: "Mock permission denied"]
                        )
                    }
                    return url
                },
                completion: { outcome in
                    XCTAssertEqual(outcome.trashedPaths, Set([okTarget.path]))
                    XCTAssertEqual(outcome.failures.count, 1)
                    XCTAssertEqual(outcome.failures.first?.0, failingTarget.name)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
        }
    }
}
