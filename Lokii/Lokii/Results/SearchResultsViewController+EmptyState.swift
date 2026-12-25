import Cocoa
import UniformTypeIdentifiers
import Quartz
import SwiftUI

extension SearchResultsViewController {
    // MARK: - Empty State View
    enum EmptyState: Equatable {
        case noMatches
        case excluded(rule: String)
        case loading
        case indexing
        case idleEmpty
    }

    /// 统一判定是否应进入空搜索隐藏态：仅当开关开启、输入为空（含纯空格）、过滤气泡无约束、目录树未选中且索引空闲时成立
    static func shouldShowIdleEmptyState(
        hideWhenEmpty: Bool,
        query: String,
        isFilterUnconstrained: Bool,
        hasActiveDirectory: Bool,
        isIndexingIdle: Bool
    ) -> Bool {
        hideWhenEmpty
            && query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && isFilterUnconstrained
            && !hasActiveDirectory
            && isIndexingIdle
    }

    /// 同步空态引导页的最近搜索胶囊（最多展示 5 条），并在当前处于 `.idleEmpty` 时执行平滑补位与显隐更新
    func updateRecentSearches(_ queries: [String]) {
        let clamped = Array(queries.prefix(Self.maxEmptyStateRecentChips))
        guard clamped != recentSearchQueries else { return }

        var oldFrames: [String: NSRect] = [:]
        for chip in recentSearchChips {
            oldFrames[chip.query] = chip.frame
        }

        recentSearchQueries = clamped
        rebuildRecentSearchChips()
        renderEmptyState()

        guard view.window != nil,
              !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion,
              !emptyRecentSection.isHiddenOrHasHiddenAncestor,
              !oldFrames.isEmpty else {
            return
        }
        emptyRecentChipsContainer.layoutSubtreeIfNeeded()
        emptyRecentChipsContainer.recalculateLayout()
        for chip in recentSearchChips {
            if let oldFrame = oldFrames[chip.query] {
                let targetOrigin = chip.frame.origin
                if abs(oldFrame.origin.x - targetOrigin.x) > 0.5 || abs(oldFrame.origin.y - targetOrigin.y) > 0.5 {
                    chip.frame.origin = oldFrame.origin
                    NSAnimationContext.runAnimationGroup { ctx in
                        ctx.duration = 0.17
                        ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                        chip.animator().frame.origin = targetOrigin
                    }
                }
            } else {
                chip.alphaValue = 0.0
                NSAnimationContext.runAnimationGroup { ctx in
                    ctx.duration = 0.16
                    ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                    chip.animator().alphaValue = 1.0
                }
            }
        }
    }

    /// 同步无结果态的当前搜索词与完整路径/模糊匹配激活状态，动态刷新副标题回显与引导卡片可用态
    func updateEmptyContext(query: String, isFuzzyActive: Bool, isMatchPathActive: Bool = false) {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed != emptyContextQuery
            || isFuzzyActive != isFuzzyModeActive
            || isMatchPathActive != isMatchPathModeActive else { return }
        emptyContextQuery = trimmed
        isFuzzyModeActive = isFuzzyActive
        isMatchPathModeActive = isMatchPathActive
        if !noMatchActionCards.isEmpty {
            noMatchActionCards[0].isCardEnabled = !(isMatchPathActive && !isFuzzyActive)
        }
        if noMatchActionCards.count > 1 {
            noMatchActionCards[1].isCardEnabled = !isFuzzyActive
        }
        renderEmptyState()
    }

    /// 供自动化测试触发“清空历史”动作，与用户点击按钮走同一路径
    func triggerClearRecentSearchesForTesting() {
        clearRecentSearchesClicked()
    }

    func rebuildRecentSearchChips() {
        for subview in emptyRecentChipsContainer.subviews {
            subview.removeFromSuperview()
        }
        recentSearchChips.removeAll()
        for query in recentSearchQueries {
            let chip = RecentSearchChipView(query: query)
            chip.onSelect = { [weak self] selected in
                self?.onSelectRecentSearch?(selected)
            }
            chip.onRemove = { [weak self] removed in
                self?.onRemoveRecentSearch?(removed)
            }
            recentSearchChips.append(chip)
            emptyRecentChipsContainer.addSubview(chip)
        }
        emptyRecentChipsContainer.recalculateLayout()
        emptyRecentChipsContainer.needsLayout = true
    }

