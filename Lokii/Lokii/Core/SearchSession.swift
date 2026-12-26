import Foundation

/// 检索会话：一个检索视窗（标准视窗或悬浮搜索条）背后与 AppKit 无关的检索意图与调度状态。
///
/// 两种呈现模式共享同一套规则：模式与大小写策略、16ms 输入防抖、代际令牌淘汰陈旧后台结果、
/// 内联胶囊指示状态推导以及跨模式移交。视窗控制器只负责把会话状态渲染到控件上，
/// 因此这些规则只需在一处维护，并可脱离视窗直接测试。
///
/// 线程约定：除 `run` 的 `prepare` 闭包与其收到的 `isCurrent` 判定外，所有成员只在主线程访问。
final class SearchSession {
    struct Request: Equatable {
        let query: String
        let mode: FfiSearchMode
        let caseSensitivity: FfiCaseSensitivity
        let sort: FfiSearchSort
        let matchPath: Bool

        init(
            query: String,
            mode: FfiSearchMode,
            caseSensitivity: FfiCaseSensitivity,
            sort: FfiSearchSort,
            matchPath: Bool = false
        ) {
            self.query = query
            self.mode = mode
            self.caseSensitivity = caseSensitivity
            self.sort = sort
            self.matchPath = matchPath
        }
    }

    /// 线程调度注入点：生产环境走 GCD，测试注入同步执行以获得确定性时序
    struct Scheduler {
        var background: (@escaping () -> Void) -> Void
        var main: (@escaping () -> Void) -> Void
        var mainAfter: (TimeInterval, DispatchWorkItem) -> Void

        static let live = Scheduler(
            background: { DispatchQueue.global(qos: .userInitiated).async(execute: $0) },
            main: { DispatchQueue.main.async(execute: $0) },
            mainAfter: { DispatchQueue.main.asyncAfter(deadline: .now() + $0, execute: $1) }
        )
    }

    /// 输入防抖窗口约为 120Hz 下两帧，合并连续击键又不引入可感知延迟
    static let debounceInterval: TimeInterval = 0.016
    /// 完整路径匹配模式持久化键名（跨重启记忆，默认关闭）
    static let matchPathDefaultsKey = "LokiiMatchPathEnabled"
    /// 完整路径匹配开关变更广播，用于在标准窗口、悬浮搜索条与菜单栏之间即时同步状态
    static let matchPathDidChangeNotification = Notification.Name("LokiiMatchPathDidChange")

    /// 外部深链接应用后的渲染意图，由视窗适配器消费。
    enum ExternalSearchEffect: Equatable {
        case applyQuery(String)
        case refreshCurrentQuery
        case activateOnly
    }

    private(set) var mode: FfiSearchMode = .auto
    private(set) var caseSensitivity: FfiCaseSensitivity = .auto
    private(set) var matchPath: Bool
    private(set) var defaultSort: FfiSearchSort
    var sort: FfiSearchSort
    private(set) var lastQuery: String = ""
    private(set) var pendingSelectionPath: String?

    let history: RecentSearchHistory

    private let search: (Request) -> FfiSearchResponse
    private let scheduler: Scheduler
    private let defaults: UserDefaults
    private let notificationCenter: NotificationCenter
    private let isIndexReady: () -> Bool
    private let generationLock = NSLock()
    private var latestGeneration: UInt64 = 0
    private var pendingWorkItem: DispatchWorkItem?

    init(
        search: @escaping (Request) -> FfiSearchResponse,
        history: RecentSearchHistory = RecentSearchHistory(),
        scheduler: Scheduler = .live,
        defaults: UserDefaults = .standard,
        notificationCenter: NotificationCenter = .default,
        defaultSort: FfiSearchSort = .relevance,
        isIndexReady: @escaping () -> Bool = { true }
    ) {
        self.search = search
        self.history = history
        self.scheduler = scheduler
        self.defaults = defaults
        self.notificationCenter = notificationCenter
        self.isIndexReady = isIndexReady
        self.matchPath = defaults.bool(forKey: Self.matchPathDefaultsKey)
        self.defaultSort = defaultSort
        self.sort = defaultSort
    }

    convenience init(engine: SearchEngine) {
        let initialDefaultSort = engine.getConfig()?.general.defaultSort ?? .relevance
        self.init(
            search: { [weak engine] request in
                guard let engine else {
                    return FfiSearchResponse(results: [], error: nil, isCaseSensitive: false, effectiveMode: request.mode, hint: nil)
                }
                return engine.search(
                    query: request.query,
                    mode: request.mode,
                    caseSensitivity: request.caseSensitivity,
                    sort: request.sort,
                    matchPath: request.matchPath
                )
            },
            defaultSort: initialDefaultSort,
            isIndexReady: { [weak engine] in engine?.stats.isReady ?? false }
        )
    }

