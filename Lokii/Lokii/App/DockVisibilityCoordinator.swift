import AppKit
import Quartz

/// 用于解耦 AppKit 窗口实例的轻量快照，便于单元测试验证窗口过滤与策略决策逻辑。
struct DockWindowSnapshot: Equatable {
    let identifier: ObjectIdentifier?
    let className: String
    let level: NSWindow.Level
    let isVisible: Bool
    let isMiniaturized: Bool
    let hasTitledStyle: Bool
    let isExcludedAuxiliary: Bool
    let isFloatingSearchPanel: Bool

    init(
        identifier: ObjectIdentifier? = nil,
        className: String,
        level: NSWindow.Level = .normal,
        isVisible: Bool,
        isMiniaturized: Bool = false,
        hasTitledStyle: Bool = true,
        isExcludedAuxiliary: Bool = false,
        isFloatingSearchPanel: Bool = false
    ) {
        self.identifier = identifier
        self.className = className
        self.level = level
        self.isVisible = isVisible
        self.isMiniaturized = isMiniaturized
        self.hasTitledStyle = hasTitledStyle
        self.isExcludedAuxiliary = isExcludedAuxiliary
        self.isFloatingSearchPanel = isFloatingSearchPanel
    }

    init(window: NSWindow) {
        let name = NSStringFromClass(type(of: window))
        let excludedByClass = Self.isExcludedClassName(name)
        let isQuickLook = window is QLPreviewPanel
        self.init(
            identifier: ObjectIdentifier(window),
            className: name,
            level: window.level,
            isVisible: window.isVisible,
            isMiniaturized: window.isMiniaturized,
            hasTitledStyle: window.styleMask.contains(.titled),
            isExcludedAuxiliary: excludedByClass || isQuickLook,
            isFloatingSearchPanel: window is FloatingSearchPanel
        )
    }

    static func isExcludedClassName(_ className: String) -> Bool {
        className.contains("StatusBar")
            || className.contains("Popover")
            || className.contains("ToolTip")
            || className.contains("MenuWindow")
    }

    /// 仅将可见或已最小化的常规/浮层/模态用户窗口计入活跃窗口；
    /// 自动排除状态栏宿主窗、Popover、ToolTip、菜单窗、QuickLook 及无标题系统辅助浮层。
    var countsAsOpenUserWindow: Bool {
        guard isVisible || isMiniaturized else { return false }
        guard !isExcludedAuxiliary else { return false }
        guard level.rawValue < NSWindow.Level.mainMenu.rawValue else { return false }
        return hasTitledStyle
    }

    /// 可见的悬浮搜索条：不计入程序坞常驻用户窗口，但在 `.regular -> .accessory` 降级期间需要保活与复焦。
    var countsAsVisibleFloatingPanel: Bool {
        isVisible && isFloatingSearchPanel && !isExcludedAuxiliary
    }
}

/// 集中协调 macOS 应用激活策略（`.regular` / `.accessory`）与窗口生命周期。
///
/// 仅在窗口呈现前、收起/关闭后与配置变更等离散事件上触发策略评估，
/// 不运行轮询定时器，且在目标策略与当前一致时直接短路，避免多余的系统调用。
final class DockVisibilityCoordinator {
    /// 策略切换至 `.accessory` 时的前台窗口保活语义，用显式枚举收敛原本分散的布尔开关与可选回调。
    private enum AccessoryPreservation {
        case none
        case activeWindowIfFocused
        case floatingPanel(NSWindow?)
    }

    /// 策略由 `.regular` 切至 `.accessory` 后，SkyLight 异步派发失焦广播的典型窗口期较单轮主线程更长；
    /// 保留短暂稳定窗口以避免异步到达的失焦通知误关闭刚切出的悬浮搜索条。
    static let defaultPreserveSettleDuration: TimeInterval = 0.35

    private(set) var mode: LokiiConfig.DockIconMode
    /// 正在执行 `.regular -> .accessory` 切换并保活前台窗口期间为 `true`，供 `applicationDidResignActive` 屏蔽失焦隐藏抖动。
    private(set) var isPreservingActiveWindow = false
    private var isTerminating = false
    private var syncScheduled = false
    private var syncGeneration: UInt64 = 0
    private var preserveWindowGeneration: UInt64 = 0
    private var pendingExcludedWindowIds: Set<ObjectIdentifier> = []
    private var pendingTransitionRestorer: (() -> Void)?

