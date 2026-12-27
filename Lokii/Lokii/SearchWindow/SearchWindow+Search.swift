import AppKit
import Combine
import UniformTypeIdentifiers
import Quartz
import SwiftUI

extension SearchWindow {
    // MARK: - Sidebar Locations & Scope Helpers

    func currentTreeRootPrefix(for scope: SearchScope, statuses: [FfiVolumeStatus]? = nil) -> String? {
        let currentStatuses = statuses ?? engine.volumeStatuses
        let localPaths = engine.getConfig()?.index.indexPaths ?? []
        return scope.effectiveTreeRootPrefix(volumeStatuses: currentStatuses, localRoots: localPaths)
    }

    func scopeDisplayInfo(
        for scope: SearchScope,
        statuses: [FfiVolumeStatus]
    ) -> SearchScope.DisplayInfo {
        scope.displayInfo(volumeStatuses: statuses, stats: engine.stats)
    }

    func refreshSidebarLocations(statuses: [FfiVolumeStatus]? = nil) {
        let currentStatuses = statuses ?? engine.volumeStatuses
        let localPaths = engine.getConfig()?.index.indexPaths ?? []
        let snapshot = SidebarLocationsSnapshot.build(
            stats: engine.stats,
            localIndexPaths: localPaths,
            volumeStatuses: currentStatuses
        )
        let showCounts = searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !isBrowsingScopedRecent
        splitViewController.updateLocations(snapshot, activeScope: session.scope, showCounts: showCounts)
    }

    func syncScopeAndLoadMoreUI(hasMore: Bool, statuses: [FfiVolumeStatus]? = nil) {
        let currentStatuses = statuses ?? engine.volumeStatuses
        let scope = session.scope
        let info = scopeDisplayInfo(for: scope, statuses: currentStatuses)
        let canExpandSubtree = hasMore
            && scope.hasUnfocusedSubdirectory
            && !searchResultsViewController.results.isEmpty

        searchResultsViewController.updateScopeBar(
            scope: info.resolvedScope,
            isOffline: info.isOffline,
            canExpandSubtree: canExpandSubtree
        )

        let resultCount = searchResultsViewController.results.count
        let offer = session.nextLoadMoreOffer(currentCount: resultCount, hasMore: hasMore)
        let cap = offer?.cap ?? SearchPaginationPolicy.effectiveCap(baseLimit: session.configuredBaseLimit)
        searchResultsViewController.updateLoadMoreState(
            hasMore: hasMore,
            nextStepDelta: offer?.delta,
            cap: cap,
            isLoading: isLoadingMore
        )

        let noMatchScopeName = scope.noMatchScopeName(volumeStatuses: currentStatuses, stats: engine.stats)
        searchResultsViewController.updateEmptyScopeContext(
            scopeName: noMatchScopeName,
            hasInlineScope: lastHasInlineScope
        )
    }

    @discardableResult
    func validateActiveVolumeScope(against statuses: [FfiVolumeStatus]) -> Bool {
        let reconciled = session.scope.reconciled(againstVolumeStatuses: statuses)
        guard reconciled != session.scope else { return false }
        session.clearScope()
        applyScopeTransition(
            browsingScopedRecent: false,
            clearDirectoryFilter: true,
            clearInlineScope: true,
            syncUI: false,
            refreshResults: false
        )
        return true
    }

    func applyScopeTransition(
        browsingScopedRecent: Bool? = nil,
        clearDirectoryFilter: Bool = false,
        clearInlineScope: Bool = false,
        syncUI: Bool = true,
        refreshResults: Bool = true
    ) {
        if let browsingScopedRecent {
            isBrowsingScopedRecent = browsingScopedRecent
        }
        isLoadingMore = false
        if clearInlineScope {
            lastHasInlineScope = false
        }
        if clearDirectoryFilter {
            splitViewController.clearDirectoryFilter()
        }
        if syncUI {
            refreshSidebarLocations()
            syncScopeAndLoadMoreUI(hasMore: false)
        }
        if refreshResults {
            refreshCurrentResults()
        }
    }

