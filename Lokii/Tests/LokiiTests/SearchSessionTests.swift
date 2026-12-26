import Foundation
import XCTest
@testable import LokiiAppLib

/// 检索会话行为测试：以同步调度器替换 GCD，使防抖、代际淘汰与移交在测试中具备确定性时序
final class SearchSessionTests: XCTestCase {
    private final class ManualClock {
        var pendingDebounce: [DispatchWorkItem] = []
        var deferredBackground: [() -> Void] = []
        var holdBackground = false

        var scheduler: SearchSession.Scheduler {
            SearchSession.Scheduler(
                background: { [unowned self] work in
                    if self.holdBackground { self.deferredBackground.append(work) } else { work() }
                },
                main: { $0() },
                mainAfter: { [unowned self] _, item in self.pendingDebounce.append(item) }
            )
        }

        func fireDebounce() {
            let items = pendingDebounce
            pendingDebounce = []
            items.filter { !$0.isCancelled }.forEach { $0.perform() }
        }

        func drainBackground() {
            let work = deferredBackground
            deferredBackground = []
            work.forEach { $0() }
        }
    }

    private var defaults: UserDefaults!
    private var suiteName: String!

    override func setUp() {
        super.setUp()
        suiteName = "SearchSessionTests.\(UUID().uuidString)"
        defaults = UserDefaults(suiteName: suiteName)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suiteName)
        super.tearDown()
    }

    private func response(_ names: [String], caseSensitive: Bool = false, mode: FfiSearchMode = .auto) -> FfiSearchResponse {
        FfiSearchResponse(
            results: names.map { TestFixture.searchResult(name: $0, path: "/tmp/\($0)") },
            error: nil,
            isCaseSensitive: caseSensitive,
            effectiveMode: mode,
            hint: nil
        )
    }

    private func makeSession(
        clock: ManualClock,
        notificationCenter: NotificationCenter = NotificationCenter(),
        defaultSort: FfiSearchSort = .relevance,
        isIndexReady: @escaping () -> Bool = { true },
        onSearch: @escaping (SearchSession.Request) -> FfiSearchResponse
    ) -> SearchSession {
        SearchSession(
            search: onSearch,
            history: RecentSearchHistory(defaults: defaults),
            scheduler: clock.scheduler,
            defaults: defaults,
            notificationCenter: notificationCenter,
            defaultSort: defaultSort,
            isIndexReady: isIndexReady
        )
    }

    func testDebouncedKeystrokesCollapseIntoLatestQuery() {
        let clock = ManualClock()
        var searched: [String] = []
        let session = makeSession(clock: clock) { [unowned self] request in
            searched.append(request.query)
            return self.response([request.query])
        }
        var delivered: [String] = []

        for query in ["r", "re", "rep"] {
            XCTAssertTrue(session.noteQuery(query))
            session.run(session.request(for: query), debounce: true) { delivered.append($0.results.first?.name ?? "") }
        }
        XCTAssertTrue(searched.isEmpty, "防抖窗口内不应发起检索")

        clock.fireDebounce()
        XCTAssertEqual(searched, ["rep"])
        XCTAssertEqual(delivered, ["rep"])
    }

    func testStaleBackgroundResultIsDropped() {
        let clock = ManualClock()
        clock.holdBackground = true
        let session = makeSession(clock: clock) { [unowned self] in self.response([$0.query]) }
        var delivered: [String] = []

        session.run(session.request(for: "old")) { delivered.append($0.results[0].name) }
        session.run(session.request(for: "new")) { delivered.append($0.results[0].name) }
        clock.drainBackground()

        XCTAssertEqual(delivered, ["new"], "被后续请求取代的结果不得回到主线程")
    }

    func testInvalidateDropsInFlightAndPendingSearches() {
        let clock = ManualClock()
        clock.holdBackground = true
        let session = makeSession(clock: clock) { [unowned self] in self.response([$0.query]) }
        var delivered = 0

        session.run(session.request(for: "a")) { _ in delivered += 1 }
        session.run(session.request(for: "ab"), debounce: true) { _ in delivered += 1 }
        session.invalidate()
        clock.fireDebounce()
        clock.drainBackground()

        XCTAssertEqual(delivered, 0)
    }

    func testPrepareCanAbandonWhenSupersededMidway() {
        let clock = ManualClock()
        let session = makeSession(clock: clock) { [unowned self] in self.response([$0.query]) }
        var delivered = 0

        session.run(session.request(for: "a"), prepare: { _, isCurrent -> Int? in
            session.invalidate()
            return isCurrent() ? 1 : nil
        }, deliver: { _ in delivered += 1 })

        XCTAssertEqual(delivered, 0)
    }

    func testNoteQueryResetsSortAndIgnoresUnchangedText() {
        let session = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }
        XCTAssertTrue(session.noteQuery("a"))
        session.sort = .modifiedAsc
        XCTAssertFalse(session.noteQuery("a"))
        XCTAssertEqual(session.sort, .modifiedAsc, "文本未变化时保留用户选择的排序")
        XCTAssertTrue(session.noteQuery("ab"))
        XCTAssertEqual(session.sort, .relevance)
    }

    func testDefaultSortAppliesOnInitQueryChangeHandoffAndConfigUpdate() {
        let session = makeSession(clock: ManualClock(), defaultSort: .modifiedDesc) { [unowned self] _ in self.response([]) }
        XCTAssertEqual(session.defaultSort, .modifiedDesc)
        XCTAssertEqual(session.sort, .modifiedDesc)
        XCTAssertEqual(session.request(for: "foo").sort, .modifiedDesc)

        // 临时切换列排序后，查询未变化保留临时排序；查询变化或移交回填恢复默认排序
        XCTAssertTrue(session.noteQuery("foo"))
        session.sort = .sizeDesc
        XCTAssertFalse(session.noteQuery("foo"))
        XCTAssertEqual(session.sort, .sizeDesc)
        XCTAssertTrue(session.noteQuery("foobar"))
        XCTAssertEqual(session.sort, .modifiedDesc)

        session.sort = .createdAsc
        session.adoptQuery("baz")
        XCTAssertEqual(session.sort, .modifiedDesc)

        let source = makeSession(clock: ManualClock(), defaultSort: .relevance) { [unowned self] _ in self.response([]) }
        let handoff = source.handoffState(query: "handoff")
        session.sort = .sizeAsc
        session.apply(handoff)
        XCTAssertEqual(session.sort, .modifiedDesc)

        // 默认排序未发生变化时返回 false，不打断当前临时列排序
        session.sort = .sizeAsc
        XCTAssertFalse(session.updateDefaultSort(.modifiedDesc))
        XCTAssertEqual(session.sort, .sizeAsc)

        // 默认排序发生变化时返回 true，并同步更新 defaultSort 与当前排序
        XCTAssertTrue(session.updateDefaultSort(.createdDesc))
        XCTAssertEqual(session.defaultSort, .createdDesc)
        XCTAssertEqual(session.sort, .createdDesc)

        session.sort = .modifiedAsc
        session.resetSortToDefault()
        XCTAssertEqual(session.sort, .createdDesc)
    }

    func testCaseCycleAndIndicators() {
        let session = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }

        XCTAssertEqual(session.caseIndicator(query: "report"), .inactive)
        XCTAssertEqual(session.caseIndicator(query: "Report"), .autoActive)
        XCTAssertEqual(session.caseIndicator(query: "Report", responseCaseSensitive: false), .inactive, "后端实际判定优先于本地预判")

        session.cycleCaseSensitivity()
        XCTAssertEqual(session.caseSensitivity, .sensitive)
        XCTAssertEqual(session.caseIndicator(query: "report"), .locked)
        session.cycleCaseSensitivity()
        XCTAssertEqual(session.caseIndicator(query: "Report"), .inactiveSlashed)
        session.cycleCaseSensitivity()
        XCTAssertEqual(session.caseSensitivity, .auto)
    }

    func testModeToggleIsExclusiveAndDrivesIndicators() {
        let session = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }

        XCTAssertEqual(session.regexIndicator(query: "/[a-z]+/"), .autoActive)
        XCTAssertEqual(session.regexIndicator(query: "/[a-z]+/", effectiveMode: .substring), .inactive)

        session.toggleMode(.fuzzy)
        XCTAssertEqual(session.fuzzyIndicator, .locked)
        session.toggleMode(.regex)
        XCTAssertEqual(session.mode, .regex)
        XCTAssertEqual(session.fuzzyIndicator, .inactive)
        XCTAssertEqual(session.regexIndicator(query: "plain"), .locked)
        session.toggleMode(.regex)
        XCTAssertEqual(session.mode, .auto)
    }

    func testRequestCarriesSessionIntent() {
        let session = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }
        session.toggleMatchPath()
        session.toggleMode(.fuzzy)
        session.cycleCaseSensitivity()
        session.sort = .sizeDesc
        XCTAssertEqual(
            session.request(for: "x"),
            SearchSession.Request(query: "x", mode: .fuzzy, caseSensitivity: .sensitive, sort: .sizeDesc, matchPath: true)
        )
    }

    func testHandoffRoundTripBetweenSessions() {
        let source = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }
        source.toggleMode(.regex)
        source.cycleCaseSensitivity()
        source.setMatchPath(true)
        let state = source.handoffState(query: "foo")

        let target = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }
        target.setMatchPath(false)
        target.sort = .modifiedAsc
        target.apply(state)
        XCTAssertEqual(target.mode, .regex)
        XCTAssertEqual(target.caseSensitivity, .sensitive)
        XCTAssertTrue(target.matchPath)
        XCTAssertEqual(target.sort, .relevance)
        XCTAssertFalse(target.noteQuery("foo"), "移交写入的查询不应再次触发检索")
    }

    func testMatchPathPersistsSyncsAndDrivesIndicators() {
        let nc = NotificationCenter()
        var notifiedCount = 0
        let token = nc.addObserver(
            forName: SearchSession.matchPathDidChangeNotification,
            object: nil,
            queue: nil
        ) { _ in
            notifiedCount += 1
        }
        defer { nc.removeObserver(token) }

        let first = makeSession(clock: ManualClock(), notificationCenter: nc) { [unowned self] _ in self.response([]) }
        XCTAssertFalse(first.matchPath, "默认应关闭匹配完整路径")
        XCTAssertEqual(first.matchPathIndicator(query: "report"), .inactive)
        XCTAssertEqual(first.matchPathIndicator(query: "src/main"), .autoActive)
        XCTAssertEqual(first.matchPathIndicator(query: "in:docs report"), .autoActive)
        XCTAssertEqual(first.matchPathIndicator(query: "/docs\\/main/"), .inactive)

        // 锁定模糊或正则时，未开启匹配路径不显示路径自动激活微光
        first.toggleMode(.fuzzy)
        XCTAssertEqual(first.matchPathIndicator(query: "src/main"), .inactive)
        first.toggleMode(.regex)
        XCTAssertEqual(first.matchPathIndicator(query: "src/main"), .inactive)
        first.toggleMode(.regex)

        // 切换开启后应持久化，并让新实例自动恢复，同时支持外部同步
        first.toggleMatchPath()
        XCTAssertTrue(first.matchPath)
        XCTAssertEqual(first.matchPathIndicator(query: "report"), .locked)
        XCTAssertEqual(notifiedCount, 1)

        let second = makeSession(clock: ManualClock(), notificationCenter: nc) { [unowned self] _ in self.response([]) }
        XCTAssertTrue(second.matchPath, "重启或新建会话应从 UserDefaults 恢复匹配完整路径开关")

        first.setMatchPath(false)
        XCTAssertEqual(notifiedCount, 2)
        XCTAssertTrue(second.syncMatchPathFromStore())
        XCTAssertFalse(second.matchPath)
        XCTAssertFalse(second.syncMatchPathFromStore(), "状态一致时同步返回 false")
    }

    func testMatchPathFuzzyInteractionAndEmptyStateActivation() {
        let nc = NotificationCenter()
        let first = makeSession(clock: ManualClock(), notificationCenter: nc) { [unowned self] _ in self.response([]) }
        let second = makeSession(clock: ManualClock(), notificationCenter: nc) { [unowned self] _ in self.response([]) }

        // 先开启 Match Path 再切换为模糊匹配：Match Path 开关保留但呈暂停态 (.inactiveSlashed)
        first.setMatchPath(true)
        first.toggleMode(.fuzzy)
        XCTAssertEqual(first.mode, .fuzzy)
        XCTAssertTrue(first.matchPath)
        XCTAssertEqual(first.matchPathIndicator(query: "docs"), .inactiveSlashed)

        // 退出模糊匹配后，此前保存的 Match Path 自动恢复锁定激活态 (.locked)
        first.toggleMode(.fuzzy)
        XCTAssertEqual(first.mode, .auto)
        XCTAssertEqual(first.matchPathIndicator(query: "docs"), .locked)

        // 在暂停态 (.inactiveSlashed) 下点击 / 或按 Option+P，应切回自动模式并维持开启状态
        first.toggleMode(.fuzzy)
        XCTAssertEqual(first.matchPathIndicator(query: "docs"), .inactiveSlashed)
        first.toggleMatchPath()
        XCTAssertEqual(first.mode, .auto)
        XCTAssertTrue(first.matchPath)
        XCTAssertEqual(first.matchPathIndicator(query: "docs"), .locked)

        // 在未开启 Match Path 的模糊模式下通过空态引导开启：自动退出模糊并激活 Match Path
        first.setMatchPath(false)
        first.toggleMode(.fuzzy)
        XCTAssertEqual(first.matchPathIndicator(query: "docs"), .inactive)
        first.enableMatchPathForSearch()
        XCTAssertEqual(first.mode, .auto)
        XCTAssertTrue(first.matchPath)
        XCTAssertEqual(first.matchPathIndicator(query: "docs"), .locked)

        // 外部商店翻转为 true 同步到处于模糊模式的会话时，同样自动退出模糊模式
        first.setMatchPath(true)
        XCTAssertTrue(second.syncMatchPathFromStore())
        second.toggleMode(.fuzzy)
        first.setMatchPath(false)
        XCTAssertTrue(second.syncMatchPathFromStore())
        XCTAssertEqual(second.mode, .fuzzy, "同步为 false 不应退出模糊模式")
        first.setMatchPath(true)
        XCTAssertTrue(second.syncMatchPathFromStore())
        XCTAssertEqual(second.mode, .auto, "同步为 true 时应退出模糊模式使完整路径生效")
        XCTAssertTrue(second.matchPath)
    }

    func testRecentHistoryPrefixMergeAndGuards() {
        let history = RecentSearchHistory(defaults: defaults)

        XCTAssertFalse(history.record("v2ray", hasResults: false), "零命中不归档")
        XCTAssertFalse(history.record(" a ", hasResults: true), "单字符碎片不归档")
        XCTAssertTrue(history.record("v2ray", hasResults: true))
        XCTAssertTrue(history.record("v2rayn", hasResults: true))
        XCTAssertEqual(history.entries, ["v2rayn"], "更短前缀被新词合并")
        XCTAssertTrue(history.record("v2", hasResults: true))
        XCTAssertEqual(history.entries, ["v2", "v2rayn"], "更长的已归档词不被短词删除")
        XCTAssertFalse(history.record("v2", hasResults: true), "队列未变化时报告无变更")

        for i in 0..<12 { history.record("query\(i)xx", hasResults: true) }
        XCTAssertEqual(history.entries.count, RecentSearchHistory.capacity)

        history.remove("QUERY11XX")
        XCTAssertFalse(history.entries.contains("query11xx"))
        history.clear()
        XCTAssertTrue(history.entries.isEmpty)
    }

    func testHistoryDisplayTitleKeepsHeadAndTail() {
        XCTAssertEqual(RecentSearchHistory.truncatedDisplayTitle("short"), "short")
        let long = String(repeating: "a", count: 20) + String(repeating: "b", count: 30)
        let title = RecentSearchHistory.truncatedDisplayTitle(long)
        XCTAssertEqual(title.count, RecentSearchHistory.maxDisplayLength)
        XCTAssertTrue(title.hasPrefix("aaaa"))
        XCTAssertTrue(title.hasSuffix("bbbb"))
        XCTAssertTrue(title.contains("…"))
    }

    func testApplyExternalSearchResetsModesPreservesMatchPathUnlessSpecified() {
        let session = makeSession(clock: ManualClock(), defaultSort: .modifiedDesc) { [unowned self] _ in
            self.response([])
        }
        session.toggleMode(.regex)
        session.cycleCaseSensitivity()
        session.setMatchPath(true)
        session.sort = .sizeAsc

        // 传入新查询但省略 mode/case/matchPath/sort：重置旧锁定的 mode/case/sort，保留既有 matchPath 持久化偏好
        let effect1 = session.applyExternalSearch(
            ExternalSearchRequest(query: "report", selectPath: "/tmp/report.pdf"),
            currentQuery: ""
        )
        XCTAssertEqual(effect1, .applyQuery("report"))
        XCTAssertEqual(session.mode, .auto)
        XCTAssertEqual(session.caseSensitivity, .auto)
        XCTAssertTrue(session.matchPath)
        XCTAssertTrue(defaults.bool(forKey: SearchSession.matchPathDefaultsKey))
        XCTAssertEqual(session.sort, .modifiedDesc)
        XCTAssertFalse(session.noteQuery("report"))

        // 显式传参时全量覆盖并同步 matchPath
        let effect2 = session.applyExternalSearch(
            ExternalSearchRequest(
                query: "cfg",
                selectPath: "/etc/cfg",
                searchMode: .fuzzy,
                caseSensitivity: .sensitive,
                matchPath: false,
                sort: .sizeDesc
            ),
            currentQuery: "report"
        )
        XCTAssertEqual(effect2, .applyQuery("cfg"))
        XCTAssertEqual(session.mode, .fuzzy)
        XCTAssertEqual(session.caseSensitivity, .sensitive)
        XCTAssertFalse(session.matchPath)
        XCTAssertFalse(defaults.bool(forKey: SearchSession.matchPathDefaultsKey))
        XCTAssertEqual(session.sort, .sizeDesc)
        XCTAssertEqual(session.pendingSelectionPath, "/etc/cfg")

        // 仅唤醒不传新查询时：无参数变化返回 activateOnly，参数变更且当前查询非空返回 refreshCurrentQuery
        XCTAssertEqual(
            session.applyExternalSearch(ExternalSearchRequest(), currentQuery: "cfg"),
            .activateOnly
        )
        XCTAssertEqual(
            session.applyExternalSearch(ExternalSearchRequest(matchPath: true), currentQuery: "  "),
            .activateOnly
        )
        XCTAssertEqual(
            session.applyExternalSearch(ExternalSearchRequest(matchPath: false), currentQuery: "cfg"),
            .refreshCurrentQuery
        )
        XCTAssertEqual(
            session.applyExternalSearch(ExternalSearchRequest(matchPath: true), currentQuery: "cfg"),
            .refreshCurrentQuery
        )
        XCTAssertEqual(session.mode, .auto)
        XCTAssertTrue(session.matchPath)
    }

    func testPendingSelectionDefersUntilIndexReadyAndClearsOnQueryMutations() {
        var ready = false
        let session = makeSession(clock: ManualClock(), isIndexReady: { ready }) { [unowned self] _ in
            self.response([])
        }

        _ = session.applyExternalSearch(
            ExternalSearchRequest(query: "report", selectPath: "/Users/me/report.pdf"),
            currentQuery: ""
        )
        XCTAssertEqual(session.consumePendingSelectionPath(), "/Users/me/report.pdf")
        XCTAssertEqual(session.pendingSelectionPath, "/Users/me/report.pdf", "索引未就绪前应保留待定位路径")

        ready = true
        XCTAssertEqual(session.consumePendingSelectionPath(), "/Users/me/report.pdf")
        XCTAssertNil(session.pendingSelectionPath, "索引就绪并消费后应自动清空")

        // noteQuery / adoptQuery / apply / invalidate 均自动作废挂起的预选路径
        ready = false
        _ = session.applyExternalSearch(
            ExternalSearchRequest(query: "a", selectPath: "/tmp/a.txt"),
            currentQuery: ""
        )
        XCTAssertTrue(session.noteQuery("ab"))
        XCTAssertNil(session.pendingSelectionPath)

        _ = session.applyExternalSearch(
            ExternalSearchRequest(query: "a", selectPath: "/tmp/a.txt"),
            currentQuery: ""
        )
        session.adoptQuery("history-item")
        XCTAssertNil(session.pendingSelectionPath)

        _ = session.applyExternalSearch(
            ExternalSearchRequest(query: "a", selectPath: "/tmp/a.txt"),
            currentQuery: ""
        )
        session.apply(SearchHandoffState(query: "handoff", mode: .auto, caseSensitivity: .auto))
        XCTAssertNil(session.pendingSelectionPath)

        _ = session.applyExternalSearch(
            ExternalSearchRequest(query: "a", selectPath: "/tmp/a.txt"),
            currentQuery: ""
        )
        session.invalidate()
        XCTAssertNil(session.pendingSelectionPath)
    }
}
