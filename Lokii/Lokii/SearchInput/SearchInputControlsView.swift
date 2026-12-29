import AppKit

/// 搜索输入框右侧模式与过滤胶囊簇的尺寸与对比度配置。
struct SearchInputControlsStyle: Equatable {
    let pillSize: NSSize
    let pillSpacing: CGFloat
    let leadingDividerGap: CGFloat
    let trailingDividerGap: CGFloat
    let filterButtonSize: NSSize
    let dividerColor: NSColor
    let inactiveControlAlpha: CGFloat

    static let standardToolbar = SearchInputControlsStyle(
        pillSize: NSSize(width: 28, height: 20),
        pillSpacing: 4,
        leadingDividerGap: 5,
        trailingDividerGap: 5,
        filterButtonSize: NSSize(width: 38, height: 22),
        dividerColor: .separatorColor,
        inactiveControlAlpha: 1.0
    )

    static let floatingBar = SearchInputControlsStyle(
        pillSize: NSSize(width: 24, height: 20),
        pillSpacing: 3,
        leadingDividerGap: 3,
        trailingDividerGap: 3,
        filterButtonSize: NSSize(width: 36, height: 22),
        dividerColor: AppearanceTokens.dynamic(.separatorColor, alpha: 0.45),
        inactiveControlAlpha: 0.82
    )
}

/// 搜索栏右侧内联模式胶囊（Aa / ~ / .* / /）、分隔线与过滤触发按钮簇。
final class SearchInputControlsView: NSView {
    let style: SearchInputControlsStyle
    let caseSensitivityButton = InlinePillButton(kind: .caseSensitivity)
    let fuzzyModeButton = InlinePillButton(kind: .fuzzy)
    let regexModeButton = InlinePillButton(kind: .regex)
    let matchPathButton = InlinePillButton(kind: .matchPath)
    let divider = NSBox()
    let filterButton = FilterTriggerButton()

    var onModePillClicked: ((InlinePillButton.Kind) -> Void)?
    var onFilterButtonClicked: (() -> Void)?

    private var modeButtons: [InlinePillButton] {
        [caseSensitivityButton, fuzzyModeButton, regexModeButton, matchPathButton]
    }

    init(style: SearchInputControlsStyle) {
        self.style = style
        super.init(frame: .zero)
        setupViews()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        divider.fillColor = style.dividerColor
        divider.needsDisplay = true
    }

    func button(for kind: InlinePillButton.Kind) -> InlinePillButton {
        switch kind {
        case .caseSensitivity: return caseSensitivityButton
        case .fuzzy: return fuzzyModeButton
        case .regex: return regexModeButton
        case .matchPath: return matchPathButton
        }
    }

    func applyIndicators(
        caseState: ModeIndicatorState,
        fuzzyState: ModeIndicatorState,
        regexState: ModeIndicatorState,
        matchPathState: ModeIndicatorState,
        filterState: FilterState,
        isFilterPresented: Bool
    ) {
        caseSensitivityButton.visualState = caseState
        fuzzyModeButton.visualState = fuzzyState
        regexModeButton.visualState = regexState
        matchPathButton.visualState = matchPathState
        filterButton.apply(filterState: filterState)
        syncOpacity(isFilterPresented: isFilterPresented)
    }

    func syncOpacity(isFilterPresented: Bool) {
        let inactiveAlpha = style.inactiveControlAlpha
        if inactiveAlpha >= 1.0 {
            caseSensitivityButton.alphaValue = 1.0
            fuzzyModeButton.alphaValue = 1.0
            regexModeButton.alphaValue = 1.0
            matchPathButton.alphaValue = 1.0
            filterButton.alphaValue = 1.0
            return
        }
        // 大小写的 `.inactiveSlashed` 是用户显式锁定的不区分大小写状态，保持全不透明；
        // 完整路径的 `.inactiveSlashed` 表示模糊模式下被暂停，需与未激活态一致降暗。
        caseSensitivityButton.alphaValue = (caseSensitivityButton.visualState == .inactive) ? inactiveAlpha : 1.0
        fuzzyModeButton.alphaValue = (fuzzyModeButton.visualState == .inactive) ? inactiveAlpha : 1.0
        regexModeButton.alphaValue = (regexModeButton.visualState == .inactive) ? inactiveAlpha : 1.0
        matchPathButton.alphaValue = (matchPathButton.visualState == .inactive || matchPathButton.visualState == .inactiveSlashed)
            ? inactiveAlpha
            : 1.0
        filterButton.alphaValue = (isFilterPresented || filterButton.activeCount > 0) ? 1.0 : inactiveAlpha
    }