    private let policyReader: () -> NSApplication.ActivationPolicy
    private let policySetter: (NSApplication.ActivationPolicy) -> Bool
    private let windowSnapshotProvider: () -> [DockWindowSnapshot]
    private let activeWindowRestorerBuilder: () -> (() -> Void)?
    private let asyncScheduler: (@escaping () -> Void) -> Void
    private let preserveSettleScheduler: (@escaping () -> Void) -> Void
    private let notificationCenter: NotificationCenter
    private var observers: [NSObjectProtocol] = []

    init(
        initialMode: LokiiConfig.DockIconMode,
        notificationCenter: NotificationCenter = .default,
        observeWindowNotifications: Bool = true,
        policyReader: @escaping () -> NSApplication.ActivationPolicy = { NSApp.activationPolicy() },
        policySetter: @escaping (NSApplication.ActivationPolicy) -> Bool = { NSApp.setActivationPolicy($0) },
        windowSnapshotProvider: @escaping () -> [DockWindowSnapshot] = {
            NSApp.windows.map(DockWindowSnapshot.init(window:))
        },
        activeWindowRestorerBuilder: @escaping () -> (() -> Void)? = {
            DockVisibilityCoordinator.makeFrontWindowRestorer()
        },
        asyncScheduler: ((@escaping () -> Void) -> Void)? = nil,
        preserveSettleScheduler: ((@escaping () -> Void) -> Void)? = nil
    ) {
        self.mode = initialMode
        self.notificationCenter = notificationCenter
        self.policyReader = policyReader
        self.policySetter = policySetter
        self.windowSnapshotProvider = windowSnapshotProvider
        self.activeWindowRestorerBuilder = activeWindowRestorerBuilder
        let resolvedAsync = asyncScheduler ?? { block in
            DispatchQueue.main.async(execute: block)
        }
        self.asyncScheduler = resolvedAsync
        if let preserveSettleScheduler {
            self.preserveSettleScheduler = preserveSettleScheduler
        } else if asyncScheduler != nil {
            // 单测仅注入自定义异步调度器时复用它以保持稳定期解除的可预测性
            self.preserveSettleScheduler = resolvedAsync
        } else {
            self.preserveSettleScheduler = { block in
                DispatchQueue.main.asyncAfter(deadline: .now() + Self.defaultPreserveSettleDuration, execute: block)
            }
        }

        if observeWindowNotifications {
            installWindowObservers()
        }
    }

    deinit {
        for observer in observers {
            notificationCenter.removeObserver(observer)
        }
    }

    /// 纯策略映射函数：根据用户配置与当前是否存在打开的用户窗口决定目标激活策略。
    static func targetPolicy(
        for mode: LokiiConfig.DockIconMode,
        hasOpenUserWindow: Bool
    ) -> NSApplication.ActivationPolicy {
        switch mode {
        case .always:
            return .regular
        case .whenOpen:
            return hasOpenUserWindow ? .regular : .accessory
        case .never:
            return .accessory
        }
    }

    /// 判断窗口快照集合（剔除正在关闭的窗口）中是否存在打开的用户窗口。
    static func hasOpenUserWindow(
        in snapshots: [DockWindowSnapshot],
        excluding excludedIds: Set<ObjectIdentifier> = []
    ) -> Bool {
        snapshots.contains { snapshot in
            if let id = snapshot.identifier, excludedIds.contains(id) {
                return false
            }
            return snapshot.countsAsOpenUserWindow
        }
    }

    /// 判断窗口快照集合（剔除正在关闭的窗口）中是否存在可见的悬浮搜索条。
    static func hasVisibleFloatingPanel(
        in snapshots: [DockWindowSnapshot],
        excluding excludedIds: Set<ObjectIdentifier> = []
    ) -> Bool {
        snapshots.contains { snapshot in
            if let id = snapshot.identifier, excludedIds.contains(id) {
                return false
            }
            return snapshot.countsAsVisibleFloatingPanel
        }
    }

    /// 窗口呈现前同步调用：在 `makeKeyAndOrderFront` 与 `NSApp.activate` 之前完成策略升格，
    /// 规避从 `.accessory` 切 `.regular` 时的焦点抢占时序竞争。
    /// - Returns: 若本次调用实际将策略切换至 `.regular`，返回 `true`。
    @discardableResult
    func prepareForWindowPresentation() -> Bool {
        guard !isTerminating else { return false }
        // 即将呈现或复用窗口时，作废此前关窗排队的旧异步回落任务并清空待排除集合，避免误隐藏程序坞图标。
        syncGeneration &+= 1
        pendingExcludedWindowIds.removeAll()
        syncScheduled = false
        let desired = Self.targetPolicy(for: mode, hasOpenUserWindow: true)
        let changed = applyPolicyIfNeeded(desired, preservation: .none)
        return changed && desired == .regular
    }

