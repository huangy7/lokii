import AppKit

/// 单次 Rust `analyzeQuery` 调用的缓存快照，供高亮、模式胶囊、过滤界面回填与检索执行复用。
struct QueryAnalysisSnapshot {
    let query: String
    let mode: FfiSearchMode
    let analysis: FfiQueryAnalysis
    let filterState: FilterState

    var hasInlineScope: Bool { analysis.hasInlineScope }
    var hasFilterSyntax: Bool { !analysis.highlightSpans.isEmpty }
}

enum SearchInputCommitSource: Equatable {
    case filterEdit
    case recentHistory
    case programmatic
}

/// 文本变化后向宿主视窗传达的检索调度意图。
enum SearchInputQueryExecution: Equatable {
    case immediate
    case debounced(TimeInterval)
    case holdCurrentResults
}

enum SearchInputNavigationDirection: Equatable {
    case up
    case down
}

/// 过滤条件呈现接缝：隔离标准窗口瞬态气泡与悬浮搜索条内联过滤条的差异。
protocol SearchFilterPresentation: AnyObject {
    var isPresented: Bool { get }
    var currentFilterState: FilterState { get }
    var isEditingInternalTextField: Bool { get }
    var dismissesBeforeRecentDropdown: Bool { get }
    var dismissesOnWindowHide: Bool { get }
    var onFilterStateEdited: ((FilterState) -> Void)? { get set }

    func updateDisplayedFilterState(_ state: FilterState)
    func toggleFilterPresentation(relativeTo anchorView: NSView, initialState: FilterState)
    func closeFilterPresentation()
    func reloadLocalization()
}

extension SearchFilterPresentation {
    var isEditingInternalTextField: Bool { false }
    var dismissesBeforeRecentDropdown: Bool { true }
    var dismissesOnWindowHide: Bool { true }
    func reloadLocalization() {}
}

/// 搜索输入模块向所属检索视窗派发意图的窄接缝。
protocol SearchInputHost: AnyObject {
    var canPerformSearch: Bool { get }
    var hasVisibleResults: Bool { get }
    var recentSearchDropdownAnchorView: NSView { get }
    var recentSearchDropdownHorizontalInset: CGFloat { get }

    func searchInput(
        _ input: SearchInputController,
        didChangeQuery query: String,
        snapshot: QueryAnalysisSnapshot,
        wasEmpty: Bool,
        isNowEmpty: Bool,
        execution: SearchInputQueryExecution
    )
    func searchInputDirectoryCompletionCandidates(_ input: SearchInputController) -> [SyntaxCompletionItem]
    func searchInput(
        _ input: SearchInputController,
        didCommitQuery query: String,
        snapshot: QueryAnalysisSnapshot,
        source: SearchInputCommitSource
    )
    func searchInput(
        _ input: SearchInputController,
        didChangeModeForQuery query: String,
        snapshot: QueryAnalysisSnapshot
    )
    func searchInputDidSubmitReturn(_ input: SearchInputController, commandModifier: Bool)
    func searchInput(
        _ input: SearchInputController,
        handleVerticalNavigation direction: SearchInputNavigationDirection,
        textView: NSTextView
    ) -> Bool
    func searchInputDidRequestStepOutScope(_ input: SearchInputController) -> Bool
    func searchInputDidRequestEscape(_ input: SearchInputController)
    func searchInput(_ input: SearchInputController, didUpdateDisplayedQuery query: String)
    func searchInput(_ input: SearchInputController, didUpdateRecentHistory entries: [String])
}

extension SearchInputHost {
    func searchInputDirectoryCompletionCandidates(_ input: SearchInputController) -> [SyntaxCompletionItem] {
        []
    }
}

/// 统一编排双窗口搜索输入行为的深度模块：
/// 1. 单条目 `(query, mode)` 词法快照缓存，消除单次击键下多处重复跨 FFI 分析；
/// 2. 安全语法胶囊高亮（保护 IME 组字与重置 `typingAttributes`）；
/// 3. 右侧模式胶囊与过滤按钮簇的统一渲染与本地化；
/// 4. 与过滤呈现适配器之间的 IME 安全双向同步；
/// 5. 最近搜索下拉面板与共享输入框键盘命令调度。
final class SearchInputController: NSObject, NSSearchFieldDelegate {
    let session: SearchSession
    let searchField: NSSearchField
    let controlsView: SearchInputControlsView
    let filterPresentation: SearchFilterPresentation
    let recentSearchDropdownController: RecentSearchDropdownController
    let syntaxCompletionController: QuerySyntaxCompletionController
    weak var host: SearchInputHost?

