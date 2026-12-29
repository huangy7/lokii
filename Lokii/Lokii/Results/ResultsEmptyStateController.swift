import Cocoa

/// 检索结果区空态状态模型
enum ResultsEmptyState: Equatable {
    case noMatches
    case excluded(rule: String)
    case loading
    case indexing
    case idleEmpty
    case scopedReady(scopeName: String, entryCount: UInt64, isOffline: Bool)

    var isScopedReady: Bool {
        if case .scopedReady = self { return true }
        return false
    }

    var collapsesTableHeader: Bool {
        self == .idleEmpty || isScopedReady
    }
}

/// 空态视图交互事件代理协议
protocol ResultsEmptyStateDelegate: AnyObject {
    func emptyStateDidRequestManageIndexRules()
    func emptyStateDidSelectSyntaxExample(_ example: String)
    func emptyStateDidSelectRecentSearch(_ query: String)
    func emptyStateDidRemoveRecentSearch(_ query: String)
    func emptyStateDidClearRecentSearches()
    func emptyStateDidSelectVolumeScope(_ item: IdleVolumeChipItem)
    func emptyStateDidRequestBrowseScopedRecent()
    func emptyStateDidRequestSwitchToAllLocations()
    func emptyStateDidRequestEnableMatchPath()
    func emptyStateDidRequestEnableFuzzyMode()
    func emptyStateDidRequestOpenFilterPopover()
}

extension ResultsEmptyStateDelegate {
    func emptyStateDidRequestManageIndexRules() {}
    func emptyStateDidSelectSyntaxExample(_ example: String) {}
    func emptyStateDidSelectRecentSearch(_ query: String) {}
    func emptyStateDidRemoveRecentSearch(_ query: String) {}
    func emptyStateDidClearRecentSearches() {}
    func emptyStateDidSelectVolumeScope(_ item: IdleVolumeChipItem) {}
    func emptyStateDidRequestBrowseScopedRecent() {}
    func emptyStateDidRequestSwitchToAllLocations() {}
    func emptyStateDidRequestEnableMatchPath() {}
    func emptyStateDidRequestEnableFuzzyMode() {}
    func emptyStateDidRequestOpenFilterPopover() {}
}

/// 检索结果区空态独立控制器
///
/// 集中管理无结果、排除规则命中、索引加载/重建、空查询引导页与受限位置准备态，
/// 收敛语法卡片、最近搜索胶囊、外置卷胶囊与行动建议卡片的渲染和事件分发。
final class ResultsEmptyStateController: NSViewController {
    static let maxEmptyStateRecentChips = 5

    static let idleSyntaxExamples: [(example: String, descKey: String)] = [
        ("*.pdf", "search.empty.idle.tip.wildcard"),
        ("ext:pdf,docx", "search.empty.idle.tip.ext"),
        ("foo | bar", "search.empty.idle.tip.or"),
        ("size:>10m", "search.empty.idle.tip.size"),
        ("!node_modules", "search.empty.idle.tip.exclude"),
        ("in:Desktop", "search.empty.idle.tip.scope"),
    ]