    func selectSidebarLocation(
        _ location: FfiSearchLocation,
        displayName: String?,
        preferredDirectoryPath: String? = nil
    ) {
        let canonicalDisplayName: String?
        switch location {
        case .all, .localOnly:
            canonicalDisplayName = nil
        case .volume(let volumeId):
            if let provided = displayName?.trimmingCharacters(in: .whitespacesAndNewlines), !provided.isEmpty {
                canonicalDisplayName = provided
            } else if let status = engine.volumeStatuses.first(where: { $0.volumeId == volumeId }) {
                canonicalDisplayName = status.resolvedDisplayName
            } else {
                canonicalDisplayName = volumeId
            }
        }

        let changed: Bool
        if location == .localOnly, let localRoot = preferredDirectoryPath {
            changed = session.setLocalRootScope(localRoot)
        } else {
            changed = session.setLocation(location, displayName: canonicalDisplayName)
        }
        guard changed else { return }

        applyScopeTransition(
            browsingScopedRecent: false,
            clearDirectoryFilter: true,
            clearInlineScope: true
        )
    }

    func focusDirectoryAndRefresh(_ path: String) {
        if splitViewController.isSidebarCollapsed {
            splitViewController.isSidebarCollapsed = false
        }
        guard session.focusDirectory(path) else { return }
        // 显式聚焦子树后即使输入框为空也立即展开目录内容，避免停留在空白准备态
        applyScopeTransition(
            browsingScopedRecent: true,
            clearDirectoryFilter: true
        )
    }

    func exitDirectoryFocusAndRefresh() {
        guard session.exitDirectoryFocus() else { return }
        applyScopeTransition(
            browsingScopedRecent: false,
            clearDirectoryFilter: true
        )
    }

    func returnToFocusedRootAndRefresh() {
        let hadSubdirOnly = session.scope.hasUnfocusedSubdirectory
        guard session.setDirectoryScope(nil) else { return }
        isLoadingMore = false
        refreshSidebarLocations()
        if hadSubdirOnly && splitViewController.canRestoreBaseSilently {
            splitViewController.exitSubdirectoryToBaseSilently()
            syncScopeAndLoadMoreUI(hasMore: splitViewController.currentHasMore)
            return
        }
        applyScopeTransition(refreshResults: true)
    }

    func clearScopeAndRefresh() {
        let changed = session.clearScope()
        guard changed || isBrowsingScopedRecent else { return }
        applyScopeTransition(
            browsingScopedRecent: false,
            clearDirectoryFilter: true,
            clearInlineScope: true
        )
    }

    @discardableResult
    func stepOutScopeAndRefresh() -> Bool {
        let hadSubdirOnly = session.scope.hasUnfocusedSubdirectory
        guard session.stepOutScope() else { return false }
        if session.scope.focusedDirectoryRoot == nil {
            isBrowsingScopedRecent = false
        }
        isLoadingMore = false
        refreshSidebarLocations()
        if hadSubdirOnly && splitViewController.canRestoreBaseSilently {
            splitViewController.exitSubdirectoryToBaseSilently()
            syncScopeAndLoadMoreUI(hasMore: splitViewController.currentHasMore)
            return true
        }
        syncScopeAndLoadMoreUI(hasMore: false)
        refreshCurrentResults()
        return true
    }

    func resolvedPathForInsertIn() -> String? {
        if let active = session.scope.activePathForInsertIn {
            return active
        }
        return currentTreeRootPrefix(for: session.scope)
    }

    func insertScopeInQuery(_ path: String) {
        let rewritten = SearchScopeQueryFormatter.insertInScope(
            path: path,
            into: searchField.stringValue,
            mode: session.mode
        )
        session.clearScope()
        applyScopeTransition(
            browsingScopedRecent: false,
            clearDirectoryFilter: true,
            clearInlineScope: true,
            syncUI: false,
            refreshResults: false
        )
        searchField.stringValue = rewritten
        applyQuerySyntaxHighlighting()
        updateFilterButtonState(forQuery: rewritten)
        updateCaseSensitivityButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        refreshSidebarLocations()
        syncScopeAndLoadMoreUI(hasMore: false)
        focusSearchField()
        session.adoptQuery(rewritten)
        performSearch(query: rewritten)
    }

    func browseScopedRecent() {
        isBrowsingScopedRecent = true
        isLoadingMore = false
        refreshSidebarLocations()
        loadDefaultResults()
    }