    private let defaultFontSize: CGFloat
    private let filterCoordinator = FilterQuerySyncCoordinator()
    private let queryAnalyzer: (String, FfiSearchMode) -> FfiQueryAnalysis
    private var cachedSnapshot: QueryAnalysisSnapshot?
    private var hasAppliedFilterSyntaxHighlighting = false
    private var activeCompletionTokenRange: NSRange?
    private var syntaxCompletionAcceptsReturn = false
    private var pendingBareColonCompletion: (token: String, range: NSRange)?

    init(
        session: SearchSession,
        searchField: NSSearchField,
        defaultFontSize: CGFloat,
        controlsStyle: SearchInputControlsStyle,
        filterPresentation: SearchFilterPresentation,
        recentSearchDropdownController: RecentSearchDropdownController = RecentSearchDropdownController(),
        syntaxCompletionController: QuerySyntaxCompletionController = QuerySyntaxCompletionController(),
        queryAnalyzer: @escaping (String, FfiSearchMode) -> FfiQueryAnalysis = { analyzeQuery(query: $0, mode: $1) }
    ) {
        self.session = session
        self.searchField = searchField
        self.defaultFontSize = defaultFontSize
        self.controlsView = SearchInputControlsView(style: controlsStyle)
        self.filterPresentation = filterPresentation
        self.recentSearchDropdownController = recentSearchDropdownController
        self.syntaxCompletionController = syntaxCompletionController
        self.queryAnalyzer = queryAnalyzer
        super.init()

        searchField.delegate = self

        controlsView.onModePillClicked = { [weak self] kind in
            self?.handleModePillClicked(kind)
        }
        controlsView.onFilterButtonClicked = { [weak self] in
            self?.toggleFilterPresentation()
        }

        filterPresentation.onFilterStateEdited = { [weak self] newState in
            self?.handleFilterEdited(newState)
        }

        recentSearchDropdownController.onSelect = { [weak self] query in
            self?.selectRecentSearch(query)
        }
        recentSearchDropdownController.onRemove = { [weak self] query in
            self?.removeRecentSearch(query)
        }
        recentSearchDropdownController.onClear = { [weak self] in
            self?.clearRecentSearches()
        }
        recentSearchDropdownController.onClose = { [weak self] in
            guard let self,
                  let window = self.searchField.window,
                  window.isVisible,
                  NSApp.isActive,
                  window.firstResponder === window else {
                return
            }
            self.focusSearchField(behavior: .cursorAtEnd)
        }

        syntaxCompletionController.onSelect = { [weak self] item in
            self?.applySyntaxCompletion(item)
        }

        session.onHistoryDidChange = { [weak self] in
            guard let self else { return }
            let entries = self.session.history.entries
            if self.recentSearchDropdownController.isShown {
                self.recentSearchDropdownController.update(entries: entries)
            }
            self.host?.searchInput(self, didUpdateRecentHistory: entries)
        }

        syncChrome(for: searchField.stringValue)
    }

    // MARK: - Query & Snapshot State

    /// 编辑态优先读取字段编辑器文本，避免访问 `NSCell.stringValue` 触发同步排版与触控栏刷新。
    var currentQuery: String {
        searchField.currentEditor()?.string ?? searchField.stringValue
    }

    var currentSnapshot: QueryAnalysisSnapshot {
        snapshot(for: currentQuery, mode: session.mode)
    }

    var currentFilterState: FilterState {
        currentSnapshot.filterState
    }

    var isFilterEffectivelyUnconstrained: Bool {
        currentFilterState.isUnconstrained
            && (!filterPresentation.isPresented || filterPresentation.currentFilterState.isUnconstrained)
    }

    var isMatchPathEffectivelyActive: Bool {
        session.matchPath && session.mode != .fuzzy
    }

    func snapshot(for query: String, mode: FfiSearchMode? = nil) -> QueryAnalysisSnapshot {
        let targetMode = mode ?? session.mode
        if let cached = cachedSnapshot, cached.query == query, cached.mode == targetMode {
            return cached
        }
        let analysis = queryAnalyzer(query, targetMode)
        let snap = QueryAnalysisSnapshot(
            query: query,
            mode: targetMode,
            analysis: analysis,
            filterState: FilterQuerySyncCoordinator.filterState(from: analysis)
        )
        cachedSnapshot = snap
        return snap
    }

