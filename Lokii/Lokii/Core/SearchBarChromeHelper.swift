import Cocoa

/// 共享主窗口与浮窗的搜索栏过滤胶囊状态更新与语法高亮应用逻辑。
enum SearchBarChromeHelper {
    static func updateFilterButton(_ button: FilterTriggerButton, state: FilterState) {
        let count = state.activeCount
        button.activeCount = count
        let config = NSImage.SymbolConfiguration(pointSize: 12, weight: .medium)
        button.image = NSImage(
            systemSymbolName: "line.3.horizontal.decrease",
            accessibilityDescription: L("filter.title")
        )?.withSymbolConfiguration(config)

        if count > 0 {
            button.title = "\(count)"
            button.contentTintColor = .controlAccentColor
            button.state = .on
            let template = L("filter.button.tooltip.active")
            button.toolTip = template == "filter.button.tooltip.active"
                ? "\(L("filter.title")): \(count) (⌥F)"
                : String(format: template, count)
        } else {
            button.title = ""
            button.contentTintColor = .secondaryLabelColor
            button.state = .off
            let tooltip = L("filter.button.tooltip")
            button.toolTip = tooltip == "filter.button.tooltip"
                ? "\(L("filter.title")) (⌥F)"
                : tooltip
        }
        button.needsDisplay = true
    }

    /// 单次调用 Rust `analyzeQuery` 并同步语法高亮、4 个模式胶囊与过滤按钮角标，消除单次击键 6-7 次重复 FFI 词法往返。
    @discardableResult
    static func analyzeAndSyncInputChrome(
        query: String,
        searchField: NSSearchField?,
        defaultFontSize: CGFloat,
        hasAppliedHighlighting: inout Bool,
        session: SearchSession,
        caseButton: InlinePillButton,
        fuzzyButton: InlinePillButton,
        regexButton: InlinePillButton,
        matchPathButton: InlinePillButton,
        filterButton: FilterTriggerButton
    ) -> (analysis: FfiQueryAnalysis, filterState: FilterState) {
        let analysis = analyzeQuery(query: query, mode: session.mode)
        let filterState = FilterQuerySyncCoordinator.filterState(from: analysis)
        applyQuerySyntaxHighlighting(
            to: searchField,
            defaultFontSize: defaultFontSize,
            hasAppliedHighlighting: &hasAppliedHighlighting,
            precomputedAnalysis: analysis
        )
        caseButton.visualState = session.caseIndicator(query: query, preview: analysis.preview)
        fuzzyButton.visualState = session.fuzzyIndicator
        regexButton.visualState = session.regexIndicator(query: query, preview: analysis.preview)
        matchPathButton.visualState = session.matchPathIndicator(query: query, preview: analysis.preview)
        updateFilterButton(filterButton, state: filterState)
        return (analysis, filterState)
    }

    /// 处理主窗口与悬浮搜索条共用的输入框键盘命令（最近搜索下拉导航、IME 保护、Escape 与空输入退格退栈）。
    static func handleSharedFieldCommand(
        _ commandSelector: Selector,
        textView: NSTextView,
        recentSearchDropdownController: RecentSearchDropdownController,
        hasActiveScope: Bool,
        onStepOutScope: () -> Void,
        onEscape: () -> Void
    ) -> Bool {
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
            onEscape()
            return true
        }

        if commandSelector == #selector(NSResponder.deleteBackward(_:)) {
            if !textView.hasMarkedText() && textView.string.isEmpty && hasActiveScope {
                onStepOutScope()
                return true
            }
        }

        return false
    }

    /// 仅在当前输入存在过滤语法或需清除旧高亮时写入 `textStorage`，保护 IME 组字与长路径光标滚动。
    static func applyQuerySyntaxHighlighting(
        to searchField: NSSearchField?,
        defaultFontSize: CGFloat,
        hasAppliedHighlighting: inout Bool,
        precomputedAnalysis: FfiQueryAnalysis? = nil
    ) {
        guard let searchField,
              let fieldEditor = searchField.currentEditor() as? NSTextView,
              !fieldEditor.hasMarkedText(),
              let storage = fieldEditor.textStorage else {
            return
        }

        let query = fieldEditor.string
        let analysis = precomputedAnalysis ?? analyzeQuery(query: query, mode: .auto)
        let hasFilterSyntax = !analysis.highlightSpans.isEmpty
        if !hasFilterSyntax && !hasAppliedHighlighting {
            return
        }

        PillLayoutManager.ensureInstalled(on: fieldEditor)

        let baseFont = searchField.font ?? .systemFont(ofSize: defaultFontSize)
        let formatted = FilterQuerySyncCoordinator.formatQuerySyntax(
            query,
            spans: analysis.highlightSpans,
            baseFont: baseFont
        )
        hasAppliedHighlighting = hasFilterSyntax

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
}