    static func truncatedEmptyQueryDisplay(_ query: String) -> String {
        let maxLen = 36
        guard query.count > maxLen else { return query }
        let head = query.prefix(17)
        let tail = query.suffix(18)
        return "\(head)…\(tail)"
    }

    func renderEmptyState() {
        let shouldCollapseHeader = results.isEmpty && emptyState == .idleEmpty
        if shouldCollapseHeader {
            if tableView.headerView != nil {
                tableView.headerView = nil
            }
        } else if let savedHeader = savedHeaderView, tableView.headerView !== savedHeader {
            tableView.headerView = savedHeader
        }
        emptyStateContainer.isHidden = !results.isEmpty || (emptyState == .noMatches && !hasAppliedResults)
        guard results.isEmpty else { return }

        let isExcluded: Bool
        let isIdleEmpty: Bool
        let isNoMatches: Bool
        switch emptyState {
        case .noMatches:
            emptyTitleLabel.stringValue = L("search.empty.title")
            emptyTitleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            if emptyContextQuery.isEmpty {
                emptySubtitleLabel.stringValue = L("search.empty.subtitle")
            } else {
                emptySubtitleLabel.stringValue = String(
                    format: L("search.empty.subtitleWithQuery"),
                    Self.truncatedEmptyQueryDisplay(emptyContextQuery)
                )
            }
            emptyIconImageView.image = Self.noMatchSymbolImage
            for (index, card) in noMatchActionCards.enumerated() {
                if index == 0 {
                    card.isCardEnabled = !(isMatchPathModeActive && !isFuzzyModeActive)
                } else if index == 1 {
                    card.isCardEnabled = !isFuzzyModeActive
                }
                card.refreshContent()
            }
            isExcluded = false
            isIdleEmpty = false
            isNoMatches = true
        case .excluded(let rule):
            emptyTitleLabel.stringValue = L("search.empty.excluded.title")
            emptyTitleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.excluded.subtitle")
            emptyRuleNameLabel.stringValue = rule
            emptyIconImageView.image = Self.excludedSymbolImage
            isExcluded = true
            isIdleEmpty = false
            isNoMatches = false
        case .loading:
            emptyTitleLabel.stringValue = L("search.empty.loading.title")
            emptyTitleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.loading.subtitle")
            emptyIconImageView.image = Self.indexingSymbolImage
            isExcluded = false
            isIdleEmpty = false
            isNoMatches = false
        case .indexing:
            emptyTitleLabel.stringValue = L("search.empty.indexing.title")
            emptyTitleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.indexing.subtitle")
            emptyIconImageView.image = Self.indexingSymbolImage
            isExcluded = false
            isIdleEmpty = false
            isNoMatches = false
        case .idleEmpty:
            emptyTitleLabel.stringValue = L("search.empty.idle.title")
            emptyTitleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.idle.subtitle")
            emptyIconImageView.image = Self.idleSearchSymbolImage
            emptySyntaxSectionTitle.stringValue = L("search.empty.idle.section.syntax")
            emptyRecentTitleLabel.stringValue = L("search.empty.idle.section.recent")
            updateClearRecentButtonTitle()
            for card in syntaxTipButtons {
                card.refreshLocalization()
            }
            isExcluded = false
            isIdleEmpty = true
            isNoMatches = false
        }

        emptyRuleTagLabel.stringValue = "\(L("search.empty.excluded.tag")): "
        emptyManageRulesButton.title = L("search.empty.manageRules")
        emptyManageRulesButton.setAccessibilityLabel(L("search.empty.manageRules"))
        emptySubtitleLabel.isHidden = false
        emptyRuleRow.isHidden = !isExcluded
        emptyManageRulesButton.isHidden = !isExcluded
        emptySyntaxSection.isHidden = !isIdleEmpty
        emptyRecentSection.isHidden = !(isIdleEmpty && !recentSearchQueries.isEmpty)
        emptyNoMatchActionsGrid.isHidden = !isNoMatches
    }

