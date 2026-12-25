import AppKit
import Combine
import UniformTypeIdentifiers
import Quartz
import SwiftUI

// MARK: - SearchMainSplitViewControllerDelegate

extension SearchWindow: SearchMainSplitViewControllerDelegate {
    func searchMainSplitViewDidSelect(result: FfiSearchResult?) {
        searchResultsViewController.updateBottomPath(for: result)
    }

    func searchMainSplitViewDidDoubleClick(result: FfiSearchResult) {
        recordCurrentSearchQueryIfNeeded()
        openResultWithFeedback(result)
    }

    func searchMainSplitViewDidConsumeResult() {
        recordCurrentSearchQueryIfNeeded()
    }

    func searchMainSplitViewDidRequestRebuild() {
        rebuildIndexClicked()
    }

    func searchMainSplitViewDidRequestFocusSearchField() {
        focusSearchField()
    }

    func searchMainSplitViewDidTrashItems(paths: Set<String>, remainingCount: Int) {
        updateMatchCountText(searchResultsViewController.results.count)
    }

    func searchMainSplitViewDidFilterResults(filteredCount: Int, totalCount: Int, activeDirectory: String?) {
        guard lastSearchError == nil else { return }
        if !isApplyingIdleEmptyState
            && !splitViewController.isUpdatingSearchResults
            && activeDirectory == nil
            && shouldShowIdleEmptyState
            && (!splitViewController.rawResults.isEmpty || searchResultsViewController.emptyState != .idleEmpty) {
            loadDefaultResults()
            return
        }
        if !searchField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || activeDirectory != nil {
            updateMatchCountText(filteredCount)
        } else {
            searchMatchText = nil
        }
    }

    func searchMainSplitViewDidChangeServerSort(_ sort: FfiSearchSort) {
        guard indexingState != .failed else { return }
        session.sort = sort
        let query = searchField.stringValue
        if query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            loadDefaultResults()
        } else {
            performSearch(query: query, autoSelectFirstRow: false)
        }
    }

    func searchMainSplitViewDidSwitchToClientSort() {
        session.resetSortToDefault()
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

// MARK: - NSSearchFieldDelegate

extension SearchWindow: NSSearchFieldDelegate {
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

        // 回车确认命令：输入法组字期间放行上屏；其余场景归档有效搜索历史并打开当前选定条目
        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            if textView.hasMarkedText() {
                return false
            }
            openSelected()
            return true
        }

        // 取消命令 (Escape)：
        // 1. 若处于输入法组字/候选态（markedText），放行交由输入法取消候选；
        // 2. 其余场景统一由 handleEscape 分层响应（关闭浮层/清空输入/退出窗口）。
        if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
            if textView.hasMarkedText() {
                return false
            }
            handleEscape()
            return true
        }

        // 方向上键语义命令：当输入为空时，按向上键回填上一次搜索词
        if commandSelector == #selector(NSResponder.moveUp(_:)) {
            let length = (textView.string as NSString).length
            if length == 0, let lastQuery = session.history.entries.first {
                session.adoptQuery(lastQuery)
                searchField.stringValue = lastQuery
                focusSearchField()
                performSearch(query: lastQuery)
                return true
            }
        }

        // 方向下键语义命令：空输入且当前无结果时优先展开历史列表；否则将焦点交接至结果列表
        if commandSelector == #selector(NSResponder.moveDown(_:)) {
            let length = (textView.string as NSString).length
            if length == 0 && searchResultsViewController.results.isEmpty && !session.history.entries.isEmpty {
                if filterPopoverController.isShown {
                    filterPopoverController.close()
                }
                recentSearchDropdownController.show(
                    relativeTo: searchContainer,
                    entries: session.history.entries,
                    selectFirst: true
                )
                return true
            }
            if textView.selectedRange.length == 0 && textView.selectedRange.location == length {
                let count = searchResultsViewController.results.count
                if count > 0 {
                    let targetRow: Int? = (searchResultsViewController.tableView.selectedRow == 0 && count > 1) ? 1 : nil
                    return searchResultsViewController.focusResults(row: targetRow)
                }
            }
        }
        return false
    }
}

