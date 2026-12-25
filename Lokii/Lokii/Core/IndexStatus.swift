import Combine
import Foundation

/// 索引事件来源：首次初始化，或手动重建 / watcher 运行期全量对账（二者共用进度与完成刷表语义）
enum IndexEventSource: Equatable {
    case initialize
    case rebuild
}

/// Rust 核心回传的索引生命周期事件（类型化，取代以字符串键传递的通知字典）
enum IndexEvent: Equatable {
    case startupMode(isColdStart: Bool)
    case progress(scanned: UInt64, source: IndexEventSource)
    case ready(total: UInt64, source: IndexEventSource)
    /// 重建因并发扫描冲突或扫描失败提前返回：与完成同样结束重建阶段，但可与成功完成区分
    case rebuildAborted(total: UInt64)
    case updated(total: UInt64)
    case watcherError(message: String, source: IndexEventSource)
    case initializationFailed(message: String)
}

enum IndexPhase: Equatable {
    case idle
    case initializing
    case rebuilding
    case failed
}

/// 状态转移产生的界面副作用，由各视窗按自身形态渲染
enum IndexStatusEffect: Equatable {
    /// 启动模式已确定：冷启动呈现全窗建库遮罩，热启动呈现加载文案
    case startup(isColdStart: Bool)
    /// 进入重建阶段（本端手动发起或外部入口发起）
    case rebuildStarted
    /// 当前阶段的扫描进度；`isColdStartScan` 为真时同步更新冷启动遮罩计数
    case progress(scanned: UInt64, isColdStartScan: Bool)
    case totalChanged(UInt64)
    /// 当前阶段结束；`fromColdStart` 区分收起全窗遮罩还是内联进度
    case finished(fromColdStart: Bool)
    /// 空闲期外部重建已完成：仅需刷新当前结果
    case refreshResults
    case rebuildFailed(message: String)
    case initializationFailed(message: String)
}

/// 索引生命周期状态机：并发的 initialize / rebuild 事件只能结束与自身同源的阶段，
/// 其余仅刷新计数。纯值类型，便于以事件序列表驱动测试。
struct IndexStatusMachine: Equatable {
    private(set) var phase: IndexPhase = .initializing
    /// 启动模式确定前默认为冷启动，保证遮罩不会被提前跳过
    private(set) var isColdStart = true

    /// 本端发起重建：仅空闲时允许
    mutating func beginRebuild() -> [IndexStatusEffect] {
        guard phase == .idle else { return [] }
        phase = .rebuilding
        return [.rebuildStarted]
    }

    mutating func apply(_ event: IndexEvent) -> [IndexStatusEffect] {
        if case let .initializationFailed(message) = event {
            phase = .failed
            return [.initializationFailed(message: message)]
        }
        guard phase != .failed else { return [] }

        switch event {
        case let .startupMode(cold):
            isColdStart = cold
            return [.startup(isColdStart: cold)]

        case let .progress(scanned, source):
            var effects: [IndexStatusEffect] = []
            if phase == .idle && source == .rebuild {
                phase = .rebuilding
                effects.append(.rebuildStarted)
            }
            guard phase != .idle else { return effects }
            if phase == .initializing && (!isColdStart || source == .rebuild) { return effects }
            if phase == .rebuilding && source != .rebuild { return effects }
            effects.append(.progress(scanned: scanned, isColdStartScan: isColdStart && phase == .initializing))
            return effects

        case let .ready(total, source):
            return finish(total: total, source: source)

        case let .rebuildAborted(total):
            return finish(total: total, source: .rebuild)

        case let .updated(total):
            return [.totalChanged(total)]

        case let .watcherError(message, source):
            guard phase == .rebuilding, source == .rebuild else { return [] }
            phase = .idle
            return [.rebuildFailed(message: message)]

        case .initializationFailed:
            return []
        }
    }

    private mutating func finish(total: UInt64, source: IndexEventSource) -> [IndexStatusEffect] {
        var effects: [IndexStatusEffect] = [.totalChanged(total)]
        switch phase {
        case .idle:
            if source == .rebuild { effects.append(.refreshResults) }
            return effects
        case .initializing where source == .rebuild,
             .rebuilding where source != .rebuild:
            return effects
        default:
            effects.append(.finished(fromColdStart: phase == .initializing && isColdStart))
            phase = .idle
            return effects
        }
    }
}

/// 每个检索引擎持有一份索引状态：主视窗、悬浮搜索条与偏好设置都订阅同一份状态与副作用流，
/// 不再各自从通知里推导，因此对「是否正在重建」等判断永远一致。主线程访问。
final class IndexStatusModel: ObservableObject {
    @Published private(set) var phase: IndexPhase = .initializing
    @Published private(set) var rebuildScannedCount: UInt64 = 0
    private(set) var hasStarted = false
    private var machine = IndexStatusMachine()
    private let effectSubject = PassthroughSubject<IndexStatusEffect, Never>()

    var effects: AnyPublisher<IndexStatusEffect, Never> { effectSubject.eraseToAnyPublisher() }
    var isColdStart: Bool { machine.isColdStart }
    var isRebuilding: Bool { phase == .rebuilding }
    /// 后台正在建库、重建或对账（悬浮条索引指示器）
    var isBusy: Bool { phase == .initializing || phase == .rebuilding }

    func send(_ event: IndexEvent) {
        switch event {
        case .startupMode, .progress, .ready:
            hasStarted = true
        case .rebuildAborted, .updated, .watcherError, .initializationFailed:
            break
        }
        publish(machine.apply(event))
    }

    @discardableResult
    func beginRebuild() -> Bool {
        let effects = machine.beginRebuild()
        publish(effects)
        return !effects.isEmpty
    }

    private func publish(_ effects: [IndexStatusEffect]) {
        if phase != machine.phase { phase = machine.phase }
        var nextCount = rebuildScannedCount
        for effect in effects {
            switch effect {
            case .rebuildStarted, .finished, .rebuildFailed, .initializationFailed:
                nextCount = 0
            case let .progress(scanned, isColdStartScan) where !isColdStartScan && machine.phase == .rebuilding:
                nextCount = scanned
            case .startup, .progress, .totalChanged, .refreshResults:
                break
            }
        }
        if rebuildScannedCount != nextCount {
            rebuildScannedCount = nextCount
        }
        effects.forEach(effectSubject.send)
    }
}
