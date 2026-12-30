import Cocoa
import XCTest
@testable import LokiiAppLib

final class SearchInputTests: XCTestCase {
    private final class MockIMETextView: NSTextView {
        var isMarked = false
        override func hasMarkedText() -> Bool { isMarked }
    }

    private final class MockEditableSearchField: NSSearchField {
        let mockEditor = MockIMETextView()
        override func currentEditor() -> NSText? { mockEditor }
    }

    private final class FakeFilterPresentation: SearchFilterPresentation {
        var isPresented = false
        var currentFilterState = FilterState()
        var isEditingInternalTextField = false
        var dismissesBeforeRecentDropdown = true
        var dismissesOnWindowHide = true
        var onFilterStateEdited: ((FilterState) -> Void)?

        var toggleCalls = 0
        var closeCalls = 0
        var localizationReloadCalls = 0
        var displayedUpdates: [FilterState] = []

        func updateDisplayedFilterState(_ state: FilterState) {
            currentFilterState = state
            displayedUpdates.append(state)
        }

        func toggleFilterPresentation(relativeTo anchorView: NSView, initialState: FilterState) {
            toggleCalls += 1
            isPresented.toggle()
            if isPresented {
                currentFilterState = initialState
            }
        }

        func closeFilterPresentation() {
            closeCalls += 1
            isPresented = false
        }

        func reloadLocalization() {
            localizationReloadCalls += 1
        }
    }

    private final class FakeSearchInputHost: SearchInputHost {
        var canPerformSearch = true
        var hasVisibleResults = false
        let recentSearchDropdownAnchorView = NSView(frame: NSRect(x: 0, y: 0, width: 320, height: 28))
        var recentSearchDropdownHorizontalInset: CGFloat = 0

        var changedQueries: [(query: String, wasEmpty: Bool, isNowEmpty: Bool, hasInlineScope: Bool)] = []
        var changedExecutions: [SearchInputQueryExecution] = []
        var committedQueries: [(query: String, source: SearchInputCommitSource)] = []
        var modeChangedQueries: [String] = []
        var returnSubmissions: [Bool] = []
        var verticalNavCalls: [SearchInputNavigationDirection] = []
        var verticalNavResult = true
        var stepOutScopeCalls = 0
        var escapeCalls = 0
        var displayedQueries: [String] = []
        var historyUpdates: [[String]] = []

        func searchInput(
            _ input: SearchInputController,
            didChangeQuery query: String,
            snapshot: QueryAnalysisSnapshot,
            wasEmpty: Bool,
            isNowEmpty: Bool,
            execution: SearchInputQueryExecution
        ) {
            changedQueries.append((query, wasEmpty, isNowEmpty, snapshot.hasInlineScope))
            changedExecutions.append(execution)
        }

        func searchInput(
            _ input: SearchInputController,
            didCommitQuery query: String,
            snapshot: QueryAnalysisSnapshot,
            source: SearchInputCommitSource
        ) {
            committedQueries.append((query, source))
        }

        func searchInput(
            _ input: SearchInputController,
            didChangeModeForQuery query: String,
            snapshot: QueryAnalysisSnapshot
        ) {
            modeChangedQueries.append(query)
        }

        func searchInputDidSubmitReturn(_ input: SearchInputController, commandModifier: Bool) {
            returnSubmissions.append(commandModifier)
        }

        func searchInput(
            _ input: SearchInputController,
            handleVerticalNavigation direction: SearchInputNavigationDirection,
            textView: NSTextView
        ) -> Bool {
            verticalNavCalls.append(direction)
            return verticalNavResult
        }

        func searchInputDidRequestStepOutScope(_ input: SearchInputController) -> Bool {
            stepOutScopeCalls += 1
            return true
        }

        func searchInputDidRequestEscape(_ input: SearchInputController) {
            escapeCalls += 1
        }

        func searchInput(_ input: SearchInputController, didUpdateDisplayedQuery query: String) {
            displayedQueries.append(query)
        }