    // MARK: - Query Intent

    /// 记录输入框文本；返回 false 表示文本未变化，调用方无需重检索。
    /// 文本变化时排序回落为默认排序，并清掉尚未消费的外部预选路径。
    @discardableResult
    func noteQuery(_ query: String) -> Bool {
        guard query != lastQuery else { return false }
        lastQuery = query
        sort = defaultSort
        pendingSelectionPath = nil
        return true
    }

    /// 程序化写入查询（历史回填、移交）时同步基准文本，防止随后的文本变更回调重复触发检索，
    /// 同时作废旧的外部预选路径，避免历史回填沿用先前的定位目标。
    func adoptQuery(_ query: String) {
        lastQuery = query
        sort = defaultSort
        pendingSelectionPath = nil
    }

    /// 将当前会话排序重置为默认排序
    func resetSortToDefault() {
        sort = defaultSort
    }

    /// 更新默认排序策略；仅当默认值发生实际变化时同步更新当前会话排序并返回 true
    @discardableResult
    func updateDefaultSort(_ newDefault: FfiSearchSort) -> Bool {
        guard newDefault != defaultSort else { return false }
        defaultSort = newDefault
        sort = newDefault
        return true
    }

    /// 大小写策略循环：自动 → 区分 → 不区分 → 自动
    func cycleCaseSensitivity() {
        switch caseSensitivity {
        case .auto: caseSensitivity = .sensitive
        case .sensitive: caseSensitivity = .insensitive
        case .insensitive: caseSensitivity = .auto
        }
    }

    /// 模糊 / 正则为互斥锁定模式，再次点击同一模式回到自动识别
    func toggleMode(_ target: FfiSearchMode) {
        mode = (mode == target) ? .auto : target
    }

    /// 切换「匹配完整路径」开关，持久化并广播至同进程其他视窗与菜单；
    /// 若当前处于模糊匹配模式（完整路径已暂停），切换或快捷键激活时同步切回自动模式并开启路径匹配。
    func toggleMatchPath() {
        if mode == .fuzzy {
            mode = .auto
            setMatchPath(true)
            return
        }
        setMatchPath(!matchPath)
    }

    /// 从无结果空态行动引导开启完整路径匹配：若当前处于模糊模式则切回自动模式并开启路径匹配
    func enableMatchPathForSearch() {
        if mode == .fuzzy {
            mode = .auto
        }
        setMatchPath(true)
    }

    /// 显式设置「匹配完整路径」状态，变化时写入 UserDefaults 并广播同步通知
    func setMatchPath(_ enabled: Bool) {
        let changed = (matchPath != enabled)
        matchPath = enabled
        defaults.set(enabled, forKey: Self.matchPathDefaultsKey)
        if changed {
            notificationCenter.post(name: Self.matchPathDidChangeNotification, object: self)
        }
    }

    /// 从持久化仓库同步外部视窗或菜单触发的路径匹配状态，避免循环广播
    @discardableResult
    func syncMatchPathFromStore() -> Bool {
        let stored = defaults.bool(forKey: Self.matchPathDefaultsKey)
        guard stored != matchPath else { return false }
        matchPath = stored
        if stored && mode == .fuzzy {
            mode = .auto
        }
        return true
    }

    func request(for query: String) -> Request {
        Request(
            query: query,
            mode: mode,
            caseSensitivity: caseSensitivity,
            sort: sort,
            matchPath: matchPath
        )
    }

    // MARK: - Handoff

    func handoffState(query: String) -> SearchHandoffState {
        SearchHandoffState(
            query: query,
            mode: mode,
            caseSensitivity: caseSensitivity,
            matchPath: matchPath
        )
    }

    func apply(_ state: SearchHandoffState) {
        mode = state.mode
        caseSensitivity = state.caseSensitivity
        matchPath = state.matchPath
        defaults.set(state.matchPath, forKey: Self.matchPathDefaultsKey)
        adoptQuery(state.query)
    }