    /// 悬浮搜索条呈现前同步调用：若无其他常规用户窗口且策略需从 `.regular` 回落至 `.accessory`，
    /// 同步完成降级并启动失焦保护与窗口复焦，防止策略回落触发的失焦广播将悬浮条误关闭。
    /// - Returns: 若本次调用实际将策略切换至 `.accessory`，返回 `true`。
    @discardableResult
    func prepareForFloatingPresentation(for targetWindow: NSWindow? = nil) -> Bool {
        guard !isTerminating else { return false }
        syncGeneration &+= 1
        pendingExcludedWindowIds.removeAll()
        syncScheduled = false
        let snapshots = windowSnapshotProvider()
        let hasOpenWindow = Self.hasOpenUserWindow(in: snapshots)
        let desired = Self.targetPolicy(for: mode, hasOpenUserWindow: hasOpenWindow)
        let applied = applyPolicyIfNeeded(
            desired,
            preservation: desired == .accessory ? .floatingPanel(targetWindow) : .none
        )
        return applied && desired == .accessory
    }

    /// 主动取消失焦保活保护与挂起的复焦回调（如悬浮条自行收起或终止时）。
    func cancelActiveWindowPreservation() {
        preserveWindowGeneration &+= 1
        isPreservingActiveWindow = false
        pendingTransitionRestorer = nil
    }

    /// 更新用户配置的程序坞图标模式并立即生效（无需重启）。
    func updateMode(_ newMode: LokiiConfig.DockIconMode) {
        guard !isTerminating else { return }
        syncGeneration &+= 1
        pendingExcludedWindowIds.removeAll()
        syncScheduled = false
        mode = newMode
        syncPolicyNow(preserveActiveWindowIfDroppingToAccessory: true)
    }

    /// 合并同一 runloop 回合内的多次窗口事件，异步重算目标激活策略。
    func schedulePolicySync(excluding window: NSWindow? = nil) {
        guard !isTerminating else { return }
        if let window {
            pendingExcludedWindowIds.insert(ObjectIdentifier(window))
        }
        guard !syncScheduled else { return }
        syncScheduled = true
        let scheduledGeneration = syncGeneration
        asyncScheduler { [weak self] in
            guard let self, !self.isTerminating, self.syncGeneration == scheduledGeneration else { return }
            let excluded = self.pendingExcludedWindowIds
            self.pendingExcludedWindowIds.removeAll()
            self.syncScheduled = false
            self.syncPolicyNow(excluding: excluded, preserveActiveWindowIfDroppingToAccessory: false)
        }
    }

    /// 立即按当前窗口快照评估并应用激活策略。
    func syncPolicyNow(
        excluding excludedIds: Set<ObjectIdentifier> = [],
        preserveActiveWindowIfDroppingToAccessory: Bool = false
    ) {
        guard !isTerminating else { return }
        let snapshots = windowSnapshotProvider()
        let hasOpenWindow = Self.hasOpenUserWindow(in: snapshots, excluding: excludedIds)
        let hasFloatingPanel = Self.hasVisibleFloatingPanel(in: snapshots, excluding: excludedIds)
        let desired = Self.targetPolicy(for: mode, hasOpenUserWindow: hasOpenWindow)
        // 仅当用户在设置窗等前台界面中主动切入 `.never`（切为 `.accessory` 且仍有可见窗口），
        // 或因关闭最后一个常规窗口而回落 `.accessory` 且屏幕上仍有可见悬浮搜索条时，保活前台焦点；
        // 最后一个窗口全部收起/关闭导致的 `.accessory` 切换不应抢夺焦点，以便自然交还给前一个前台应用。
        let preservation: AccessoryPreservation
        if desired == .accessory {
            if hasFloatingPanel {
                preservation = .floatingPanel(nil)
            } else if preserveActiveWindowIfDroppingToAccessory && hasOpenWindow {
                preservation = .activeWindowIfFocused
            } else {
                preservation = .none
            }
        } else {
            preservation = .none
        }
        applyPolicyIfNeeded(desired, preservation: preservation)
    }

    /// 应用进入退出流程时调用，阻止销毁窗口阶段再触发无意义的程序坞图标回落动画。
    func beginTermination() {
        isTerminating = true
        syncGeneration &+= 1
        preserveWindowGeneration &+= 1
        isPreservingActiveWindow = false
        pendingTransitionRestorer = nil
        pendingExcludedWindowIds.removeAll()
        syncScheduled = false
    }