        func searchInput(_ input: SearchInputController, didUpdateRecentHistory entries: [String]) {
            historyUpdates.append(entries)
        }
    }

    private func makeDefaults() -> (UserDefaults, String) {
        let suiteName = "SearchInputTests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        return (defaults, suiteName)
    }

    private func makeSession(defaults: UserDefaults) -> SearchSession {
        SearchSession(
            search: { _ in
                FfiSearchResponse(
                    results: [],
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: false
                )
            },
            history: RecentSearchHistory(defaults: defaults),
            scheduler: SearchSession.Scheduler(
                background: { $0() },
                main: { $0() },
                mainAfter: { _, work in work.perform() }
            ),
            defaults: defaults
        )
    }

    func testSinglePassQueryAnalysisCachingAcrossTypingFilterAndResponse() {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        var analyzeCallCount = 0
        let session = makeSession(defaults: defaults)
        let field = NSSearchField()
        let filter = FakeFilterPresentation()
        let host = FakeSearchInputHost()
        let input = SearchInputController(
            session: session,
            searchField: field,
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: filter,
            recentSearchDropdownController: RecentSearchDropdownController(animates: false),
            queryAnalyzer: { query, mode in
                analyzeCallCount += 1
                return analyzeQuery(query: query, mode: mode)
            }
        )
        input.host = host
        analyzeCallCount = 0

        field.stringValue = "report type:code"
        input.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
        XCTAssertEqual(analyzeCallCount, 1, "单次击键只应跨 FFI 调用一次 analyzeQuery")
        XCTAssertEqual(input.controlsView.filterButton.activeCount, 1)
        XCTAssertEqual(host.changedQueries.count, 1)

        // 读取过滤状态、行内作用域标记与响应回填均命中同一缓存快照
        XCTAssertEqual(input.currentFilterState.selectedTypes, [.code])
        XCTAssertFalse(input.currentSnapshot.hasInlineScope)
        input.applySearchResponse(FfiSearchResponse(
            results: [],
            error: nil,
            isCaseSensitive: true,
            effectiveMode: .substring,
            hint: nil,
            hasMore: false
        ))
        XCTAssertEqual(analyzeCallCount, 1, "缓存命中时不得再次调用 analyzeQuery")
        XCTAssertEqual(input.controlsView.caseSensitivityButton.visualState, .autoActive)

        // 切换模式会改变快照键，应重新分析一次
        input.toggleMode(.regex)
        XCTAssertEqual(analyzeCallCount, 2)
        XCTAssertEqual(input.controlsView.regexModeButton.visualState, .locked)
        XCTAssertEqual(host.modeChangedQueries, ["report type:code"])
    }

