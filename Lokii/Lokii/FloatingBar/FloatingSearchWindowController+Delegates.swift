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

// MARK: - NSSearchFieldDelegate

extension FloatingSearchWindowController: NSSearchFieldDelegate {
    func controlTextDidChange(_ obj: Notification) {
        if recentSearchDropdownController.isShown {
            if !searchField.stringValue.isEmpty {
                recentSearchDropdownController.close()
            } else {
                recentSearchDropdownController.clearSelection()
            }
        }
        applyQuerySyntaxHighlighting()
        updateCaseSensitivityButtonState()
        updateRegexModeButtonState()
        updateMatchPathButtonState()
        searchChanged()
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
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

        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            if textView.hasMarkedText() {
                return false
            }
            if NSApp.currentEvent?.modifierFlags.contains(.command) == true {
                revealSelectedAndDismiss()
            } else {
                openSelectedAndDismiss()
            }
            return true
        }

        if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
            if textView.hasMarkedText() {
                return false
            }
            handleEscape()
            return true
        }

        // 空输入退格命令：非输入法组字且作用域受限时，按「子目录 -> 聚焦根 -> 位置 -> 全部位置」逐级退栈
        if commandSelector == #selector(NSResponder.deleteBackward(_:)) {
            if !textView.hasMarkedText() && textView.string.isEmpty && !session.scope.isUnconstrained {
                stepOutScopeAndRefresh()
                return true
            }
        }

        if commandSelector == #selector(NSResponder.moveDown(_:)) {
            if (textView.string as NSString).length == 0 && results.isEmpty && !session.history.entries.isEmpty {
                recentSearchDropdownController.show(
                    relativeTo: inputBarContainer,
                    horizontalInset: 10,
                    entries: session.history.entries,
                    selectFirst: true
                )
                return true
            }
            guard !results.isEmpty else { return false }
            let currentRow = tableView.selectedRow
            let nextRow = currentRow < 0 ? 0 : min(currentRow + 1, results.count - 1)
            tableView.selectRowIndexes(IndexSet(integer: nextRow), byExtendingSelection: false)
            tableView.scrollRowToVisible(nextRow)
            snapScrollToRowBoundary(animated: false)
            return true
        }

        if commandSelector == #selector(NSResponder.moveUp(_:)) {
            if (textView.string as NSString).length == 0, let last = session.history.entries.first {
                searchField.stringValue = last
                session.adoptQuery(last)
                clearButton.isHidden = false
                focusSearchField()
                evaluateQueryAndSearch(query: last)
                return true
            }
            guard !results.isEmpty else { return false }
            let currentRow = tableView.selectedRow
            let prevRow = max(currentRow - 1, 0)
            tableView.selectRowIndexes(IndexSet(integer: prevRow), byExtendingSelection: false)
            tableView.scrollRowToVisible(prevRow)
            snapScrollToRowBoundary(animated: false)
            return true
        }

        return false
    }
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
