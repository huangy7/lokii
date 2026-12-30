import AppKit
import Combine
import UniformTypeIdentifiers
import Quartz
import SwiftUI

// MARK: - SearchMainSplitViewControllerDelegate

extension SearchWindow: SearchMainSplitViewControllerDelegate {
    func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?) {
        guard lastSearchError == nil else { return }
        if activeDirectory == nil
            && shouldShowIdleEmptyState
            && (!splitViewController.rawResults.isEmpty || searchResultsViewController.emptyState != .idleEmpty) {
            loadDefaultResults()
            return
        }
        let hasActiveDir = activeDirectory != nil
        if !searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || hasActiveDir
            || splitViewController.currentHasMore {
            updateMatchCountText(filteredCount, hasMore: splitViewController.currentHasMore)
        } else {
            searchMatchText = nil
        }
        syncScopeAndLoadMoreUI(hasMore: splitViewController.currentHasMore)
    }

    func searchMainSplitViewDidRequestScopedDirectoryQuery(directory: String) {
        guard indexingState != .failed else { return }
        isLoadingMore = false
        refreshSidebarLocations()
        syncScopeAndLoadMoreUI(hasMore: splitViewController.currentHasMore)
        refreshCurrentResults(isSubdirectoryFill: true, autoSelectFirstRow: true)
    }

    func searchMainSplitViewDidRequestExitSubdirectoryToBase() {
        guard indexingState != .failed else { return }
        isLoadingMore = false
        refreshSidebarLocations()
        refreshCurrentResults()
    }

    func searchMainSplitViewDidTrashItems(paths: Set<String>, remainingCount: Int) {
        updateMatchCountText(searchResultsViewController.results.count, hasMore: splitViewController.currentHasMore)
    }

    func searchMainSplitViewDidChangeServerSort(_ sort: FfiSearchSort) {
        guard indexingState != .failed else { return }
        session.sort = sort
        isLoadingMore = false
        let isSubdirFill = splitViewController.isTreeFrozen || session.scope.hasUnfocusedSubdirectory
        refreshCurrentResults(isSubdirectoryFill: isSubdirFill, autoSelectFirstRow: false)
    }

    func searchMainSplitViewDidSwitchToClientSort() {
        session.resetSortToDefault()
    }
}

// MARK: - SidebarNavigationDelegate

extension SearchWindow: SidebarNavigationDelegate {
    func sidebarDidSelectLocation(_ location: FfiSearchLocation, displayName: String?, preferredDirectoryPath: String?) {
        selectSidebarLocation(location, displayName: displayName, preferredDirectoryPath: preferredDirectoryPath)
    }

    func sidebarDidRequestFocusDirectory(path: String) {
        focusDirectoryAndRefresh(path)
    }

    func sidebarDidRequestInsertInScope(path: String) {
        insertScopeInQuery(path)
    }

    func sidebarDidRequestRevealInFinder(path: String) {
        guard !engine.isPathOffline(path) else {
            searchResultsViewController.bottomBarController.showBlockedActionFeedback()
            return
        }
        searchResultsViewController.actionCoordinator.environment.revealFiles([URL(fileURLWithPath: path)])
    }

    func sidebarDidRequestManageIndexRules() {
        navigation?.openIndexPreferences()
    }
}

// MARK: - SearchResultsSurfaceDelegate

extension SearchWindow: SearchResultsSurfaceDelegate {
    func searchResultsDidDoubleClick(result: FfiSearchResult) {
        recordCurrentSearchQueryIfNeeded()
        openResultWithFeedback(result)
    }

    func searchResultsDidConsumeResult() {
        recordCurrentSearchQueryIfNeeded()
    }

    func searchResultsDidRequestRebuild() {
        rebuildIndexClicked()
    }

    func searchResultsDidRequestFocusSearchField() {
        focusSearchField()
    }

    func searchResultsDidRequestFocusDirectory(path: String) {
        focusDirectoryAndRefresh(path)
    }

    func searchResultsDidRequestExcludeDirectory(path: String) {
        guard var config = engine.getConfig() else { return }
        if !config.index.excludePaths.contains(path) {
            config.index.excludePaths.append(path)
            _ = engine.updateConfig(config)
            let currentQuery = searchField.stringValue
            if currentQuery.isEmpty {
                loadDefaultResults()
            } else {
                performSearch(query: currentQuery)
            }
        }
    }