    func testModePillsDriveSessionIndicatorsAndFloatingBarDimming() {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let session = makeSession(defaults: defaults)
        let field = NSSearchField()
        let filter = FakeFilterPresentation()
        let floatingInput = SearchInputController(
            session: session,
            searchField: field,
            defaultFontSize: 20,
            controlsStyle: .floatingBar,
            filterPresentation: filter,
            recentSearchDropdownController: RecentSearchDropdownController(animates: false)
        )

        // 初始态全部未激活，悬浮条统一降暗为 0.82
        XCTAssertEqual(floatingInput.controlsView.caseSensitivityButton.alphaValue, 0.82, accuracy: 0.001)
        XCTAssertEqual(floatingInput.controlsView.fuzzyModeButton.alphaValue, 0.82, accuracy: 0.001)
        XCTAssertEqual(floatingInput.controlsView.regexModeButton.alphaValue, 0.82, accuracy: 0.001)
        XCTAssertEqual(floatingInput.controlsView.matchPathButton.alphaValue, 0.82, accuracy: 0.001)
        XCTAssertEqual(floatingInput.controlsView.filterButton.alphaValue, 0.82, accuracy: 0.001)

        // 大小写切换至 .insensitive (.inactiveSlashed) 时为用户显式锁定，保持全不透明
        floatingInput.controlsView.caseSensitivityButton.performClick(nil)
        XCTAssertEqual(floatingInput.controlsView.caseSensitivityButton.visualState, .locked)
        XCTAssertEqual(floatingInput.controlsView.caseSensitivityButton.alphaValue, 1.0, accuracy: 0.001)
        floatingInput.controlsView.caseSensitivityButton.performClick(nil)
        XCTAssertEqual(floatingInput.controlsView.caseSensitivityButton.visualState, .inactiveSlashed)
        XCTAssertEqual(floatingInput.controlsView.caseSensitivityButton.alphaValue, 1.0, accuracy: 0.001)

        // 完整路径开启后切入模糊模式，呈暂停斜杠态并降暗为 0.82
        floatingInput.controlsView.matchPathButton.performClick(nil)
        XCTAssertEqual(floatingInput.controlsView.matchPathButton.visualState, .locked)
        XCTAssertEqual(floatingInput.controlsView.matchPathButton.alphaValue, 1.0, accuracy: 0.001)
        floatingInput.controlsView.fuzzyModeButton.performClick(nil)
        XCTAssertEqual(floatingInput.controlsView.matchPathButton.visualState, .inactiveSlashed)
        XCTAssertEqual(floatingInput.controlsView.matchPathButton.alphaValue, 0.82, accuracy: 0.001)
        XCTAssertEqual(floatingInput.controlsView.fuzzyModeButton.alphaValue, 1.0, accuracy: 0.001)

        // 标准工具栏风格下未激活态始终保持全不透明
        let standardInput = SearchInputController(
            session: makeSession(defaults: defaults),
            searchField: NSSearchField(),
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: FakeFilterPresentation(),
            recentSearchDropdownController: RecentSearchDropdownController(animates: false)
        )
        XCTAssertEqual(standardInput.controlsView.caseSensitivityButton.alphaValue, 1.0, accuracy: 0.001)
        XCTAssertEqual(standardInput.controlsView.matchPathButton.alphaValue, 1.0, accuracy: 0.001)
        XCTAssertEqual(standardInput.controlsView.filterButton.alphaValue, 1.0, accuracy: 0.001)
    }

