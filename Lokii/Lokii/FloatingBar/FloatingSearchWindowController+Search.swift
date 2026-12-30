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

    func evaluateQueryAndSearch(query: String) {
        if query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            session.invalidate()
            results = []
            searchInput.syncChrome(for: query)
            tableView.reloadData()
            applyExpansionState(.collapsed, animate: true)
            return
        }

        performSearch(query: query, debounce: true)
    }

    func performSearch(query: String, debounce: Bool = false, debounceInterval: TimeInterval? = nil) {
        needsSearchRefreshOnShow = false
        session.run(session.request(for: query), debounce: debounce, debounceInterval: debounceInterval) { [weak self] response in
            guard let self else { return }
            let preferredSelectionPath = self.session.consumePendingSelectionPath()
            self.results = response.results
            self.searchInput.applySearchResponse(response)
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
                    self.navigation?.openIndexPreferences(diagnosticPath: pathHint)
                }
            ))
            return
        }

        if isIndexingActive && !engine.stats.isReady {
            applyIndexingEmptyState()
            return
        }

        let rawQuery = searchInput.currentQuery
        let trimmed = rawQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        let snapshot = searchInput.snapshot(for: rawQuery, mode: session.mode)
        let currentFilterState = snapshot.filterState

        if !session.scope.isUnconstrained {
            let scopeName = session.scope.noMatchScopeName(
                volumeStatuses: engine.volumeStatuses,
                stats: engine.stats
            ) ?? session.scope.resolvedLocationTitle
            let subtitle: String
            if trimmed.isEmpty {
                subtitle = L("floatingBar.noMatches.genericHint")
            } else if snapshot.hasInlineScope {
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
                    self?.searchInput.enableMatchPathForSearch()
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
                    self?.searchInput.toggleMode(.fuzzy)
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
                    self?.searchInput.enableMatchPathForSearch()
                    self?.focusSearchField()
                },
                secondaryActionTitle: L("floatingBar.enableFuzzy"),
                onSecondaryAction: { [weak self] in
                    self?.searchInput.toggleMode(.fuzzy)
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
                self?.searchInput.toggleMode(.fuzzy)
                self?.focusSearchField()
            },
            secondaryActionTitle: L("floatingBar.enableMatchPath"),
            onSecondaryAction: { [weak self] in
                self?.searchInput.enableMatchPathForSearch()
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
        VolumePath.matchVolumeStatus(forPath: result.path, in: engine.volumeStatuses)?.kind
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
        offlineActionCoordinator.handle(
            item: item,
            action: action,
            engine: engine,
            presentation: .init(
                window: { [weak self] in self?.window },
                onShowBlocked: { [weak self] message in
                    self?.showTransientNotice(message)
                },
                onShowProgress: { [weak self] progressText, _ in
                    self?.showTransientNotice(progressText, autoDismiss: false)
                },
                onCancelProgress: { [weak self] in
                    self?.hideTransientNotice()
                },
                onOpenSucceeded: { [weak self] in
                    self?.dismissAfterAction()
                },
                onRevealResolved: { [weak self] resolvedPath in
                    NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: resolvedPath)])
                    self?.dismissAfterAction()
                }
            )
        )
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
        if QuickLookOwnership.dismissIfOwned(byWindow: window, controller: self) {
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

    // MARK: - Search Input Forwarding & Escape / Focus

    var isMatchPathEffectivelyActive: Bool {
        searchInput.isMatchPathEffectivelyActive
    }

    @objc func toggleRecentSearchesDropdown(_ sender: NSButton) {
        searchInput.toggleRecentSearchesDropdown()
    }

    func selectRecentSearch(_ query: String) {
        searchInput.selectRecentSearch(query)
    }

    func removeRecentSearch(_ query: String) {
        searchInput.removeRecentSearch(query)
    }

    func clearRecentSearches() {
        searchInput.clearRecentSearches()
    }

    func recordCurrentSearchQueryIfNeeded() {
        session.noteResultConsumed()
    }

    func handleEscape() {
        if searchInput.closeSyntaxCompletionIfShown() {
            return
        }
        if searchInput.closeRecentSearchDropdownIfShown() {
            return
        }
        if QuickLookOwnership.dismissIfOwned(byWindow: window, controller: self) {
            return
        }
        if searchInput.closeFilterPresentationIfShown() {
            return
        }
        if !searchField.stringValue.isEmpty || !searchInput.currentFilterState.isUnconstrained {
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
        searchInput.focusSearchField(behavior: selectAll ? .selectAll : .cursorAtEnd)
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

