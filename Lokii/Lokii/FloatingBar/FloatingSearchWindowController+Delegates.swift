import AppKit
import Combine
import Quartz
import UniformTypeIdentifiers


// MARK: - NSWindowDelegate

extension FloatingSearchWindowController: NSWindowDelegate {
    func windowDidMove(_ notification: Notification) {
        guard !isApplyingProgrammaticFrame,
              shouldRememberWindowPosition,
              let panel = window,
              panel.isVisible else {
            return
        }
        positionStore.saveTopLeft(NSPoint(x: panel.frame.minX, y: panel.frame.maxY))
    }
}

// MARK: - Inline Filter Bar Adapter

final class FloatingInlineFilterBarAdapter: SearchFilterPresentation {
    weak var owner: FloatingSearchWindowController?
    let barView: FloatingInlineFilterBarView

    var isPresented: Bool {
        owner?.isFilterBarExpanded ?? false
    }

    var currentFilterState: FilterState {
        barView.state
    }

    var dismissesBeforeRecentDropdown: Bool { false }
    var dismissesOnWindowHide: Bool { false }

    var onFilterStateEdited: ((FilterState) -> Void)? {
        get { barView.onStateChanged }
        set { barView.onStateChanged = newValue }
    }

    init(barView: FloatingInlineFilterBarView) {
        self.barView = barView
    }

    func updateDisplayedFilterState(_ state: FilterState) {
        barView.update(state: state)
    }

    func toggleFilterPresentation(relativeTo anchorView: NSView, initialState: FilterState) {
        guard let owner else { return }
        owner.isFilterBarExpanded.toggle()
        if owner.isFilterBarExpanded {
            barView.update(state: initialState)
        }
        owner.applyExpansionState(owner.expansionState, animate: true)
        owner.focusSearchField()
    }

    func closeFilterPresentation() {
        guard let owner, owner.isFilterBarExpanded else { return }
        owner.isFilterBarExpanded = false
        owner.applyExpansionState(owner.expansionState, animate: true)
        owner.focusSearchField()
    }

    func reloadLocalization() {
        barView.refreshLocalization()
    }
}

// MARK: - SearchInputHost

extension FloatingSearchWindowController: SearchInputHost {
    var canPerformSearch: Bool { true }

    var hasVisibleResults: Bool {
        !results.isEmpty
    }

    var recentSearchDropdownAnchorView: NSView {
        inputBarContainer
    }

    var recentSearchDropdownHorizontalInset: CGFloat {
        10
    }

    func searchInput(
        _ input: SearchInputController,
        didChangeQuery query: String,
        snapshot: QueryAnalysisSnapshot,
        wasEmpty: Bool,
        isNowEmpty: Bool,
        execution: SearchInputQueryExecution
    ) {
        switch execution {
        case .holdCurrentResults:
            session.cancelPendingDebounce()
        case .immediate:
            performSearch(query: query, debounce: false)
        case let .debounced(interval):
            if isNowEmpty {
                evaluateQueryAndSearch(query: query)
            } else {
                performSearch(query: query, debounce: true, debounceInterval: interval)
            }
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
        evaluateQueryAndSearch(query: query)
    }

    func searchInput(
        _ input: SearchInputController,
        didChangeModeForQuery query: String,
        snapshot: QueryAnalysisSnapshot
    ) {
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            performSearch(query: query)
        }
    }

    func searchInputDidSubmitReturn(_ input: SearchInputController, commandModifier: Bool) {
        if commandModifier {
            revealSelectedAndDismiss()
        } else {
            openSelectedAndDismiss()
        }
    }

    func searchInput(
        _ input: SearchInputController,
        handleVerticalNavigation direction: SearchInputNavigationDirection,
        textView: NSTextView
    ) -> Bool {
        guard !results.isEmpty else { return false }
        let currentRow = tableView.selectedRow
        let targetRow: Int
        switch direction {
        case .down:
            targetRow = currentRow < 0 ? 0 : min(currentRow + 1, results.count - 1)
        case .up:
            targetRow = max(currentRow - 1, 0)
        }
        tableView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
        tableView.scrollRowToVisible(targetRow)
        snapScrollToRowBoundary(animated: false)
        return true
    }

    func searchInputDidRequestStepOutScope(_ input: SearchInputController) -> Bool {
        stepOutScopeAndRefresh()
    }

    func searchInputDidRequestEscape(_ input: SearchInputController) {
        handleEscape()
    }

    func searchInput(_ input: SearchInputController, didUpdateDisplayedQuery query: String) {
        clearButton.isHidden = query.isEmpty
    }

    func searchInput(_ input: SearchInputController, didUpdateRecentHistory entries: [String]) {}
}

// MARK: - NSTableViewDataSource & NSTableViewDelegate