    @discardableResult
    private func applyPolicyIfNeeded(
        _ target: NSApplication.ActivationPolicy,
        preservation: AccessoryPreservation = .none
    ) -> Bool {
        let current = policyReader()
        guard current != target else { return false }
        // 在切换策略之前先捕获前台窗口状态，避免 `setActivationPolicy(.accessory)` 同步清掉 `NSApp.isActive`
        let restoreFrontWindow: (() -> Void)?
        let shouldSuppressBlur: Bool
        switch preservation {
        case .none:
            restoreFrontWindow = nil
            shouldSuppressBlur = false
        case .activeWindowIfFocused:
            restoreFrontWindow = activeWindowRestorerBuilder()
            shouldSuppressBlur = (restoreFrontWindow != nil)
        case .floatingPanel(let targetWindow):
            restoreFrontWindow = targetWindow.map(Self.makeWindowRestorer(for:)) ?? activeWindowRestorerBuilder()
            shouldSuppressBlur = true
        }
        var preserveToken: UInt64 = 0
        if shouldSuppressBlur {
            preserveWindowGeneration &+= 1
            preserveToken = preserveWindowGeneration
            isPreservingActiveWindow = true
            pendingTransitionRestorer = restoreFrontWindow
        } else if target == .regular {
            cancelActiveWindowPreservation()
        }
        let applied = policySetter(target)
        if applied, shouldSuppressBlur {
            restoreFrontWindow?()
            // 延后解除失焦隐藏抑制，覆盖系统在切换激活策略后异步派发的 `didResignActiveNotification`。
            preserveSettleScheduler { [weak self] in
                guard let self, self.preserveWindowGeneration == preserveToken else { return }
                self.isPreservingActiveWindow = false
                self.pendingTransitionRestorer = nil
            }
        } else if shouldSuppressBlur, preserveWindowGeneration == preserveToken {
            isPreservingActiveWindow = false
            pendingTransitionRestorer = nil
        }
        return applied
    }

    private func handleApplicationDidResignActive() {
        guard !isTerminating, isPreservingActiveWindow, let restorer = pendingTransitionRestorer else { return }
        pendingTransitionRestorer = nil
        let token = preserveWindowGeneration
        asyncScheduler { [weak self] in
            guard let self, !self.isTerminating, self.preserveWindowGeneration == token else { return }
            restorer()
        }
    }

    private func installWindowObservers() {
        let willClose = notificationCenter.addObserver(
            forName: NSWindow.willCloseNotification,
            object: nil,
            queue: .main
        ) { [weak self] notification in
            let closingWindow = notification.object as? NSWindow
            self?.schedulePolicySync(excluding: closingWindow)
        }

        let didBecomeKey = notificationCenter.addObserver(
            forName: NSWindow.didBecomeKeyNotification,
            object: nil,
            queue: .main
        ) { [weak self] notification in
            guard let self, !self.isTerminating else { return }
            guard let window = notification.object as? NSWindow else { return }
            guard DockWindowSnapshot(window: window).countsAsOpenUserWindow else { return }
            self.pendingExcludedWindowIds.remove(ObjectIdentifier(window))
            self.syncPolicyNow()
        }

        let didDeminiaturize = notificationCenter.addObserver(
            forName: NSWindow.didDeminiaturizeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.schedulePolicySync()
        }

        let didResignActive = notificationCenter.addObserver(
            forName: NSApplication.didResignActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.handleApplicationDidResignActive()
        }

        observers = [willClose, didBecomeKey, didDeminiaturize, didResignActive]
    }

    /// 在 `.regular -> .accessory` 切换前捕获当前前台窗口或可见的悬浮搜索条；
    /// 切换完成后保持该窗口置前并维持激活态，防止系统在策略回落时退至其他应用后方。
    private static func makeFrontWindowRestorer() -> (() -> Void)? {
        if NSApp.isActive, let frontWindow = NSApp.keyWindow ?? NSApp.mainWindow, frontWindow.isVisible {
            return makeWindowRestorer(for: frontWindow)
        }
        if let floatingPanel = NSApp.windows.first(where: { $0 is FloatingSearchPanel && $0.isVisible }) {
            return makeWindowRestorer(for: floatingPanel)
        }
        return nil
    }

    private static func makeWindowRestorer(for window: NSWindow) -> () -> Void {
        return { [weak window] in
            guard let window, window.isVisible else { return }
            NSApp.activate(ignoringOtherApps: true)
            window.makeKeyAndOrderFront(nil)
            DispatchQueue.main.async { [weak window] in
                guard let window, window.isVisible else { return }
                NSApp.activate(ignoringOtherApps: true)
                window.makeKeyAndOrderFront(nil)
            }
        }
    }
}