    /// 应用外部深链接检索参数并产出渲染意图。
    ///
    /// 当外部链接携带新查询或定位路径时，未显式指定的模式与大小写锁定状态复位为自动，
    /// `matchPath` 仅在外部显式传入时更新（未传则保留持久化偏好），并托管外部预选路径；
    /// 当外部链接仅用于唤醒时，仅覆盖显式参数，并告知视窗是否需按新选项重查当前输入。
    func applyExternalSearch(_ request: ExternalSearchRequest, currentQuery: String) -> ExternalSearchEffect {
        if request.query != nil || request.selectPath != nil {
            let targetQuery = request.query ?? ""
            let nextMode = request.searchMode ?? .auto
            let nextCase = request.caseSensitivity ?? .auto
            let nextSort = request.sort ?? defaultSort

            mode = nextMode
            caseSensitivity = nextCase
            if let explicitMatchPath = request.matchPath, matchPath != explicitMatchPath {
                setMatchPath(explicitMatchPath)
            }
            adoptQuery(targetQuery)
            sort = nextSort
            pendingSelectionPath = targetQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? nil
                : request.selectPath
            return .applyQuery(targetQuery)
        }

        var optionsChanged = false
        if let explicitMode = request.searchMode, mode != explicitMode {
            mode = explicitMode
            optionsChanged = true
        }
        if let explicitCase = request.caseSensitivity, caseSensitivity != explicitCase {
            caseSensitivity = explicitCase
            optionsChanged = true
        }
        if let explicitMatchPath = request.matchPath {
            if explicitMatchPath && mode == .fuzzy && request.searchMode == nil {
                mode = .auto
                optionsChanged = true
            }
            if matchPath != explicitMatchPath {
                setMatchPath(explicitMatchPath)
                optionsChanged = true
            }
        }
        if let explicitSort = request.sort, sort != explicitSort {
            sort = explicitSort
            optionsChanged = true
        }
        if optionsChanged && !currentQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return .refreshCurrentQuery
        }
        return .activateOnly
    }

    /// 读取当前待消费的外部预选路径；仅在索引初始化就绪后才清除挂起状态，
    /// 确保冷启动建库尚未完成期间到达的深链接能在首次索引就绪重查后完成高亮定位。
    func consumePendingSelectionPath() -> String? {
        let target = pendingSelectionPath
        if target != nil && isIndexReady() {
            pendingSelectionPath = nil
        }
        return target
    }

    // MARK: - Execution

    /// 作废全部在途检索与待触发的防抖任务；用于清空输入或切换到不需要检索结果的空态
    func invalidate() {
        pendingWorkItem?.cancel()
        pendingWorkItem = nil
        pendingSelectionPath = nil
        _ = nextGeneration()
    }

    /// 发起一次检索。
    /// - `debounce` 为 true 时延迟一个防抖窗口，期间的新请求会取消本次请求。
    /// - `prepare` 在后台线程对响应做二次加工（排序、建树），可借助 `isCurrent` 提前放弃陈旧结果。
    /// - `deliver` 仅在该请求仍为最新代际时于主线程回调。
    func run<Payload>(
        _ request: Request,
        debounce: Bool = false,
        prepare: @escaping (FfiSearchResponse, _ isCurrent: () -> Bool) -> Payload?,
        deliver: @escaping (Payload) -> Void
    ) {
        pendingWorkItem?.cancel()
        pendingWorkItem = nil
        guard debounce else {
            execute(request, prepare: prepare, deliver: deliver)
            return
        }
        let item = DispatchWorkItem { [weak self] in
            self?.pendingWorkItem = nil
            self?.execute(request, prepare: prepare, deliver: deliver)
        }
        pendingWorkItem = item
        scheduler.mainAfter(Self.debounceInterval, item)
    }

    func run(_ request: Request, debounce: Bool = false, deliver: @escaping (FfiSearchResponse) -> Void) {
        run(request, debounce: debounce, prepare: { response, _ in response }, deliver: deliver)
    }

    private func execute<Payload>(
        _ request: Request,
        prepare: @escaping (FfiSearchResponse, _ isCurrent: () -> Bool) -> Payload?,
        deliver: @escaping (Payload) -> Void
    ) {
        let generation = nextGeneration()
        let search = self.search
        let scheduler = self.scheduler
        scheduler.background { [weak self] in
            guard let self else { return }
            let isCurrent = { self.isCurrent(generation) }
            let response = search(request)
            guard isCurrent(), let payload = prepare(response, isCurrent), isCurrent() else { return }
            scheduler.main { [weak self] in
                guard let self, self.isCurrent(generation) else { return }
                deliver(payload)
            }
        }
    }

    private func nextGeneration() -> UInt64 {
        generationLock.lock()
        defer { generationLock.unlock() }
        latestGeneration &+= 1
        return latestGeneration
    }

    private func isCurrent(_ generation: UInt64) -> Bool {
        generationLock.lock()
        defer { generationLock.unlock() }
        return latestGeneration == generation
    }

    // MARK: - Inline Pill Indicators

    /// 大小写胶囊：锁定策略直接映射；自动策略优先采用后端回传的实际判定，否则按查询文本本地预判
    func caseIndicator(query: String, responseCaseSensitive: Bool? = nil) -> InlinePillButton.VisualState {
        switch caseSensitivity {
        case .sensitive:
            return .locked
        case .insensitive:
            return .inactiveSlashed
        case .auto:
            let effective = responseCaseSensitive ?? Self.hasEffectiveUppercase(query: query, mode: mode)
            return effective ? .autoActive : .inactive
        }
    }

    var fuzzyIndicator: InlinePillButton.VisualState {
        mode == .fuzzy ? .locked : .inactive
    }

    /// 正则胶囊：锁定模式直接映射；自动模式优先采用后端回传的实际生效模式，否则按正则语法糖本地预判
    func regexIndicator(query: String, effectiveMode: FfiSearchMode? = nil) -> InlinePillButton.VisualState {
        if mode == .regex { return .locked }
        let effective = effectiveMode.map { $0 == .regex } ?? Self.hasRegexSugar(query: query)
        return effective ? .autoActive : .inactive
    }

    /// 完整路径匹配胶囊：
    /// - 模糊模式下暂停完整路径匹配：若开关本身为开启则呈现带斜线禁用态，否则为未激活态；
    /// - 显式开启为锁定实心；
    /// - 未开启且非正则时若查询显式包含 `/` 或 `in:` 路径语法，呈现柔和微光。
    func matchPathIndicator(query: String) -> InlinePillButton.VisualState {
        if mode == .fuzzy {
            return matchPath ? .inactiveSlashed : .inactive
        }
        if matchPath { return .locked }
        if mode == .regex { return .inactive }
        return Self.hasPathSyntax(query: query, mode: mode) ? .autoActive : .inactive
    }

    /// 智能大小写预判与后端派发共用同一套查询解释规则，保证胶囊提示与实际检索一致
    static func hasEffectiveUppercase(query: String, mode: FfiSearchMode = .auto) -> Bool {
        previewQueryFlags(query: query, mode: mode).hasEffectiveUppercase
    }

    static func hasRegexSugar(query: String) -> Bool {
        previewQueryFlags(query: query, mode: .auto).hasRegexSugar
    }

    static func hasPathSyntax(query: String, mode: FfiSearchMode = .auto) -> Bool {
        previewQueryFlags(query: query, mode: mode).hasPathSyntax
    }

    /// 「为什么搜不到」引导：从查询中提取首个包含 `/` 的路径词元（兼容 `in:` 前缀与带引号的含空格路径），
    /// 交给偏好设置的路径诊断预填（由 Rust 核心统一分词提取）
    static func diagnosticPathCandidate(from query: String) -> String? {
        analyzeQuery(query: query, mode: .auto).diagnosticPathCandidate
    }
}

