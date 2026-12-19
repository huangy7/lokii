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
        XCTAssertEqual(outcome.failures.first?.name, "b-fail.txt")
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
                    XCTAssertEqual(outcome.failures.first?.name, failingTarget.name)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
        }
    }

    func testTrashUnsupportedErrorAndFallbackEligibility() {
        let cocoaUnsupported = NSError(domain: NSCocoaErrorDomain, code: NSFeatureUnsupportedError)
        let posixEnotsup = NSError(domain: NSPOSIXErrorDomain, code: Int(ENOTSUP))
        let posixEopnotsupp = NSError(domain: NSPOSIXErrorDomain, code: Int(EOPNOTSUPP))
        let posixExdev = NSError(domain: NSPOSIXErrorDomain, code: Int(EXDEV))
        let osUnimp = NSError(domain: NSOSStatusErrorDomain, code: -4)
        let osFsUnsupported = NSError(domain: NSOSStatusErrorDomain, code: -1407)
        let wrappedUnsupported = NSError(
            domain: NSCocoaErrorDomain,
            code: NSFileWriteUnknownError,
            userInfo: [NSUnderlyingErrorKey: posixEnotsup]
        )
        let localPermissionDenied = NSError(domain: NSCocoaErrorDomain, code: NSFileWriteNoPermissionError)

        XCTAssertTrue(SafeTrashService.isTrashUnsupportedError(cocoaUnsupported))
        XCTAssertTrue(SafeTrashService.isTrashUnsupportedError(posixEnotsup))
        XCTAssertTrue(SafeTrashService.isTrashUnsupportedError(posixEopnotsupp))
        XCTAssertTrue(SafeTrashService.isTrashUnsupportedError(posixExdev))
        XCTAssertTrue(SafeTrashService.isTrashUnsupportedError(osUnimp))
        XCTAssertTrue(SafeTrashService.isTrashUnsupportedError(osFsUnsupported))
        XCTAssertTrue(SafeTrashService.isTrashUnsupportedError(wrappedUnsupported))
        XCTAssertFalse(SafeTrashService.isTrashUnsupportedError(localPermissionDenied))

        let networkFailure = SafeTrashFailure(
            target: SafeTrashTarget(path: "/Volumes/NAS/share/a.txt", name: "a.txt"),
            error: localPermissionDenied
        )
        let localFailure = SafeTrashFailure(
            target: SafeTrashTarget(path: "/Users/demo/locked.txt", name: "locked.txt"),
            error: localPermissionDenied
        )
        let localUnsupportedFailure = SafeTrashFailure(
            target: SafeTrashTarget(path: "/Users/demo/special.txt", name: "special.txt"),
            error: cocoaUnsupported
        )

        XCTAssertTrue(SafeTrashService.canOfferPermanentDeleteFallback(for: networkFailure))
        XCTAssertFalse(SafeTrashService.canOfferPermanentDeleteFallback(for: localFailure))
        XCTAssertTrue(SafeTrashService.canOfferPermanentDeleteFallback(for: localUnsupportedFailure))
    }

    func testPerformPermanentDeleteRemovesFilesHealsMissingAndCollectsFailures() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("lokii-permdelete-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let fileA = tempDir.appendingPathComponent("a.txt")
        let fileB = tempDir.appendingPathComponent("b-fail.txt")
        let fileMissing = tempDir.appendingPathComponent("c-missing.txt")
        let fileD = tempDir.appendingPathComponent("d.txt")

        try Data("a".utf8).write(to: fileA)
        try Data("b".utf8).write(to: fileB)
        try Data("d".utf8).write(to: fileD)

        let targets = [
            SafeTrashTarget(path: fileA.path, name: "a.txt"),
            SafeTrashTarget(path: fileB.path, name: "b-fail.txt"),
            SafeTrashTarget(path: fileMissing.path, name: "c-missing.txt"),
            SafeTrashTarget(path: fileD.path, name: "d.txt"),
        ]

        let outcome = SafeTrashService.performPermanentDelete(targets) { url in
            if url.path == fileB.path {
                throw NSError(
                    domain: NSCocoaErrorDomain,
                    code: NSFileWriteNoPermissionError,
                    userInfo: [NSLocalizedDescriptionKey: "Mock permission denied"]
                )
            }
            try SafeTrashService.defaultRemoveItem(at: url)
        }

        XCTAssertEqual(outcome.trashedPaths, Set([fileA.path, fileMissing.path, fileD.path]))
        XCTAssertEqual(outcome.failures.count, 1)
        XCTAssertEqual(outcome.failures.first?.name, "b-fail.txt")
        XCTAssertEqual(outcome.failures.first?.path, fileB.path)
        XCTAssertFalse(FileManager.default.fileExists(atPath: fileA.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: fileB.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: fileD.path))
    }

    @MainActor
    func testExecutePermanentDeleteBatchAlwaysConfirmsAndHandlesCancel() {
        let singleTarget = [SafeTrashTarget(path: "/Volumes/NAS/one.txt", name: "one.txt")]

        // 1) 即便仅有 1 项也强制触发确认弹窗；用户取消时不调用 removeHandler
        do {
            let recorder = LockedTrashRecorder()
            var confirmCalls = 0
            var preflightCompleted = false
            let exp = expectation(description: "perm-delete-cancel")

            SafeTrashService.executePermanentDeleteBatch(
                targets: singleTarget,
                in: nil,
                datalessCounter: { _ in 1 },
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                confirmPermanentDelete: { targets, datalessCount, completion in
                    XCTAssertTrue(preflightCompleted)
                    XCTAssertEqual(targets, singleTarget)
                    XCTAssertEqual(datalessCount, 1)
                    confirmCalls += 1
                    completion(false)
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
            XCTAssertEqual(confirmCalls, 1)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
        }

        // 2) 用户确认后执行删除
        do {
            let recorder = LockedTrashRecorder()
            var confirmCalls = 0
            let exp = expectation(description: "perm-delete-confirm")

            SafeTrashService.executePermanentDeleteBatch(
                targets: singleTarget,
                in: nil,
                datalessCounter: { _ in 0 },
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                confirmPermanentDelete: { _, _, completion in
                    confirmCalls += 1
                    completion(true)
                },
                completion: { outcome in
                    XCTAssertEqual(outcome.trashedPaths, Set(singleTarget.map(\.path)))
                    XCTAssertTrue(outcome.failures.isEmpty)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(confirmCalls, 1)
            XCTAssertEqual(recorder.recordedPaths, singleTarget.map(\.path))
        }

        // 3) 无宿主窗口且无自定义确认回调时保守取消，绝不静默删盘
        do {
            let recorder = LockedTrashRecorder()
            let exp = expectation(description: "perm-delete-no-window-guard")

            SafeTrashService.executePermanentDeleteBatch(
                targets: singleTarget,
                in: nil,
                datalessCounter: { _ in 0 },
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                completion: { outcome in
                    XCTAssertTrue(outcome.trashedPaths.isEmpty)
                    XCTAssertTrue(outcome.failures.isEmpty)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
        }
    }

    @MainActor
    func testHandleTrashFailuresFallbackAndNonFallbackPaths() {
        let remoteTarget = SafeTrashTarget(path: "/Volumes/NAS/share/remote.bin", name: "remote.bin")
        let localTarget = SafeTrashTarget(path: "/Users/demo/local-locked.txt", name: "local-locked.txt")

        let failures = [
            SafeTrashFailure(
                target: remoteTarget,
                error: NSError(domain: NSCocoaErrorDomain, code: NSFeatureUnsupportedError)
            ),
            SafeTrashFailure(
                target: localTarget,
                error: NSError(domain: NSCocoaErrorDomain, code: NSFileWriteNoPermissionError)
            ),
        ]

        // 1) 取消回退：仅收集可回退目标，取消时不调用 removeHandler
        do {
            let recorder = LockedTrashRecorder()
            var capturedFallbackTargets: [SafeTrashTarget] = []
            var completionCalled = false

            SafeTrashService.handleTrashFailures(
                failures,
                in: nil,
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                confirmFallback: { receivedFailures, fallbackTargets, proceed in
                    XCTAssertEqual(receivedFailures.count, 2)
                    capturedFallbackTargets = fallbackTargets
                    proceed(false)
                },
                onPermanentDeleteCompleted: { _ in
                    completionCalled = true
                }
            )

            XCTAssertEqual(capturedFallbackTargets, [remoteTarget])
            XCTAssertFalse(completionCalled)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
        }

        // 2) 确认回退：仅对可回退目标执行永久删除
        do {
            let recorder = LockedTrashRecorder()
            let exp = expectation(description: "fallback-delete-confirm")

            SafeTrashService.handleTrashFailures(
                failures,
                in: nil,
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                confirmFallback: { _, _, proceed in
                    proceed(true)
                },
                onPermanentDeleteCompleted: { outcome in
                    XCTAssertEqual(outcome.trashedPaths, Set([remoteTarget.path]))
                    XCTAssertTrue(outcome.failures.isEmpty)
                    exp.fulfill()
                }
            )

            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(recorder.recordedPaths, [remoteTarget.path])
        }

        // 3) 仅本地不可回退错误：不触发 confirmFallback
        do {
            let recorder = LockedTrashRecorder()
            var fallbackPrompted = false

            SafeTrashService.handleTrashFailures(
                [failures[1]],
                in: nil,
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                confirmFallback: { _, _, proceed in
                    fallbackPrompted = true
                    proceed(true)
                }
            )

            XCTAssertFalse(fallbackPrompted)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
        }
    }

    @MainActor
    func testPermanentDeleteAndFallbackAlertsBindReturnAndEscapeKeys() throws {
        let hostWindow = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 220),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        hostWindow.isReleasedWhenClosed = false
        hostWindow.orderBack(nil)
        defer { hostWindow.close() }

        let target = SafeTrashTarget(path: "/Volumes/WorkNAS/sample.bin", name: "sample.bin")
        let returnEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "\r",
            charactersIgnoringModifiers: "\r",
            isARepeat: false,
            keyCode: 36
        ))
        let escapeEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "\u{1b}",
            charactersIgnoringModifiers: "\u{1b}",
            isARepeat: false,
            keyCode: 53
        ))

        // 1) 直接永久删除确认表单：验证破坏性主按钮、回车确认与 Esc 取消
        do {
            var confirmResult: Bool?
            SafeTrashService.presentPermanentDeleteConfirmation(
                targets: [target],
                datalessCount: 0,
                in: hostWindow
            ) { confirmed in
                confirmResult = confirmed
            }

            let sheet = try XCTUnwrap(hostWindow.attachedSheet)
            XCTAssertTrue(sheet.performKeyEquivalent(with: returnEvent))
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05))
            XCTAssertEqual(confirmResult, true)
        }

        do {
            var confirmResult: Bool?
            SafeTrashService.presentPermanentDeleteConfirmation(
                targets: [target],
                datalessCount: 1,
                in: hostWindow
            ) { confirmed in
                confirmResult = confirmed
            }

            let sheet = try XCTUnwrap(hostWindow.attachedSheet)
            XCTAssertTrue(sheet.performKeyEquivalent(with: escapeEvent))
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05))
            XCTAssertEqual(confirmResult, false)
        }

        // 2) 网络卷移入废纸篓失败回退删除弹窗：回车触发永久删除，Esc 取消
        let failure = SafeTrashFailure(
            target: target,
            error: NSError(domain: NSCocoaErrorDomain, code: NSFeatureUnsupportedError)
        )
        do {
            let recorder = LockedTrashRecorder()
            let exp = expectation(description: "fallback-sheet-return")

            SafeTrashService.handleTrashFailures(
                [failure],
                in: hostWindow,
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                onPermanentDeleteCompleted: { outcome in
                    XCTAssertEqual(outcome.trashedPaths, Set([target.path]))
                    exp.fulfill()
                }
            )

            let sheet = try XCTUnwrap(hostWindow.attachedSheet)
            XCTAssertTrue(sheet.performKeyEquivalent(with: returnEvent))
            wait(for: [exp], timeout: 2.0)
            XCTAssertEqual(recorder.recordedPaths, [target.path])
        }

        do {
            let recorder = LockedTrashRecorder()
            var completed = false

            SafeTrashService.handleTrashFailures(
                [failure],
                in: hostWindow,
                removeHandler: { url in _ = try recorder.recordOnly(url) },
                onPermanentDeleteCompleted: { _ in
                    completed = true
                }
            )

            let sheet = try XCTUnwrap(hostWindow.attachedSheet)
            XCTAssertTrue(sheet.performKeyEquivalent(with: escapeEvent))
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05))
            XCTAssertFalse(completed)
            XCTAssertTrue(recorder.recordedPaths.isEmpty)
        }

        // 校验弹窗构造方法自身配置的按钮破坏性标记与标题
        let deleteAlert = SafeTrashService.makePermanentDeleteAlert(targets: [target], datalessCount: 1)
        XCTAssertTrue(deleteAlert.buttons.first?.hasDestructiveAction == true)
        XCTAssertTrue(deleteAlert.informativeText.contains(String(format: L("search.delete.datalessWarning"), 1)))

        let fallbackAlert = SafeTrashService.makeTrashFailureFallbackAlert(
            failures: [failure],
            fallbackTargets: [target]
        )
        XCTAssertEqual(fallbackAlert.messageText, L("search.trash.failedTitle"))
        XCTAssertTrue(fallbackAlert.buttons.first?.hasDestructiveAction == true)
    }

    func testFormatFailureDetailsTruncatesLongLists() {
        let failures = (1...10).map { idx in
            SafeTrashFailure(
                target: SafeTrashTarget(path: "/Volumes/NAS/file-\(idx).txt", name: "file-\(idx).txt"),
                error: NSError(
                    domain: NSCocoaErrorDomain,
                    code: NSFeatureUnsupportedError,
                    userInfo: [NSLocalizedDescriptionKey: "Not supported"]
                )
            )
        }

        let formatted = SafeTrashService.formatFailureDetails(failures)
        XCTAssertTrue(formatted.contains("file-1.txt"))
        XCTAssertTrue(formatted.contains("file-8.txt"))
        XCTAssertFalse(formatted.contains("file-9.txt"))
        XCTAssertTrue(formatted.contains(String(format: L("search.trash.moreErrors"), 2)))
    }
}