extension FloatingSearchWindowController: NSTableViewDataSource, NSTableViewDelegate {
    func numberOfRows(in tableView: NSTableView) -> Int {
        results.count
    }

    func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
        FloatingGlassRowView()
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard row >= 0, row < results.count else { return nil }
        let result = results[row]
        let offline = isResultOffline(result)
        let icon = iconForFile(at: result.path, isDir: result.isDir, isOffline: offline, fileExtension: result.extension)

        let cell = (tableView.makeView(withIdentifier: FloatingSearchResultCellView.reuseIdentifier, owner: nil) as? FloatingSearchResultCellView)
            ?? {
                let created = FloatingSearchResultCellView()
                created.identifier = FloatingSearchResultCellView.reuseIdentifier
                return created
            }()

        cell.configure(result: result, icon: icon, isOffline: offline, volumeKind: volumeKind(for: result))
        cell.setRowSelected(tableView.selectedRow == row)
        loadCustomBundleIconIfNeeded(for: result, isOffline: offline, into: cell)
        return cell
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        updateSelectedPreviewBadge(for: currentSelectedResult)
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().reloadData()
        }
    }

    func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
        guard row >= 0, row < results.count else { return nil }
        let result = results[row]
        if isResultOffline(result) {
            return nil
        }
        return NSURL(fileURLWithPath: result.path)
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forRowIndexes rowIndexes: IndexSet) {
        isDraggingOut = true
        recordCurrentSearchQueryIfNeeded()
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
        isDraggingOut = false
    }
}

// MARK: - NSMenuItemValidation

extension FloatingSearchWindowController: NSMenuItemValidation {
    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(switchToStandardWindow) {
            return true
        }
        guard let item = currentSelectedResult else { return false }
        switch menuItem.action {
        case #selector(contextOpenItem):
            if isResultOffline(item) {
                if engine.offlineReconnectDescriptor(forPath: item.path)?.canAutoReconnect == true {
                    menuItem.title = L("search.ctx.reconnectAndOpen")
                    return true
                }
                menuItem.title = L("search.ctx.open")
                return false
            }
            menuItem.title = L("search.ctx.open")
            return true
        case #selector(contextRevealItem):
            if isResultOffline(item) {
                if engine.offlineReconnectDescriptor(forPath: item.path)?.canAutoReconnect == true {
                    menuItem.title = L("search.ctx.reconnectAndReveal")
                    return true
                }
                menuItem.title = L("search.ctx.revealInFinder")
                return false
            }
            menuItem.title = L("search.ctx.revealInFinder")
            return true
        case #selector(contextOpenInTerminal),
             #selector(contextQuickLook):
            return !isResultOffline(item)
        case #selector(contextCopyPath),
             #selector(contextCopyName):
            return true
        default:
            return true
        }
    }
}

// MARK: - Quick Look Integration

extension FloatingSearchWindowController: FloatingSearchPreviewPanelHandling, QLPreviewPanelDataSource, QLPreviewPanelDelegate {
    func floatingPanel(_ panel: NSPanel, acceptsPreviewPanelControl previewPanel: QLPreviewPanel!) -> Bool {
        true
    }

    func floatingPanel(_ panel: NSPanel, beginPreviewPanelControl previewPanel: QLPreviewPanel!) {
        previewPanel.dataSource = self
        previewPanel.delegate = self
    }

    func floatingPanel(_ panel: NSPanel, endPreviewPanelControl previewPanel: QLPreviewPanel!) {
        previewPanel.dataSource = nil
        previewPanel.delegate = nil
    }

    func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int {
        guard let item = currentSelectedResult, !isResultOffline(item) else { return 0 }
        return 1
    }

    func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> (any QLPreviewItem)! {
        guard let item = currentSelectedResult, !isResultOffline(item) else { return nil }
        return NSURL(fileURLWithPath: item.path)
    }

    func previewPanel(_ panel: QLPreviewPanel!, handle event: NSEvent!) -> Bool {
        guard let event,
              let action = QuickLookNavigation.action(for: event),
              !results.isEmpty else {
            return false
        }
        switch action {
        case .step(let delta):
            if let targetRow = QuickLookNavigation.nextPreviewableIndex(
                from: tableView.selectedRow,
                delta: delta,
                count: results.count,
                isPreviewable: { !isResultOffline(results[$0]) }
            ) {
                tableView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
                tableView.scrollRowToVisible(targetRow)
                snapScrollToRowBoundary(animated: false)
            }
            return true
        }
    }

    func previewPanel(_ panel: QLPreviewPanel!, sourceFrameOnScreenFor item: (any QLPreviewItem)!) -> NSRect {
        let row = tableView.selectedRow
        guard row >= 0, row < results.count else { return .zero }
        let rowRect = tableView.rect(ofRow: row)
        let windowRect = tableView.convert(rowRect, to: nil)
        return window?.convertToScreen(windowRect) ?? .zero
    }
}