    private func storeSnapshot(query: String, mode: FfiSearchMode, analysis: FfiQueryAnalysis) -> QueryAnalysisSnapshot {
        let snap = QueryAnalysisSnapshot(
            query: query,
            mode: mode,
            analysis: analysis,
            filterState: FilterQuerySyncCoordinator.filterState(from: analysis)
        )
        cachedSnapshot = snap
        return snap
    }

    // MARK: - Chrome & Syntax Highlighting

    @discardableResult
    func syncChrome(
        for query: String? = nil,
        responseCaseSensitive: Bool? = nil,
        effectiveMode: FfiSearchMode? = nil
    ) -> QueryAnalysisSnapshot {
        let targetQuery = query ?? currentQuery
        let snap = snapshot(for: targetQuery, mode: session.mode)
        applyQuerySyntaxHighlighting(using: snap)
        controlsView.applyIndicators(
            caseState: session.caseIndicator(
                query: targetQuery,
                responseCaseSensitive: responseCaseSensitive,
                preview: snap.analysis.preview
            ),
            fuzzyState: session.fuzzyIndicator,
            regexState: session.regexIndicator(
                query: targetQuery,
                effectiveMode: effectiveMode,
                preview: snap.analysis.preview
            ),
            matchPathState: session.matchPathIndicator(
                query: targetQuery,
                preview: snap.analysis.preview
            ),
            filterState: snap.filterState,
            isFilterPresented: filterPresentation.isPresented
        )
        return snap
    }

    func applySearchResponse(_ response: FfiSearchResponse) {
        syncChrome(
            for: currentQuery,
            responseCaseSensitive: response.isCaseSensitive,
            effectiveMode: response.effectiveMode
        )
    }

    func applyQuerySyntaxHighlighting() {
        applyQuerySyntaxHighlighting(using: currentSnapshot)
    }

    /// 仅在当前输入存在过滤语法或需清除旧高亮时写入 `textStorage`，保护 IME 组字与长路径光标滚动。
    private func applyQuerySyntaxHighlighting(using snap: QueryAnalysisSnapshot) {
        guard let fieldEditor = searchField.currentEditor() as? NSTextView,
              !fieldEditor.hasMarkedText(),
              let storage = fieldEditor.textStorage else {
            return
        }

        let hasFilterSyntax = snap.hasFilterSyntax
        if !hasFilterSyntax && !hasAppliedFilterSyntaxHighlighting {
            return
        }

        PillLayoutManager.ensureInstalled(on: fieldEditor)

        let baseFont = searchField.font ?? .systemFont(ofSize: defaultFontSize)
        let formatted = FilterQuerySyncCoordinator.formatQuerySyntax(
            fieldEditor.string,
            spans: snap.analysis.highlightSpans,
            baseFont: baseFont
        )
        hasAppliedFilterSyntaxHighlighting = hasFilterSyntax

        guard formatted.length == storage.length else { return }
        let fullRange = NSRange(location: 0, length: storage.length)
        let savedRange = fieldEditor.selectedRange
        storage.beginEditing()
        formatted.enumerateAttributes(in: fullRange) { attributes, range, _ in
            storage.setAttributes(attributes, range: range)
        }
        storage.endEditing()
        fieldEditor.selectedRange = savedRange
        // 重置编辑态默认属性，防止胶囊末尾紧跟中文/多字节输入法组字时继承胶囊背景与字距。
        fieldEditor.typingAttributes = [
            .font: baseFont,
            .foregroundColor: NSColor.labelColor,
        ]
    }

    // MARK: - Focus & Programmatic Updates

    func focusSearchField(behavior: SearchFieldFocusBehavior = .cursorAtEnd) {
        guard let window = searchField.window else { return }
        window.makeFirstResponder(searchField)
        if let editor = searchField.currentEditor() as? NSTextView {
            let length = (searchField.stringValue as NSString).length
            let targetRange = (behavior == .selectAll)
                ? NSRange(location: 0, length: length)
                : NSRange(location: length, length: 0)
            editor.selectedRange = targetRange
            editor.scrollRangeToVisible(targetRange)
        }
        applyQuerySyntaxHighlighting()
    }

