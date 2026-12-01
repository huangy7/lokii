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

    private(set) var mode: FfiSearchMode = .auto
    private(set) var caseSensitivity: FfiCaseSensitivity = .auto
    var sort: FfiSearchSort = .relevance
    private(set) var lastQuery: String = ""

    let history: RecentSearchHistory

    private let search: (Request) -> FfiSearchResponse
    private let scheduler: Scheduler
    private let generationLock = NSLock()
    private var latestGeneration: UInt64 = 0
    private var pendingWorkItem: DispatchWorkItem?

    init(
        search: @escaping (Request) -> FfiSearchResponse,
        history: RecentSearchHistory = RecentSearchHistory(),
        scheduler: Scheduler = .live
    ) {
        self.search = search
        self.history = history
        self.scheduler = scheduler
    }

    convenience init(engine: SearchEngine) {
        self.init(search: { [weak engine] request in
            guard let engine else {
                return FfiSearchResponse(results: [], error: nil, isCaseSensitive: false, effectiveMode: request.mode, hint: nil)
            }
            return engine.search(
                query: request.query,
                mode: request.mode,
                caseSensitivity: request.caseSensitivity,
                sort: request.sort
            )
        })
    }

    // MARK: - Query Intent

    /// 记录输入框文本；返回 false 表示文本未变化，调用方无需重检索。
    /// 文本变化时排序回落为相关度，避免旧列排序套用在新结果集上。
    @discardableResult
    func noteQuery(_ query: String) -> Bool {
        guard query != lastQuery else { return false }
        lastQuery = query
        sort = .relevance
        return true
    }

    /// 程序化写入查询（历史回填、移交）时同步基准文本，防止随后的文本变更回调重复触发检索
    func adoptQuery(_ query: String) {
        lastQuery = query
        sort = .relevance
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

    func request(for query: String) -> Request {
        Request(query: query, mode: mode, caseSensitivity: caseSensitivity, sort: sort)
    }

    // MARK: - Handoff

    func handoffState(query: String) -> SearchHandoffState {
        SearchHandoffState(query: query, mode: mode, caseSensitivity: caseSensitivity)
    }

    func apply(_ state: SearchHandoffState) {
        mode = state.mode
        caseSensitivity = state.caseSensitivity
        adoptQuery(state.query)
    }

    // MARK: - Execution

    /// 作废全部在途检索与待触发的防抖任务；用于清空输入或切换到不需要检索结果的空态
    func invalidate() {
        pendingWorkItem?.cancel()
        pendingWorkItem = nil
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

    /// 智能大小写预判与后端派发共用同一套查询解释规则，保证胶囊提示与实际检索一致
    static func hasEffectiveUppercase(query: String, mode: FfiSearchMode = .auto) -> Bool {
        previewQueryFlags(query: query, mode: mode).hasEffectiveUppercase
    }

    static func hasRegexSugar(query: String) -> Bool {
        previewQueryFlags(query: query, mode: .auto).hasRegexSugar
    }

    /// 「为什么搜不到」引导：从查询中提取首个包含 `/` 的路径词元（兼容 `in:` 前缀与带引号的含空格路径），
    /// 交给偏好设置的路径诊断预填
    static func diagnosticPathCandidate(from query: String) -> String? {
        var tokens: [String] = []
        var current = ""
        var inQuotes = false
        for ch in query {
            if ch == "\"" {
                inQuotes.toggle()
                continue
            }
            if ch.isWhitespace && !inQuotes {
                if !current.isEmpty {
                    tokens.append(current)
                    current = ""
                }
            } else {
                current.append(ch)
            }
        }
        if !current.isEmpty {
            tokens.append(current)
        }
        return tokens
            .map { $0.hasPrefix("in:") ? String($0.dropFirst(3)) : $0 }
            .first { $0.contains("/") }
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
