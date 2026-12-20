import XCTest
@testable import LokiiAppLib

/// 索引状态机表驱动测试：事件序列 → 阶段与界面副作用
final class IndexStatusMachineTests: XCTestCase {
    private func run(_ events: [IndexEvent], from start: IndexStatusMachine = IndexStatusMachine()) -> (IndexStatusMachine, [IndexStatusEffect]) {
        var machine = start
        let effects = events.flatMap { machine.apply($0) }
        return (machine, effects)
    }

    private var idle: IndexStatusMachine {
        run([.startupMode(isColdStart: false), .ready(total: 1, source: .initialize)]).0
    }

    func testColdStartShowsOverlayProgressAndFinishesFromOverlay() {
        let (machine, effects) = run([
            .startupMode(isColdStart: true),
            .progress(scanned: 10, source: .initialize),
            .ready(total: 99, source: .initialize),
        ])
        XCTAssertEqual(machine.phase, .idle)
        XCTAssertEqual(effects, [
            .startup(isColdStart: true),
            .progress(scanned: 10, isColdStartScan: true),
            .totalChanged(99),
            .finished(fromColdStart: true),
        ])
    }

    func testHotStartIgnoresInitializeProgressAndFinishesInline() {
        let (machine, effects) = run([
            .startupMode(isColdStart: false),
            .progress(scanned: 10, source: .initialize),
            .ready(total: 5, source: .initialize),
        ])
        XCTAssertEqual(machine.phase, .idle)
        XCTAssertEqual(effects, [.startup(isColdStart: false), .totalChanged(5), .finished(fromColdStart: false)])
    }

    func testConcurrentRebuildReadyDoesNotEndInitialization() {
        let (machine, effects) = run([
            .startupMode(isColdStart: true),
            .progress(scanned: 3, source: .rebuild),
            .ready(total: 7, source: .rebuild),
        ])
        XCTAssertEqual(machine.phase, .initializing)
        XCTAssertEqual(effects, [.startup(isColdStart: true), .totalChanged(7)])
    }

    func testExternalRebuildEntersRebuildingAndIgnoresInitializeReady() {
        let (machine, effects) = run([
            .progress(scanned: 4, source: .rebuild),
            .ready(total: 8, source: .initialize),
        ], from: idle)
        XCTAssertEqual(machine.phase, .rebuilding)
        XCTAssertEqual(effects, [.rebuildStarted, .progress(scanned: 4, isColdStartScan: false), .totalChanged(8)])

        let (done, finish) = run([.ready(total: 9, source: .rebuild)], from: machine)
        XCTAssertEqual(done.phase, .idle)
        XCTAssertEqual(finish, [.totalChanged(9), .finished(fromColdStart: false)])
    }

    func testAbortedRebuildEndsRebuildingLikeCompletion() {
        var machine = idle
        XCTAssertEqual(machine.beginRebuild(), [.rebuildStarted])
        XCTAssertEqual(machine.beginRebuild(), [], "重建中不得重复发起")
        let (done, effects) = run([.rebuildAborted(total: 3)], from: machine)
        XCTAssertEqual(done.phase, .idle)
        XCTAssertEqual(effects, [.totalChanged(3), .finished(fromColdStart: false)])
    }

    func testRebuildErrorOnlyEndsMatchingRebuild() {
        var machine = idle
        _ = machine.beginRebuild()
        let (still, ignored) = run([.watcherError(message: "x", source: .initialize)], from: machine)
        XCTAssertEqual(still.phase, .rebuilding)
        XCTAssertEqual(ignored, [])

        let (done, effects) = run([.watcherError(message: "boom", source: .rebuild)], from: machine)
        XCTAssertEqual(done.phase, .idle)
        XCTAssertEqual(effects, [.rebuildFailed(message: "boom")])
    }

    func testIdleRebuildReadyOnlyRefreshesResults() {
        let (machine, effects) = run([.ready(total: 2, source: .rebuild)], from: idle)
        XCTAssertEqual(machine.phase, .idle)
        XCTAssertEqual(effects, [.totalChanged(2), .refreshResults])
    }

    func testInitializationFailureIsTerminal() {
        let (machine, effects) = run([
            .initializationFailed(message: "disk"),
            .startupMode(isColdStart: true),
            .ready(total: 1, source: .initialize),
            .updated(total: 2),
        ])
        XCTAssertEqual(machine.phase, .failed)
        XCTAssertEqual(effects, [.initializationFailed(message: "disk")])
        var failed = machine
        XCTAssertEqual(failed.beginRebuild(), [])
    }

    func testModelMirrorsPhaseBeforeEffectsArePublished() {
        let model = IndexStatusModel()
        var observedPhases: [IndexPhase] = []
        let token = model.effects.sink { _ in observedPhases.append(model.phase) }
        defer { token.cancel() }
        model.send(.startupMode(isColdStart: false))
        model.send(.ready(total: 1, source: .initialize))
        XCTAssertEqual(model.phase, .idle)
        XCTAssertEqual(observedPhases.last, .idle, "副作用渲染时阶段已切换，刷新结果不会被旧阶段拦截")
        XCTAssertTrue(model.beginRebuild())
        XCTAssertTrue(model.isRebuilding)
        XCTAssertTrue(model.isBusy)
    }

    func testModelTracksAndResetsRebuildScannedCount() {
        let model = IndexStatusModel()
        model.send(.startupMode(isColdStart: true))
        model.send(.progress(scanned: 55, source: .initialize))
        XCTAssertEqual(model.rebuildScannedCount, 0, "冷启动初始化计数不计入重建计数")

        model.send(.ready(total: 55, source: .initialize))
        XCTAssertEqual(model.rebuildScannedCount, 0)

        // 外部发起重建：progress 更新计数，ready 归零
        model.send(.progress(scanned: 1200, source: .rebuild))
        XCTAssertEqual(model.phase, .rebuilding)
        XCTAssertEqual(model.rebuildScannedCount, 1200)
        model.send(.ready(total: 1500, source: .rebuild))
        XCTAssertEqual(model.phase, .idle)
        XCTAssertEqual(model.rebuildScannedCount, 0)

        // 本端发起重建后被中止或失败均归零
        XCTAssertTrue(model.beginRebuild())
        model.send(.progress(scanned: 800, source: .rebuild))
        XCTAssertEqual(model.rebuildScannedCount, 800)
        model.send(.rebuildAborted(total: 1500))
        XCTAssertEqual(model.rebuildScannedCount, 0)

        XCTAssertTrue(model.beginRebuild())
        model.send(.progress(scanned: 300, source: .rebuild))
        XCTAssertEqual(model.rebuildScannedCount, 300)
        model.send(.watcherError(message: "failed", source: .rebuild))
        XCTAssertEqual(model.rebuildScannedCount, 0)
    }
}