    func searchResultsDidRequestFindLargeFiles(directory: String) {
        MainActor.assumeIsolated {
            navigation?.openToolkit(section: .largeFiles, scopePath: directory)
        }
    }

    func searchResultsDidRequestOfflineReconnect(item: FfiSearchResult, action: OfflineReconnectAction) {
        handleOfflineResultAction(item, action: action)
    }

    func searchResultsDidRequestLoadMore() {
        performLoadMore()
    }

    func searchResultsDidRequestOpenFDAGuide() {
        navigation?.showFDAGuide()
    }

    func searchResultsDidRequestCancelVolumeScan(_ status: FfiVolumeStatus) {
        engine.cancelVolumeScan(pathOrId: status.volumeId)
    }

    func searchResultsDidConfirmAllPendingVolumeScans() {
        engine.confirmAllPendingVolumeScans()
    }

    func searchResultsDidRequestConfigureVolumes() {
        navigation?.openIndexPreferences()
    }

    func searchResultsDidChooseVolumeRescan(volumes: [FfiVolumeStatus], setting: FfiVolumeRescanSetting) {
        for status in volumes {
            engine.setVolumeRescan(configuredPath: status.configuredPath, setting: setting)
        }
    }

    func searchResultsDidDismissVolumeBanner(_ state: VolumeBannerState) {
        bannerDismissals.dismiss(state)
        _ = refreshVolumeBanner(with: engine.volumeStatuses)
    }

    func searchResultsDidSelectScopeBarSegment(_ target: SearchScopeBarView.ClickTarget) {
        switch target {
        case .locationRoot:
            exitDirectoryFocusAndRefresh()
        case .focusedRoot:
            returnToFocusedRootAndRefresh()
        }
    }

    func searchResultsDidRequestExpandScopeSubtree() {
        guard let path = session.scope.activePathForInsertIn else { return }
        focusDirectoryAndRefresh(path)
    }

    func searchResultsDidRequestConvertScopeToQuery() {
        guard let path = resolvedPathForInsertIn() else { return }
        insertScopeInQuery(path)
    }

    func searchResultsDidRequestClearScope() {
        clearScopeAndRefresh()
    }
}

// MARK: - ResultsEmptyStateDelegate

extension SearchWindow: ResultsEmptyStateDelegate {
    func emptyStateDidRequestManageIndexRules() {
        let pathHint: String? = lastExclusionHint != nil
            ? SearchSession.diagnosticPathCandidate(from: searchField.stringValue)
            : nil
        navigation?.openIndexPreferences(diagnosticPath: pathHint)
    }

    func emptyStateDidSelectSyntaxExample(_ example: String) {
        applySyntaxExample(example)
    }

    func emptyStateDidSelectRecentSearch(_ query: String) {
        applySyntaxExample(query)
    }

    func emptyStateDidRemoveRecentSearch(_ query: String) {
        searchInput.removeRecentSearch(query)
    }

    func emptyStateDidClearRecentSearches() {
        searchInput.clearRecentSearches()
    }

    func emptyStateDidSelectVolumeScope(_ item: IdleVolumeChipItem) {
        if let volumeId = item.volumeId {
            selectSidebarLocation(.volume(volumeId: volumeId), displayName: item.displayName)
            focusSearchField()
        } else {
            navigation?.openIndexPreferences()
        }
    }

    func emptyStateDidRequestBrowseScopedRecent() {
        browseScopedRecent()
    }

    func emptyStateDidRequestSwitchToAllLocations() {
        clearScopeAndRefresh()
    }

    func emptyStateDidRequestEnableMatchPath() {
        searchInput.enableMatchPathForSearch()
    }

    func emptyStateDidRequestEnableFuzzyMode() {
        guard session.mode != .fuzzy else { return }
        searchInput.toggleMode(.fuzzy)
    }

    func emptyStateDidRequestOpenFilterPopover() {
        searchInput.toggleFilterPresentation()
    }
}

// MARK: - NSWindowDelegate

extension SearchWindow: NSWindowDelegate {
    func windowDidMove(_ notification: Notification) {
        saveWindowOriginIfNeeded()
        if !isApplyingProgrammaticFrame && pendingScreenOverflowCheck {
            resetScreenOverflowDebounce()
        }
    }

