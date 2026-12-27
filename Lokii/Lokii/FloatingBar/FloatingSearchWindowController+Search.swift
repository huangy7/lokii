import AppKit
import Combine
import Quartz
import UniformTypeIdentifiers

extension FloatingSearchWindowController {
    // MARK: - Scope Helpers

    func resolvedDisplayScope(
        for scope: SearchScope,
        statuses: [FfiVolumeStatus]
    ) -> (scope: SearchScope, isOffline: Bool) {
        let info = scope.displayInfo(volumeStatuses: statuses, stats: engine.stats)
        return (info.resolvedScope, info.isOffline)
    }

    func updateScopePill() {
        // 读取主线程内存快照 engine.volumeStatuses，避免初始化或移交期间触发后台刷新。
        let info = session.scope.displayInfo(volumeStatuses: engine.volumeStatuses, stats: engine.stats)
        scopePillView.update(scope: info.resolvedScope, isOffline: info.isOffline)
        if session.scope.isUnconstrained {
            searchFieldLeadingWithPillConstraint?.isActive = false
            searchFieldLeadingCollapsedConstraint?.isActive = true
        } else {
            searchFieldLeadingCollapsedConstraint?.isActive = false
            searchFieldLeadingWithPillConstraint?.isActive = true
        }
    }

    @discardableResult
    func reconcileActiveVolumeScope(against statuses: [FfiVolumeStatus]) -> Bool {
        let reconciled = session.scope.reconciled(againstVolumeStatuses: statuses)
        let didReset = (reconciled != session.scope)
        if didReset {
            session.clearScope()
        }
        updateScopePill()
        return didReset
    }

    func clearScopeFromPill() {
        let hadScope = session.clearScope()
        updateScopePill()
        focusSearchField()
        guard hadScope else { return }
        evaluateQueryAndSearch(query: searchField.stringValue)
    }

    @discardableResult
    func stepOutScopeAndRefresh() -> Bool {
        guard session.stepOutScope() else { return false }
        updateScopePill()
        evaluateQueryAndSearch(query: searchField.stringValue)
        return true
    }

    // MARK: - Search Execution

    @objc func searchChanged() {
        let fieldEditor = searchField.currentEditor() as? NSTextView
        if fieldEditor?.hasMarkedText() != true,
           filterCoordinator.flushPendingStateIfNeeded(searchField: searchField, performSearch: { [weak self] newQuery in
               guard let self else { return }
               self.session.adoptQuery(newQuery)
               self.clearButton.isHidden = newQuery.isEmpty
               self.updateFilterButtonState(forQuery: newQuery)
               self.applyQuerySyntaxHighlighting()
               self.evaluateQueryAndSearch(query: newQuery)
           }) {
            return
        }
        let query = searchField.stringValue
        clearButton.isHidden = query.isEmpty
        if fieldEditor?.hasMarkedText() != true && filterCoordinator.pendingState == nil {
            filterCoordinator.updateUIFromQuery(query: query) { [weak self] state in
                self?.inlineFilterBar.update(state: state)
                self?.updateFilterButton(state: state)
            }
        } else {
            updateFilterButtonState(forQuery: query)
        }
        guard session.noteQuery(query) else { return }
        evaluateQueryAndSearch(query: query)
    }

    func evaluateQueryAndSearch(query: String) {
        if query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            session.invalidate()
            results = []
            updateCaseSensitivityButtonState()
            updateRegexModeButtonState()
            updateMatchPathButtonState()
            tableView.reloadData()
            applyExpansionState(.collapsed, animate: true)
            return
        }

