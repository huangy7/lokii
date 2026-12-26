import AppKit
import Combine
import UniformTypeIdentifiers
import Quartz
import SwiftUI

extension SearchWindow {
    // MARK: - Search

    @objc func searchChanged() {
        guard indexingState != .failed else { return }

        // 优先检查并释放因输入法组字而暂存的过滤变更，避免后续陈旧短词覆盖已应用过滤的即时检索
        if filterPopoverController.flushPendingStateIfNeeded() {
            return
        }

        let query = searchField.stringValue
        updateFilterButtonState(forQuery: query)
        if filterPopoverController.isShown {
            filterPopoverController.syncStateFromQuery(query)
        }
        guard session.noteQuery(query) else { return }

        if query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            needsSearchRefreshOnShow = false
            filterPopoverController.syncStateFromQuery("")
            lastExclusionHint = nil
            searchResultsViewController.updateBottomPath(for: nil)
            updateCaseSensitivityButtonState()
            updateRegexModeButtonState()
            updateMatchPathButtonState()
            loadDefaultResults()
            return
        }

        performSearch(query: query, debounce: true)
    }


    func updateMatchCountText(_ count: Int) {
        if count == 1 {
            searchMatchText = .key("search.matchedCount.one")
        } else {
            searchMatchText = .formatted("search.matchedCount", formatFileCount(UInt64(count)))
        }
    }

    /// 点击空搜索语法速查卡片后，将示例填入搜索框并将光标定位到末尾，立即触发一次检索
    func applySyntaxExample(_ example: String) {
        searchField.stringValue = example
        window?.makeFirstResponder(searchField)
        if let editor = searchField.currentEditor() {
            let end = (example as NSString).length
            editor.selectedRange = NSRange(location: end, length: 0)
        }
        applyQuerySyntaxHighlighting()
        updateCaseSensitivityButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        searchChanged()
    }

    /// 搜索框为空时自动呈现全量索引文件与目录树（按修改时间倒序，时间相同时按文件名自然字母顺序排列）；
    /// 当用户开启「未输入时隐藏结果列表」且无过滤约束时，跳过通配查询并展示轻量语法速查空态。
    func loadDefaultResults() {
        guard indexingState != .failed else { return }
        if shouldShowIdleEmptyState {
            guard !isApplyingIdleEmptyState else { return }
            isApplyingIdleEmptyState = true
            defer { isApplyingIdleEmptyState = false }
            session.invalidate()
            lastExclusionHint = nil
            lastSearchError = nil
            searchMatchText = nil
            // 必须在派发空结果前先将空态置为 .idleEmpty，防止同步回调期间因状态未切换而重入
            searchResultsViewController.emptyState = .idleEmpty
            splitViewController.updateSearchResults(
                rawResults: [],
                tree: nil,
                deferTreeBuild: false,
                autoSelectFirstRow: false,
                activeServerSort: session.sort
            )
            searchResultsViewController.updateBottomPath(for: nil)
            return
        }
        let shouldBuildTree = splitViewController.needsDirectoryTree
        let sort = session.sort
        let request = SearchSession.Request(query: "*", mode: .wildcard, caseSensitivity: .auto, sort: sort)
        let engine = self.engine

        session.run(request, prepare: { response, isCurrent -> (items: [FfiSearchResult], tree: ResultDirectoryTree?)? in
            let sorted: [FfiSearchResult]
            if sort == .relevance {
                // 默认未检索状态下按修改时间倒序排列（最近活跃优先），时间相同时按文件名自然字母顺序排列
                sorted = response.results.sorted {
                    if $0.modified != $1.modified {
                        return $0.modified > $1.modified
                    }
                    return $0.name.localizedStandardCompare($1.name) == .orderedAscending
                }
            } else {
                sorted = response.results
            }
            guard isCurrent() else { return nil }

            // 循环外一次性预归一化卷状态快照；无外部卷且后端已返回空高亮区间时零拷贝直通
            let volumeStatuses = engine.getVolumeStatuses()
            let items: [FfiSearchResult]
            if volumeStatuses.isEmpty && sorted.allSatisfy({
                $0.matchPositions.isEmpty
                    && $0.parentMatchPositions.isEmpty
                    && $0.displayMatchPositions.isEmpty
            }) {
                items = sorted
            } else {
                let matcher = SettingsPathStatusResolver.VolumeStatusMatcher(volumeStatuses: volumeStatuses)
                items = sorted.map { item in
                    let matchedStatus = matcher.isEmpty ? nil : matcher.match(path: item.path)
                    let offline = item.isOffline || (matchedStatus.map { $0.state == .offline || $0.state == .missing } ?? false)
                    let resolvedVolumeName = item.volumeName ?? matchedStatus?.displayName
                    return FfiSearchResult(
                        name: item.name,
                        path: item.path,
                        isDir: item.isDir,
                        size: item.size,
                        modified: item.modified,
                        created: item.created,
                        extension: item.extension,
                        score: item.score,
                        matchPositions: [],
                        parentMatchPositions: [],
                        searchMode: item.searchMode,
                        isOffline: offline,
                        volumeName: resolvedVolumeName,
                        displayName: item.displayName,
                        displayMatchPositions: []
                    )
                }
            }
            guard isCurrent() else { return nil }

            let tree: ResultDirectoryTree? = (shouldBuildTree && !items.isEmpty)
                ? ResultDirectoryTree.build(from: items)
                : nil
            return (items, tree)
        }, deliver: { [weak self] payload in
            guard let self, self.indexingState != .failed else { return }
            self.updateFilterButtonState(forQuery: self.searchField.stringValue)
            self.lastExclusionHint = nil
            self.lastSearchError = nil
            self.updateEmptyState()
            self.splitViewController.updateSearchResults(
                rawResults: payload.items,
                tree: payload.tree,
                deferTreeBuild: !shouldBuildTree,
                autoSelectFirstRow: false,
                preserveSortDescriptors: sort != .relevance,
                skipLocalSort: sort != .relevance,
                activeServerSort: sort
            )
            if self.sidebarTreeViewController.selectedPath == nil {
                self.searchMatchText = nil
            }
            self.updateStatusLabel()
        })
    }

    func performSearch(query: String, autoSelectFirstRow: Bool = true, debounce: Bool = false) {
        guard indexingState != .failed else { return }
        needsSearchRefreshOnShow = false
        let request = session.request(for: query)
        let shouldBuildTree = splitViewController.needsDirectoryTree

        session.run(request, debounce: debounce, prepare: { response, _ -> (response: FfiSearchResponse, tree: ResultDirectoryTree?)? in
            let tree: ResultDirectoryTree? = (shouldBuildTree && !response.results.isEmpty)
                ? ResultDirectoryTree.build(from: response.results)
                : nil
            return (response, tree)
        }, deliver: { [weak self] payload in
            guard let self, self.indexingState != .failed else { return }
            let response = payload.response
            let preferredSelectionPath = self.session.consumePendingSelectionPath()
            self.lastExclusionHint = response.hint
            self.lastSearchError = response.error
            self.updateEmptyState()
            self.splitViewController.updateSearchResults(
                rawResults: response.results,
                tree: payload.tree,
                deferTreeBuild: !shouldBuildTree,
                autoSelectFirstRow: autoSelectFirstRow,
                preserveSortDescriptors: request.sort != .relevance,
                skipLocalSort: request.sort != .relevance,
                activeServerSort: request.sort,
                preferredSelectionPath: preferredSelectionPath
            )
            self.updateFilterButtonState(forQuery: self.searchField.stringValue)
            self.updateCaseSensitivityButtonState(responseCaseSensitive: response.isCaseSensitive)
            self.updateRegexModeButtonState(effectiveMode: response.effectiveMode)
            self.updateMatchPathButtonState()

            if let error = response.error {
                self.searchMatchText = .verbatim(error)
            } else {
                self.updateMatchCountText(self.searchResultsViewController.results.count)
            }
        })
    }

    // MARK: - Actions

    var selectedResults: [FfiSearchResult] {
        searchResultsViewController.selectedResults
    }

    @objc func openSelected() {
        recordCurrentSearchQueryIfNeeded()
        let selected = selectedResults
        guard !selected.isEmpty else { return }
        if selected.count == 1,
           let item = selected.first,
           item.isOffline || engine.isPathOffline(item.path) {
            handleOfflineResultAction(item, action: .open)
            return
        }
        if selected.contains(where: { $0.isOffline || engine.isPathOffline($0.path) }) {
            searchResultsViewController.showBlockedActionFeedback()
            return
        }
        for item in selected {
            openResultWithFeedback(item)
        }
    }

    func openResultWithFeedback(_ item: FfiSearchResult) {
        if item.isOffline || engine.isPathOffline(item.path) {
            handleOfflineResultAction(item, action: .open)
            return
        }
        engine.openFileAsync(path: item.path) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            let message = outcome.errorMessage ?? L("search.offline.actionBlocked")
            self.searchResultsViewController.showBlockedActionFeedback(message)
            if let window = self.window {
                let alert = NSAlert()
                alert.alertStyle = .warning
                alert.messageText = L("search.offline.openFailedTitle")
                alert.informativeText = message
                alert.beginSheetModal(for: window, completionHandler: nil)
            }
        }
    }

    func handleOfflineResultAction(_ item: FfiSearchResult, action: OfflineReconnectAction) {
        let descriptor = engine.offlineReconnectDescriptor(forPath: item.path)
        guard let descriptor, descriptor.canAutoReconnect else {
            let message = engine.offlineUnavailableMessage(
                for: descriptor,
                fallbackVolumeName: item.volumeName
            )
            searchResultsViewController.showBlockedActionFeedback(message)
            return
        }
        guard !isReconnectingOrConfirming else { return }

        isReconnectingOrConfirming = true
        confirmOfflineReconnectHandler(descriptor, item.name, action, window) { [weak self] confirmed in
            guard let self else { return }
            guard confirmed else {
                self.isReconnectingOrConfirming = false
                return
            }

            let progressText = String(format: L("search.offline.reconnecting"), descriptor.displayName)
            self.searchResultsViewController.showProgressActionFeedback(
                progressText,
                volumeName: descriptor.displayName
            )
            self.volumeReconnectService.reconnect(
                descriptor: descriptor,
                targetPath: item.path
            ) { [weak self] result in
                guard let self else { return }
                self.isReconnectingOrConfirming = false
                switch result {
                case .mounted(let mountPoint, let resolvedPath):
                    self.engine.notifyVolumeMounted(mountPath: mountPoint)
                    self.searchResultsViewController.cancelTemporaryStatus()
                    switch action {
                    case .open:
                        self.engine.openFileAsync(path: resolvedPath) { [weak self] outcome in
                            guard let self, !outcome.succeeded else { return }
                            let message = outcome.errorMessage ?? L("search.offline.actionBlocked")
                            self.searchResultsViewController.showBlockedActionFeedback(message)
                        }
                    case .reveal:
                        self.searchResultsViewController.revealFilesHandler([URL(fileURLWithPath: resolvedPath)])
                    }
                case .cancelled:
                    self.searchResultsViewController.cancelTemporaryStatus()
                case .failed(let message):
                    self.searchResultsViewController.showBlockedActionFeedback(message)
                }
            }
        }
    }

    @objc func onVolumeStatusesChanged() {
        searchResultsViewController.refreshOfflineStates()
        guard indexingState != .failed, engine.stats.isReady else { return }
        let currentText = searchField.stringValue
        if currentText.isEmpty {
            loadDefaultResults()
        } else {
            performSearch(query: currentText)
        }
    }

    // MARK: - Case Sensitivity Actions & State

    @objc func caseSensitivityButtonClicked(_ sender: NSButton) {
        cycleCaseSensitivity()
    }

    func cycleCaseSensitivity() {
        session.cycleCaseSensitivity()
        updateCaseSensitivityButtonState()
        if let query = searchField?.stringValue, !query.isEmpty {
            performSearch(query: query)
        }
    }

    func updateCaseSensitivityButtonState(responseCaseSensitive: Bool? = nil) {
        caseSensitivityButton.visualState = session.caseIndicator(
            query: searchField?.stringValue ?? "",
            responseCaseSensitive: responseCaseSensitive
        )
    }

    // MARK: - Fuzzy & Regex Mode Actions & State

    @objc func fuzzyModeButtonClicked(_ sender: NSButton) {
        toggleMode(.fuzzy)
    }

    @objc func regexModeButtonClicked(_ sender: NSButton) {
        toggleMode(.regex)
    }

    func toggleMode(_ mode: FfiSearchMode) {
        session.toggleMode(mode)
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        searchResultsViewController.updateEmptyContext(
            query: searchField?.stringValue ?? "",
            isFuzzyActive: session.mode == .fuzzy,
            isMatchPathActive: session.matchPath
        )
        if let query = searchField?.stringValue, !query.isEmpty {
            performSearch(query: query)
        }
    }

    func updateFuzzyModeButtonState() {
        fuzzyModeButton.visualState = session.fuzzyIndicator
    }

    func updateRegexModeButtonState(effectiveMode: FfiSearchMode? = nil) {
        regexModeButton.visualState = session.regexIndicator(
            query: searchField?.stringValue ?? "",
            effectiveMode: effectiveMode
        )
    }

    // MARK: - Match Path Actions & State

    @objc func matchPathButtonClicked(_ sender: NSButton) {
        toggleMatchPath()
    }

    @objc func toggleMatchPath() {
        session.toggleMatchPath()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        searchResultsViewController.updateEmptyContext(
            query: searchField?.stringValue ?? "",
            isFuzzyActive: session.mode == .fuzzy,
            isMatchPathActive: session.matchPath
        )
        if let query = searchField?.stringValue,
           !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        }
    }

    func enableMatchPathFromEmptyState() {
        session.enableMatchPathForSearch()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        searchResultsViewController.updateEmptyContext(
            query: searchField?.stringValue ?? "",
            isFuzzyActive: session.mode == .fuzzy,
            isMatchPathActive: session.matchPath
        )
        if let query = searchField?.stringValue,
           !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        }
    }

    var isMatchPathEffectivelyActive: Bool {
        session.matchPath && session.mode != .fuzzy
    }

    func toggleMatchPathFromExternalMenu() {
        session.toggleMatchPath()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        searchResultsViewController.updateEmptyContext(
            query: searchField?.stringValue ?? "",
            isFuzzyActive: session.mode == .fuzzy,
            isMatchPathActive: session.matchPath
        )
        guard let query = searchField?.stringValue,
              !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return
        }
        if window?.isVisible == true {
            needsSearchRefreshOnShow = false
            performSearch(query: query)
        } else {
            needsSearchRefreshOnShow = true
        }
    }

    @objc func onMatchPathDidChange(_ notification: Notification) {
        guard notification.object as AnyObject !== session else { return }
        let prevMode = session.mode
        let changed = session.syncMatchPathFromStore()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        searchResultsViewController.updateEmptyContext(
            query: searchField?.stringValue ?? "",
            isFuzzyActive: session.mode == .fuzzy,
            isMatchPathActive: session.matchPath
        )
        guard (changed || prevMode != session.mode),
              (session.mode != .fuzzy || prevMode == .fuzzy),
              let query = searchField?.stringValue,
              !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return
        }
        if window?.isVisible == true {
            needsSearchRefreshOnShow = false
            performSearch(query: query)
        } else {
            needsSearchRefreshOnShow = true
        }
    }

    func updateMatchPathButtonState() {
        matchPathButton.visualState = session.matchPathIndicator(
            query: searchField?.stringValue ?? ""
        )
    }

    // MARK: - Filter Popover Actions & State

    @objc func filterButtonClicked(_ sender: NSButton) {
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
        }
        filterPopoverController.toggle(relativeTo: filterButton)
    }

    func updateFilterButtonState(forQuery query: String) {
        let (_, state) = FilterQuerySyncCoordinator.deserialize(query: query)
        updateFilterButton(state: state)
    }

    func updateFilterButton(state: FilterState) {
        SearchBarChromeHelper.updateFilterButton(filterButton, state: state)
    }

    // MARK: - Syntax Highlighting


    func updateEmptyState() {
        searchResultsViewController.updateEmptyContext(
            query: searchField?.stringValue ?? "",
            isFuzzyActive: session.mode == .fuzzy,
            isMatchPathActive: session.matchPath
        )
        switch indexingState {
        case .initializing:
            searchResultsViewController.emptyState = engine.indexStatus.isColdStart ? .indexing : .loading
        case .rebuilding:
            searchResultsViewController.emptyState = .indexing
        case .idle, .failed:
            // 失败有自己的告警与底栏状态，空态不冒充"正在建立索引"
            if let hint = lastExclusionHint {
                searchResultsViewController.emptyState = .excluded(rule: hint)
            } else if shouldShowIdleEmptyState {
                searchResultsViewController.emptyState = .idleEmpty
            } else {
                searchResultsViewController.emptyState = .noMatches
            }
        }
    }


    /// 针对搜索框内限定词（type: / size: / ext: / mtime:）即时应用语法胶囊高亮
    func applyQuerySyntaxHighlighting() {
        SearchBarChromeHelper.applyQuerySyntaxHighlighting(
            to: searchField,
            defaultFontSize: 14,
            hasAppliedHighlighting: &hasAppliedFilterSyntaxHighlighting
        )
    }

    // MARK: - Focus Management

    /// 统一 Esc (Escape) 键分层响应机制：
    /// 1. 若当前开启了快速预览（Quick Look），优先关闭预览面板；
    /// 2. 若展开了过滤气泡浮层，优先关闭气泡浮层；
    /// 3. 若搜索输入框存在文本，清空输入框并重置回默认排序结果集，同时聚焦输入框；
    /// 4. 若搜索输入框为空，触发窗口退出微动效并隐藏视窗。
    func handleEscape() {
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().orderOut(nil)
            return
        }
        if self.recentSearchDropdownController.isShown {
            self.recentSearchDropdownController.close()
            return
        }
        if self.filterPopoverController.isShown {
            self.filterPopoverController.close()
            return
        }
        if !searchField.stringValue.isEmpty {
            searchField.stringValue = ""
            applyQuerySyntaxHighlighting()
            updateCaseSensitivityButtonState()
            updateRegexModeButtonState()
            updateMatchPathButtonState()
            searchChanged()
            focusSearchField()
            return
        }
        hideWindowWithAnimation()
    }

    /// 聚焦搜索输入框，并将输入光标定位至文本末尾
    func focusSearchField() {
        guard let window = window, let searchField = searchField else { return }
        window.makeFirstResponder(searchField)
        if let editor = searchField.currentEditor() as? NSTextView {
            let length = (searchField.stringValue as NSString).length
            let targetRange = NSRange(location: length, length: 0)
            editor.selectedRange = targetRange
            editor.scrollRangeToVisible(targetRange)
        }
        applyQuerySyntaxHighlighting()
    }
}