    func applyProgrammaticQuery(
        _ query: String,
        adoptInSession: Bool,
        commitClearedHistory: Bool = true,
        focus: SearchFieldFocusBehavior? = nil,
        commitSource: SearchInputCommitSource? = nil
    ) {
        closeSyntaxCompletionIfShown()
        pendingBareColonCompletion = nil
        searchField.stringValue = query
        if query.isEmpty {
            hasAppliedFilterSyntaxHighlighting = false
        }
        if adoptInSession {
            session.adoptQuery(query, commitClearedHistory: commitClearedHistory)
        }
        let snap = syncChrome(for: query)
        filterPresentation.updateDisplayedFilterState(snap.filterState)
        host?.searchInput(self, didUpdateDisplayedQuery: query)
        if let focus {
            focusSearchField(behavior: focus)
        }
        if let commitSource {
            host?.searchInput(self, didCommitQuery: query, snapshot: snap, source: commitSource)
        }
    }

    /// 供程序化写入 `searchField.stringValue` 后的兼容入口复用完整编辑管线。
    func handleProgrammaticFieldChange() {
        processFieldTextChange(query: currentQuery, isInteractiveEdit: false)
    }

    /// 统一处理搜索视窗局部快捷键（切换过滤浮层或单选切换文件类型）。
    func handleSearchShortcut(_ action: SearchShortcutAction) {
        switch action {
        case .toggleFilterPanel:
            toggleFilterPresentation()
        case .filterCode, .filterDocument, .filterImage, .filterMedia, .filterArchive, .filterFolder:
            guard let fileType = action.fileType else { return }
            toggleExclusiveFileType(fileType)
        }
    }

    /// 单选切换文件类型筛选：按下其他类型直接切换，再次按下当前唯一选中类型则清除类型约束。
    func toggleExclusiveFileType(_ type: FfiFileType) {
        closeSyntaxCompletionIfShown()
        pendingBareColonCompletion = nil
        var nextState = currentFilterState
        if nextState.selectedTypes == [type] {
            nextState.selectedTypes.removeAll()
        } else {
            nextState.selectedTypes = [type]
        }
        handleFilterEdited(nextState)
    }

    // MARK: - Mode Toggles & Store Sync

    private func handleModePillClicked(_ kind: InlinePillButton.Kind) {
        switch kind {
        case .caseSensitivity: cycleCaseSensitivity()
        case .fuzzy: toggleMode(.fuzzy)
        case .regex: toggleMode(.regex)
        case .matchPath: toggleMatchPath()
        }
    }

    func cycleCaseSensitivity() {
        session.cycleCaseSensitivity()
        let query = currentQuery
        let snap = syncChrome(for: query)
        host?.searchInput(self, didChangeModeForQuery: query, snapshot: snap)
    }

    func toggleMode(_ mode: FfiSearchMode) {
        session.toggleMode(mode)
        let query = currentQuery
        let snap = syncChrome(for: query)
        host?.searchInput(self, didChangeModeForQuery: query, snapshot: snap)
    }

    func toggleMatchPath() {
        session.toggleMatchPath()
        let query = currentQuery
        let snap = syncChrome(for: query)
        host?.searchInput(self, didChangeModeForQuery: query, snapshot: snap)
    }

    func enableMatchPathForSearch() {
        session.enableMatchPathForSearch()
        let query = currentQuery
        let snap = syncChrome(for: query)
        host?.searchInput(self, didChangeModeForQuery: query, snapshot: snap)
    }

    /// 在视窗显现时从持久化仓库拉取最新的完整路径匹配状态，替代跨视窗通知广播。
    /// 返回 true 表示有效状态发生变化且调用方可在必要时刷新当前查询结果。
    @discardableResult
    func syncMatchPathFromStoreIfNeeded() -> Bool {
        let prevMode = session.mode
        let changed = session.syncMatchPathFromStore()
        guard changed || prevMode != session.mode else { return false }
        syncChrome(for: currentQuery)
        return (session.mode != .fuzzy || prevMode == .fuzzy)
    }

    // MARK: - Filter Presentation & Dropdown