    static let idleSearchSymbolImage = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 20, weight: .regular))
    static let noMatchSymbolImage = NSImage(systemSymbolName: "doc.text.magnifyingglass", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 20, weight: .regular))
    static let excludedSymbolImage = NSImage(systemSymbolName: "folder.badge.minus", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 20, weight: .regular))
    static let indexingSymbolImage = NSImage(systemSymbolName: "arrow.triangle.2.circlepath", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 20, weight: .regular))

    weak var delegate: ResultsEmptyStateDelegate?
    /// 当空态切换导致表头显隐需求发生变化时回调宿主控制器
    var onHeaderCollapseRequirementChanged: (() -> Void)?

    var state: ResultsEmptyState = .noMatches {
        didSet {
            guard oldValue != state else { return }
            render()
            onHeaderCollapseRequirementChanged?()
        }
    }

    let scrollView = EmptyStateScrollView()
    private(set) var containerStack = NSStackView()
    private(set) var titleLabel = NSTextField(labelWithString: "")
    private(set) var subtitleLabel = NSTextField(wrappingLabelWithString: "")
    private(set) var ruleRow = NSStackView()
    private(set) var ruleNameLabel = NSTextField(labelWithString: "")
    private(set) var manageRulesButton = NSButton()
    private(set) var scopedButtonsRow = NSStackView()
    private(set) var scopedBrowseRecentButton = NSButton()
    private(set) var scopedAllLocationsButton = NSButton()
    private(set) var noMatchAllLocationsButton = NSButton()
    private(set) var syntaxSection = NSStackView()
    private(set) var syntaxTipButtons: [SyntaxTipCardView] = []
    private(set) var recentSection = NSStackView()
    private(set) var recentChipsContainer = FlowWrapView()
    private(set) var recentSearchChips: [RecentSearchChipView] = []
    private(set) var recentSearchQueries: [String] = []
    private(set) var volumesSection = NSStackView()
    private(set) var idleVolumeChips: [IdleVolumeChipView] = []
    private(set) var noMatchActionsGrid = NSStackView()
    private(set) var noMatchActionCards: [EmptyActionCardView] = []
    private(set) var scopeName: String? = nil
    private(set) var hasInlineScope: Bool = false

    private let iconBadge = EmptyIconBadgeView()
    private let ruleTagLabel = NSTextField(labelWithString: "")
    private let syntaxSectionTitle = NSTextField(labelWithString: "")
    private let syntaxGrid = NSStackView()
    private let recentDivider = NSBox()
    private let recentHeaderRow = NSStackView()
    private let recentTitleLabel = NSTextField(labelWithString: "")
    private let clearRecentButton = InteractiveHintButton()
    private let volumesDivider = NSBox()
    private let volumesHeaderRow = NSStackView()
    private let volumesTitleLabel = NSTextField(labelWithString: "")
    private let manageVolumesButton = InteractiveHintButton()
    private let volumesChipsContainer = FlowWrapView()

    private var unindexedExternalVolumes: [MountedVolumeEntry] = []
    private var trackedVolumeStatuses: [FfiVolumeStatus] = []
    private var contextQuery: String = ""
    private var isFuzzyModeActive: Bool = false
    private var isMatchPathModeActive: Bool = false

    init() {
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func loadView() {
        scrollView.translatesAutoresizingMaskIntoConstraints = false
        setupHierarchy()
        self.view = scrollView
    }

    // MARK: - Pure State Predicates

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

    /// 判定在已选中具体「位置」且开启空输入隐藏列表时，是否进入受限范围准备态（未点击浏览最近修改文件前）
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

    /// 纯函数：合并已追踪卷状态与未索引挂载卷，生成去重且按优先级排序的首页胶囊列表
    static func buildIdleVolumeChips(
        trackedStatuses: [FfiVolumeStatus],
        unindexedVolumes: [MountedVolumeEntry]
    ) -> [IdleVolumeChipItem] {
        var items: [IdleVolumeChipItem] = []
        var coveredKeys: Set<String> = []

        for status in trackedStatuses {
            let normalizedConfig = VolumePath.normalize(status.configuredPath)
            guard VolumePath.isVolumeRootPath(normalizedConfig) else { continue }
            guard status.isVisibleInScopeList else { continue }

            let configKey = normalizedConfig.lowercased()
            coveredKeys.insert(configKey)
            let normalizedActive = status.activePath.map(VolumePath.normalize)
            if let activeKey = normalizedActive?.lowercased() {
                coveredKeys.insert(activeKey)
            }

            let targetPath = normalizedActive ?? normalizedConfig
            let displayName = status.resolvedDisplayName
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
            let normalized = VolumePath.normalize(mounted.path)
            guard VolumePath.isVolumeRootPath(normalized) else { continue }
            let key = normalized.lowercased()
            guard !coveredKeys.contains(key) else { continue }
            coveredKeys.insert(key)

            items.append(IdleVolumeChipItem(
                id: key,
                displayName: mounted.resolvedDisplayName,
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

    static func truncatedQueryDisplay(_ query: String) -> String {
        let maxLen = 36
        guard query.count > maxLen else { return query }
        let head = query.prefix(17)
        let tail = query.suffix(18)
        return "\(head)…\(tail)"
    }

    // MARK: - Public API

    func setVisible(_ visible: Bool) {
        containerStack.isHidden = !visible
        scrollView.isHidden = !visible
        if visible {
            render()
        }
    }

    /// 同步空态引导页的最近搜索胶囊（最多展示 5 条），并在当前可见时执行平滑补位与显隐更新
    func updateRecentSearches(_ queries: [String]) {
        let clamped = Array(queries.prefix(Self.maxEmptyStateRecentChips))
        guard clamped != recentSearchQueries else { return }

        var oldFrames: [String: NSRect] = [:]
        for chip in recentSearchChips {
            oldFrames[chip.query] = chip.frame
        }

        recentSearchQueries = clamped
        rebuildRecentSearchChips()
        render()
        scrollView.syncDocumentFrame()

        guard view.window != nil,
              !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion,
              !recentSection.isHiddenOrHasHiddenAncestor,
              !oldFrames.isEmpty else {
            return
        }
        recentChipsContainer.layoutSubtreeIfNeeded()
        recentChipsContainer.recalculateLayout()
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
    func updateSearchContext(query: String, isFuzzyActive: Bool, isMatchPathActive: Bool = false) {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed != contextQuery
            || isFuzzyActive != isFuzzyModeActive
            || isMatchPathActive != isMatchPathModeActive else { return }
        contextQuery = trimmed
        isFuzzyModeActive = isFuzzyActive
        isMatchPathModeActive = isMatchPathActive
        if !noMatchActionCards.isEmpty {
            noMatchActionCards[0].isCardEnabled = !(isMatchPathActive && !isFuzzyActive)
        }
        if noMatchActionCards.count > 1 {
            noMatchActionCards[1].isCardEnabled = !isFuzzyActive
        }
        render()
    }

    /// 同步无结果空态的当前受限范围名与是否存在行内 `in:` 路径条件，用于在零命中时提示交集限制并提供全位置重搜入口
    func updateScopeContext(scopeName: String?, hasInlineScope: Bool) {
        let trimmed = scopeName?.trimmingCharacters(in: .whitespacesAndNewlines)
        let normalized = (trimmed?.isEmpty == false) ? trimmed : nil
        guard normalized != self.scopeName || hasInlineScope != self.hasInlineScope else { return }
        self.scopeName = normalized
        self.hasInlineScope = hasInlineScope
        render()
    }

    /// 检测到已挂载但未纳入索引的真实外置/网络卷时，动态强化第 4 张无结果建议卡片并同步首页外置卷胶囊
    func updateUnindexedExternalVolumes(_ volumes: [MountedVolumeEntry]) {
        unindexedExternalVolumes = volumes
        applyUnindexedVolumeCardOverride()
        rebuildIdleVolumeChips()
        render()
        scrollView.syncDocumentFrame()
    }

    /// 同步已追踪外部卷状态，刷新首页（空搜索态）「外置卷」状态胶囊区
    func updateTrackedVolumeStatuses(_ statuses: [FfiVolumeStatus]) {
        trackedVolumeStatuses = statuses
        rebuildIdleVolumeChips()
        render()
        scrollView.syncDocumentFrame()
    }

    func refreshLocalization() {
        rebuildIdleVolumeChips(force: true)
        render()
    }

    /// 供测试与外部入口触发「清空历史」动作，与用户点击按钮走同一路径
    func triggerClearRecentSearches() {
        clearRecentSearchesClicked()
    }

    // MARK: - Rendering

    private func rebuildIdleVolumeChips(force: Bool = false) {
        let items = Self.buildIdleVolumeChips(
            trackedStatuses: trackedVolumeStatuses,
            unindexedVolumes: unindexedExternalVolumes
        )
        if !force && items == idleVolumeChips.map(\.item) {
            return
        }

        for subview in volumesChipsContainer.subviews {
            subview.removeFromSuperview()
        }
        idleVolumeChips.removeAll()

        for item in items {
            let chip = IdleVolumeChipView(item: item)
            chip.onClick = { [weak self] clicked in
                guard let self else { return }
                switch clicked.status {
                case .online, .syncing, .offline:
                    self.delegate?.emptyStateDidSelectVolumeScope(clicked)
                case .needsConfirmation, .unindexed:
                    self.delegate?.emptyStateDidRequestManageIndexRules()
                }
            }
            idleVolumeChips.append(chip)
            volumesChipsContainer.addSubview(chip)
        }
        volumesChipsContainer.recalculateLayout()
    }

    private func applyUnindexedVolumeCardOverride() {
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

    private func rebuildRecentSearchChips() {
        for subview in recentChipsContainer.subviews {
            subview.removeFromSuperview()
        }
        recentSearchChips.removeAll()
        for query in recentSearchQueries {
            let chip = RecentSearchChipView(query: query)
            chip.onSelect = { [weak self] selected in
                self?.delegate?.emptyStateDidSelectRecentSearch(selected)
            }
            chip.onRemove = { [weak self] removed in
                self?.delegate?.emptyStateDidRemoveRecentSearch(removed)
            }
            recentSearchChips.append(chip)
            recentChipsContainer.addSubview(chip)
        }
        recentChipsContainer.recalculateLayout()
        recentChipsContainer.needsLayout = true
    }

    private func render() {
        guard isViewLoaded else { return }

        let isExcluded: Bool
        let isIdleEmpty: Bool
        let isScopedReady: Bool
        let isNoMatches: Bool

        switch state {
        case .noMatches:
            titleLabel.stringValue = L("search.empty.title")
            titleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            if contextQuery.isEmpty {
                subtitleLabel.stringValue = L("search.empty.subtitle")
            } else if let scopeName {
                let formatKey = hasInlineScope
                    ? "search.empty.subtitleWithScopeAndInlineIn"
                    : "search.empty.subtitleWithScope"
                subtitleLabel.stringValue = String(
                    format: L(formatKey),
                    Self.truncatedQueryDisplay(contextQuery),
                    scopeName
                )
            } else {
                subtitleLabel.stringValue = String(
                    format: L("search.empty.subtitleWithQuery"),
                    Self.truncatedQueryDisplay(contextQuery)
                )
            }
            iconBadge.imageView.image = Self.noMatchSymbolImage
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
            titleLabel.stringValue = L("search.empty.excluded.title")
            titleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            subtitleLabel.stringValue = L("search.empty.excluded.subtitle")
            ruleNameLabel.stringValue = rule
            iconBadge.imageView.image = Self.excludedSymbolImage
            isExcluded = true
            isIdleEmpty = false
            isScopedReady = false
            isNoMatches = false
        case .loading:
            titleLabel.stringValue = L("search.empty.loading.title")
            titleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            subtitleLabel.stringValue = L("search.empty.loading.subtitle")
            iconBadge.imageView.image = Self.indexingSymbolImage
            isExcluded = false
            isIdleEmpty = false
            isScopedReady = false
            isNoMatches = false
        case .indexing:
            titleLabel.stringValue = L("search.empty.indexing.title")
            titleLabel.font = .systemFont(ofSize: 17, weight: .semibold)
            subtitleLabel.stringValue = L("search.empty.indexing.subtitle")
            iconBadge.imageView.image = Self.indexingSymbolImage
            isExcluded = false
            isIdleEmpty = false
            isScopedReady = false
            isNoMatches = false
        case .idleEmpty:
            titleLabel.stringValue = L("search.empty.idle.title")
            titleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            subtitleLabel.stringValue = L("search.empty.idle.subtitle")
            iconBadge.imageView.image = Self.idleSearchSymbolImage
            syntaxSectionTitle.stringValue = L("search.empty.idle.section.syntax")
            recentTitleLabel.stringValue = L("search.empty.idle.section.recent")
            volumesTitleLabel.stringValue = L("search.empty.idle.section.volumes")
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
            titleLabel.stringValue = String(format: L("search.empty.scopedReady.title"), scopeName)
            titleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
            let formattedCount = NumberFormatter.localizedString(from: NSNumber(value: entryCount), number: .decimal)
            let subtitleKey = isOffline
                ? "search.empty.scopedReady.subtitleOffline"
                : "search.empty.scopedReady.subtitle"
            subtitleLabel.stringValue = String(format: L(subtitleKey), formattedCount)
            iconBadge.imageView.image = Self.idleSearchSymbolImage
            syntaxSectionTitle.stringValue = L("search.empty.idle.section.syntax")
            recentTitleLabel.stringValue = L("search.empty.idle.section.recent")
            updateClearRecentButtonTitle()
            for card in syntaxTipButtons {
                card.refreshLocalization()
            }
            isExcluded = false
            isIdleEmpty = false
            isScopedReady = true
            isNoMatches = false
        }

        scopedBrowseRecentButton.title = L("search.empty.scopedReady.browseRecent")
        scopedBrowseRecentButton.setAccessibilityLabel(L("search.empty.scopedReady.browseRecent"))
        scopedAllLocationsButton.title = L("search.empty.scopedReady.allLocations")
        scopedAllLocationsButton.setAccessibilityLabel(L("search.empty.scopedReady.allLocations"))
        noMatchAllLocationsButton.title = L("search.empty.searchAllLocations")
        noMatchAllLocationsButton.setAccessibilityLabel(L("search.empty.searchAllLocations"))

        ruleTagLabel.stringValue = "\(L("search.empty.excluded.tag")): "
        manageRulesButton.title = L("search.empty.manageRules")
        manageRulesButton.setAccessibilityLabel(L("search.empty.manageRules"))
        subtitleLabel.isHidden = false
        ruleRow.isHidden = !isExcluded
        manageRulesButton.isHidden = !isExcluded
        scopedButtonsRow.isHidden = !isScopedReady
        noMatchAllLocationsButton.isHidden = !(isNoMatches && scopeName != nil)
        syntaxSection.isHidden = !(isIdleEmpty || isScopedReady)
        recentSection.isHidden = !((isIdleEmpty || isScopedReady) && !recentSearchQueries.isEmpty)
        volumesSection.isHidden = !(isIdleEmpty && !idleVolumeChips.isEmpty)
        noMatchActionsGrid.isHidden = !isNoMatches
        scrollView.syncDocumentFrame()
    }

    // MARK: - View Setup

    private func setupHierarchy() {
        scrollView.contentStackView = containerStack

        containerStack.translatesAutoresizingMaskIntoConstraints = false
        containerStack.orientation = .vertical
        containerStack.alignment = .centerX
        containerStack.spacing = 8
        scrollView.documentContainer.addSubview(containerStack)

        titleLabel.font = .systemFont(ofSize: 18, weight: .semibold)
        titleLabel.textColor = .labelColor
        titleLabel.alignment = .center
        subtitleLabel.font = .systemFont(ofSize: 12.5)
        subtitleLabel.textColor = .secondaryLabelColor
        subtitleLabel.alignment = .center
        subtitleLabel.maximumNumberOfLines = 2

        ruleRow.orientation = .horizontal
        ruleRow.alignment = .centerY
        ruleRow.spacing = 4

        ruleTagLabel.font = .systemFont(ofSize: 12)
        ruleTagLabel.textColor = .secondaryLabelColor
        ruleTagLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        ruleNameLabel.font = .systemFont(ofSize: 12, weight: .medium)
        ruleNameLabel.textColor = .labelColor
        ruleNameLabel.lineBreakMode = .byTruncatingMiddle
        ruleNameLabel.maximumNumberOfLines = 1

        ruleRow.addArrangedSubview(ruleTagLabel)
        ruleRow.addArrangedSubview(ruleNameLabel)

        manageRulesButton.bezelStyle = .rounded
        manageRulesButton.controlSize = .regular
        manageRulesButton.image = NSImage(systemSymbolName: "slider.horizontal.3", accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 12, weight: .regular))
        manageRulesButton.imagePosition = .imageLeading
        manageRulesButton.contentTintColor = .secondaryLabelColor
        manageRulesButton.target = self
        manageRulesButton.action = #selector(manageIndexRulesClicked)

        scopedButtonsRow.orientation = .horizontal
        scopedButtonsRow.alignment = .centerY
        scopedButtonsRow.spacing = 10

        scopedBrowseRecentButton.bezelStyle = .push
        scopedBrowseRecentButton.controlSize = .regular
        scopedBrowseRecentButton.bezelColor = .controlAccentColor
        scopedBrowseRecentButton.refusesFirstResponder = true
        scopedBrowseRecentButton.focusRingType = .none
        scopedBrowseRecentButton.target = self
        scopedBrowseRecentButton.action = #selector(browseScopedRecentClicked)

        scopedAllLocationsButton.bezelStyle = .push
        scopedAllLocationsButton.controlSize = .regular
        scopedAllLocationsButton.refusesFirstResponder = true
        scopedAllLocationsButton.focusRingType = .none
        scopedAllLocationsButton.target = self
        scopedAllLocationsButton.action = #selector(switchToAllLocationsClicked)

        scopedButtonsRow.addArrangedSubview(scopedBrowseRecentButton)
        scopedButtonsRow.addArrangedSubview(scopedAllLocationsButton)

        noMatchAllLocationsButton.bezelStyle = .push
        noMatchAllLocationsButton.controlSize = .regular
        noMatchAllLocationsButton.bezelColor = .controlAccentColor
        noMatchAllLocationsButton.refusesFirstResponder = true
        noMatchAllLocationsButton.focusRingType = .none
        noMatchAllLocationsButton.target = self
        noMatchAllLocationsButton.action = #selector(switchToAllLocationsClicked)

        // 语法速查分区
        syntaxSection.translatesAutoresizingMaskIntoConstraints = false
        syntaxSection.orientation = .vertical
        syntaxSection.alignment = .leading
        syntaxSection.spacing = 8

        syntaxSectionTitle.translatesAutoresizingMaskIntoConstraints = false
        syntaxSectionTitle.font = .systemFont(ofSize: 11.5, weight: .medium)
        syntaxSectionTitle.textColor = .secondaryLabelColor

        syntaxGrid.translatesAutoresizingMaskIntoConstraints = false
        syntaxGrid.orientation = .vertical
        syntaxGrid.alignment = .centerX
        syntaxGrid.spacing = 8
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
                    self?.delegate?.emptyStateDidSelectSyntaxExample(example)
                }
                syntaxTipButtons.append(card)
                rowStack.addArrangedSubview(card)
            }
            syntaxGrid.addArrangedSubview(rowStack)
            rowStack.widthAnchor.constraint(equalTo: syntaxGrid.widthAnchor).isActive = true
        }
        syntaxSection.addArrangedSubview(syntaxSectionTitle)
        syntaxSection.addArrangedSubview(syntaxGrid)

        // 最近搜索分区（仅存在历史记录时显示，单行收敛）
        recentSection.translatesAutoresizingMaskIntoConstraints = false
        recentSection.orientation = .vertical
        recentSection.alignment = .leading
        recentSection.spacing = 7

        recentDivider.translatesAutoresizingMaskIntoConstraints = false
        recentDivider.boxType = .separator

        recentHeaderRow.translatesAutoresizingMaskIntoConstraints = false
        recentHeaderRow.orientation = .horizontal
        recentHeaderRow.alignment = .centerY
        recentHeaderRow.spacing = 8

        recentTitleLabel.translatesAutoresizingMaskIntoConstraints = false
        recentTitleLabel.font = .systemFont(ofSize: 11.5, weight: .medium)
        recentTitleLabel.textColor = .secondaryLabelColor

        let spacer = NSView()
        spacer.translatesAutoresizingMaskIntoConstraints = false
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)

        clearRecentButton.translatesAutoresizingMaskIntoConstraints = false
        clearRecentButton.isBordered = false
        clearRecentButton.focusRingType = .none
        clearRecentButton.contentTintColor = .secondaryLabelColor
        let trashConfig = NSImage.SymbolConfiguration(pointSize: 11, weight: .regular)
        clearRecentButton.image = NSImage(systemSymbolName: "trash", accessibilityDescription: nil)?
            .withSymbolConfiguration(trashConfig)
        clearRecentButton.imagePosition = .imageTrailing
        clearRecentButton.imageHugsTitle = true
        clearRecentButton.target = self
        clearRecentButton.action = #selector(clearRecentSearchesClicked)
        updateClearRecentButtonTitle()

        recentHeaderRow.addArrangedSubview(recentTitleLabel)
        recentHeaderRow.addArrangedSubview(spacer)
        recentHeaderRow.addArrangedSubview(clearRecentButton)

        recentChipsContainer.translatesAutoresizingMaskIntoConstraints = false
        recentChipsContainer.maxLines = 1
        recentSection.addArrangedSubview(recentDivider)
        recentSection.addArrangedSubview(recentHeaderRow)
        recentSection.addArrangedSubview(recentChipsContainer)
        recentSection.setCustomSpacing(10, after: recentDivider)

        // 外置卷分区（仅存在已追踪外部卷或未索引挂载卷时显示）
        volumesSection.translatesAutoresizingMaskIntoConstraints = false
        volumesSection.orientation = .vertical
        volumesSection.alignment = .leading
        volumesSection.spacing = 7

        volumesDivider.translatesAutoresizingMaskIntoConstraints = false
        volumesDivider.boxType = .separator

        volumesHeaderRow.translatesAutoresizingMaskIntoConstraints = false
        volumesHeaderRow.orientation = .horizontal
        volumesHeaderRow.alignment = .centerY
        volumesHeaderRow.spacing = 8

        volumesTitleLabel.translatesAutoresizingMaskIntoConstraints = false
        volumesTitleLabel.font = .systemFont(ofSize: 11.5, weight: .medium)
        volumesTitleLabel.textColor = .secondaryLabelColor

        let volumesSpacer = NSView()
        volumesSpacer.translatesAutoresizingMaskIntoConstraints = false
        volumesSpacer.setContentHuggingPriority(.defaultLow, for: .horizontal)

        manageVolumesButton.translatesAutoresizingMaskIntoConstraints = false
        manageVolumesButton.isBordered = false
        manageVolumesButton.focusRingType = .none
        manageVolumesButton.contentTintColor = .secondaryLabelColor
        let manageIconConfig = NSImage.SymbolConfiguration(pointSize: 10.5, weight: .regular)
        manageVolumesButton.image = NSImage(systemSymbolName: "arrow.up.right", accessibilityDescription: nil)?
            .withSymbolConfiguration(manageIconConfig)
        manageVolumesButton.imagePosition = .imageTrailing
        manageVolumesButton.imageHugsTitle = true
        manageVolumesButton.target = self
        manageVolumesButton.action = #selector(manageIndexRulesClicked)
        updateManageVolumesButtonTitle()

        volumesHeaderRow.addArrangedSubview(volumesTitleLabel)
        volumesHeaderRow.addArrangedSubview(volumesSpacer)
        volumesHeaderRow.addArrangedSubview(manageVolumesButton)

        volumesChipsContainer.translatesAutoresizingMaskIntoConstraints = false
        volumesSection.addArrangedSubview(volumesDivider)
        volumesSection.addArrangedSubview(volumesHeaderRow)
        volumesSection.addArrangedSubview(volumesChipsContainer)
        volumesSection.setCustomSpacing(10, after: volumesDivider)

        // 无匹配结果 2x2 可点击行动建议卡片
        noMatchActionsGrid.translatesAutoresizingMaskIntoConstraints = false
        noMatchActionsGrid.orientation = .vertical
        noMatchActionsGrid.alignment = .centerX
        noMatchActionsGrid.spacing = 10

        let matchPathCard = EmptyActionCardView(
            symbol: "doc.text.magnifyingglass",
            disabledSymbol: "checkmark.circle",
            titleKey: "search.empty.action.tryMatchPath.title",
            subtitleKey: "search.empty.action.tryMatchPath.subtitle",
            disabledSubtitleKey: "search.empty.action.tryMatchPath.activeSubtitle"
        )
        matchPathCard.onAction = { [weak self] in
            self?.delegate?.emptyStateDidRequestEnableMatchPath()
        }

        let fuzzyCard = EmptyActionCardView(
            symbol: "sparkle.magnifyingglass",
            disabledSymbol: "checkmark.circle",
            titleKey: "search.empty.action.tryFuzzy.title",
            subtitleKey: "search.empty.action.tryFuzzy.subtitle",
            disabledSubtitleKey: "search.empty.action.tryFuzzy.activeSubtitle"
        )
        fuzzyCard.onAction = { [weak self] in
            self?.delegate?.emptyStateDidRequestEnableFuzzyMode()
        }

        let filterCard = EmptyActionCardView(
            symbol: "slider.horizontal.3",
            titleKey: "search.empty.action.checkFilters.title",
            subtitleKey: "search.empty.action.checkFilters.subtitle"
        )
        filterCard.onAction = { [weak self] in
            self?.delegate?.emptyStateDidRequestOpenFilterPopover()
        }

        let scopeCard = EmptyActionCardView(
            symbol: "folder.badge.questionmark",
            titleKey: "search.empty.action.checkScope.title",
            subtitleKey: "search.empty.action.checkScope.subtitle"
        )
        scopeCard.onAction = { [weak self] in
            self?.delegate?.emptyStateDidRequestManageIndexRules()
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
            noMatchActionsGrid.addArrangedSubview(rowStack)
            rowStack.widthAnchor.constraint(equalTo: noMatchActionsGrid.widthAnchor).isActive = true
            actionEqualWidthConstraints.append(leftCard.widthAnchor.constraint(equalTo: rightCard.widthAnchor))
        }
        actionEqualWidthConstraints.append(
            noMatchActionCards[2].widthAnchor.constraint(equalTo: noMatchActionCards[0].widthAnchor)
        )
        NSLayoutConstraint.activate(actionEqualWidthConstraints)

        for element in [
            iconBadge,
            titleLabel,
            subtitleLabel,
            scopedButtonsRow,
            ruleRow,
            manageRulesButton,
            syntaxSection,
            recentSection,
            volumesSection,
            noMatchAllLocationsButton,
            noMatchActionsGrid,
        ] {
            element.translatesAutoresizingMaskIntoConstraints = false
            containerStack.addArrangedSubview(element)
        }
        containerStack.setCustomSpacing(8, after: iconBadge)
        containerStack.setCustomSpacing(4, after: titleLabel)
        containerStack.setCustomSpacing(14, after: subtitleLabel)
        containerStack.setCustomSpacing(14, after: scopedButtonsRow)
        containerStack.setCustomSpacing(14, after: ruleRow)
        containerStack.setCustomSpacing(12, after: syntaxSection)
        containerStack.setCustomSpacing(12, after: recentSection)
        containerStack.setCustomSpacing(12, after: noMatchAllLocationsButton)

        let preferredWidth = containerStack.widthAnchor.constraint(equalToConstant: 560)
        preferredWidth.priority = .defaultHigh
        let maxWidthConstraint = containerStack.widthAnchor.constraint(
            lessThanOrEqualTo: scrollView.documentContainer.widthAnchor,
            constant: -56
        )
        maxWidthConstraint.priority = NSLayoutConstraint.Priority(751)
        let centerYConstraint = containerStack.centerYAnchor.constraint(
            equalTo: scrollView.documentContainer.centerYAnchor,
            constant: -24
        )
        centerYConstraint.priority = NSLayoutConstraint.Priority(300)
        let bottomPaddingConstraint = containerStack.bottomAnchor.constraint(
            lessThanOrEqualTo: scrollView.documentContainer.bottomAnchor,
            constant: -16
        )
        bottomPaddingConstraint.priority = .defaultHigh
        let topPaddingConstraint = containerStack.topAnchor.constraint(
            greaterThanOrEqualTo: scrollView.documentContainer.topAnchor,
            constant: 16
        )
        topPaddingConstraint.priority = NSLayoutConstraint.Priority(999)
        let actionsWidth = noMatchActionsGrid.widthAnchor.constraint(equalToConstant: 560)
        actionsWidth.priority = .defaultHigh

        NSLayoutConstraint.activate([
            containerStack.centerXAnchor.constraint(equalTo: scrollView.documentContainer.centerXAnchor),
            centerYConstraint,
            topPaddingConstraint,
            bottomPaddingConstraint,
            maxWidthConstraint,
            preferredWidth,
            titleLabel.widthAnchor.constraint(equalTo: containerStack.widthAnchor),
            subtitleLabel.widthAnchor.constraint(equalTo: containerStack.widthAnchor),
            ruleNameLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 380),
            syntaxSection.widthAnchor.constraint(equalTo: containerStack.widthAnchor),
            syntaxGrid.widthAnchor.constraint(equalTo: syntaxSection.widthAnchor),
            recentSection.widthAnchor.constraint(equalTo: containerStack.widthAnchor),
            recentDivider.widthAnchor.constraint(equalTo: recentSection.widthAnchor),
            recentHeaderRow.widthAnchor.constraint(equalTo: recentSection.widthAnchor),
            recentChipsContainer.widthAnchor.constraint(equalTo: recentSection.widthAnchor),
            volumesSection.widthAnchor.constraint(equalTo: containerStack.widthAnchor),
            volumesDivider.widthAnchor.constraint(equalTo: volumesSection.widthAnchor),
            volumesHeaderRow.widthAnchor.constraint(equalTo: volumesSection.widthAnchor),
            volumesChipsContainer.widthAnchor.constraint(equalTo: volumesSection.widthAnchor),
            actionsWidth,
            noMatchActionsGrid.widthAnchor.constraint(lessThanOrEqualTo: containerStack.widthAnchor),
        ])
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        render()
    }

    private func updateClearRecentButtonTitle() {
        let title = L("search.empty.idle.clearHistory")
        clearRecentButton.attributedTitle = NSAttributedString(
            string: title + " ",
            attributes: [
                .font: NSFont.systemFont(ofSize: 11.5, weight: .regular),
                .foregroundColor: NSColor.secondaryLabelColor,
            ]
        )
        clearRecentButton.setAccessibilityLabel(title)
    }

    private func updateManageVolumesButtonTitle() {
        let title = L("search.empty.idle.manageVolumes")
        manageVolumesButton.attributedTitle = NSAttributedString(
            string: title + " ",
            attributes: [
                .font: NSFont.systemFont(ofSize: 11.5, weight: .regular),
                .foregroundColor: NSColor.secondaryLabelColor,
            ]
        )
        manageVolumesButton.setAccessibilityLabel(title)
    }

    // MARK: - Actions

    @objc private func manageIndexRulesClicked() {
        delegate?.emptyStateDidRequestManageIndexRules()
    }

    @objc private func clearRecentSearchesClicked() {
        delegate?.emptyStateDidClearRecentSearches()
    }

    @objc private func browseScopedRecentClicked() {
        delegate?.emptyStateDidRequestBrowseScopedRecent()
    }

    @objc private func switchToAllLocationsClicked() {
        delegate?.emptyStateDidRequestSwitchToAllLocations()
    }
}