    func testIMESafeFilterEditDefersWriteAndFlushesOnCommit() {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let session = makeSession(defaults: defaults)
        let field = MockEditableSearchField()
        field.stringValue = "wenjian"
        field.mockEditor.string = "wenjian"
        field.mockEditor.isMarked = true

        let filter = FakeFilterPresentation()
        let host = FakeSearchInputHost()
        let input = SearchInputController(
            session: session,
            searchField: field,
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: filter,
            recentSearchDropdownController: RecentSearchDropdownController(animates: false)
        )
        input.host = host

        var codeFilter = FilterState()
        codeFilter.selectedTypes = [.code]
        filter.onFilterStateEdited?(codeFilter)

        // 组字期间不得覆写文本框，但角标先行提示已选数量
        XCTAssertEqual(field.mockEditor.string, "wenjian")
        XCTAssertEqual(input.controlsView.filterButton.activeCount, 1)
        XCTAssertTrue(host.committedQueries.isEmpty)

        // 提交文字结束组字后，下一次变动立即应用暂存过滤并推进光标到末尾
        field.mockEditor.isMarked = false
        field.mockEditor.string = "文件"
        field.stringValue = "文件"
        input.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))

        XCTAssertEqual(field.stringValue, "文件 type:code ")
        XCTAssertEqual(host.committedQueries.last?.source, .filterEdit)
        XCTAssertEqual(host.committedQueries.last?.query, "文件 type:code ")
        XCTAssertTrue(field.mockEditor.layoutManager is PillLayoutManager)
        XCTAssertEqual(field.mockEditor.selectedRange.location, ("文件 type:code " as NSString).length)
    }

    func testFilterPresentationSeamBehaviors() {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let session = makeSession(defaults: defaults)
        session.history.record("alpha", hasResults: true)

        let window = NSWindow(
            contentRect: NSRect(x: 100, y: 100, width: 500, height: 300),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        defer { window.close() }

        let host = FakeSearchInputHost()
        window.contentView?.addSubview(host.recentSearchDropdownAnchorView)

        let filter = FakeFilterPresentation()
        filter.dismissesBeforeRecentDropdown = true
        filter.dismissesOnWindowHide = true
        let input = SearchInputController(
            session: session,
            searchField: NSSearchField(),
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: filter,
            recentSearchDropdownController: RecentSearchDropdownController(animates: false)
        )
        input.host = host
        defer { input.closeTransientPopovers() }

        input.toggleFilterPresentation()
        XCTAssertTrue(filter.isPresented)
        input.toggleRecentSearchesDropdown()
        XCTAssertFalse(filter.isPresented, "dismissesBeforeRecentDropdown 为 true 时展开历史须先收起过滤面板")
        XCTAssertTrue(input.recentSearchDropdownController.isShown)

        input.toggleFilterPresentation()
        XCTAssertFalse(input.recentSearchDropdownController.isShown)
        XCTAssertTrue(filter.isPresented)
        input.closeTransientPopovers()
        XCTAssertFalse(filter.isPresented)

        // dismissesOnWindowHide 为 false 时，隐藏窗口保留内联过滤条状态
        filter.dismissesBeforeRecentDropdown = false
        filter.dismissesOnWindowHide = false
        input.toggleFilterPresentation()
        XCTAssertTrue(filter.isPresented)
        input.closeTransientPopovers()
        XCTAssertTrue(filter.isPresented)

        // 验证真实适配器契约差异
        let popoverAdapter = FilterPopoverController(animates: false)
        XCTAssertTrue(popoverAdapter.dismissesBeforeRecentDropdown)
        XCTAssertTrue(popoverAdapter.dismissesOnWindowHide)
        let inlineAdapter = FloatingInlineFilterBarAdapter(barView: FloatingInlineFilterBarView())
        XCTAssertFalse(inlineAdapter.dismissesBeforeRecentDropdown)
        XCTAssertFalse(inlineAdapter.dismissesOnWindowHide)
    }

    func testSharedKeyboardCommandsAndOptionFShortcut() throws {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let session = makeSession(defaults: defaults)
        session.history.record("report.pdf", hasResults: true)
        session.setLocation(.volume(volumeId: "vol-1"), displayName: "Ext")

        let window = NSWindow(
            contentRect: NSRect(x: 100, y: 100, width: 500, height: 300),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        defer { window.close() }

        let host = FakeSearchInputHost()
        window.contentView?.addSubview(host.recentSearchDropdownAnchorView)
        let field = NSSearchField()
        let input = SearchInputController(
            session: session,
            searchField: field,
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: FakeFilterPresentation(),
            recentSearchDropdownController: RecentSearchDropdownController(animates: false)
        )
        input.host = host
        defer { input.closeTransientPopovers() }

        let editor = MockIMETextView()
        editor.string = ""

        // IME 组字期间拦截 Backspace 与 Esc
        editor.isMarked = true
        XCTAssertFalse(input.control(field, textView: editor, doCommandBy: #selector(NSResponder.deleteBackward(_:))))
        XCTAssertEqual(host.stepOutScopeCalls, 0)
        XCTAssertFalse(input.control(field, textView: editor, doCommandBy: #selector(NSResponder.cancelOperation(_:))))
        XCTAssertEqual(host.escapeCalls, 0)

        // 非组字态：空框 Backspace 退栈、Esc 兜底
        editor.isMarked = false
        XCTAssertTrue(input.control(field, textView: editor, doCommandBy: #selector(NSResponder.deleteBackward(_:))))
        XCTAssertEqual(host.stepOutScopeCalls, 1)
        XCTAssertTrue(input.control(field, textView: editor, doCommandBy: #selector(NSResponder.cancelOperation(_:))))
        XCTAssertEqual(host.escapeCalls, 1)

        // 空框 + 无结果 + 有历史：moveDown 展开下拉并支持键盘确认
        host.hasVisibleResults = false
        XCTAssertTrue(input.control(field, textView: editor, doCommandBy: #selector(NSResponder.moveDown(_:))))
        XCTAssertTrue(input.recentSearchDropdownController.isShown)
        XCTAssertTrue(input.control(field, textView: editor, doCommandBy: #selector(NSResponder.insertNewline(_:))))
        XCTAssertFalse(input.recentSearchDropdownController.isShown)
        XCTAssertEqual(host.committedQueries.last?.query, "report.pdf")
        XCTAssertEqual(host.committedQueries.last?.source, .recentHistory)

        // 有结果时 moveDown 转交宿主
        editor.string = ""
        host.hasVisibleResults = true
        XCTAssertTrue(input.control(field, textView: editor, doCommandBy: #selector(NSResponder.moveDown(_:))))
        XCTAssertEqual(host.verticalNavCalls, [.down])

        // Option+F 拦截守卫：repeat 不重复触发，IME 组字态放行
        var optionFCount = 0
        let firstOptF = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "ƒ",
            charactersIgnoringModifiers: "f",
            isARepeat: false,
            keyCode: 3
        ))
        let repeatOptF = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "ƒ",
            charactersIgnoringModifiers: "f",
            isARepeat: true,
            keyCode: 3
        ))
        XCTAssertTrue(SearchInputShortcuts.interceptSearchShortcutKeyDown(firstOptF, in: window, store: SearchShortcutStore(defaults: defaults, notificationCenter: NotificationCenter())) { action in
            if action == .toggleFilterPanel { optionFCount += 1 }
        })
        XCTAssertTrue(SearchInputShortcuts.interceptSearchShortcutKeyDown(repeatOptF, in: window, store: SearchShortcutStore(defaults: defaults, notificationCenter: NotificationCenter())) { action in
            if action == .toggleFilterPanel { optionFCount += 1 }
        })
        XCTAssertEqual(optionFCount, 1)
    }

    func testStoreBackedMatchPathSyncWithoutNotifications() {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let sessionA = makeSession(defaults: defaults)
        let sessionB = makeSession(defaults: defaults)
        sessionB.toggleMode(.fuzzy)

        let inputB = SearchInputController(
            session: sessionB,
            searchField: NSSearchField(),
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: FakeFilterPresentation(),
            recentSearchDropdownController: RecentSearchDropdownController(animates: false)
        )
        XCTAssertFalse(inputB.syncMatchPathFromStoreIfNeeded())

        sessionA.setMatchPath(true)
        XCTAssertTrue(inputB.syncMatchPathFromStoreIfNeeded())
        XCTAssertTrue(sessionB.matchPath)
        XCTAssertEqual(sessionB.mode, .auto)
        XCTAssertEqual(inputB.controlsView.matchPathButton.visualState, .locked)
        XCTAssertFalse(inputB.syncMatchPathFromStoreIfNeeded())
    }

    func testSearchInputLocalizationKeysParity() throws {
        let zhContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let auditedFiles = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii/SearchInput") + [
            "Lokii/Lokii/Components/InlinePillButton.swift",
            "Lokii/Lokii/Components/FilterTriggerButton.swift",
        ]
        let keyRegex = try NSRegularExpression(pattern: #"(?:L\(|localizedKey:\s*|titleKey:\s*)"([^"]+)""#)
        for file in auditedFiles {
            let source = try TestFixture.readRepoFile(file)
            let range = NSRange(source.startIndex..<source.endIndex, in: source)
            for match in keyRegex.matches(in: source, range: range) {
                if let keyRange = Range(match.range(at: 1), in: source) {
                    let key = String(source[keyRange])
                    XCTAssertTrue(zhContent.contains("\"\(key)\""), "\(file) 使用的 Key 缺失于 zh-Hans: \(key)")
                    XCTAssertTrue(enContent.contains("\"\(key)\""), "\(file) 使用的 Key 缺失于 en: \(key)")
                }
            }
        }
    }
}