    func toggleFilterPresentation() {
        if filterPresentation.dismissesBeforeRecentDropdown && recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
        }
        filterPresentation.toggleFilterPresentation(
            relativeTo: controlsView.filterButton,
            initialState: currentFilterState
        )
        controlsView.syncOpacity(isFilterPresented: filterPresentation.isPresented)
    }

    @discardableResult
    func closeFilterPresentationIfShown() -> Bool {
        guard filterPresentation.isPresented else { return false }
        filterPresentation.closeFilterPresentation()
        controlsView.syncOpacity(isFilterPresented: filterPresentation.isPresented)
        return true
    }

    func syncFilterPresentationOpacity() {
        controlsView.syncOpacity(isFilterPresented: filterPresentation.isPresented)
    }

    func toggleRecentSearchesDropdown() {
        closeSyntaxCompletionIfShown()
        if filterPresentation.dismissesBeforeRecentDropdown && filterPresentation.isPresented {
            filterPresentation.closeFilterPresentation()
            controlsView.syncOpacity(isFilterPresented: filterPresentation.isPresented)
        }
        guard let host else { return }
        recentSearchDropdownController.toggle(
            relativeTo: host.recentSearchDropdownAnchorView,
            horizontalInset: host.recentSearchDropdownHorizontalInset,
            entries: session.history.entries
        )
    }

    func showRecentSearchesDropdown(selectFirst: Bool) {
        closeSyntaxCompletionIfShown()
        if filterPresentation.dismissesBeforeRecentDropdown && filterPresentation.isPresented {
            filterPresentation.closeFilterPresentation()
            controlsView.syncOpacity(isFilterPresented: filterPresentation.isPresented)
        }
        guard let host else { return }
        recentSearchDropdownController.show(
            relativeTo: host.recentSearchDropdownAnchorView,
            horizontalInset: host.recentSearchDropdownHorizontalInset,
            entries: session.history.entries,
            selectFirst: selectFirst
        )
    }

    @discardableResult
    func closeSyntaxCompletionIfShown() -> Bool {
        activeCompletionTokenRange = nil
        syntaxCompletionAcceptsReturn = false
        guard syntaxCompletionController.isShown else { return false }
        syntaxCompletionController.close()
        return true
    }

    @discardableResult
    func closeRecentSearchDropdownIfShown() -> Bool {
        guard recentSearchDropdownController.isShown else { return false }
        recentSearchDropdownController.close()
        return true
    }

    func closeTransientPopovers() {
        closeSyntaxCompletionIfShown()
        pendingBareColonCompletion = nil
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
        }
        if filterPresentation.dismissesOnWindowHide && filterPresentation.isPresented {
            filterPresentation.closeFilterPresentation()
            controlsView.syncOpacity(isFilterPresented: filterPresentation.isPresented)
        }
    }

    func selectRecentSearch(_ query: String) {
        applyProgrammaticQuery(
            query,
            adoptInSession: true,
            focus: .cursorAtEnd,
            commitSource: .recentHistory
        )
    }

    func removeRecentSearch(_ query: String) {
        session.removeHistoryEntry(query)
    }

    func clearRecentSearches() {
        session.clearHistory()
    }

    func refreshRecentSearchesIfShown() {
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.update(entries: session.history.entries)
        }
    }

    func reloadLocalization() {
        closeSyntaxCompletionIfShown()
        recentSearchDropdownController.reloadLocalization()
        filterPresentation.reloadLocalization()
        controlsView.reloadLocalization(
            filterState: currentFilterState,
            isFilterPresented: filterPresentation.isPresented
        )
    }

    // MARK: - Filter Sync (IME-Safe)

    private func handleFilterEdited(_ newState: FilterState) {
        filterPresentation.updateDisplayedFilterState(newState)
        // 若用户并非在过滤浮层内部数值输入框中键入，确保主搜索框处于编辑态以便光标推进至尾部
        if searchField.currentEditor() == nil && !filterPresentation.isEditingInternalTextField {
            searchField.window?.makeFirstResponder(searchField)
        }
        let precomputedKeyword = cachedSnapshot.flatMap { cached -> String? in
            cached.query == currentQuery && cached.mode == session.mode ? cached.analysis.keyword : nil
        }
        filterCoordinator.updateQueryFromUI(
            state: newState,
            searchField: searchField,
            precomputedKeyword: precomputedKeyword,
            mode: session.mode,
            queryAnalyzer: queryAnalyzer,
            performSearch: { [weak self] newQuery, newAnalysis in
                guard let self else { return }
                let snap = self.storeSnapshot(query: newQuery, mode: self.session.mode, analysis: newAnalysis)
                self.hasAppliedFilterSyntaxHighlighting = snap.hasFilterSyntax
                self.session.adoptQuery(newQuery)
                self.controlsView.applyIndicators(
                    caseState: self.session.caseIndicator(query: newQuery, preview: newAnalysis.preview),
                    fuzzyState: self.session.fuzzyIndicator,
                    regexState: self.session.regexIndicator(query: newQuery, preview: newAnalysis.preview),
                    matchPathState: self.session.matchPathIndicator(query: newQuery, preview: newAnalysis.preview),
                    filterState: snap.filterState,
                    isFilterPresented: self.filterPresentation.isPresented
                )
                self.host?.searchInput(self, didUpdateDisplayedQuery: newQuery)
                self.host?.searchInput(self, didCommitQuery: newQuery, snapshot: snap, source: .filterEdit)
            }
        )
        // 若 IME 组字期间被暂存，至少让角标和按钮亮度先反映用户刚点选的过滤状态
        if filterCoordinator.pendingState != nil {
            controlsView.filterButton.apply(filterState: newState)
            controlsView.syncOpacity(isFilterPresented: filterPresentation.isPresented)
        }
    }

    @discardableResult
    private func flushPendingFilterStateIfNeeded() -> Bool {
        guard let pending = filterCoordinator.pendingState else { return false }
        let fieldEditor = searchField.currentEditor() as? NSTextView
        if fieldEditor?.hasMarkedText() == true {
            return false
        }
        return filterCoordinator.flushPendingStateIfNeeded(
            searchField: searchField,
            precomputedKeyword: nil,
            mode: session.mode,
            queryAnalyzer: queryAnalyzer,
            performSearch: { [weak self] newQuery, newAnalysis in
                guard let self else { return }
                let snap = self.storeSnapshot(query: newQuery, mode: self.session.mode, analysis: newAnalysis)
                self.hasAppliedFilterSyntaxHighlighting = snap.hasFilterSyntax
                self.filterPresentation.updateDisplayedFilterState(pending)
                self.session.adoptQuery(newQuery)
                self.controlsView.applyIndicators(
                    caseState: self.session.caseIndicator(query: newQuery, preview: newAnalysis.preview),
                    fuzzyState: self.session.fuzzyIndicator,
                    regexState: self.session.regexIndicator(query: newQuery, preview: newAnalysis.preview),
                    matchPathState: self.session.matchPathIndicator(query: newQuery, preview: newAnalysis.preview),
                    filterState: snap.filterState,
                    isFilterPresented: self.filterPresentation.isPresented
                )
                self.host?.searchInput(self, didUpdateDisplayedQuery: newQuery)
                self.host?.searchInput(self, didCommitQuery: newQuery, snapshot: snap, source: .filterEdit)
            }
        )
    }

    // MARK: - NSSearchFieldDelegate

    func controlTextDidChange(_ obj: Notification) {
        let query = currentQuery
        if recentSearchDropdownController.isShown {
            if !query.isEmpty {
                recentSearchDropdownController.close()
            } else {
                recentSearchDropdownController.clearSelection()
            }
        }
        processFieldTextChange(query: query, isInteractiveEdit: true)
    }

    private func currentCaretUtf16Offset(in query: String) -> Int {
        if let editor = searchField.currentEditor() as? NSTextView {
            return editor.selectedRange.location + editor.selectedRange.length
        }
        return (query as NSString).length
    }

    private func replaceUtf16Range(_ range: NSRange, with replacement: String, commit: Bool) {
        let current = currentQuery
        let nsCurrent = current as NSString
        guard range.location >= 0, range.location + range.length <= nsCurrent.length else { return }
        let newQuery = nsCurrent.replacingCharacters(in: range, with: replacement)
        let newCaret = range.location + (replacement as NSString).length
        let snap = snapshot(for: newQuery, mode: session.mode)
        let baseFont = searchField.font ?? .systemFont(ofSize: defaultFontSize)
        let formatted = FilterQuerySyncCoordinator.formatQuerySyntax(
            newQuery,
            spans: snap.analysis.highlightSpans,
            baseFont: baseFont
        )

        searchField.stringValue = newQuery
        if let editor = searchField.currentEditor() as? NSTextView, let storage = editor.textStorage {
            PillLayoutManager.ensureInstalled(on: editor)
            storage.beginEditing()
            storage.setAttributedString(formatted)
            storage.endEditing()
            let targetRange = NSRange(location: newCaret, length: 0)
            editor.selectedRange = targetRange
            editor.scrollRangeToVisible(targetRange)
            editor.typingAttributes = [
                .font: baseFont,
                .foregroundColor: NSColor.labelColor,
            ]
        }
        hasAppliedFilterSyntaxHighlighting = snap.hasFilterSyntax
        pendingBareColonCompletion = nil
        activeCompletionTokenRange = nil
        syntaxCompletionAcceptsReturn = false

        if commit {
            session.adoptQuery(newQuery)
            syncChrome(for: newQuery)
            filterPresentation.updateDisplayedFilterState(snap.filterState)
            host?.searchInput(self, didUpdateDisplayedQuery: newQuery)
            host?.searchInput(self, didCommitQuery: newQuery, snapshot: snap, source: .filterEdit)
        } else {
            processFieldTextChange(query: newQuery, isInteractiveEdit: true)
        }
    }

    private func applySyntaxCompletion(_ item: SyntaxCompletionItem) {
        guard let range = activeCompletionTokenRange else { return }
        replaceUtf16Range(range, with: item.insertText, commit: true)
    }

    private func presentSyntaxCompletion(
        kind: QueryDirectiveKind,
        tokenRange: NSRange,
        valuePrefix: String,
        prefixText: String,
        acceptsReturn: Bool
    ) {
        pendingBareColonCompletion = nil
        let dirCandidates = (kind == .inScope)
            ? (host?.searchInputDirectoryCompletionCandidates(self) ?? [])
            : []
        let items = QuerySyntaxTypingAnalyzer.completionItems(
            for: kind,
            valuePrefix: valuePrefix,
            prefixText: prefixText,
            directoryCandidates: dirCandidates
        )
        guard !items.isEmpty, let host else {
            closeSyntaxCompletionIfShown()
            return
        }
        closeRecentSearchDropdownIfShown()
        activeCompletionTokenRange = tokenRange
        syntaxCompletionAcceptsReturn = acceptsReturn
        syntaxCompletionController.showOrUpdate(
            items: items,
            relativeTo: host.recentSearchDropdownAnchorView,
            horizontalInset: host.recentSearchDropdownHorizontalInset
        )
    }

    private func processFieldTextChange(query: String, isInteractiveEdit: Bool) {
        guard host?.canPerformSearch ?? true else { return }

        // 优先释放因输入法组字暂存的过滤状态，避免后续陈旧短词覆盖已应用过滤的即时检索。
        if flushPendingFilterStateIfNeeded() {
            return
        }

        let snap = syncChrome(for: query)
        host?.searchInput(self, didUpdateDisplayedQuery: query)

        let fieldEditor = searchField.currentEditor() as? NSTextView
        let isComposing = fieldEditor?.hasMarkedText() == true
        if !isComposing && filterCoordinator.pendingState == nil {
            filterCoordinator.syncUIFromPrecomputedState(snap.filterState) { [weak self] state in
                self?.filterPresentation.updateDisplayedFilterState(state)
            }
        }

        let wasEmpty = session.lastQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let isNowEmpty = query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty

        if isNowEmpty || isComposing || !isInteractiveEdit {
            closeSyntaxCompletionIfShown()
            pendingBareColonCompletion = nil
        }

        var execution: SearchInputQueryExecution = .debounced(SearchSession.debounceInterval)
        if !isNowEmpty && !isComposing && isInteractiveEdit {
            let caret = currentCaretUtf16Offset(in: query)
            let decision = QuerySyntaxTypingAnalyzer.analyze(snapshot: snap, caretUtf16Offset: caret)
            switch decision {
            case .normal:
                closeSyntaxCompletionIfShown()
                pendingBareColonCompletion = nil
                execution = .debounced(SearchSession.debounceInterval)

            case let .bareDirectivePrefix(exactColonToken, tokenRange, interval):
                closeSyntaxCompletionIfShown()
                pendingBareColonCompletion = exactColonToken.map { (token: $0, range: tokenRange) }
                execution = .debounced(interval)

            case let .incompleteDirective(kind, tokenRange, valuePrefix, prefixText):
                presentSyntaxCompletion(
                    kind: kind,
                    tokenRange: tokenRange,
                    valuePrefix: valuePrefix,
                    prefixText: prefixText,
                    acceptsReturn: true
                )
                execution = .holdCurrentResults

            case let .completableDirective(kind, tokenRange, valuePrefix, prefixText):
                presentSyntaxCompletion(
                    kind: kind,
                    tokenRange: tokenRange,
                    valuePrefix: valuePrefix,
                    prefixText: prefixText,
                    acceptsReturn: false
                )
                execution = .debounced(SearchSession.debounceInterval)
            }
        }

        guard session.noteQuery(query) else { return }

        if isNowEmpty {
            filterPresentation.updateDisplayedFilterState(FilterState())
        }
        host?.searchInput(
            self,
            didChangeQuery: query,
            snapshot: snap,
            wasEmpty: wasEmpty,
            isNowEmpty: isNowEmpty,
            execution: execution
        )
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        if syntaxCompletionController.isShown && !textView.hasMarkedText() {
            if commandSelector == #selector(NSResponder.moveDown(_:)) {
                syntaxCompletionAcceptsReturn = true
                syntaxCompletionController.moveSelectionDown()
                return true
            }
            if commandSelector == #selector(NSResponder.moveUp(_:)) {
                syntaxCompletionAcceptsReturn = true
                syntaxCompletionController.moveSelectionUp()
                return true
            }
            if commandSelector == #selector(NSResponder.insertTab(_:)) {
                syntaxCompletionController.confirmSelection()
                return true
            }
            if commandSelector == #selector(NSResponder.insertNewline(_:)), syntaxCompletionAcceptsReturn {
                syntaxCompletionController.confirmSelection()
                return true
            }
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                closeSyntaxCompletionIfShown()
                return true
            }
        }

        if !syntaxCompletionController.isShown,
           !textView.hasMarkedText(),
           commandSelector == #selector(NSResponder.insertTab(_:)),
           let bare = pendingBareColonCompletion {
            replaceUtf16Range(bare.range, with: bare.token, commit: false)
            return true
        }

        if recentSearchDropdownController.isShown {
            if commandSelector == #selector(NSResponder.moveDown(_:)) {
                recentSearchDropdownController.moveSelectionDown()
                return true
            }
            if commandSelector == #selector(NSResponder.moveUp(_:)) {
                recentSearchDropdownController.moveSelectionUp()
                return true
            }
            if commandSelector == #selector(NSResponder.insertNewline(_:)) {
                if textView.hasMarkedText() {
                    return false
                }
                if recentSearchDropdownController.selectedIndex != nil {
                    recentSearchDropdownController.confirmSelection()
                    return true
                }
            }
            if commandSelector == #selector(NSResponder.deleteBackward(_:)) ||
                commandSelector == #selector(NSResponder.deleteForward(_:)) {
                if !textView.hasMarkedText() && recentSearchDropdownController.selectedIndex != nil {
                    recentSearchDropdownController.removeSelection()
                    return true
                }
            }
        }

        if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
            if textView.hasMarkedText() {
                return false
            }
            host?.searchInputDidRequestEscape(self)
            return true
        }

        if commandSelector == #selector(NSResponder.deleteBackward(_:)) {
            if !textView.hasMarkedText() && textView.string.isEmpty && !session.scope.isUnconstrained {
                return host?.searchInputDidRequestStepOutScope(self) ?? false
            }
        }

        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            if textView.hasMarkedText() {
                return false
            }
            let commandModifier = NSApp.currentEvent?.modifierFlags.contains(.command) == true
            host?.searchInputDidSubmitReturn(self, commandModifier: commandModifier)
            return true
        }

        if commandSelector == #selector(NSResponder.moveUp(_:)) {
            if (textView.string as NSString).length == 0, let lastQuery = session.history.entries.first {
                selectRecentSearch(lastQuery)
                return true
            }
            return host?.searchInput(self, handleVerticalNavigation: .up, textView: textView) ?? false
        }

        if commandSelector == #selector(NSResponder.moveDown(_:)) {
            let length = (textView.string as NSString).length
            let hasResults = host?.hasVisibleResults ?? false
            if length == 0 && !hasResults && !session.history.entries.isEmpty {
                showRecentSearchesDropdown(selectFirst: true)
                return true
            }
            return host?.searchInput(self, handleVerticalNavigation: .down, textView: textView) ?? false
        }

        return false
    }
}
