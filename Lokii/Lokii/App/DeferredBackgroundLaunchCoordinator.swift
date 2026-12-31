import Foundation

/// 协调应用启动后的延迟初始化：将更新器激活收敛至首次用户交互展示，
/// 并在首次有效呈现落地前保护 0.3 秒完全磁盘访问权限检查不被快速关闭竞态抢跑或丢失。
final class DeferredBackgroundLaunchCoordinator {
    typealias DelayScheduler = (_ delay: TimeInterval, _ work: @escaping () -> Void) -> () -> Void

    private static let defaultDelayScheduler: DelayScheduler = { delay, work in
        let item = DispatchWorkItem(block: work)
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
        return { item.cancel() }
    }

    private let delay: TimeInterval
    private let scheduleAfter: DelayScheduler
    private let isSearchSurfaceVisible: () -> Bool
    private let onPromptFDA: () -> Void
    private let onStartUpdater: () -> Void

    private(set) var isAwaitingFirstSearch: Bool
    private(set) var hasCompletedInitialFDAPrompt = false
    private(set) var hasStartedUpdater = false
    private var cancelPendingFDACheck: (() -> Void)?

    init(
        launchedInBackground: Bool,
        delay: TimeInterval = 0.3,
        scheduleAfter: @escaping DelayScheduler = DeferredBackgroundLaunchCoordinator.defaultDelayScheduler,
        isSearchSurfaceVisible: @escaping () -> Bool,
        onPromptFDA: @escaping () -> Void,
        onStartUpdater: @escaping () -> Void
    ) {
        self.delay = delay
        self.scheduleAfter = scheduleAfter
        self.isSearchSurfaceVisible = isSearchSurfaceVisible
        self.onPromptFDA = onPromptFDA
        self.onStartUpdater = onStartUpdater
        self.isAwaitingFirstSearch = launchedInBackground
    }

    var shouldAllowFDAPrompt: Bool {
        !isAwaitingFirstSearch
    }

    func startImmediatelyForForegroundLaunch() {
        startUpdaterIfNeeded()
        guard !hasCompletedInitialFDAPrompt else { return }
        scheduleFDACheck(requireVisibleSearchSurface: false)
    }

    func searchSurfaceWillShow() {
        startUpdaterIfNeeded()
        guard !hasCompletedInitialFDAPrompt else { return }
        scheduleFDACheck(requireVisibleSearchSurface: true)
    }

    func searchSurfaceWillHide() {
        cancelPendingFDACheck?()
        cancelPendingFDACheck = nil
    }

    func startUpdaterIfNeeded() {
        guard !hasStartedUpdater else { return }
        hasStartedUpdater = true
        onStartUpdater()
    }

    private func scheduleFDACheck(requireVisibleSearchSurface: Bool) {
        cancelPendingFDACheck?()
        cancelPendingFDACheck = scheduleAfter(delay) { [weak self] in
            guard let self else { return }
            self.cancelPendingFDACheck = nil
            if requireVisibleSearchSurface && !self.isSearchSurfaceVisible() {
                return
            }
            self.isAwaitingFirstSearch = false
            self.hasCompletedInitialFDAPrompt = true
            self.onPromptFDA()
        }
    }
}
