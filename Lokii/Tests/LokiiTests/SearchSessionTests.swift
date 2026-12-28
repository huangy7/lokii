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
            hint: nil,
            hasMore: false
        )
    }

    private func makeSession(
        clock: ManualClock,
        notificationCenter: NotificationCenter = NotificationCenter(),
        defaultSort: FfiSearchSort = .relevance,
        isIndexReady: @escaping () -> Bool = { true },
        now: @escaping () -> TimeInterval = { 0 },
        onSearch: @escaping (SearchSession.Request) -> FfiSearchResponse
    ) -> SearchSession {
        SearchSession(
            search: onSearch,
            history: RecentSearchHistory(defaults: defaults),
            scheduler: clock.scheduler,
            defaults: defaults,
            notificationCenter: notificationCenter,
            defaultSort: defaultSort,
            isIndexReady: isIndexReady,
            now: now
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

    func testScopeTransitionsStickyAcrossQueryChangesAndThreeLevelStepOut() {
        let session = makeSession(clock: ManualClock(), defaultSort: .modifiedDesc) { [unowned self] _ in
            self.response([])
        }
        XCTAssertEqual(session.scope, .all)
        XCTAssertTrue(session.scope.isUnconstrained)
        XCTAssertNil(session.scope.activePathForInsertIn)

        // 切换位置清空子目录与聚焦根，并把排序恢复为默认排序；重复设置同一位置保持幂等
        session.sort = .sizeAsc
        XCTAssertTrue(session.setLocation(.volume(volumeId: "vol-1"), displayName: "Home2"))
        XCTAssertEqual(session.scope.location, .volume(volumeId: "vol-1"))
        XCTAssertEqual(session.scope.locationDisplayName, "Home2")
        XCTAssertNil(session.scope.directoryPath)
        XCTAssertNil(session.scope.focusedDirectoryRoot)
        XCTAssertEqual(session.sort, .modifiedDesc)
        XCTAssertFalse(session.scope.isUnconstrained)
        XCTAssertFalse(session.setLocation(.volume(volumeId: "vol-1"), displayName: "Home2"))

        // 设置目录作用域与聚焦目录：保留 location，request 与 defaultResultsRequest 自动携带作用域
        XCTAssertTrue(session.focusDirectory("/Volumes/Home2/video/"))
        XCTAssertEqual(session.scope.focusedDirectoryRoot, "/Volumes/Home2/video")
        XCTAssertEqual(session.scope.directoryPath, "/Volumes/Home2/video")
        XCTAssertEqual(session.scope.activePathForInsertIn, "/Volumes/Home2/video")
        XCTAssertFalse(session.focusDirectory("/Volumes/Home2/video"))

        XCTAssertTrue(session.setDirectoryScope("/Volumes/Home2/video/archive/"))
        XCTAssertEqual(session.scope.directoryPath, "/Volumes/Home2/video/archive")
        XCTAssertEqual(session.scope.activePathForInsertIn, "/Volumes/Home2/video/archive")
        XCTAssertEqual(
            session.request(for: "*.pdf"),
            SearchSession.Request(
                query: "*.pdf",
                mode: .auto,
                caseSensitivity: .auto,
                sort: .modifiedDesc,
                matchPath: false,
                location: .volume(volumeId: "vol-1"),
                scopeDir: "/Volumes/Home2/video/archive",
                limitOverride: nil
            )
        )
        XCTAssertEqual(
            session.request(for: "*.pdf", scopeDirOverride: "/Volumes/Home2/books", limitOverride: 1500),
            SearchSession.Request(
                query: "*.pdf",
                mode: .auto,
                caseSensitivity: .auto,
                sort: .modifiedDesc,
                matchPath: false,
                location: .volume(volumeId: "vol-1"),
                scopeDir: "/Volumes/Home2/books",
                limitOverride: 1500
            )
        )
        XCTAssertEqual(
            session.defaultResultsRequest(),
            SearchSession.Request(
                query: "*",
                mode: .wildcard,
                caseSensitivity: .auto,
                sort: .modifiedDesc,
                matchPath: false,
                location: .volume(volumeId: "vol-1"),
                scopeDir: "/Volumes/Home2/video/archive",
                limitOverride: nil
            )
        )

        // 修改或清空搜索词保持作用域粘性，仅复位分页状态
        XCTAssertNotNil(session.advancePagination())
        XCTAssertTrue(session.noteQuery("architecture"))
        XCTAssertEqual(session.scope.location, .volume(volumeId: "vol-1"))
        XCTAssertEqual(session.scope.focusedDirectoryRoot, "/Volumes/Home2/video")
        XCTAssertEqual(session.scope.directoryPath, "/Volumes/Home2/video/archive")
        XCTAssertNil(session.resultLimitOverride)
        XCTAssertEqual(session.loadMoreClickCount, 0)
        XCTAssertTrue(session.noteQuery(""))
        XCTAssertEqual(session.scope.location, .volume(volumeId: "vol-1"))
        XCTAssertEqual(session.scope.focusedDirectoryRoot, "/Volumes/Home2/video")
        XCTAssertEqual(session.scope.directoryPath, "/Volumes/Home2/video/archive")

        // setDirectoryScope(nil) 在存在聚焦根时回到聚焦根
        XCTAssertTrue(session.setDirectoryScope(nil))
        XCTAssertEqual(session.scope.directoryPath, "/Volumes/Home2/video")
        XCTAssertFalse(session.setDirectoryScope(nil))

        // exitDirectoryFocus 保留 location 并清除聚焦根与子目录
        XCTAssertTrue(session.setDirectoryScope("/Volumes/Home2/video/archive"))
        XCTAssertTrue(session.exitDirectoryFocus())
        XCTAssertEqual(session.scope.location, .volume(volumeId: "vol-1"))
        XCTAssertNil(session.scope.focusedDirectoryRoot)
        XCTAssertNil(session.scope.directoryPath)
        XCTAssertFalse(session.exitDirectoryFocus())

        // 三级逐级回退：directoryPath -> focusedDirectoryRoot -> location -> false
        XCTAssertTrue(session.focusDirectory("/Volumes/Home2/video"))
        XCTAssertTrue(session.setDirectoryScope("/Volumes/Home2/video/sub"))
        XCTAssertTrue(session.stepOutScope())
        XCTAssertEqual(session.scope.directoryPath, "/Volumes/Home2/video")
        XCTAssertEqual(session.scope.focusedDirectoryRoot, "/Volumes/Home2/video")
        XCTAssertEqual(session.scope.location, .volume(volumeId: "vol-1"))

        XCTAssertTrue(session.stepOutScope())
        XCTAssertNil(session.scope.directoryPath)
        XCTAssertNil(session.scope.focusedDirectoryRoot)
        XCTAssertEqual(session.scope.location, .volume(volumeId: "vol-1"))

        XCTAssertTrue(session.stepOutScope())
        XCTAssertEqual(session.scope, .all)
        XCTAssertFalse(session.stepOutScope())

        // setLocalRootScope 与 clearScope
        XCTAssertTrue(session.setLocalRootScope("/Users/me/Codes/"))
        XCTAssertEqual(session.scope.location, .localOnly)
        XCTAssertNil(session.scope.locationDisplayName)
        XCTAssertEqual(session.scope.focusedDirectoryRoot, "/Users/me/Codes")
        XCTAssertEqual(session.scope.directoryPath, "/Users/me/Codes")
        XCTAssertFalse(session.setLocalRootScope("/Users/me/Codes"))
        XCTAssertTrue(session.clearScope())
        XCTAssertEqual(session.scope, .all)
        XCTAssertFalse(session.clearScope())

        // 卷位置省略 displayName 时重复设置保持幂等，不触发无效分页/排序重置
        XCTAssertTrue(session.setLocation(.volume(volumeId: "vol-1"), displayName: "Home2"))
        XCTAssertNotNil(session.advancePagination())
        XCTAssertFalse(session.setLocation(.volume(volumeId: "vol-1"), displayName: nil))
        XCTAssertNotNil(session.resultLimitOverride)
        XCTAssertTrue(session.clearScope())

        // 外部深链接：纯唤醒保留作用域，携带 query 或 selectPath 时强制复位为 .all
        XCTAssertTrue(session.setLocation(.volume(volumeId: "vol-1"), displayName: "Home2"))
        XCTAssertEqual(
            session.applyExternalSearch(ExternalSearchRequest(matchPath: true), currentQuery: ""),
            .activateOnly
        )
        XCTAssertEqual(session.scope.location, .volume(volumeId: "vol-1"))

        XCTAssertEqual(
            session.applyExternalSearch(ExternalSearchRequest(query: "report"), currentQuery: ""),
            .applyQuery("report")
        )
        XCTAssertEqual(session.scope, .all)

        XCTAssertTrue(session.setLocation(.volume(volumeId: "vol-1"), displayName: "Home2"))
        XCTAssertEqual(
            session.applyExternalSearch(ExternalSearchRequest(selectPath: "/tmp/file.txt"), currentQuery: ""),
            .applyQuery("")
        )
        XCTAssertEqual(session.scope, .all)

        // effectiveTreeRootPrefix 规则校验
        let volStatus = TestFixture.volumeStatus(
            volumeId: "vol-1",
            configuredPath: "/Volumes/Home2",
            activePath: "/Volumes/Home2-1/",
            displayName: "Home2",
            kind: "external",
            state: .online,
            entryCount: 100,
            isRemounted: true,
            hasCache: true
        )
        let volConfiguredOnly = TestFixture.volumeStatus(
            volumeId: "vol-2",
            configuredPath: "/Volumes/Archive/",
            activePath: nil,
            displayName: "Archive",
            kind: "network",
            state: .offline,
            entryCount: 42,
            hasCache: true
        )
        XCTAssertNil(SearchScope.all.effectiveTreeRootPrefix(volumeStatuses: [volStatus], localRoots: ["/Users/me"]))
        XCTAssertEqual(
            SearchScope(location: .volume(volumeId: "vol-1"), directoryPath: nil, locationDisplayName: "Home2", focusedDirectoryRoot: nil)
                .effectiveTreeRootPrefix(volumeStatuses: [volStatus], localRoots: ["/Users/me"]),
            "/Volumes/Home2-1"
        )
        XCTAssertEqual(
            SearchScope(location: .volume(volumeId: "vol-2"), directoryPath: nil, locationDisplayName: "Archive", focusedDirectoryRoot: nil)
                .effectiveTreeRootPrefix(volumeStatuses: [volStatus, volConfiguredOnly], localRoots: ["/Users/me"]),
            "/Volumes/Archive"
        )
        XCTAssertEqual(
            SearchScope(location: .volume(volumeId: "vol-1"), directoryPath: nil, locationDisplayName: "Home2", focusedDirectoryRoot: "/Volumes/Home2-1/video/")
                .effectiveTreeRootPrefix(volumeStatuses: [volStatus], localRoots: ["/Users/me"]),
            "/Volumes/Home2-1/video"
        )
        XCTAssertEqual(
            SearchScope(location: .localOnly, directoryPath: nil, locationDisplayName: "本机", focusedDirectoryRoot: nil)
                .effectiveTreeRootPrefix(volumeStatuses: [volStatus], localRoots: ["/Users/me/", "/Users/me", "/Volumes/Home2/sub"]),
            "/Users/me"
        )
        XCTAssertNil(
            SearchScope(location: .localOnly, directoryPath: nil, locationDisplayName: "本机", focusedDirectoryRoot: nil)
                .effectiveTreeRootPrefix(volumeStatuses: [volStatus], localRoots: ["/Users/me", "/Users/shared"])
        )
    }

    func testHandoffRoundTripPreservesSearchScope() {
        let source = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }
        XCTAssertTrue(source.setLocation(.volume(volumeId: "vol-home2"), displayName: "Home2"))
        XCTAssertTrue(source.focusDirectory("/Volumes/Home2/video"))
        XCTAssertTrue(source.setDirectoryScope("/Volumes/Home2/video/swift"))
        XCTAssertEqual(source.advancePagination(), 1500)

        let state = source.handoffState(query: "report")
        XCTAssertEqual(state.scope.location, .volume(volumeId: "vol-home2"))
        XCTAssertEqual(state.scope.locationDisplayName, "Home2")
        XCTAssertEqual(state.scope.focusedDirectoryRoot, "/Volumes/Home2/video")
        XCTAssertEqual(state.scope.directoryPath, "/Volumes/Home2/video/swift")

        let target = makeSession(clock: ManualClock()) { [unowned self] _ in self.response([]) }
        XCTAssertEqual(target.advancePagination(), 1500)
        target.apply(state)

        XCTAssertEqual(target.scope, source.scope)
        XCTAssertNil(target.resultLimitOverride, "跨形态移交后临时分页上限应复位为配置基准")
        XCTAssertEqual(target.loadMoreClickCount, 0)
        XCTAssertEqual(target.request(for: "report").location, .volume(volumeId: "vol-home2"))
        XCTAssertEqual(target.request(for: "report").scopeDir, "/Volumes/Home2/video/swift")
        XCTAssertNil(target.request(for: "report").limitOverride)
    }

    func testPaginationDoublingCapAndResetOnStateChange() {
        var configuredLimit: UInt64 = 500
        let session = SearchSession(
            search: { [unowned self] _ in self.response([]) },
            history: RecentSearchHistory(defaults: defaults),
            scheduler: ManualClock().scheduler,
            defaults: defaults,
            notificationCenter: NotificationCenter(),
            baseLimitProvider: { configuredLimit }
        )

        // 默认 baseLimit = 500：1500 (+1000) -> 3500 (+2000) -> 7500 (+4000) -> 10000 (+2500) -> nil
        let expectedDefaultSteps: [(UInt64, UInt64)] = [
            (1500, 1000),
            (3500, 2000),
            (7500, 4000),
            (10_000, 2500),
        ]
        var simulatedCount = 500
        for (expectedNew, expectedDelta) in expectedDefaultSteps {
            let offer = session.nextLoadMoreOffer(currentCount: simulatedCount, hasMore: true)
            XCTAssertEqual(offer?.newLimit, expectedNew)
            XCTAssertEqual(offer?.delta, expectedDelta)
            XCTAssertEqual(offer?.cap, 10_000)
            XCTAssertFalse(session.isAtPaginationCap(currentCount: simulatedCount, hasMore: true))

            XCTAssertEqual(session.advancePagination(), expectedNew)
            XCTAssertEqual(session.resultLimitOverride, expectedNew)
            XCTAssertEqual(session.request(for: "*.pdf").limitOverride, expectedNew)
            XCTAssertEqual(session.defaultResultsRequest().limitOverride, expectedNew)
            simulatedCount = Int(expectedNew)
        }
        XCTAssertNil(session.nextLoadMoreOffer(currentCount: 10_000, hasMore: true))
        XCTAssertNil(session.advancePagination())
        XCTAssertTrue(session.isAtPaginationCap(currentCount: 10_000, hasMore: true))
        XCTAssertFalse(session.isAtPaginationCap(currentCount: 10_000, hasMore: false))

        // 小基准 baseLimit = 200：按 +1000 / +2000 / +4000 扩到 10000
        let small1 = SearchPaginationPolicy.nextLoadMore(baseLimit: 200, currentCount: 200, hasMore: true, clickCount: 0)
        let small2 = SearchPaginationPolicy.nextLoadMore(baseLimit: 200, currentCount: 1200, hasMore: true, clickCount: 1)
        let small3 = SearchPaginationPolicy.nextLoadMore(baseLimit: 200, currentCount: 3200, hasMore: true, clickCount: 2)
        let small4 = SearchPaginationPolicy.nextLoadMore(baseLimit: 200, currentCount: 7200, hasMore: true, clickCount: 3)
        XCTAssertEqual(small1?.newLimit, 1200)
        XCTAssertEqual(small1?.delta, 1000)
        XCTAssertEqual(small2?.newLimit, 3200)
        XCTAssertEqual(small2?.delta, 2000)
        XCTAssertEqual(small3?.newLimit, 7200)
        XCTAssertEqual(small3?.delta, 4000)
        XCTAssertEqual(small4?.newLimit, 10_000)
        XCTAssertEqual(small4?.delta, 2800)

        // 大基准 baseLimit = 2000：4000 -> 8000 -> 10000 -> nil
        configuredLimit = 2000
        session.resetPagination()
        let offer1 = SearchPaginationPolicy.nextLoadMore(baseLimit: 2000, currentCount: 2000, hasMore: true, clickCount: 0)
        let offer2 = SearchPaginationPolicy.nextLoadMore(baseLimit: 2000, currentCount: 4000, hasMore: true, clickCount: 1)
        let offer3 = SearchPaginationPolicy.nextLoadMore(baseLimit: 2000, currentCount: 8000, hasMore: true, clickCount: 2)
        let offer4 = SearchPaginationPolicy.nextLoadMore(baseLimit: 2000, currentCount: 10_000, hasMore: true, clickCount: 3)
        XCTAssertEqual(offer1?.newLimit, 4000)
        XCTAssertEqual(offer1?.delta, 2000)
        XCTAssertEqual(offer2?.newLimit, 8000)
        XCTAssertEqual(offer2?.delta, 4000)
        XCTAssertEqual(offer3?.newLimit, 10_000)
        XCTAssertEqual(offer3?.delta, 2000)
        XCTAssertNil(offer4)

        // 溢出保护：超大 clickCount 不崩溃且返回 nil
        XCTAssertNil(SearchPaginationPolicy.nextLoadMore(baseLimit: 500, currentCount: 500, hasMore: true, clickCount: 100))
        XCTAssertNil(SearchPaginationPolicy.nextLoadMore(baseLimit: 500, currentCount: 500, hasMore: true, clickCount: Int.max))

        // 状态变更均复位 resultLimitOverride 与 loadMoreClickCount
        configuredLimit = 500
        let resetActions: [(String, () -> Void)] = [
            ("noteQuery", { _ = session.noteQuery("q-\(UUID().uuidString)") }),
            ("setLocation", { _ = session.setLocation(.volume(volumeId: "v-\(UUID().uuidString)"), displayName: "D") }),
            ("setDirectoryScope", { _ = session.setDirectoryScope("/tmp/dir-\(UUID().uuidString)") }),
            ("focusDirectory", { _ = session.focusDirectory("/tmp/focus-\(UUID().uuidString)") }),
            ("stepOutScope", { _ = session.stepOutScope() }),
            ("cycleCaseSensitivity", { session.cycleCaseSensitivity() }),
            ("toggleMode", { session.toggleMode(.fuzzy) }),
            ("toggleMatchPath", { session.toggleMatchPath() }),
        ]
        for (label, mutate) in resetActions {
            XCTAssertNotNil(session.advancePagination(), "\(label) 前应可推进分页")
            mutate()
            XCTAssertNil(session.resultLimitOverride, "\(label) 应复位 resultLimitOverride")
            XCTAssertEqual(session.loadMoreClickCount, 0, "\(label) 应复位 loadMoreClickCount")
        }
    }

    func testInsertInScopeFormatterWithSpacesAndDisjunction() {
        XCTAssertEqual(SearchScopeQueryFormatter.formatInToken(path: "/Volumes/Home2/"), "in:/Volumes/Home2")
        XCTAssertEqual(SearchScopeQueryFormatter.formatInToken(path: "/"), "in:/")
        XCTAssertEqual(SearchScopeQueryFormatter.formatInToken(path: "/Volumes/My Disk"), "in:\"/Volumes/My Disk\"")
        XCTAssertEqual(
            SearchScopeQueryFormatter.formatInToken(path: "/Volumes/A\"B"),
            "in:\"/Volumes/A\\\"B\""
        )

        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/My Disk", into: ""),
            "in:\"/Volumes/My Disk\""
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "in:/old report"),
            "report in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "in:\"/Old Disk\" report"),
            "report in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "foo | in:/old bar"),
            "foo in:/Volumes/Home2 | bar in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "\"foo|bar\""),
            "\"foo|bar\" in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "\"in:/keep\" foo"),
            "\"in:/keep\" foo in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "regex:a\\|b"),
            "regex:a\\|b in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "regex:a|b"),
            "regex:a|b in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "regex:\"foo in:/bar\" baz"),
            "regex:\"foo in:/bar\" baz in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "/a|b/i"),
            "/a|b/i in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "foo|bar", mode: .regex),
            "foo|bar in:/Volumes/Home2"
        )
        XCTAssertEqual(
            SearchScopeQueryFormatter.insertInScope(path: "/Volumes/Home2", into: "!in:/Trash report"),
            "!in:/Trash report in:/Volumes/Home2"
        )
    }

    func testSearchScopeDomainHelpersAndVolumeStatusPredicates() {
        let stats = FfiIndexStats(totalCount: 500, primaryCount: 180, isReady: true)
        let volOnline = TestFixture.volumeStatus(
            volumeId: "vol-1",
            configuredPath: "/Volumes/Home2",
            activePath: " /Volumes/Home2-1/ ",
            displayName: "Home2",
            kind: "network",
            state: .online,
            entryCount: 120,
            isRemounted: true,
            hasCache: true
        )
        let volOffline = TestFixture.volumeStatus(
            volumeId: "vol-off",
            configuredPath: "/Volumes/Cold",
            displayName: "",
            kind: "external",
            state: .offline,
            entryCount: 45,
            hasCache: true
        )
        let volMissingEmpty = TestFixture.volumeStatus(
            volumeId: "vol-miss",
            configuredPath: "/Volumes/Ghost",
            displayName: "Ghost",
            kind: "external",
            state: .missing,
            entryCount: 0,
            hasCache: false
        )

        XCTAssertFalse(volOnline.isOfflineOrMissing)
        XCTAssertTrue(volOffline.isOfflineOrMissing)
        XCTAssertTrue(volOffline.hasBrowsableCache)
        XCTAssertFalse(volMissingEmpty.isVisibleInScopeList)
        XCTAssertEqual(volOnline.effectiveRootPath, "/Volumes/Home2-1")
        XCTAssertEqual(volOffline.resolvedDisplayName, "Cold")

        // 本地根过滤统一排除卷子树并保留独立本地目录，且统一使用白名单边界避免前缀误伤
        let filteredRoots = SearchScope.filterLocalRoots(
            ["/Users/me/Docs/", "/Volumes/Home2/sub", "/Volumes/Home2-1/clip", "/Volumes/Home2-extra"],
            excludingVolumes: [volOnline]
        )
        XCTAssertEqual(Set(filteredRoots), Set(["/Users/me/Docs", "/Volumes/Home2-extra"]))

        // DisplayInfo & noMatchScopeName
        let volMissingDisplayScope = SearchScope(
            location: .volume(volumeId: "vol-off"),
            directoryPath: "/Volumes/Cold/archives/",
            locationDisplayName: nil,
            focusedDirectoryRoot: nil
        )
        let info = volMissingDisplayScope.displayInfo(volumeStatuses: [volOffline], stats: stats)
        XCTAssertEqual(info.name, "Cold")
        XCTAssertEqual(info.entryCount, 45)
        XCTAssertTrue(info.isOffline)
        XCTAssertEqual(info.resolvedScope.locationDisplayName, "Cold")
        XCTAssertTrue(volMissingDisplayScope.hasUnfocusedSubdirectory)
        XCTAssertEqual(
            volMissingDisplayScope.noMatchScopeName(volumeStatuses: [volOffline], stats: stats),
            "Cold / archives"
        )

        // 聚焦根目录存在且无更深子目录时，hasUnfocusedSubdirectory 必须为 false（忽略尾斜杠差异）
        let focusedSameDir = SearchScope(
            location: .localOnly,
            directoryPath: "/Users/me/Codes/",
            locationDisplayName: "STALE",
            focusedDirectoryRoot: "/Users/me/Codes"
        )
        XCTAssertFalse(focusedSameDir.hasUnfocusedSubdirectory)
        XCTAssertEqual(focusedSameDir.resolvedLocationTitle, L("search.sidebar.location.local"))
        XCTAssertEqual(focusedSameDir.noMatchScopeName(volumeStatuses: [], stats: stats), "Codes")
    }

    func testHistoryLifecycleCollapsesSameLineageAndClearsOnZeroMatchOrError() {
        var currentTime: TimeInterval = 10.0
        var nextResponse = response(["item"])
        let clock = ManualClock()
        let session = makeSession(clock: clock, now: { currentTime }) { _ in nextResponse }
        var didChangeCount = 0
        session.onHistoryDidChange = { didChangeCount += 1 }

        // 同源输入与叠加过滤器：不产生任何中间碎片写盘
        for query in ["rep", "report", "report.pdf", "type:document report.pdf"] {
            XCTAssertTrue(session.noteQuery(query))
            session.run(session.request(for: query)) { _ in }
            currentTime += 0.3
        }
        XCTAssertEqual(session.pendingHistoryQuery, "type:document report.pdf")
        XCTAssertTrue(session.history.entries.isEmpty)
        XCTAssertEqual(didChangeCount, 0)

        // 同源继续输入变为零结果或语法报错：清空候选，避免误记先前前缀或无效查询
        nextResponse = response([])
        XCTAssertTrue(session.noteQuery("type:document report.pdf_2026"))
        session.run(session.request(for: "type:document report.pdf_2026")) { _ in }
        XCTAssertNil(session.pendingHistoryQuery)
        XCTAssertFalse(session.endViewing(reason: .dismissed))
        XCTAssertTrue(session.history.entries.isEmpty)

        nextResponse = response(["report"])
        XCTAssertTrue(session.noteQuery("report"))
        session.run(session.request(for: "report")) { _ in }
        nextResponse = FfiSearchResponse(
            results: response(["report"]).results,
            error: "syntax error",
            isCaseSensitive: false,
            effectiveMode: .auto,
            hint: nil,
            hasMore: false
        )
        XCTAssertTrue(session.noteQuery("report["))
        session.run(session.request(for: "report[")) { _ in }
        XCTAssertNil(session.pendingHistoryQuery)
        XCTAssertFalse(session.endViewing(reason: .dismissed))
        XCTAssertTrue(session.history.entries.isEmpty)

        // 单字符查询忽略
        nextResponse = response(["a"])
        XCTAssertTrue(session.noteQuery("a"))
        session.run(session.request(for: "a")) { _ in }
        XCTAssertNil(session.pendingHistoryQuery)
        XCTAssertFalse(session.endViewing(reason: .dismissed))
        XCTAssertTrue(session.history.entries.isEmpty)

        // defaultResultsRequest（trackHistory: false）不记录也不清除现有候选
        nextResponse = response(["nginx.conf"])
        XCTAssertTrue(session.noteQuery("nginx.conf"))
        session.run(session.request(for: "nginx.conf")) { _ in }
        nextResponse = response(["default.txt"])
        session.run(session.defaultResultsRequest(), trackHistory: false) { _ in }
        XCTAssertEqual(session.pendingHistoryQuery, "nginx.conf")
        XCTAssertTrue(session.history.entries.isEmpty)
        XCTAssertEqual(didChangeCount, 0)
    }

    func testHistoryLifecycleCommitsOnCloseClearConsumedAndPreventsResurrection() {
        var currentTime: TimeInterval = 50.0
        let nextResponse = response(["hit"])
        let clock = ManualClock()
        let session = makeSession(clock: clock, now: { currentTime }) { _ in nextResponse }
        var didChangeCount = 0
        session.onHistoryDidChange = { didChangeCount += 1 }

        // 即使只停留 0.2s，关窗时只要匹配当前查询仍立即入库，且不触发 onHistoryDidChange（避免淡出卡顿）
        XCTAssertTrue(session.noteQuery("nginx.conf"))
        session.run(session.request(for: "nginx.conf")) { _ in }
        currentTime = 50.2
        XCTAssertTrue(session.endViewing(reason: .dismissed))
        XCTAssertEqual(session.history.entries, ["nginx.conf"])
        XCTAssertNil(session.pendingHistoryQuery)
        XCTAssertEqual(didChangeCount, 0)

        // Bug 1 回归：通过 adoptQuery("")（如过滤气泡「全部清除」）清空过滤词时自动提交并通知 UI
        session.adoptQuery("type:code")
        session.run(session.request(for: "type:code")) { _ in }
        session.adoptQuery("")
        XCTAssertEqual(session.history.entries, ["type:code", "nginx.conf"])
        XCTAssertEqual(didChangeCount, 1)

        // 若输入框已变成尚未返回结果的新查询，关窗丢弃旧候选避免误记前缀
        XCTAssertTrue(session.noteQuery("report"))
        session.run(session.request(for: "report")) { _ in }
        XCTAssertTrue(session.noteQuery("report_xyz"))
        XCTAssertFalse(session.endViewing(reason: .dismissed))
        XCTAssertNil(session.pendingHistoryQuery)
        XCTAssertEqual(session.history.entries, ["type:code", "nginx.conf"])

        // Bug 2 回归：消费结果后不再重复提交；随后输入未确认查询再消费也不得误记新词
        XCTAssertTrue(session.noteQuery("strongSwan"))
        session.run(session.request(for: "strongSwan")) { _ in }
        XCTAssertTrue(session.noteResultConsumed())
        XCTAssertEqual(session.history.entries.first, "strongSwan")
        XCTAssertEqual(didChangeCount, 2)
        XCTAssertFalse(session.endViewing(reason: .dismissed))
        XCTAssertTrue(session.noteQuery("*.pdf_notfound"))
        XCTAssertFalse(session.noteResultConsumed())
        XCTAssertEqual(session.history.entries.first, "strongSwan")

        // 无候选时直接消费也不得记录未搜索的输入
        session.adoptQuery("xy")
        XCTAssertFalse(session.noteResultConsumed())
        XCTAssertEqual(session.history.entries.first, "strongSwan")

        // Bug 3 回归：显式删除或清空历史后，关窗不得把已删条目写回
        XCTAssertTrue(session.noteQuery("Makefile"))
        session.run(session.request(for: "Makefile")) { _ in }
        session.removeHistoryEntry("Makefile")
        XCTAssertEqual(didChangeCount, 3)
        XCTAssertFalse(session.endViewing(reason: .dismissed))
        XCTAssertFalse(session.history.entries.contains("Makefile"))

        XCTAssertTrue(session.noteQuery("Cargo.toml"))
        session.run(session.request(for: "Cargo.toml")) { _ in }
        session.clearHistory()
        XCTAssertEqual(didChangeCount, 4)
        XCTAssertFalse(session.endViewing(reason: .dismissed))
        XCTAssertTrue(session.history.entries.isEmpty)
    }

    func testHistoryLifecycleTopicPivotRespectsDwellAndPreservesMatchedAtOnSameQueryRefresh() {
        var currentTime: TimeInterval = 100.0
        let clock = ManualClock()
        let session = makeSession(clock: clock, now: { currentTime }) { [unowned self] _ in self.response(["hit"]) }
        var didChangeCount = 0
        session.onHistoryDidChange = { didChangeCount += 1 }

        // 短暂误输（0.4s < 1.2s）后切到新主题：不记录旧词
        XCTAssertTrue(session.noteQuery("am"))
        session.run(session.request(for: "am")) { _ in }
        currentTime = 100.4
        XCTAssertTrue(session.noteQuery("Makefile"))
        session.run(session.request(for: "Makefile")) { _ in }
        XCTAssertTrue(session.history.entries.isEmpty)
        XCTAssertEqual(session.pendingHistoryQuery, "Makefile")
        XCTAssertEqual(didChangeCount, 0)

        // 同词刷新（如切排序/分页）不重置 matchedAt，确保停留时长按首次命中累积
        currentTime = 101.1 // Makefile 已停留 0.7s
        session.run(session.request(for: "Makefile")) { _ in }
        currentTime = 101.7 // 距首次命中 1.3s >= 1.2s，距同词刷新仅 0.6s
        XCTAssertTrue(session.noteQuery("strongSwan"))
        session.run(session.request(for: "strongSwan")) { _ in }
        XCTAssertEqual(session.history.entries, ["Makefile"])
        XCTAssertEqual(session.pendingHistoryQuery, "strongSwan")
        XCTAssertEqual(didChangeCount, 1)

        // 模式移交接收端清空残留候选
        session.apply(SearchHandoffState(query: "strongSwan", mode: .auto, caseSensitivity: .auto))
        XCTAssertNil(session.pendingHistoryQuery)
    }
}