    func reloadLocalization(filterState: FilterState, isFilterPresented: Bool) {
        for button in modeButtons {
            button.updateTooltipAndAccessibility()
        }
        filterButton.apply(filterState: filterState)
        syncOpacity(isFilterPresented: isFilterPresented)
    }

    private func setupViews() {
        translatesAutoresizingMaskIntoConstraints = false
        setContentHuggingPriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .horizontal)

        for button in modeButtons {
            button.translatesAutoresizingMaskIntoConstraints = false
            button.target = self
            button.action = #selector(modeButtonClicked(_:))
            button.setContentHuggingPriority(.required, for: .horizontal)
            button.setContentCompressionResistancePriority(.required, for: .horizontal)
            addSubview(button)
        }

        divider.translatesAutoresizingMaskIntoConstraints = false
        divider.boxType = .custom
        divider.borderWidth = 0
        divider.fillColor = style.dividerColor
        addSubview(divider)

        filterButton.translatesAutoresizingMaskIntoConstraints = false
        filterButton.target = self
        filterButton.action = #selector(filterButtonTapped(_:))
        filterButton.setContentHuggingPriority(.required, for: .horizontal)
        filterButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        addSubview(filterButton)

        let containerHeight = max(style.pillSize.height, style.filterButtonSize.height)

        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: containerHeight),

            caseSensitivityButton.leadingAnchor.constraint(equalTo: leadingAnchor),
            caseSensitivityButton.trailingAnchor.constraint(equalTo: fuzzyModeButton.leadingAnchor, constant: -style.pillSpacing),
            caseSensitivityButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            caseSensitivityButton.widthAnchor.constraint(equalToConstant: style.pillSize.width),
            caseSensitivityButton.heightAnchor.constraint(equalToConstant: style.pillSize.height),

            fuzzyModeButton.trailingAnchor.constraint(equalTo: regexModeButton.leadingAnchor, constant: -style.pillSpacing),
            fuzzyModeButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            fuzzyModeButton.widthAnchor.constraint(equalToConstant: style.pillSize.width),
            fuzzyModeButton.heightAnchor.constraint(equalToConstant: style.pillSize.height),

            regexModeButton.trailingAnchor.constraint(equalTo: matchPathButton.leadingAnchor, constant: -style.pillSpacing),
            regexModeButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            regexModeButton.widthAnchor.constraint(equalToConstant: style.pillSize.width),
            regexModeButton.heightAnchor.constraint(equalToConstant: style.pillSize.height),

            matchPathButton.trailingAnchor.constraint(equalTo: divider.leadingAnchor, constant: -style.leadingDividerGap),
            matchPathButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            matchPathButton.widthAnchor.constraint(equalToConstant: style.pillSize.width),
            matchPathButton.heightAnchor.constraint(equalToConstant: style.pillSize.height),

            divider.trailingAnchor.constraint(equalTo: filterButton.leadingAnchor, constant: -style.trailingDividerGap),
            divider.centerYAnchor.constraint(equalTo: centerYAnchor),
            divider.widthAnchor.constraint(equalToConstant: 1),
            divider.heightAnchor.constraint(equalToConstant: 14),

            filterButton.trailingAnchor.constraint(equalTo: trailingAnchor),
            filterButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            filterButton.widthAnchor.constraint(equalToConstant: style.filterButtonSize.width),
            filterButton.heightAnchor.constraint(equalToConstant: style.filterButtonSize.height),
        ])
    }

    @objc private func modeButtonClicked(_ sender: InlinePillButton) {
        onModePillClicked?(sender.kind)
    }

    @objc private func filterButtonTapped(_ sender: FilterTriggerButton) {
        onFilterButtonClicked?()
    }
}