        performSearch(query: query, debounce: true)
    }

    func performSearch(query: String, debounce: Bool = false) {
        needsSearchRefreshOnShow = false
        session.run(session.request(for: query), debounce: debounce) { [weak self] response in
            guard let self else { return }
            let preferredSelectionPath = self.session.consumePendingSelectionPath()
            self.results = response.results
            self.updateCaseSensitivityButtonState(responseCaseSensitive: response.isCaseSensitive)
            self.updateRegexModeButtonState(effectiveMode: response.effectiveMode)
            self.updateMatchPathButtonState()
            self.tableView.reloadData()

            if response.results.isEmpty {
                self.configureMessageView(for: response)
                self.applyExpansionState(.message, animate: true)
            } else {
                let targetRow = preferredSelectionPath.flatMap {
                    LokiiDeepLink.matchingRowIndex(forPath: $0, in: response.results)
                } ?? 0
                // 先按结果数量展开面板视口高度，再居中滚到目标行并做整行对齐。
                self.applyExpansionState(.results(count: response.results.count), animate: true)
                self.bodyContainer.layoutSubtreeIfNeeded()
                self.tableView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
                self.scrollFloatingRowToCenterIfNeeded(targetRow)
                self.updateSelectedPreviewBadge(for: response.results[targetRow])
            }
            if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
                QLPreviewPanel.shared().reloadData()
            }
        }
    }

    private func scrollFloatingRowToCenterIfNeeded(_ row: Int) {
        guard row >= 0, row < results.count else { return }
        let clipView = tableScrollView.contentView
        let viewportHeight = clipView.bounds.height
        let contentHeight = tableView.bounds.height
        guard viewportHeight > 0, contentHeight > viewportHeight else {
            tableView.scrollRowToVisible(row)
            return
        }
        let rowRect = tableView.rect(ofRow: row)
        guard !rowRect.isEmpty else {
            tableView.scrollRowToVisible(row)
            return
        }
        if clipView.bounds.contains(rowRect) {
            return
        }
        let rawY = rowRect.midY - viewportHeight / 2.0
        let targetY = FloatingSearchBarLayout.snappedScrollOffsetY(
            currentY: rawY,
            contentHeight: contentHeight,
            viewportHeight: viewportHeight
        )
        clipView.setBoundsOrigin(NSPoint(x: 0, y: targetY))
        tableScrollView.reflectScrolledClipView(clipView)
    }

    func updateSelectedPreviewBadge(for result: FfiSearchResult?) {
        guard let result else {
            selectedPreviewPath = nil
            selectedPreviewIconButton.image = nil
            selectedPreviewIconButton.isHidden = true
            return
        }
        let offline = isResultOffline(result)
        selectedPreviewPath = result.path
        selectedPreviewIconButton.image = iconForFile(
            at: result.path,
            isDir: result.isDir,
            isOffline: offline,
            fileExtension: result.extension
        )
        selectedPreviewIconButton.alphaValue = offline ? 0.55 : 1.0
        selectedPreviewIconButton.toolTip = result.name
        selectedPreviewIconButton.isHidden = false

        let targetPath = result.path
        iconResolver.loadCustomBundleIconIfNeeded(
            for: targetPath,
            isOffline: offline,
            isPathOffline: engine.isPathOffline(targetPath)
        ) { [weak self] loaded in
            if let self, self.selectedPreviewPath == targetPath {
                self.selectedPreviewIconButton.image = loaded
            }
        }
    }

    func applyIndexingEmptyState() {
        let isHotLoading = engine.indexStatus.phase == .initializing && !engine.indexStatus.isColdStart
        emptyStateView.apply(.init(
            symbolName: "magnifyingglass",
            title: L(isHotLoading ? "search.empty.loading.title" : "search.buildingIndex"),
            subtitle: L(isHotLoading ? "search.empty.loading.subtitle" : "search.scanningFiles"),
            actionTitle: nil,
            onAction: nil
        ))
    }

    func configureMessageView(for response: FfiSearchResponse) {
        if let error = response.error {
            emptyStateView.apply(.init(
                symbolName: "exclamationmark.triangle",
                title: L("search.error.syntax"),
                subtitle: error,
                actionTitle: nil,
                onAction: nil
            ))
            return
        }

        if let hint = response.hint {
            emptyStateView.apply(.init(
                symbolName: "folder.badge.minus",
                title: L("search.empty.excluded.title"),
                subtitle: "\(L("search.empty.excluded.tag")): \(hint)",
                actionTitle: L("search.empty.manageRules"),
                onAction: { [weak self] in
                    guard let self else { return }
                    let pathHint = SearchSession.diagnosticPathCandidate(from: self.searchField.stringValue)
                    self.hideWindow(animated: false)
                    self.onOpenIndexPreferences?(pathHint)
                }
            ))
            return
        }

        if isIndexingActive && !engine.stats.isReady {
            applyIndexingEmptyState()
            return
        }

        let rawQuery = searchField.stringValue
        let trimmed = rawQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        let currentFilterState = FilterQuerySyncCoordinator.deserialize(query: rawQuery).state

        if !session.scope.isUnconstrained {
            let scopeName = session.scope.noMatchScopeName(
                volumeStatuses: engine.volumeStatuses,
                stats: engine.stats
            ) ?? session.scope.resolvedLocationTitle
            let subtitle: String
            if trimmed.isEmpty {
                subtitle = L("floatingBar.noMatches.genericHint")
            } else if analyzeQuery(query: trimmed, mode: session.mode).hasInlineScope {
                subtitle = String(format: L("search.empty.subtitleWithScopeAndInlineIn"), trimmed, scopeName)
            } else {
                subtitle = String(format: L("search.empty.subtitleWithScope"), trimmed, scopeName)
            }
            emptyStateView.apply(.init(
                symbolName: "magnifyingglass",
                title: L("floatingBar.noMatches"),
                subtitle: subtitle,
                actionTitle: L("search.empty.searchAllLocations"),
                onAction: { [weak self] in
                    self?.clearScopeFromPill()
                },
                secondaryActionTitle: currentFilterState.isUnconstrained ? nil : L("floatingBar.clearFilters"),
                onSecondaryAction: currentFilterState.isUnconstrained ? nil : { [weak self] in
                    self?.inlineFilterBar.clearAllFilters()
                    self?.focusSearchField()
                }
            ))
            return
        }

        if !currentFilterState.isUnconstrained {
            emptyStateView.apply(.init(
                symbolName: "magnifyingglass",
                title: L("floatingBar.noMatches"),
                subtitle: L("floatingBar.noMatches.filteredHint"),
                actionTitle: L("floatingBar.clearFilters"),
                onAction: { [weak self] in
                    self?.inlineFilterBar.clearAllFilters()
                    self?.focusSearchField()
                }
            ))
            return
        }

        let isMultiWord = trimmed.split(whereSeparator: \.isWhitespace).count >= 2

        if session.mode == .fuzzy {
            emptyStateView.apply(.init(
                symbolName: "magnifyingglass",
                title: L("floatingBar.noMatches"),
                subtitle: L("floatingBar.noMatches.genericHint"),
                actionTitle: L("floatingBar.enableMatchPath"),
                onAction: { [weak self] in
                    self?.enableMatchPathFromEmptyState()
                    self?.focusSearchField()
                }
            ))
            return
        }

        if session.matchPath {
            emptyStateView.apply(.init(
                symbolName: "magnifyingglass",
                title: L("floatingBar.noMatches"),
                subtitle: L("floatingBar.noMatches.pathHint"),
                actionTitle: L("floatingBar.enableFuzzy"),
                onAction: { [weak self] in
                    self?.toggleMode(.fuzzy)
                    self?.focusSearchField()
                }
            ))
            return
        }

        if isMultiWord {
            emptyStateView.apply(.init(
                symbolName: "magnifyingglass",
                title: L("floatingBar.noMatches"),
                subtitle: L("floatingBar.noMatches.multiWordHint"),
                actionTitle: L("floatingBar.enableMatchPath"),
                onAction: { [weak self] in
                    self?.enableMatchPathFromEmptyState()
                    self?.focusSearchField()
                },
                secondaryActionTitle: L("floatingBar.enableFuzzy"),
                onSecondaryAction: { [weak self] in
                    self?.toggleMode(.fuzzy)
                    self?.focusSearchField()
                }
            ))
            return
        }

        emptyStateView.apply(.init(
            symbolName: "magnifyingglass",
            title: L("floatingBar.noMatches"),
            subtitle: L("floatingBar.noMatches.fuzzyHint"),
            actionTitle: L("floatingBar.enableFuzzy"),
            onAction: { [weak self] in
                self?.toggleMode(.fuzzy)
                self?.focusSearchField()
            },
            secondaryActionTitle: L("floatingBar.enableMatchPath"),
            onSecondaryAction: { [weak self] in
                self?.enableMatchPathFromEmptyState()
                self?.focusSearchField()
            }
        ))
    }

    func showTransientNotice(_ message: String, autoDismiss: Bool = true) {
        temporaryStatusWorkItem?.cancel()
        temporaryStatusWorkItem = nil
        transientToastLabel.stringValue = message
        transientToastView.isHidden = false
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.14
            transientToastView.animator().alphaValue = 1.0
        }
        guard autoDismiss else { return }
        let item = DispatchWorkItem { [weak self] in
            self?.hideTransientNotice()
        }
        temporaryStatusWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0, execute: item)
    }

    func hideTransientNotice() {
        temporaryStatusWorkItem?.cancel()
        temporaryStatusWorkItem = nil
        guard !transientToastView.isHidden else { return }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.18
            self.transientToastView.animator().alphaValue = 0.0
        }, completionHandler: { [weak self] in
            guard let self, self.temporaryStatusWorkItem == nil else { return }
            self.transientToastView.isHidden = true
        })
    }

    // MARK: - Actions & Keyboard Control

    @objc func clearButtonClicked() {
        resetToCollapsedIdleState(animate: true)
        focusSearchField()
    }

    @objc func selectedPreviewClicked() {
        openSelectedAndDismiss()
    }

    @objc func tableViewDoubleClicked() {
        let clickedRow = tableView.clickedRow
        if clickedRow >= 0, clickedRow < results.count {
            tableView.selectRowIndexes(IndexSet(integer: clickedRow), byExtendingSelection: false)
        }
        openSelectedAndDismiss()
    }

    var currentSelectedResult: FfiSearchResult? {
        let row = tableView.selectedRow
        guard row >= 0, row < results.count else { return nil }
        return results[row]
    }

    func isResultOffline(_ result: FfiSearchResult) -> Bool {
        result.isOffline || engine.isPathOffline(result.path)
    }

    func volumeKind(for result: FfiSearchResult) -> String? {
        SettingsPathStatusResolver.matchVolumeStatus(forPath: result.path, in: engine.volumeStatuses)?.kind
    }

    func openSelectedAndDismiss() {
        guard let item = currentSelectedResult else { return }
        if isResultOffline(item) {
            handleOfflineAction(item, action: .open)
            return
        }
        engine.openFileAsync(path: item.path) { [weak self] outcome in
            guard let self, !outcome.succeeded else { return }
            let message = outcome.errorMessage ?? L("search.offline.actionBlocked")
            self.showTransientNotice(message)
        }
        dismissAfterAction()
    }

    func revealSelectedAndDismiss() {
        guard let item = currentSelectedResult else { return }
        if isResultOffline(item) {
            handleOfflineAction(item, action: .reveal)
            return
        }
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: item.path)])
        dismissAfterAction()
    }

    func handleOfflineAction(_ item: FfiSearchResult, action: OfflineReconnectAction) {
        let descriptor = engine.offlineReconnectDescriptor(forPath: item.path)
        guard let descriptor, descriptor.canAutoReconnect else {
            let message = engine.offlineUnavailableMessage(
                for: descriptor,
                fallbackVolumeName: item.volumeName
            )
            showTransientNotice(message)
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
            self.showTransientNotice(progressText, autoDismiss: false)
            self.volumeReconnectService.reconnect(
                descriptor: descriptor,
                targetPath: item.path
            ) { [weak self] result in
                guard let self else { return }
                self.isReconnectingOrConfirming = false
                switch result {
                case .mounted(let mountPoint, let resolvedPath):
                    self.engine.notifyVolumeMounted(mountPath: mountPoint)
                    switch action {
                    case .open:
                        self.engine.openFileAsync(path: resolvedPath) { [weak self] outcome in
                            guard let self else { return }
                            if outcome.succeeded {
                                self.hideTransientNotice()
                                self.dismissAfterAction()
                            } else {
                                let message = outcome.errorMessage ?? L("search.offline.actionBlocked")
                                self.showTransientNotice(message)
                            }
                        }
                    case .reveal:
                        self.hideTransientNotice()
                        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: resolvedPath)])
                        self.dismissAfterAction()
                    }
                case .cancelled:
                    self.hideTransientNotice()
                case .failed(let message):
                    self.showTransientNotice(message)
                }
            }
        }
    }

    func copySelectedPathAndDismiss() {
        guard let item = currentSelectedResult else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(item.path, forType: .string)
        dismissAfterAction()
    }

    func openSelectedInTerminalAndDismiss() {
        guard let item = currentSelectedResult else { return }
        if isResultOffline(item) {
            showTransientNotice(L("search.offline.actionBlocked"))
            return
        }
        TerminalLauncher.openBatch(
            at: [URL(fileURLWithPath: item.path)],
            preferredIdentifier: engine.getConfig()?.general.terminalBundleId
        )
        dismissAfterAction()
    }

    func toggleQuickLook() {
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().orderOut(nil)
            return
        }
        guard let item = currentSelectedResult else { return }
        if isResultOffline(item) {
            showTransientNotice(L("search.offline.actionBlocked"))
            return
        }
        let panel = QLPreviewPanel.shared()
        panel?.makeKeyAndOrderFront(nil)
        panel?.reloadData()
    }

    // MARK: - Context Menu Actions

    @objc func contextOpenItem() { openSelectedAndDismiss() }
    @objc func contextRevealItem() { revealSelectedAndDismiss() }
    @objc func contextOpenInTerminal() { openSelectedInTerminalAndDismiss() }
    @objc func contextQuickLook() { toggleQuickLook() }
    @objc func contextCopyPath() { copySelectedPathAndDismiss() }

    @objc func contextCopyName() {
        guard let item = currentSelectedResult else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(item.name, forType: .string)
        dismissAfterAction()
    }

    // MARK: - Mode Toggles & Filter Popover

    @objc func caseSensitivityButtonClicked() {
        session.cycleCaseSensitivity()
        updateCaseSensitivityButtonState()
        let query = searchField.stringValue
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        }
    }

    func updateCaseSensitivityButtonState(responseCaseSensitive: Bool? = nil) {
        caseSensitivityButton.visualState = session.caseIndicator(
            query: searchField?.stringValue ?? "",
            responseCaseSensitive: responseCaseSensitive
        )
        updateControlVisualOpacity()
    }

    @objc func fuzzyModeButtonClicked() { toggleMode(.fuzzy) }
    @objc func regexModeButtonClicked() { toggleMode(.regex) }

    func toggleMode(_ mode: FfiSearchMode) {
        session.toggleMode(mode)
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        let query = searchField.stringValue
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        }
    }

    func updateFuzzyModeButtonState() {
        fuzzyModeButton.visualState = session.fuzzyIndicator
        updateControlVisualOpacity()
    }

    func updateRegexModeButtonState(effectiveMode: FfiSearchMode? = nil) {
        regexModeButton.visualState = session.regexIndicator(
            query: searchField?.stringValue ?? "",
            effectiveMode: effectiveMode
        )
        updateControlVisualOpacity()
    }

    @objc func matchPathButtonClicked() { toggleMatchPath() }

    @objc func toggleMatchPath() {
        session.toggleMatchPath()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        let query = searchField.stringValue
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        }
    }

    func enableMatchPathFromEmptyState() {
        session.enableMatchPathForSearch()
        updateFuzzyModeButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        let query = searchField.stringValue
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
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
        let query = searchField.stringValue
        guard !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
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
        guard (changed || prevMode != session.mode),
              (session.mode != .fuzzy || prevMode == .fuzzy) else {
            return
        }
        let query = searchField.stringValue
        guard !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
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
        updateControlVisualOpacity()
    }

    @objc func filterButtonClicked() {
        toggleFilterBar()
    }

    func toggleFilterBar() {
        isFilterBarExpanded.toggle()
        if isFilterBarExpanded {
            let state = FilterQuerySyncCoordinator.deserialize(query: searchField.stringValue).state
            inlineFilterBar.update(state: state)
        }
        applyExpansionState(expansionState, animate: true)
        focusSearchField()
    }

    func updateFilterButtonState(forQuery query: String) {
        let (_, state) = FilterQuerySyncCoordinator.deserialize(query: query)
        updateFilterButton(state: state)
    }

    func updateFilterButton(state: FilterState) {
        SearchBarChromeHelper.updateFilterButton(filterButton, state: state)
        updateControlVisualOpacity()
    }

    // MARK: - Recent Searches Dropdown

    @objc func toggleRecentSearchesDropdown(_ sender: NSButton) {
        recentSearchDropdownController.toggle(
            relativeTo: inputBarContainer,
            horizontalInset: 10,
            entries: session.history.entries
        )
    }

    func selectRecentSearch(_ query: String) {
        searchField.stringValue = query
        session.adoptQuery(query)
        clearButton.isHidden = query.isEmpty
        applyQuerySyntaxHighlighting()
        updateCaseSensitivityButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        focusSearchField()
        evaluateQueryAndSearch(query: query)
    }

    func removeRecentSearch(_ query: String) {
        session.history.remove(query)
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.update(entries: session.history.entries)
        }
    }

    func clearRecentSearches() {
        session.history.clear()
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.update(entries: [])
        }
    }

    func recordCurrentSearchQueryIfNeeded() {
        guard session.history.record(searchField.stringValue, hasResults: !results.isEmpty) else { return }
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.update(entries: session.history.entries)
        }
    }

    // MARK: - Syntax Highlighting & Escape / Focus

    func applyQuerySyntaxHighlighting() {
        SearchBarChromeHelper.applyQuerySyntaxHighlighting(
            to: searchField,
            defaultFontSize: 20,
            hasAppliedHighlighting: &hasAppliedFilterSyntaxHighlighting
        )
    }

    func handleEscape() {
        if recentSearchDropdownController.isShown {
            recentSearchDropdownController.close()
            return
        }
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().orderOut(nil)
            return
        }
        if isFilterBarExpanded {
            isFilterBarExpanded = false
            applyExpansionState(expansionState, animate: true)
            focusSearchField()
            return
        }
        let filterState = FilterQuerySyncCoordinator.deserialize(query: searchField.stringValue).state
        if !searchField.stringValue.isEmpty || !filterState.isUnconstrained {
            resetToCollapsedIdleState(animate: true)
            focusSearchField()
            return
        }
        if !session.scope.isUnconstrained {
            clearScopeFromPill()
            return
        }
        hideWindow(animated: true)
    }

    func focusSearchField(selectAll: Bool = false) {
        guard let window, let searchField else { return }
        window.makeFirstResponder(searchField)
        if let editor = searchField.currentEditor() as? NSTextView {
            let length = (searchField.stringValue as NSString).length
            let targetRange = selectAll ? NSRange(location: 0, length: length) : NSRange(location: length, length: 0)
            editor.selectedRange = targetRange
            editor.scrollRangeToVisible(targetRange)
        }
        applyQuerySyntaxHighlighting()
    }

    // MARK: - Safe Icon Loading

    func iconForFile(at path: String, isDir: Bool, isOffline: Bool, fileExtension: String?) -> NSImage {
        iconResolver.iconForFile(
            at: path,
            isDir: isDir,
            isOffline: isOffline,
            isPathOffline: engine.isPathOffline(path),
            fileExtension: fileExtension
        )
    }

    func loadCustomBundleIconIfNeeded(for result: FfiSearchResult, isOffline: Bool, into cell: FloatingSearchResultCellView) {
        let path = result.path
        cell.representedPath = path
        iconResolver.loadCustomBundleIconIfNeeded(
            for: path,
            isOffline: isOffline,
            isPathOffline: engine.isPathOffline(path)
        ) { [weak cell] loaded in
            if let cell, cell.representedPath == path {
                cell.iconView.image = loaded
            }
        }
    }
}

