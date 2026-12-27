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
        case scopedReady(scopeName: String, entryCount: UInt64, isOffline: Bool)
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

    /// 判定在已选中具体「位置」且开启空输入隐藏列表时，是否进入受限范围准备态（未点击浏览最近修改文件前）。
    static func shouldShowScopedReadyState(
        hideWhenEmpty: Bool,
        query: String,
        isFilterUnconstrained: Bool,
        hasActiveDirectory: Bool,
        isBrowsingScopedRecent: Bool,
        isIndexingIdle: Bool
    ) -> Bool {
        hideWhenEmpty
            && query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && isFilterUnconstrained
            && !hasActiveDirectory
            && !isBrowsingScopedRecent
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
        emptyStateScrollView.syncDocumentFrame()

        guard view.window != nil,
              !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion,
              !emptyRecentSection.isHiddenOrHasHiddenAncestor,
              !oldFrames.isEmpty else {
            return
        }
        emptyRecentChipsContainer.layoutSubtreeIfNeeded()
        emptyRecentChipsContainer.recalculateLayout()
        for chip in recentSearchChips where !chip.isHidden {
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

    /// 同步无结果空态的当前受限范围名与是否存在行内 `in:` 路径条件，用于在零命中时提示交集限制并提供全位置重搜入口。
    func updateEmptyScopeContext(scopeName: String?, hasInlineScope: Bool) {
        let trimmed = scopeName?.trimmingCharacters(in: .whitespacesAndNewlines)
        let normalized = (trimmed?.isEmpty == false) ? trimmed : nil
        guard normalized != emptyScopeName || hasInlineScope != emptyHasInlineScope else { return }
        emptyScopeName = normalized
        emptyHasInlineScope = hasInlineScope
        renderEmptyState()
    }

    /// 检测到已挂载但未纳入索引的真实外置/网络卷时，动态强化第 4 张无结果建议卡片并同步首页外置卷胶囊。
    func updateUnindexedExternalVolumes(_ volumes: [MountedVolumeEntry]) {
        unindexedExternalVolumes = volumes
        applyUnindexedVolumeCardOverride()
        rebuildIdleVolumeChips()
        renderEmptyState()
        emptyStateScrollView.syncDocumentFrame()
    }

    /// 同步已追踪外部卷状态，刷新首页（空搜索态）「外置卷」状态胶囊区。
    func updateTrackedVolumeStatuses(_ statuses: [FfiVolumeStatus]) {
        trackedVolumeStatuses = statuses
        rebuildIdleVolumeChips()
        renderEmptyState()
        emptyStateScrollView.syncDocumentFrame()
    }

    /// 纯函数：合并已追踪卷状态与未索引挂载卷，生成去重且按优先级排序的首页胶囊列表。
    static func buildIdleVolumeChips(
        trackedStatuses: [FfiVolumeStatus],
        unindexedVolumes: [MountedVolumeEntry]
    ) -> [IdleVolumeChipItem] {
        var items: [IdleVolumeChipItem] = []
        var coveredKeys: Set<String> = []

        for status in trackedStatuses {
            let normalizedConfig = SettingsPathStatusResolver.normalizePath(status.configuredPath)
            guard SettingsPathStatusResolver.isVolumeRootPath(normalizedConfig) else { continue }
            guard status.isVisibleInScopeList else {
                continue
            }

            let configKey = normalizedConfig.lowercased()
            coveredKeys.insert(configKey)
            let normalizedActive = status.activePath.map(SettingsPathStatusResolver.normalizePath)
            if let activeKey = normalizedActive?.lowercased() {
                coveredKeys.insert(activeKey)
            }

            let targetPath = normalizedActive ?? normalizedConfig
            let displayName = status.displayName.isEmpty
                ? (normalizedConfig as NSString).lastPathComponent
                : status.displayName
            let chipStatus: IdleVolumeChipStatus
            switch status.state {
            case .online:
                chipStatus = .online(entryCount: status.entryCount)
            case .syncing:
                chipStatus = .syncing(scannedCount: status.scannedCount)
            case .needsConfirmation:
                chipStatus = .needsConfirmation
            case .offline, .missing:
                chipStatus = .offline(entryCount: status.entryCount)
            }

            items.append(IdleVolumeChipItem(
                id: configKey,
                displayName: displayName,
                targetPath: targetPath,
                kind: status.kind,
                status: chipStatus,
                volumeId: status.volumeId
            ))
        }

        for mounted in unindexedVolumes where !mounted.isDiskImage {
            let normalized = SettingsPathStatusResolver.normalizePath(mounted.path)
            guard SettingsPathStatusResolver.isVolumeRootPath(normalized) else { continue }
            let key = normalized.lowercased()
            guard !coveredKeys.contains(key) else { continue }
            coveredKeys.insert(key)

            items.append(IdleVolumeChipItem(
                id: key,
                displayName: mounted.displayName.isEmpty
                    ? (normalized as NSString).lastPathComponent
                    : mounted.displayName,
                targetPath: normalized,
                kind: mounted.kind,
                status: .unindexed,
                volumeId: nil
            ))
        }

        return items.sorted { lhs, rhs in
            if lhs.status.sortPriority != rhs.status.sortPriority {
                return lhs.status.sortPriority < rhs.status.sortPriority
            }
            return lhs.displayName.localizedStandardCompare(rhs.displayName) == .orderedAscending
        }
    }

    func rebuildIdleVolumeChips(force: Bool = false) {
        let items = Self.buildIdleVolumeChips(
            trackedStatuses: trackedVolumeStatuses,
            unindexedVolumes: unindexedExternalVolumes
        )
        if !force && items == idleVolumeChips.map(\.item) {
            return
        }

        for subview in emptyVolumesChipsContainer.subviews {
            subview.removeFromSuperview()
        }
        idleVolumeChips.removeAll()

        for item in items {
            let chip = IdleVolumeChipView(item: item)
            chip.onClick = { [weak self] clicked in
                guard let self else { return }
                switch clicked.status {
                case .online, .syncing, .offline:
                    self.onSelectVolumeScope?(clicked)
                case .needsConfirmation, .unindexed:
                    self.onManageIndexRules?()
                }
            }
            idleVolumeChips.append(chip)
            emptyVolumesChipsContainer.addSubview(chip)
        }
        emptyVolumesChipsContainer.recalculateLayout()
    }

    func applyUnindexedVolumeCardOverride() {
        guard noMatchActionCards.count > 3 else { return }
        let card = noMatchActionCards[3]
        if let first = unindexedExternalVolumes.first {
            card.overrideSymbol = "externaldrive.badge.plus"
            card.overrideTitle = L("search.empty.action.enableExternalVolumes.title")
            if unindexedExternalVolumes.count == 1 {
                card.overrideSubtitle = String(
                    format: L("search.empty.action.enableExternalVolumes.single"),
                    first.displayName
                )
            } else {
                card.overrideSubtitle = String(
                    format: L("search.empty.action.enableExternalVolumes.multiple"),
                    first.displayName,
                    unindexedExternalVolumes.count - 1
                )
            }
        } else {
            card.overrideSymbol = nil
            card.overrideTitle = nil
            card.overrideSubtitle = nil
        }
        card.refreshContent()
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
        let isScopedReadyState: Bool
        if case .scopedReady = emptyState {
            isScopedReadyState = true
        } else {
            isScopedReadyState = false
        }
        let shouldCollapseHeader = results.isEmpty && (emptyState == .idleEmpty || isScopedReadyState)
        if shouldCollapseHeader {
            if tableView.headerView != nil {
                tableView.headerView = nil
            }
        } else if let savedHeader = savedHeaderView, tableView.headerView !== savedHeader {
            tableView.headerView = savedHeader
        }
        let hideEmpty = !results.isEmpty || (emptyState == .noMatches && !hasAppliedResults)
        emptyStateContainer.isHidden = hideEmpty
        emptyStateScrollView.isHidden = hideEmpty
        guard results.isEmpty else { return }

        let isExcluded: Bool
        let isIdleEmpty: Bool
        let isScopedReady: Bool
        let isNoMatches: Bool
        switch emptyState {
        case .noMatches:
            emptyTitleLabel.stringValue = L("search.empty.title")
            emptyTitleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            if emptyContextQuery.isEmpty {
                emptySubtitleLabel.stringValue = L("search.empty.subtitle")
            } else if let scopeName = emptyScopeName {
                let formatKey = emptyHasInlineScope
                    ? "search.empty.subtitleWithScopeAndInlineIn"
                    : "search.empty.subtitleWithScope"
                emptySubtitleLabel.stringValue = String(
                    format: L(formatKey),
                    Self.truncatedEmptyQueryDisplay(emptyContextQuery),
                    scopeName
                )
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
                } else if index == 3 {
                    applyUnindexedVolumeCardOverride()
                    continue
                }
                card.refreshContent()
            }
            isExcluded = false
            isIdleEmpty = false
            isScopedReady = false
            isNoMatches = true
        case .excluded(let rule):
            emptyTitleLabel.stringValue = L("search.empty.excluded.title")
            emptyTitleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.excluded.subtitle")
            emptyRuleNameLabel.stringValue = rule
            emptyIconImageView.image = Self.excludedSymbolImage
            isExcluded = true
            isIdleEmpty = false
            isScopedReady = false
            isNoMatches = false
        case .loading:
            emptyTitleLabel.stringValue = L("search.empty.loading.title")
            emptyTitleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.loading.subtitle")
            emptyIconImageView.image = Self.indexingSymbolImage
            isExcluded = false
            isIdleEmpty = false
            isScopedReady = false
            isNoMatches = false
        case .indexing:
            emptyTitleLabel.stringValue = L("search.empty.indexing.title")
            emptyTitleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.indexing.subtitle")
            emptyIconImageView.image = Self.indexingSymbolImage
            isExcluded = false
            isIdleEmpty = false
            isScopedReady = false
            isNoMatches = false
        case .idleEmpty:
            emptyTitleLabel.stringValue = L("search.empty.idle.title")
            emptyTitleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            emptySubtitleLabel.stringValue = L("search.empty.idle.subtitle")
            emptyIconImageView.image = Self.idleSearchSymbolImage
            emptySyntaxSectionTitle.stringValue = L("search.empty.idle.section.syntax")
            emptyRecentTitleLabel.stringValue = L("search.empty.idle.section.recent")
            emptyVolumesTitleLabel.stringValue = L("search.empty.idle.section.volumes")
            updateClearRecentButtonTitle()
            updateManageVolumesButtonTitle()
            for card in syntaxTipButtons {
                card.refreshLocalization()
            }
            isExcluded = false
            isIdleEmpty = true
            isScopedReady = false
            isNoMatches = false
        case .scopedReady(let scopeName, let entryCount, let isOffline):
            emptyTitleLabel.stringValue = String(format: L("search.empty.scopedReady.title"), scopeName)
            emptyTitleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            let formattedCount = NumberFormatter.localizedString(from: NSNumber(value: entryCount), number: .decimal)
            let subtitleKey = isOffline
                ? "search.empty.scopedReady.subtitleOffline"
                : "search.empty.scopedReady.subtitle"
            emptySubtitleLabel.stringValue = String(format: L(subtitleKey), formattedCount)
            emptyIconImageView.image = Self.idleSearchSymbolImage
            emptySyntaxSectionTitle.stringValue = L("search.empty.idle.section.syntax")
            emptyRecentTitleLabel.stringValue = L("search.empty.idle.section.recent")
            updateClearRecentButtonTitle()
            for card in syntaxTipButtons {
                card.refreshLocalization()
            }
            isExcluded = false
            isIdleEmpty = false
            isScopedReady = true
            isNoMatches = false
        }

        emptyScopedBrowseRecentButton.title = L("search.empty.scopedReady.browseRecent")
        emptyScopedBrowseRecentButton.setAccessibilityLabel(L("search.empty.scopedReady.browseRecent"))
        emptyScopedAllLocationsButton.title = L("search.empty.scopedReady.allLocations")
        emptyScopedAllLocationsButton.setAccessibilityLabel(L("search.empty.scopedReady.allLocations"))
        emptyNoMatchAllLocationsButton.title = L("search.empty.searchAllLocations")
        emptyNoMatchAllLocationsButton.setAccessibilityLabel(L("search.empty.searchAllLocations"))

        emptyRuleTagLabel.stringValue = "\(L("search.empty.excluded.tag")): "
        emptyManageRulesButton.title = L("search.empty.manageRules")
        emptyManageRulesButton.setAccessibilityLabel(L("search.empty.manageRules"))
        emptySubtitleLabel.isHidden = false
        emptyRuleRow.isHidden = !isExcluded
        emptyManageRulesButton.isHidden = !isExcluded
        emptyScopedButtonsRow.isHidden = !isScopedReady
        emptyNoMatchScopeRow.isHidden = !(isNoMatches && emptyScopeName != nil)
        emptySyntaxSection.isHidden = !(isIdleEmpty || isScopedReady)
        emptyRecentSection.isHidden = !((isIdleEmpty || isScopedReady) && !recentSearchQueries.isEmpty)
        emptyVolumesSection.isHidden = !(isIdleEmpty && !idleVolumeChips.isEmpty)
        emptyNoMatchActionsGrid.isHidden = !isNoMatches
        emptyStateScrollView.syncDocumentFrame()
    }

    func setupEmptyState(in containerView: NSView) {
        containerView.addSubview(emptyStateScrollView)
        emptyStateScrollView.contentStackView = emptyStateContainer

        emptyStateContainer.translatesAutoresizingMaskIntoConstraints = false
        emptyStateContainer.orientation = .vertical
        emptyStateContainer.alignment = .centerX
        emptyStateContainer.spacing = 8
        emptyStateScrollView.documentContainer.addSubview(emptyStateContainer)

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

        // 受限位置准备态操作行与零命中全位置恢复行均包裹在 NSStackView 内，
        // 保证 emptyManageRulesButton 仍是 emptyStateContainer 下唯一的直接 NSButton 子项。
        emptyScopedButtonsRow.orientation = .horizontal
        emptyScopedButtonsRow.alignment = .centerY
        emptyScopedButtonsRow.spacing = 10

        emptyScopedBrowseRecentButton.bezelStyle = .push
        emptyScopedBrowseRecentButton.controlSize = .regular
        emptyScopedBrowseRecentButton.bezelColor = .controlAccentColor
        emptyScopedBrowseRecentButton.refusesFirstResponder = true
        emptyScopedBrowseRecentButton.focusRingType = .none
        emptyScopedBrowseRecentButton.target = self
        emptyScopedBrowseRecentButton.action = #selector(browseScopedRecentClicked)

        emptyScopedAllLocationsButton.bezelStyle = .push
        emptyScopedAllLocationsButton.controlSize = .regular
        emptyScopedAllLocationsButton.refusesFirstResponder = true
        emptyScopedAllLocationsButton.focusRingType = .none
        emptyScopedAllLocationsButton.target = self
        emptyScopedAllLocationsButton.action = #selector(switchToAllLocationsClicked)

        emptyScopedButtonsRow.addArrangedSubview(emptyScopedBrowseRecentButton)
        emptyScopedButtonsRow.addArrangedSubview(emptyScopedAllLocationsButton)

        emptyNoMatchScopeRow.orientation = .horizontal
        emptyNoMatchScopeRow.alignment = .centerY
        emptyNoMatchScopeRow.spacing = 8

        emptyNoMatchAllLocationsButton.bezelStyle = .push
        emptyNoMatchAllLocationsButton.controlSize = .regular
        emptyNoMatchAllLocationsButton.bezelColor = .controlAccentColor
        emptyNoMatchAllLocationsButton.refusesFirstResponder = true
        emptyNoMatchAllLocationsButton.focusRingType = .none
        emptyNoMatchAllLocationsButton.target = self
        emptyNoMatchAllLocationsButton.action = #selector(switchToAllLocationsClicked)

        emptyNoMatchScopeRow.addArrangedSubview(emptyNoMatchAllLocationsButton)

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

        // 2. 「最近搜索」分区（仅存在历史记录时显示，单行收敛避免首页底部过重）
        emptyRecentSection.translatesAutoresizingMaskIntoConstraints = false
        emptyRecentSection.orientation = .vertical
        emptyRecentSection.alignment = .leading
        emptyRecentSection.spacing = 7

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
        emptyRecentChipsContainer.maxLines = 1
        emptyRecentSection.addArrangedSubview(emptyRecentDivider)
        emptyRecentSection.addArrangedSubview(emptyRecentHeaderRow)
        emptyRecentSection.addArrangedSubview(emptyRecentChipsContainer)
        emptyRecentSection.setCustomSpacing(10, after: emptyRecentDivider)

        // 2.5 「外置卷」分区（仅存在已追踪外部卷或未索引挂载卷时显示）
        emptyVolumesSection.translatesAutoresizingMaskIntoConstraints = false
        emptyVolumesSection.orientation = .vertical
        emptyVolumesSection.alignment = .leading
        emptyVolumesSection.spacing = 7

        emptyVolumesDivider.translatesAutoresizingMaskIntoConstraints = false
        emptyVolumesDivider.boxType = .separator

        emptyVolumesHeaderRow.translatesAutoresizingMaskIntoConstraints = false
        emptyVolumesHeaderRow.orientation = .horizontal
        emptyVolumesHeaderRow.alignment = .centerY
        emptyVolumesHeaderRow.spacing = 8

        emptyVolumesTitleLabel.translatesAutoresizingMaskIntoConstraints = false
        emptyVolumesTitleLabel.font = .systemFont(ofSize: 11.5, weight: .medium)
        emptyVolumesTitleLabel.textColor = .secondaryLabelColor

        let volumesSpacer = NSView()
        volumesSpacer.translatesAutoresizingMaskIntoConstraints = false
        volumesSpacer.setContentHuggingPriority(.defaultLow, for: .horizontal)

        emptyManageVolumesButton.translatesAutoresizingMaskIntoConstraints = false
        emptyManageVolumesButton.isBordered = false
        emptyManageVolumesButton.focusRingType = .none
        emptyManageVolumesButton.contentTintColor = .secondaryLabelColor
        let manageIconConfig = NSImage.SymbolConfiguration(pointSize: 10.5, weight: .regular)
        emptyManageVolumesButton.image = NSImage(systemSymbolName: "arrow.up.right", accessibilityDescription: nil)?
            .withSymbolConfiguration(manageIconConfig)
        emptyManageVolumesButton.imagePosition = .imageTrailing
        emptyManageVolumesButton.imageHugsTitle = true
        emptyManageVolumesButton.target = self
        emptyManageVolumesButton.action = #selector(manageIndexRulesClicked)
        updateManageVolumesButtonTitle()

        emptyVolumesHeaderRow.addArrangedSubview(emptyVolumesTitleLabel)
        emptyVolumesHeaderRow.addArrangedSubview(volumesSpacer)
        emptyVolumesHeaderRow.addArrangedSubview(emptyManageVolumesButton)

        emptyVolumesChipsContainer.translatesAutoresizingMaskIntoConstraints = false
        emptyVolumesSection.addArrangedSubview(emptyVolumesDivider)
        emptyVolumesSection.addArrangedSubview(emptyVolumesHeaderRow)
        emptyVolumesSection.addArrangedSubview(emptyVolumesChipsContainer)
        emptyVolumesSection.setCustomSpacing(10, after: emptyVolumesDivider)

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
        var actionEqualWidthConstraints: [NSLayoutConstraint] = []
        for rowIndex in stride(from: 0, to: noMatchActionCards.count, by: 2) {
            let rowStack = NSStackView()
            rowStack.translatesAutoresizingMaskIntoConstraints = false
            rowStack.orientation = .horizontal
            rowStack.distribution = .fillEqually
            rowStack.spacing = 12
            let leftCard = noMatchActionCards[rowIndex]
            let rightCard = noMatchActionCards[rowIndex + 1]
            rowStack.addArrangedSubview(leftCard)
            rowStack.addArrangedSubview(rightCard)
            emptyNoMatchActionsGrid.addArrangedSubview(rowStack)
            rowStack.widthAnchor.constraint(equalTo: emptyNoMatchActionsGrid.widthAnchor).isActive = true
            actionEqualWidthConstraints.append(leftCard.widthAnchor.constraint(equalTo: rightCard.widthAnchor))
        }
        actionEqualWidthConstraints.append(
            noMatchActionCards[2].widthAnchor.constraint(equalTo: noMatchActionCards[0].widthAnchor)
        )
        NSLayoutConstraint.activate(actionEqualWidthConstraints)

        for element in [
            emptyIconBadge,
            emptyTitleLabel,
            emptySubtitleLabel,
            emptyScopedButtonsRow,
            emptyRuleRow,
            emptyManageRulesButton,
            emptySyntaxSection,
            emptyRecentSection,
            emptyVolumesSection,
            emptyNoMatchScopeRow,
            emptyNoMatchActionsGrid,
        ] {
            element.translatesAutoresizingMaskIntoConstraints = false
            emptyStateContainer.addArrangedSubview(element)
        }
        emptyStateContainer.setCustomSpacing(8, after: emptyIconBadge)
        emptyStateContainer.setCustomSpacing(4, after: emptyTitleLabel)
        emptyStateContainer.setCustomSpacing(14, after: emptySubtitleLabel)
        emptyStateContainer.setCustomSpacing(14, after: emptyScopedButtonsRow)
        emptyStateContainer.setCustomSpacing(14, after: emptyRuleRow)
        emptyStateContainer.setCustomSpacing(12, after: emptySyntaxSection)
        emptyStateContainer.setCustomSpacing(12, after: emptyRecentSection)
        emptyStateContainer.setCustomSpacing(12, after: emptyNoMatchScopeRow)

        let preferredWidth = emptyStateContainer.widthAnchor.constraint(equalToConstant: 560)
        preferredWidth.priority = .defaultHigh
        let maxWidthConstraint = emptyStateContainer.widthAnchor.constraint(
            lessThanOrEqualTo: emptyStateScrollView.documentContainer.widthAnchor,
            constant: -56
        )
        maxWidthConstraint.priority = NSLayoutConstraint.Priority(751)
        let centerYConstraint = emptyStateContainer.centerYAnchor.constraint(
            equalTo: emptyStateScrollView.documentContainer.centerYAnchor,
            constant: -24
        )
        centerYConstraint.priority = NSLayoutConstraint.Priority(300)
        let bottomPaddingConstraint = emptyStateContainer.bottomAnchor.constraint(
            lessThanOrEqualTo: emptyStateScrollView.documentContainer.bottomAnchor,
            constant: -16
        )
        bottomPaddingConstraint.priority = .defaultHigh
        let topPaddingConstraint = emptyStateContainer.topAnchor.constraint(
            greaterThanOrEqualTo: emptyStateScrollView.documentContainer.topAnchor,
            constant: 16
        )
        topPaddingConstraint.priority = NSLayoutConstraint.Priority(999)
        let actionsWidth = emptyNoMatchActionsGrid.widthAnchor.constraint(equalToConstant: 560)
        actionsWidth.priority = .defaultHigh
        NSLayoutConstraint.activate([
            emptyStateContainer.centerXAnchor.constraint(equalTo: emptyStateScrollView.documentContainer.centerXAnchor),
            centerYConstraint,
            topPaddingConstraint,
            bottomPaddingConstraint,
            maxWidthConstraint,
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
            emptyVolumesSection.widthAnchor.constraint(equalTo: emptyStateContainer.widthAnchor),
            emptyVolumesDivider.widthAnchor.constraint(equalTo: emptyVolumesSection.widthAnchor),
            emptyVolumesHeaderRow.widthAnchor.constraint(equalTo: emptyVolumesSection.widthAnchor),
            emptyVolumesChipsContainer.widthAnchor.constraint(equalTo: emptyVolumesSection.widthAnchor),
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

    func updateManageVolumesButtonTitle() {
        let title = L("search.empty.idle.manageVolumes")
        emptyManageVolumesButton.attributedTitle = NSAttributedString(
            string: title + " ",
            attributes: [
                .font: NSFont.systemFont(ofSize: 11.5, weight: .regular),
                .foregroundColor: NSColor.secondaryLabelColor,
            ]
        )
        emptyManageVolumesButton.setAccessibilityLabel(title)
    }

    @objc func manageIndexRulesClicked() {
        onManageIndexRules?()
    }

    @objc func clearRecentSearchesClicked() {
        onClearRecentSearches?()
    }

    @objc func browseScopedRecentClicked() {
        onBrowseScopedRecent?()
    }

    @objc func switchToAllLocationsClicked() {
        onSwitchToAllLocations?()
    }

}
