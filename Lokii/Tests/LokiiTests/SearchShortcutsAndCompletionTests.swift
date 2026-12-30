import AppKit
import XCTest
@testable import LokiiAppLib

final class SearchShortcutsAndCompletionTests: XCTestCase {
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
        var onFilterStateEdited: ((FilterState) -> Void)?

        func updateDisplayedFilterState(_ state: FilterState) {
            currentFilterState = state
        }

        func toggleFilterPresentation(relativeTo anchorView: NSView, initialState: FilterState) {
            isPresented.toggle()
        }

        func closeFilterPresentation() {
            isPresented = false
        }
    }

    private final class FakeSearchInputHost: SearchInputHost {
        var canPerformSearch = true
        var hasVisibleResults = false
        let recentSearchDropdownAnchorView = NSView(frame: NSRect(x: 0, y: 0, width: 360, height: 28))
        var recentSearchDropdownHorizontalInset: CGFloat = 0
        var directoryCandidates: [SyntaxCompletionItem] = []

        var changedQueries: [(query: String, execution: SearchInputQueryExecution)] = []
        var committedQueries: [(query: String, source: SearchInputCommitSource)] = []
        var returnSubmissions: [Bool] = []

        func searchInput(
            _ input: SearchInputController,
            didChangeQuery query: String,
            snapshot: QueryAnalysisSnapshot,
            wasEmpty: Bool,
            isNowEmpty: Bool,
            execution: SearchInputQueryExecution
        ) {
            changedQueries.append((query, execution))
        }

        func searchInputDirectoryCompletionCandidates(_ input: SearchInputController) -> [SyntaxCompletionItem] {
            directoryCandidates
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
        ) {}

        func searchInputDidSubmitReturn(_ input: SearchInputController, commandModifier: Bool) {
            returnSubmissions.append(commandModifier)
        }

        func searchInput(
            _ input: SearchInputController,
            handleVerticalNavigation direction: SearchInputNavigationDirection,
            textView: NSTextView
        ) -> Bool { false }

        func searchInputDidRequestStepOutScope(_ input: SearchInputController) -> Bool { false }
        func searchInputDidRequestEscape(_ input: SearchInputController) {}
        func searchInput(_ input: SearchInputController, didUpdateDisplayedQuery query: String) {}
        func searchInput(_ input: SearchInputController, didUpdateRecentHistory entries: [String]) {}
    }

    private func makeDefaults() -> (UserDefaults, String) {
        let suiteName = "SearchShortcutsAndCompletionTests.\(UUID().uuidString)"
        return (UserDefaults(suiteName: suiteName)!, suiteName)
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

    func testSearchShortcutStoreDefaultsPersistenceConflictAndMatching() throws {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let store = SearchShortcutStore(defaults: defaults, notificationCenter: NotificationCenter())
        XCTAssertEqual(store.shortcut(for: .toggleFilterPanel), .init(.f, modifiers: [.option]))
        for action in SearchShortcutAction.fileTypeActions {
            XCTAssertNil(store.shortcut(for: action))
        }
        XCTAssertTrue(store.isAtDefaults)

        // 绑定裸 Option+C / Option+M 并校验持久化往返
        let optC = KeyboardShortcuts.Shortcut(.c, modifiers: [.option])
        let optF = KeyboardShortcuts.Shortcut(.f, modifiers: [.option])
        store.setShortcut(optC, for: .filterCode)
        XCTAssertFalse(store.isAtDefaults)
        XCTAssertEqual(store.conflictingAction(for: optF, excluding: .filterFolder), .toggleFilterPanel)

        // 替换冲突：把 ⌥F 从过滤面板改绑到文件夹
        store.setShortcut(optF, for: .filterFolder, replaceConflicting: true)
        XCTAssertNil(store.shortcut(for: .toggleFilterPanel))
        XCTAssertEqual(store.shortcut(for: .filterFolder), optF)

        let reloaded = SearchShortcutStore(defaults: defaults, notificationCenter: NotificationCenter())
        XCTAssertNil(reloaded.shortcut(for: .toggleFilterPanel))
        XCTAssertEqual(reloaded.shortcut(for: .filterCode), optC)
        XCTAssertEqual(reloaded.shortcut(for: .filterFolder), optF)

        let optCEvent = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "ç",
            charactersIgnoringModifiers: "c",
            isARepeat: false,
            keyCode: 8
        ))
        XCTAssertEqual(reloaded.action(matching: optCEvent), .filterCode)

        reloaded.resetToDefaults()
        XCTAssertTrue(reloaded.isAtDefaults)
        XCTAssertEqual(reloaded.shortcut(for: .toggleFilterPanel), optF)
        XCTAssertNil(reloaded.shortcut(for: .filterCode))
    }

    func testExclusiveFileTypeShortcutToggleAndWindowInterception() throws {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let session = makeSession(defaults: defaults)
        let field = MockEditableSearchField()
        field.stringValue = "report"
        field.mockEditor.string = "report"
        let host = FakeSearchInputHost()
        let input = SearchInputController(
            session: session,
            searchField: field,
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: FakeFilterPresentation(),
            recentSearchDropdownController: RecentSearchDropdownController(animates: false),
            syntaxCompletionController: QuerySyntaxCompletionController(animates: false)
        )
        input.host = host

        // 单选切换：无 -> code -> folder -> 清除
        input.handleSearchShortcut(.filterCode)
        XCTAssertEqual(field.stringValue, "report type:code ")

        input.handleSearchShortcut(.filterFolder)
        XCTAssertEqual(field.stringValue, "report type:folder ")

        input.handleSearchShortcut(.filterFolder)
        XCTAssertEqual(field.stringValue, "report")

        // 保留既有大小/时间条件
        field.stringValue = "report size:>10m"
        field.mockEditor.string = "report size:>10m"
        input.handleSearchShortcut(.filterMedia)
        XCTAssertTrue(field.stringValue.contains("type:media"))
        XCTAssertTrue(field.stringValue.contains("size:>10m"))

        // 窗口拦截裸 Option+M 并吞掉重复按键
        let store = SearchShortcutStore(defaults: defaults, notificationCenter: NotificationCenter())
        store.setShortcut(.init(.m, modifiers: [.option]), for: .filterMedia)
        let window = LokiiWindow(
            contentRect: NSRect(x: 0, y: 0, width: 400, height: 200),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        defer { window.close() }

        var fired: [SearchShortcutAction] = []
        let firstOptM = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "µ",
            charactersIgnoringModifiers: "m",
            isARepeat: false,
            keyCode: 46
        ))
        let repeatOptM = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.option],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            characters: "µ",
            charactersIgnoringModifiers: "m",
            isARepeat: true,
            keyCode: 46
        ))
        XCTAssertTrue(SearchInputShortcuts.interceptSearchShortcutKeyDown(firstOptM, in: window, store: store) { fired.append($0) })
        XCTAssertTrue(SearchInputShortcuts.interceptSearchShortcutKeyDown(repeatOptM, in: window, store: store) { fired.append($0) })
        XCTAssertEqual(fired, [.filterMedia])
    }

    func testQuerySyntaxTypingAnalyzerAdaptiveDebounceAndHold() {
        // 裸关键字前缀分级防抖
        XCTAssertEqual(
            QuerySyntaxTypingAnalyzer.analyze(query: "i", caretUtf16Offset: 1),
            .bareDirectivePrefix(exactColonToken: nil, tokenRangeUtf16: NSRange(location: 0, length: 1), debounceInterval: 0.16)
        )
        XCTAssertEqual(
            QuerySyntaxTypingAnalyzer.analyze(query: "ty", caretUtf16Offset: 2),
            .bareDirectivePrefix(exactColonToken: nil, tokenRangeUtf16: NSRange(location: 0, length: 2), debounceInterval: 0.26)
        )
        XCTAssertEqual(
            QuerySyntaxTypingAnalyzer.analyze(query: "in", caretUtf16Offset: 2),
            .bareDirectivePrefix(exactColonToken: "in:", tokenRangeUtf16: NSRange(location: 0, length: 2), debounceInterval: 0.35)
        )
        XCTAssertEqual(
            QuerySyntaxTypingAnalyzer.analyze(query: "type", caretUtf16Offset: 4),
            .bareDirectivePrefix(exactColonToken: "type:", tokenRangeUtf16: NSRange(location: 0, length: 4), debounceInterval: 0.35)
        )

        // 大写敏感普通词元与常规单词不受延迟影响
        XCTAssertEqual(QuerySyntaxTypingAnalyzer.analyze(query: "Type", caretUtf16Offset: 4), .normal)
        XCTAssertEqual(QuerySyntaxTypingAnalyzer.analyze(query: "IN", caretUtf16Offset: 2), .normal)
        XCTAssertEqual(QuerySyntaxTypingAnalyzer.analyze(query: "index", caretUtf16Offset: 5), .normal)
        XCTAssertEqual(QuerySyntaxTypingAnalyzer.analyze(query: "types", caretUtf16Offset: 5), .normal)

        // 未完成的带冒号指令：挂起搜索（直接消费单次 analyzeQuery 的 highlightSpans，零二次 FFI）
        for incomplete in ["type:", "type:c", "type:co", "type:code,", "in:", "size:", "size:>", "mtime:", "mtime:<", "ext:", "regex:"] {
            let spans = analyzeQuery(query: incomplete, mode: .auto).highlightSpans
            let decision = QuerySyntaxTypingAnalyzer.analyze(
                query: incomplete,
                caretUtf16Offset: (incomplete as NSString).length,
                highlightSpans: spans
            )
            if case .incompleteDirective = decision {
                // OK
            } else {
                XCTFail("期望 \(incomplete) 判定为 incompleteDirective，实际为 \(decision)")
            }
        }

        // 有效指令不再挂起
        for valid in ["type:code", "type:doc,img", "size:>10m", "mtime:<7d", "ext:pdf", "regex:foo"] {
            let spans = analyzeQuery(query: valid, mode: .auto).highlightSpans
            let decision = QuerySyntaxTypingAnalyzer.analyze(
                query: valid,
                caretUtf16Offset: (valid as NSString).length,
                highlightSpans: spans
            )
            XCTAssertEqual(decision, .normal, "期望 \(valid) 判定为 .normal")
        }

        // 引号与否定词元保持 normal
        XCTAssertEqual(QuerySyntaxTypingAnalyzer.analyze(query: "\"type:co", caretUtf16Offset: 8), .normal)
        XCTAssertEqual(QuerySyntaxTypingAnalyzer.analyze(query: "!type:", caretUtf16Offset: 6), .normal)

        // in: 目录补全（包含空格路径自动加引号）
        let dirs = QuerySyntaxTypingAnalyzer.buildDirectoryCandidates(
            localIndexPaths: ["/Users/demo/My Projects"],
            volumeStatuses: [],
            homeDirectory: "/Users/demo"
        )
        let matches = QuerySyntaxTypingAnalyzer.completionItems(
            for: .inScope,
            valuePrefix: "proj",
            prefixText: "in:",
            directoryCandidates: dirs
        )
        XCTAssertEqual(matches.first?.displayToken, "in:\"/Users/demo/My Projects\"")
        XCTAssertEqual(matches.first?.insertText, "in:\"/Users/demo/My Projects\" ")
    }

    func testLazySyntaxCompletionPopupLifecycleAndTabAcceptance() throws {
        let (defaults, suiteName) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let window = NSWindow(
            contentRect: NSRect(x: 100, y: 100, width: 520, height: 320),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        defer { window.close() }

        let host = FakeSearchInputHost()
        window.contentView?.addSubview(host.recentSearchDropdownAnchorView)

        // 历史下拉同样采用懒创建 NSPanel
        let recent = RecentSearchDropdownController(animates: false)
        XCTAssertFalse(recent.isPanelCreated)

        let field = MockEditableSearchField()
        let completion = QuerySyntaxCompletionController(animates: false)
        var analyzeCalls = 0
        let input = SearchInputController(
            session: makeSession(defaults: defaults),
            searchField: field,
            defaultFontSize: 14,
            controlsStyle: .standardToolbar,
            filterPresentation: FakeFilterPresentation(),
            recentSearchDropdownController: recent,
            syntaxCompletionController: completion,
            queryAnalyzer: { query, mode in
                analyzeCalls += 1
                return analyzeQuery(query: query, mode: mode)
            }
        )
        input.host = host
        defer { input.closeTransientPopovers() }

        // 未触发语法补全前不创建 NSPanel
        XCTAssertFalse(completion.isPanelCreated)
        analyzeCalls = 0

        // size:/mtime:/type:co 均只跨 FFI 调用一次 analyzeQuery
        for sample in ["size:>10m", "size:>", "mtime:<7d", "type:co"] {
            analyzeCalls = 0
            field.stringValue = sample
            field.mockEditor.string = sample
            field.mockEditor.selectedRange = NSRange(location: (sample as NSString).length, length: 0)
            input.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
            XCTAssertEqual(analyzeCalls, 1, "\(sample) 只应触发一次 analyzeQuery")
        }
        input.closeSyntaxCompletionIfShown()
        field.stringValue = ""
        field.mockEditor.string = ""
        field.mockEditor.selectedRange = NSRange(location: 0, length: 0)
        input.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
        XCTAssertFalse(completion.isShown)

        // 敲 bare `type` 后按 Tab 补出 `type:` 并进入 holdCurrentResults + 弹出补全
        field.stringValue = "type"
        field.mockEditor.string = "type"
        field.mockEditor.selectedRange = NSRange(location: 4, length: 0)
        input.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
        XCTAssertEqual(host.changedQueries.last?.execution, .debounced(0.35))
        XCTAssertTrue(completion.isPanelCreated) // 前序 type:co 已懒创建过面板
        XCTAssertFalse(completion.isShown)

        XCTAssertTrue(input.control(field, textView: field.mockEditor, doCommandBy: #selector(NSResponder.insertTab(_:))))
        XCTAssertEqual(field.stringValue, "type:")
        XCTAssertTrue(completion.isPanelCreated)
        XCTAssertTrue(completion.isShown)
        XCTAssertEqual(host.changedQueries.last?.execution, .holdCurrentResults)

        // 过滤到 `type:co` 并按 Tab 接受 -> 立即提交检索并清空浮层行视图
        field.stringValue = "type:co"
        field.mockEditor.string = "type:co"
        field.mockEditor.selectedRange = NSRange(location: 7, length: 0)
        input.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
        XCTAssertEqual(host.changedQueries.last?.execution, .holdCurrentResults)
        XCTAssertEqual(completion.items.first?.displayToken, "type:code")

        XCTAssertTrue(input.control(field, textView: field.mockEditor, doCommandBy: #selector(NSResponder.insertTab(_:))))
        XCTAssertFalse(completion.isShown)
        XCTAssertEqual(completion.rowCountForTesting, 0)
        XCTAssertEqual(field.stringValue, "type:code ")
        XCTAssertEqual(host.committedQueries.last?.query, "type:code ")

        // completableDirective（如 in:Des）下默认 Enter 仍提交打开结果，Tab 才接受补全；移动选区后 Enter 可接受
        host.directoryCandidates = QuerySyntaxTypingAnalyzer.buildDirectoryCandidates(
            localIndexPaths: ["/Users/demo/Desktop"],
            volumeStatuses: [],
            homeDirectory: "/Users/demo"
        )
        field.stringValue = "in:Des"
        field.mockEditor.string = "in:Des"
        field.mockEditor.selectedRange = NSRange(location: 6, length: 0)
        input.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
        XCTAssertTrue(completion.isShown)
        XCTAssertTrue(input.control(field, textView: field.mockEditor, doCommandBy: #selector(NSResponder.insertNewline(_:))))
        XCTAssertEqual(host.returnSubmissions.count, 1)
        XCTAssertEqual(field.stringValue, "in:Des")

        // 完整路径精确自匹配时不再弹出候选框
        let exactSelfMatches = QuerySyntaxTypingAnalyzer.completionItems(
            for: .inScope,
            valuePrefix: "/Users/demo/Desktop",
            prefixText: "in:",
            directoryCandidates: host.directoryCandidates
        )
        XCTAssertTrue(exactSelfMatches.isEmpty)

        // 用户显式按方向键选择后，Enter 可直接接受补全
        XCTAssertTrue(input.control(field, textView: field.mockEditor, doCommandBy: #selector(NSResponder.moveDown(_:))))
        XCTAssertTrue(input.control(field, textView: field.mockEditor, doCommandBy: #selector(NSResponder.insertNewline(_:))))
        XCTAssertEqual(field.stringValue, "in:/Users/demo/Desktop ")
        XCTAssertFalse(completion.isShown)
    }

    func testNewShortcutsAndCompletionLocalizationKeysParity() throws {
        let zhContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")
        let auditedFiles = [
            "Lokii/Lokii/KeyboardShortcuts/DoubleTapModifierShortcut.swift",
            "Lokii/Lokii/Preferences/PreferencesShortcutsPane.swift",
            "Lokii/Lokii/Preferences/PreferencesPrivacyAndAboutPanes.swift",
            "Lokii/Lokii/SearchInput/SearchShortcutStore.swift",
            "Lokii/Lokii/SearchInput/LocalShortcutRecorder.swift",
            "Lokii/Lokii/SearchInput/QuerySyntaxTypingAnalyzer.swift",
            "Lokii/Lokii/SearchInput/QuerySyntaxCompletionController.swift",
            "Lokii/Lokii/Components/GlassDropdownHost.swift",
        ]
        let keyRegex = try NSRegularExpression(pattern: #"(?:L\(|titleKey:\s*|subtitleKey:\s*)"([^"]+)""#)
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
        // Double-tap keys referenced via .localized
        for key in ["shortcut.doubleTap.left", "shortcut.doubleTap.right", "shortcut.doubleTap.tapAgain"] {
            XCTAssertTrue(zhContent.contains("\"\(key)\""), "zh-Hans 缺少 \(key)")
            XCTAssertTrue(enContent.contains("\"\(key)\""), "en 缺少 \(key)")
        }
    }
}