    func performLoadMore() {
        guard indexingState != .failed, !isLoadingMore, splitViewController.currentHasMore else { return }
        guard session.advancePagination() != nil else { return }
        isLoadingMore = true
        syncScopeAndLoadMoreUI(hasMore: splitViewController.currentHasMore)
        refreshCurrentResults(
            isSubdirectoryFill: splitViewController.isTreeFrozen,
            preserveScrollOrigin: true,
            autoSelectFirstRow: false
        )
    }

    // MARK: - Search

    @objc func searchChanged() {
        guard indexingState != .failed else { return }

        // 优先检查并释放因输入法组字而暂存的过滤变更，避免后续陈旧短词覆盖已应用过滤的即时检索
        if filterPopoverController.flushPendingStateIfNeeded() {
            return
        }

        let query = searchField.stringValue
        let wasEmpty = session.lastQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let isNowEmpty = query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        updateFilterButtonState(forQuery: query)
        if filterPopoverController.isShown {
            filterPopoverController.syncStateFromQuery(query)
        }
        guard session.noteQuery(query) else { return }
        isLoadingMore = false

        if wasEmpty != isNowEmpty {
            refreshSidebarLocations()
        }

        if isNowEmpty {
            needsSearchRefreshOnShow = false
            filterPopoverController.syncStateFromQuery("")
            lastExclusionHint = nil
            lastHasInlineScope = false
            searchResultsViewController.updateBottomPath(for: nil)
            updateCaseSensitivityButtonState()
            updateRegexModeButtonState()
            updateMatchPathButtonState()
            loadDefaultResults()
            return
        }

        performSearch(query: query, debounce: true)
    }