    func windowDidResize(_ notification: Notification) {
        if !isApplyingProgrammaticFrame {
            cancelPendingScreenOverflowCheck()
        }
        saveWindowSizeIfNeeded()
    }

    func windowDidChangeScreen(_ notification: Notification) {
        scheduleScreenOverflowCheck()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        hideWindowWithAnimation()
        return false
    }
}

// MARK: - SearchInputHost

extension SearchWindow: SearchInputHost {
    var canPerformSearch: Bool {
        indexingState != .failed
    }

    var hasVisibleResults: Bool {
        !searchResultsViewController.results.isEmpty
    }

    var recentSearchDropdownAnchorView: NSView {
        searchContainer
    }

    var recentSearchDropdownHorizontalInset: CGFloat {
        0
    }

    func searchInput(
        _ input: SearchInputController,
        didChangeQuery query: String,
        snapshot: QueryAnalysisSnapshot,
        wasEmpty: Bool,
        isNowEmpty: Bool,
        execution: SearchInputQueryExecution
    ) {
        if execution == .holdCurrentResults {
            session.cancelPendingDebounce()
            return
        }
        isLoadingMore = false
        if wasEmpty != isNowEmpty {
            refreshSidebarLocations()
        }
        if isNowEmpty {
            needsSearchRefreshOnShow = false
            lastExclusionHint = nil
            lastHasInlineScope = false
            searchResultsViewController.updateBottomPath(for: nil)
            loadDefaultResults()
            return
        }
        switch execution {
        case .immediate:
            performSearch(query: query, debounce: false)
        case let .debounced(interval):
            performSearch(query: query, debounce: true, debounceInterval: interval)
        case .holdCurrentResults:
            break
        }
    }

    func searchInputDirectoryCompletionCandidates(_ input: SearchInputController) -> [SyntaxCompletionItem] {
        let localPaths = engine.getConfig()?.index.indexPaths ?? []
        return QuerySyntaxTypingAnalyzer.buildDirectoryCandidates(
            localIndexPaths: localPaths,
            volumeStatuses: engine.volumeStatuses
        )
    }

    func searchInput(
        _ input: SearchInputController,
        didCommitQuery query: String,
        snapshot: QueryAnalysisSnapshot,
        source: SearchInputCommitSource
    ) {
        guard indexingState != .failed else { return }
        isLoadingMore = false
        if query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            searchResultsViewController.updateBottomPath(for: nil)
            loadDefaultResults()
        } else {
            performSearch(query: query)
        }
    }

    func searchInput(
        _ input: SearchInputController,
        didChangeModeForQuery query: String,
        snapshot: QueryAnalysisSnapshot
    ) {
        searchResultsViewController.emptyStateController.updateSearchContext(
            query: query,
            isFuzzyActive: session.mode == .fuzzy,
            isMatchPathActive: session.matchPath
        )
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        }
    }

    func searchInputDidSubmitReturn(_ input: SearchInputController, commandModifier: Bool) {
        openSelected()
    }

    func searchInput(
        _ input: SearchInputController,
        handleVerticalNavigation direction: SearchInputNavigationDirection,
        textView: NSTextView
    ) -> Bool {
        guard direction == .down else { return false }
        let length = (textView.string as NSString).length
        guard textView.selectedRange.length == 0 && textView.selectedRange.location == length else {
            return false
        }
        let count = searchResultsViewController.results.count
        guard count > 0 else { return false }
        let targetRow: Int? = (searchResultsViewController.tableView.selectedRow == 0 && count > 1) ? 1 : nil
        return searchResultsViewController.focusResults(row: targetRow)
    }

    func searchInputDidRequestStepOutScope(_ input: SearchInputController) -> Bool {
        stepOutScopeAndRefresh()
    }

    func searchInputDidRequestEscape(_ input: SearchInputController) {
        handleEscape()
    }

    func searchInput(_ input: SearchInputController, didUpdateDisplayedQuery query: String) {}

    func searchInput(_ input: SearchInputController, didUpdateRecentHistory entries: [String]) {
        searchResultsViewController.emptyStateController.updateRecentSearches(entries)
    }
}
