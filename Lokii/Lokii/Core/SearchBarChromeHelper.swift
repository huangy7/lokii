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

    /// 仅在当前输入存在过滤语法或需清除旧高亮时写入 `textStorage`，保护 IME 组字与长路径光标滚动。
    static func applyQuerySyntaxHighlighting(
        to searchField: NSSearchField?,
        defaultFontSize: CGFloat,
        hasAppliedHighlighting: inout Bool
    ) {
        guard let searchField,
              let fieldEditor = searchField.currentEditor() as? NSTextView,
              !fieldEditor.hasMarkedText(),
              let storage = fieldEditor.textStorage else {
            return
        }

        let query = fieldEditor.string
        let analysis = analyzeQuery(query: query, mode: .auto)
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