    func updateMatchCountText(_ count: Int, hasMore: Bool = false) {
        let formatted = formatFileCount(UInt64(max(0, count)))
        if hasMore {
            searchMatchText = .formatted("search.matchedCountPlus", formatted)
        } else if count == 1 {
            searchMatchText = .key("search.matchedCount.one")
        } else {
            searchMatchText = .formatted("search.matchedCount", formatted)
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

    /// 搜索框为空时自动呈现当前作用域下的索引文件与目录树（按修改时间倒序，时间相同时按文件名自然字母顺序排列）；
    /// 当用户开启「未输入时隐藏结果列表」且无过滤约束时，跳过通配查询并展示轻量欢迎态或位置准备态。
    func loadDefaultResults(isSubdirectoryFill: Bool = false, preserveScrollOrigin: Bool = false) {
        guard indexingState != .failed else { return }
        if !preserveScrollOrigin {
            isLoadingMore = false
        }
        if !isSubdirectoryFill && shouldShowIdleEmptyState {
            guard !isApplyingIdleEmptyState else { return }
            isApplyingIdleEmptyState = true
            defer { isApplyingIdleEmptyState = false }
            session.invalidate()
            lastExclusionHint = nil
            lastSearchError = nil
            lastHasInlineScope = false
            isLoadingMore = false
            searchMatchText = nil
            // 必须在派发空结果前先将空态置为 .idleEmpty，防止同步回调期间因状态未切换而重入
            searchResultsViewController.emptyState = .idleEmpty
            splitViewController.applyResults(
                [],
                kind: .clear(scope: session.scope, activeServerSort: session.sort)
            )
            searchResultsViewController.updateBottomPath(for: nil)
            syncScopeAndLoadMoreUI(hasMore: false)
            refreshSidebarLocations()
            return
        }
        if !isSubdirectoryFill && shouldShowScopedReadyState {
            guard !isApplyingIdleEmptyState else { return }
            isApplyingIdleEmptyState = true
            defer { isApplyingIdleEmptyState = false }
            session.invalidate()
            lastExclusionHint = nil
            lastSearchError = nil
            lastHasInlineScope = false
            isLoadingMore = false
            searchMatchText = nil
            let statuses = engine.volumeStatuses
            let info = scopeDisplayInfo(for: session.scope, statuses: statuses)
            searchResultsViewController.emptyState = .scopedReady(
                scopeName: info.name,
                entryCount: info.entryCount,
                isOffline: info.isOffline
            )
            splitViewController.applyResults(
                [],
                kind: .clear(
                    scope: session.scope,
                    treeRootPrefix: currentTreeRootPrefix(for: session.scope, statuses: statuses),
                    activeServerSort: session.sort
                )
            )
            searchResultsViewController.updateBottomPath(for: nil)
            syncScopeAndLoadMoreUI(hasMore: false, statuses: statuses)
            refreshSidebarLocations(statuses: statuses)
            return
        }

        let scopeSnapshot = session.scope
        let treeRootPrefix = isSubdirectoryFill
            ? splitViewController.currentTreeRootPrefix
            : currentTreeRootPrefix(for: scopeSnapshot)
        let shouldBuildTree = !isSubdirectoryFill && splitViewController.needsDirectoryTree
        let sort = session.sort
        let request = session.defaultResultsRequest()
        let volumeStatusesSnapshot = engine.volumeStatuses

        session.run(request, prepare: { response, isCurrent -> (items: [FfiSearchResult], tree: ResultDirectoryTree?, hasMore: Bool)? in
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

            // 循环外一次性预归一化主线程捕获的卷状态快照，避免在后台线程跨线程读取 @Published
            // 或在冷启动未就绪核心上触发额外刷新通知；无外部卷且后端已返回空高亮区间时零拷贝直通。
            let volumeStatuses = volumeStatusesSnapshot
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
                    let offline = item.isOffline || (matchedStatus?.isOfflineOrMissing ?? false)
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
                ? ResultDirectoryTree.build(from: items, rootPrefix: treeRootPrefix)
                : nil
            return (items, tree, response.hasMore)
        }, deliver: { [weak self] payload in
            guard let self, self.indexingState != .failed else { return }
            self.isLoadingMore = false
            self.updateFilterButtonState(forQuery: self.searchField.stringValue)
            self.lastExclusionHint = nil
            self.lastSearchError = nil
            self.lastHasInlineScope = false
            self.updateEmptyState()
            let updateKind: SearchMainSplitViewController.ResultUpdateKind
            if preserveScrollOrigin {
                updateKind = isSubdirectoryFill
                    ? .subdirectoryPagination(scope: scopeSnapshot)
                    : .basePagination(
                        scope: scopeSnapshot,
                        tree: payload.tree,
                        treeRootPrefix: treeRootPrefix,
                        deferTreeBuild: !shouldBuildTree,
                        resultsAlreadyScoped: scopeSnapshot.directoryPath != nil
                    )
            } else if isSubdirectoryFill {
                updateKind = .subdirectoryFill(
                    scope: scopeSnapshot,
                    autoSelectFirstRow: false,
                    activeServerSort: sort
                )
            } else {
                updateKind = .base(
                    scope: scopeSnapshot,
                    tree: payload.tree,
                    treeRootPrefix: treeRootPrefix,
                    deferTreeBuild: !shouldBuildTree,
                    resultsAlreadyScoped: scopeSnapshot.directoryPath != nil,
                    autoSelectFirstRow: false,
                    activeServerSort: sort
                )
            }
            self.splitViewController.applyResults(
                payload.items,
                hasMore: payload.hasMore,
                kind: updateKind
            )
            let hasActiveDir = scopeSnapshot.directoryPath != nil || self.sidebarTreeViewController.selectedPath != nil
            if hasActiveDir || payload.hasMore {
                self.updateMatchCountText(self.searchResultsViewController.results.count, hasMore: payload.hasMore)
            } else {
                self.searchMatchText = nil
            }
            self.syncScopeAndLoadMoreUI(hasMore: payload.hasMore)
            self.updateStatusLabel()
        })
    }

    func performSearch(
        query: String,
        autoSelectFirstRow: Bool = true,
        debounce: Bool = false,
        isSubdirectoryFill: Bool = false,
        preserveScrollOrigin: Bool = false
    ) {
        guard indexingState != .failed else { return }
        if !preserveScrollOrigin {
            isLoadingMore = false
        }
        needsSearchRefreshOnShow = false
        let request = session.request(for: query)
        let scopeSnapshot = session.scope
        let treeRootPrefix = isSubdirectoryFill
            ? splitViewController.currentTreeRootPrefix
            : currentTreeRootPrefix(for: scopeSnapshot)
        let shouldBuildTree = !isSubdirectoryFill && splitViewController.needsDirectoryTree

        session.run(request, debounce: debounce, prepare: { response, _ -> (response: FfiSearchResponse, tree: ResultDirectoryTree?, hasInlineScope: Bool)? in
            let hasInlineScope = analyzeQuery(query: query, mode: request.mode).hasInlineScope
            let tree: ResultDirectoryTree? = (shouldBuildTree && !response.results.isEmpty)
                ? ResultDirectoryTree.build(from: response.results, rootPrefix: treeRootPrefix)
                : nil
            return (response, tree, hasInlineScope)
        }, deliver: { [weak self] payload in
            guard let self, self.indexingState != .failed else { return }
            self.isLoadingMore = false
            let response = payload.response
            let preferredSelectionPath = preserveScrollOrigin ? nil : self.session.consumePendingSelectionPath()
            self.lastExclusionHint = response.hint
            self.lastSearchError = response.error
            self.lastHasInlineScope = payload.hasInlineScope
            self.updateEmptyState()
            let updateKind: SearchMainSplitViewController.ResultUpdateKind
            if preserveScrollOrigin {
                updateKind = isSubdirectoryFill
                    ? .subdirectoryPagination(scope: scopeSnapshot)
                    : .basePagination(
                        scope: scopeSnapshot,
                        tree: payload.tree,
                        treeRootPrefix: treeRootPrefix,
                        deferTreeBuild: !shouldBuildTree,
                        resultsAlreadyScoped: scopeSnapshot.directoryPath != nil
                    )
            } else if isSubdirectoryFill {
                updateKind = .subdirectoryFill(
                    scope: scopeSnapshot,
                    autoSelectFirstRow: autoSelectFirstRow,
                    activeServerSort: request.sort,
                    preferredSelectionPath: preferredSelectionPath
                )
            } else {
                updateKind = .base(
                    scope: scopeSnapshot,
                    tree: payload.tree,
                    treeRootPrefix: treeRootPrefix,
                    deferTreeBuild: !shouldBuildTree,
                    resultsAlreadyScoped: scopeSnapshot.directoryPath != nil,
                    autoSelectFirstRow: autoSelectFirstRow,
                    activeServerSort: request.sort,
                    preferredSelectionPath: preferredSelectionPath
                )
            }
            self.splitViewController.applyResults(
                response.results,
                hasMore: response.hasMore,
                kind: updateKind
            )
            self.updateFilterButtonState(forQuery: self.searchField.stringValue)
            self.updateCaseSensitivityButtonState(responseCaseSensitive: response.isCaseSensitive)
            self.updateRegexModeButtonState(effectiveMode: response.effectiveMode)
            self.updateMatchPathButtonState()

            if let error = response.error {
                self.searchMatchText = .verbatim(error)
            } else {
                self.updateMatchCountText(self.searchResultsViewController.results.count, hasMore: response.hasMore)
            }
            self.syncScopeAndLoadMoreUI(hasMore: response.hasMore)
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

    func handleVolumeStatusUpdate(_ update: SearchEngine.VolumeStatusUpdate) {
        let didResetScope = refreshVolumeBanner(with: update.statuses)
        guard update.lifecycleChanged || didResetScope else { return }
        searchResultsViewController.refreshOfflineStates()
        guard indexingState != .failed, isIndexReady() else { return }
        let isSubdirFill = splitViewController.isTreeFrozen || session.scope.hasUnfocusedSubdirectory
        refreshCurrentResults(isSubdirectoryFill: isSubdirFill)
    }

    @objc func onVolumeStatusesChanged() {
        handleVolumeStatusUpdate(
            SearchEngine.VolumeStatusUpdate(statuses: engine.volumeStatuses, lifecycleChanged: true)
        )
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
            } else if shouldShowScopedReadyState {
                let info = scopeDisplayInfo(for: session.scope, statuses: engine.volumeStatuses)
                searchResultsViewController.emptyState = .scopedReady(
                    scopeName: info.name,
                    entryCount: info.entryCount,
                    isOffline: info.isOffline
                )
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
        if !session.scope.isUnconstrained {
            clearScopeAndRefresh()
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