/// 最近检索历史：两种呈现模式共享同一份持久化队列
struct RecentSearchHistory {
    static let defaultsKey = "LokiiRecentSearches"
    static let capacity = 8
    static let maxDisplayLength = 36

    private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    var entries: [String] {
        Array((defaults.stringArray(forKey: Self.defaultsKey) ?? []).prefix(Self.capacity))
    }

    /// 归档检索词，返回队列是否发生变化：
    /// 1. 要求存在实际命中结果且首尾裁剪后长度 >= 2，拦截零命中错别字与单字符碎片；
    /// 2. 前缀演进合并：仅移除与新词相同或为其更短前缀的旧记录（忽略大小写，如先搜 "v2ray" 后搜 "v2rayn"），
    ///    保护已归档的更长完整检索词（如已存在 "lokii_promo_optimized.mp4" 时再搜 "lokii" 不会误删前者）；
    /// 3. 队列未变化时跳过写盘，调用方据此跳过菜单重建。
    @discardableResult
    func record(_ query: String, hasResults: Bool) -> Bool {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard hasResults, trimmed.count >= 2 else { return false }
        let lowerTrimmed = trimmed.lowercased()
        let current = entries
        let updated = Array(([trimmed] + current.filter { !lowerTrimmed.hasPrefix($0.lowercased()) }).prefix(Self.capacity))
        guard updated != current else { return false }
        store(updated)
        return true
    }

    func remove(_ query: String) {
        store(entries.filter { $0.caseInsensitiveCompare(query) != .orderedSame })
    }

    func clear() {
        store([])
    }

    private func store(_ list: [String]) {
        defaults.set(Array(list.prefix(Self.capacity)), forKey: Self.defaultsKey)
    }

    /// 针对菜单展示层对超长历史检索词执行中间省略（保留首尾关键字符），
    /// 防止深层目录路径将下拉菜单横向撑爆，完整检索词仍保存在 `representedObject` 与 `toolTip` 中。
    static func truncatedDisplayTitle(_ query: String) -> String {
        guard query.count > maxDisplayLength else { return query }
        let headCount = (maxDisplayLength - 1) / 2
        let tailCount = maxDisplayLength - 1 - headCount
        return "\(query.prefix(headCount))…\(query.suffix(tailCount))"
    }
}