    func setupEmptyState(in containerView: NSView) {
        emptyStateContainer.translatesAutoresizingMaskIntoConstraints = false
        emptyStateContainer.orientation = .vertical
        emptyStateContainer.alignment = .centerX
        emptyStateContainer.spacing = 8
        containerView.addSubview(emptyStateContainer)

        emptyTitleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
        emptyTitleLabel.textColor = .labelColor
        emptyTitleLabel.alignment = .center
        emptySubtitleLabel.font = .systemFont(ofSize: 12.5)
        emptySubtitleLabel.textColor = .secondaryLabelColor
        emptySubtitleLabel.alignment = .center
        emptySubtitleLabel.maximumNumberOfLines = 2

        emptyRuleRow.orientation = .horizontal
        emptyRuleRow.alignment = .centerY
        emptyRuleRow.spacing = 4

        emptyRuleTagLabel.font = .systemFont(ofSize: 12)
        emptyRuleTagLabel.textColor = .secondaryLabelColor
        emptyRuleTagLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        emptyRuleNameLabel.font = .systemFont(ofSize: 12, weight: .medium)
        emptyRuleNameLabel.textColor = .labelColor
        emptyRuleNameLabel.lineBreakMode = .byTruncatingMiddle
        emptyRuleNameLabel.maximumNumberOfLines = 1

        emptyRuleRow.addArrangedSubview(emptyRuleTagLabel)
        emptyRuleRow.addArrangedSubview(emptyRuleNameLabel)

        emptyManageRulesButton.bezelStyle = .rounded
        emptyManageRulesButton.controlSize = .regular
        emptyManageRulesButton.image = NSImage(systemSymbolName: "slider.horizontal.3", accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 12, weight: .regular))
        emptyManageRulesButton.imagePosition = .imageLeading
        emptyManageRulesButton.contentTintColor = .secondaryLabelColor
        emptyManageRulesButton.target = self
        emptyManageRulesButton.action = #selector(manageIndexRulesClicked)

        // 1. 「试试这样搜索」语法分区
        emptySyntaxSection.translatesAutoresizingMaskIntoConstraints = false
        emptySyntaxSection.orientation = .vertical
        emptySyntaxSection.alignment = .leading
        emptySyntaxSection.spacing = 8

        emptySyntaxSectionTitle.translatesAutoresizingMaskIntoConstraints = false
        emptySyntaxSectionTitle.font = .systemFont(ofSize: 11.5, weight: .medium)
        emptySyntaxSectionTitle.textColor = .secondaryLabelColor

        emptySyntaxGrid.translatesAutoresizingMaskIntoConstraints = false
        emptySyntaxGrid.orientation = .vertical
        emptySyntaxGrid.alignment = .centerX
        emptySyntaxGrid.spacing = 8
        syntaxTipButtons.removeAll()
        for rowIndex in stride(from: 0, to: Self.idleSyntaxExamples.count, by: 2) {
            let rowStack = NSStackView()
            rowStack.translatesAutoresizingMaskIntoConstraints = false
            rowStack.orientation = .horizontal
            rowStack.distribution = .fillEqually
            rowStack.spacing = 12
            for offset in 0..<2 where rowIndex + offset < Self.idleSyntaxExamples.count {
                let item = Self.idleSyntaxExamples[rowIndex + offset]
                let card = SyntaxTipCardView(syntaxExample: item.example, descriptionKey: item.descKey)
                card.onSelect = { [weak self] example in
                    self?.onSelectSyntaxExample?(example)
                }
                syntaxTipButtons.append(card)
                rowStack.addArrangedSubview(card)
            }
            emptySyntaxGrid.addArrangedSubview(rowStack)
            rowStack.widthAnchor.constraint(equalTo: emptySyntaxGrid.widthAnchor).isActive = true
        }
        emptySyntaxSection.addArrangedSubview(emptySyntaxSectionTitle)
        emptySyntaxSection.addArrangedSubview(emptySyntaxGrid)

        // 2. 「最近搜索」分区（仅存在历史记录时显示）
        emptyRecentSection.translatesAutoresizingMaskIntoConstraints = false
        emptyRecentSection.orientation = .vertical
        emptyRecentSection.alignment = .leading
        emptyRecentSection.spacing = 8

        emptyRecentDivider.translatesAutoresizingMaskIntoConstraints = false
        emptyRecentDivider.boxType = .separator

        emptyRecentHeaderRow.translatesAutoresizingMaskIntoConstraints = false
        emptyRecentHeaderRow.orientation = .horizontal
        emptyRecentHeaderRow.alignment = .centerY
        emptyRecentHeaderRow.spacing = 8

        emptyRecentTitleLabel.translatesAutoresizingMaskIntoConstraints = false
        emptyRecentTitleLabel.font = .systemFont(ofSize: 11.5, weight: .medium)
        emptyRecentTitleLabel.textColor = .secondaryLabelColor

        let spacer = NSView()
        spacer.translatesAutoresizingMaskIntoConstraints = false
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)

        emptyClearRecentButton.translatesAutoresizingMaskIntoConstraints = false
        emptyClearRecentButton.isBordered = false
        emptyClearRecentButton.focusRingType = .none
        emptyClearRecentButton.contentTintColor = .secondaryLabelColor
        let trashConfig = NSImage.SymbolConfiguration(pointSize: 11, weight: .regular)
        emptyClearRecentButton.image = NSImage(systemSymbolName: "trash", accessibilityDescription: nil)?
            .withSymbolConfiguration(trashConfig)
        emptyClearRecentButton.imagePosition = .imageTrailing
        emptyClearRecentButton.imageHugsTitle = true
        emptyClearRecentButton.target = self
        emptyClearRecentButton.action = #selector(clearRecentSearchesClicked)
        updateClearRecentButtonTitle()

        emptyRecentHeaderRow.addArrangedSubview(emptyRecentTitleLabel)
        emptyRecentHeaderRow.addArrangedSubview(spacer)
        emptyRecentHeaderRow.addArrangedSubview(emptyClearRecentButton)

        emptyRecentChipsContainer.translatesAutoresizingMaskIntoConstraints = false
        emptyRecentSection.addArrangedSubview(emptyRecentDivider)
        emptyRecentSection.addArrangedSubview(emptyRecentHeaderRow)
        emptyRecentSection.addArrangedSubview(emptyRecentChipsContainer)
        emptyRecentSection.setCustomSpacing(12, after: emptyRecentDivider)

        // 3. 无匹配结果 2x2 可点击行动建议卡片
        emptyNoMatchActionsGrid.translatesAutoresizingMaskIntoConstraints = false
        emptyNoMatchActionsGrid.orientation = .vertical
        emptyNoMatchActionsGrid.alignment = .centerX
        emptyNoMatchActionsGrid.spacing = 10

        let matchPathCard = EmptyActionCardView(
            symbol: "doc.text.magnifyingglass",
            disabledSymbol: "checkmark.circle",
            titleKey: "search.empty.action.tryMatchPath.title",
            subtitleKey: "search.empty.action.tryMatchPath.subtitle",
            disabledSubtitleKey: "search.empty.action.tryMatchPath.activeSubtitle"
        )
        matchPathCard.onAction = { [weak self] in
            self?.onEnableMatchPath?()
        }

        let fuzzyCard = EmptyActionCardView(
            symbol: "sparkle.magnifyingglass",
            disabledSymbol: "checkmark.circle",
            titleKey: "search.empty.action.tryFuzzy.title",
            subtitleKey: "search.empty.action.tryFuzzy.subtitle",
            disabledSubtitleKey: "search.empty.action.tryFuzzy.activeSubtitle"
        )
        fuzzyCard.onAction = { [weak self] in
            self?.onEnableFuzzyMode?()
        }

        let filterCard = EmptyActionCardView(
            symbol: "slider.horizontal.3",
            titleKey: "search.empty.action.checkFilters.title",
            subtitleKey: "search.empty.action.checkFilters.subtitle"
        )
        filterCard.onAction = { [weak self] in
            self?.onOpenFilterPopover?()
        }

        let scopeCard = EmptyActionCardView(
            symbol: "folder.badge.questionmark",
            titleKey: "search.empty.action.checkScope.title",
            subtitleKey: "search.empty.action.checkScope.subtitle"
        )
        scopeCard.onAction = { [weak self] in
            self?.onManageIndexRules?()
        }

        noMatchActionCards = [matchPathCard, fuzzyCard, filterCard, scopeCard]
        for rowIndex in stride(from: 0, to: noMatchActionCards.count, by: 2) {
            let rowStack = NSStackView()
            rowStack.translatesAutoresizingMaskIntoConstraints = false
            rowStack.orientation = .horizontal
            rowStack.distribution = .fillEqually
            rowStack.spacing = 12
            rowStack.addArrangedSubview(noMatchActionCards[rowIndex])
            rowStack.addArrangedSubview(noMatchActionCards[rowIndex + 1])
            emptyNoMatchActionsGrid.addArrangedSubview(rowStack)
            rowStack.widthAnchor.constraint(equalTo: emptyNoMatchActionsGrid.widthAnchor).isActive = true
        }

        for element in [
            emptyIconBadge,
            emptyTitleLabel,
            emptySubtitleLabel,
            emptyRuleRow,
            emptyManageRulesButton,
            emptySyntaxSection,
            emptyRecentSection,
            emptyNoMatchActionsGrid,
        ] {
            element.translatesAutoresizingMaskIntoConstraints = false
            emptyStateContainer.addArrangedSubview(element)
        }
        emptyStateContainer.setCustomSpacing(10, after: emptyIconBadge)
        emptyStateContainer.setCustomSpacing(5, after: emptyTitleLabel)
        emptyStateContainer.setCustomSpacing(18, after: emptySubtitleLabel)
        emptyStateContainer.setCustomSpacing(16, after: emptyRuleRow)
        emptyStateContainer.setCustomSpacing(16, after: emptySyntaxSection)

        let preferredWidth = emptyStateContainer.widthAnchor.constraint(equalToConstant: 560)
        preferredWidth.priority = .defaultHigh
        let actionsWidth = emptyNoMatchActionsGrid.widthAnchor.constraint(equalToConstant: 560)
        actionsWidth.priority = .defaultHigh
        NSLayoutConstraint.activate([
            preferredWidth,
            emptyTitleLabel.widthAnchor.constraint(equalTo: emptyStateContainer.widthAnchor),
            emptySubtitleLabel.widthAnchor.constraint(equalTo: emptyStateContainer.widthAnchor),
            emptyRuleNameLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 380),
            emptySyntaxSection.widthAnchor.constraint(equalTo: emptyStateContainer.widthAnchor),
            emptySyntaxGrid.widthAnchor.constraint(equalTo: emptySyntaxSection.widthAnchor),
            emptyRecentSection.widthAnchor.constraint(equalTo: emptyStateContainer.widthAnchor),
            emptyRecentDivider.widthAnchor.constraint(equalTo: emptyRecentSection.widthAnchor),
            emptyRecentHeaderRow.widthAnchor.constraint(equalTo: emptyRecentSection.widthAnchor),
            emptyRecentChipsContainer.widthAnchor.constraint(equalTo: emptyRecentSection.widthAnchor),
            actionsWidth,
            emptyNoMatchActionsGrid.widthAnchor.constraint(lessThanOrEqualTo: emptyStateContainer.widthAnchor),
        ])
        renderEmptyState()
    }

    func updateClearRecentButtonTitle() {
        let title = L("search.empty.idle.clearHistory")
        emptyClearRecentButton.attributedTitle = NSAttributedString(
            string: title + " ",
            attributes: [
                .font: NSFont.systemFont(ofSize: 11.5, weight: .regular),
                .foregroundColor: NSColor.secondaryLabelColor,
            ]
        )
        emptyClearRecentButton.setAccessibilityLabel(title)
    }

    @objc func manageIndexRulesClicked() {
        onManageIndexRules?()
    }

    @objc func clearRecentSearchesClicked() {
        onClearRecentSearches?()
    }

}
