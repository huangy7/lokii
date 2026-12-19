import Cocoa
import UniformTypeIdentifiers
import Quartz
import SwiftUI


// MARK: - Notification & Density Model

extension Notification.Name {
    static let tableDensityDidChange = Notification.Name("LokiiTableDensityDidChange")
}

/// 检索结果列表排版密度与尺寸联动模型
public enum TableDensity: Int, CaseIterable {
    case compact = 11
    case standard = 13
    case comfortable = 15
    case large = 17

    public static let minFontSize: Int = 11
    public static let maxFontSize: Int = 19
    public static let defaultFontSize: Int = 13
    public static let fontSizeUserDefaultsKey = "LokiiTableFontSize"

    public var fontSize: CGFloat { CGFloat(rawValue) }

    /// 档位对应的本地化标题键
    var titleKey: String {
        switch self {
        case .compact: return "density.compact"
        case .standard: return "density.standard"
        case .comfortable: return "density.comfortable"
        case .large: return "density.large"
        }
    }

    /// 生效字号，读写统一落在同一 UserDefaults 键；未持久化时回退默认档位
    static var savedFontSize: CGFloat {
        get {
            let saved = UserDefaults.standard.double(forKey: fontSizeUserDefaultsKey)
            return saved > 0 ? CGFloat(saved) : CGFloat(defaultFontSize)
        }
        set {
            UserDefaults.standard.set(Double(newValue), forKey: fontSizeUserDefaultsKey)
        }
    }

    /// 行高、图标与日期列宽随字号连续缩放，三者共享同一套分档边界，故边界只在此定义一次
    private static func tier(for fontSize: CGFloat) -> Int {
        switch Int(fontSize) {
        case ...11: return 0
        case 12...13: return 1
        case 14...15: return 2
        case 16...17: return 3
        default: return 4
        }
    }

    private static let rowHeights: [CGFloat] = [21, 24, 27, 30, 33]
    private static let iconSizes: [CGFloat] = [14, 16, 18, 20, 22]
    private static let dateColumnMinWidths: [CGFloat] = [130, 150, 170, 190, 210]

    public static func calculateRowHeight(for fontSize: CGFloat) -> CGFloat {
        rowHeights[tier(for: fontSize)]
    }

    public static func calculateIconSize(for fontSize: CGFloat) -> CGFloat {
        iconSizes[tier(for: fontSize)]
    }

    public static func calculateDateMinWidth(for fontSize: CGFloat) -> CGFloat {
        dateColumnMinWidths[tier(for: fontSize)]
    }
}

/// 列表字体缓存池：按生效字号集中构建，避免高频滚动时重复分配 CoreText 字体描述符
struct TableFontCache {
    let regular: NSFont
    let bold: NSFont
    let monospacedDigit: NSFont

    init(fontSize: CGFloat) {
        self.regular = .systemFont(ofSize: fontSize)
        self.bold = .systemFont(ofSize: fontSize, weight: .bold)
        self.monospacedDigit = .monospacedDigitSystemFont(ofSize: fontSize, weight: .regular)
    }
}

// MARK: - SearchResultsViewControllerDelegate

/// 检索虚拟列表事件代理协议
protocol SearchResultsViewControllerDelegate: AnyObject {
    /// 虚拟列表选中项变更回调
    func searchResultsDidSelect(result: FfiSearchResult?)
    /// 虚拟列表行双击确认回调
    func searchResultsDidDoubleClick(result: FfiSearchResult)
    /// 索引重建请求回调
    func searchResultsDidRequestRebuild()
    /// 虚拟列表首行上移回调，用于将焦点交还搜索输入框
    func searchResultsDidRequestFocusSearchField()
    /// 检索结果条目成功移入废纸篓回调（用于联动上层容器与目录聚合树同步）
    func searchResultsDidTrashItems(paths: Set<String>)
    /// 请求设置作用域目录过滤回调
    func searchResultsDidRequestScopeFilter(path: String)
    /// 检索结果条目被用户有效消费回调（如访达定位、终端唤起、复制、预览、拖拽等），用于归档有效搜索历史
    func searchResultsDidConsumeResult()
    /// 用户切换或清除需全量索引重排的列排序方式时回调（大小/修改日期/创建日期）
    func searchResultsDidChangeServerSort(_ sort: FfiSearchSort)
    /// 用户切换至仅在当前列表执行的本地列排序（名称/路径/扩展名）时回调
    func searchResultsDidSwitchToClientSort()
}

extension SearchResultsViewControllerDelegate {
    func searchResultsDidRequestRebuild() {}
    func searchResultsDidRequestFocusSearchField() {}
    func searchResultsDidTrashItems(paths: Set<String>) {}
    func searchResultsDidRequestScopeFilter(path: String) {}
    func searchResultsDidConsumeResult() {}
    func searchResultsDidChangeServerSort(_ sort: FfiSearchSort) {}
    func searchResultsDidSwitchToClientSort() {}
}


// MARK: - SearchResultsViewController

/// 原生 AppKit 高信息密度虚拟列表控制器
///
/// 承载检索命中结果的高性能虚拟列表渲染、多列权重排版、表头点击排序、
/// 匹配字符高亮、系统图标缓存、上下文菜单交互以及内聚式底栏状态呈现。
final class SearchResultsViewController: NSViewController {
    weak var delegate: SearchResultsViewControllerDelegate?

    let tableView = SearchTableView()
    let tableScrollView = NSScrollView()

    // ── 内聚底栏核心组件 ──
    let separator = NSBox()
    let bottomBar = NSView()
    let pathBar = BreadcrumbPathControl()
    let multiSelectionSummaryLabel = NSTextField(labelWithString: "")
    let statusLabel = NSTextField(labelWithString: "")
    let inlineProgressIndicator: NSProgressIndicator = {
        let pi = NSProgressIndicator()
        pi.translatesAutoresizingMaskIntoConstraints = false
        pi.style = .spinning
        pi.controlSize = .small
        pi.isIndeterminate = true
        pi.isDisplayedWhenStopped = false
        pi.isHidden = true
        pi.wantsLayer = true
        return pi
    }()
    let rebuildContainer = SearchResultsCenterSpinContainerView()
    let rebuildButton = NSButton()
    let statusFeedbackCapsule = StatusFeedbackCapsuleView()
    let fdaHintButton: NSButton = InteractiveHintButton()
    private var hasFullDiskAccess: Bool = true
    /// 完全磁盘访问受限指引点击回调
    var onOpenFDAGuide: (() -> Void)?

    // MARK: - Status Bar State & Temporary Feedback
    /// 权威持久状态文本（由业务层或后台进度广播实时驱动）
    private var persistedStatusText: String = ""
    /// 当前是否处于临时状态反馈展示期
    private var isShowingTemporaryStatus: Bool = false
    /// 临时状态自动恢复任务
    private var temporaryStatusWorkItem: DispatchWorkItem?

    var results: [FfiSearchResult] = []
    let iconCache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 256
        return cache
    }()
    /// 基于文件类型/扩展名的纯内存图标缓存（仅在主线程读写），规避普通文件逐路径查盘与缓存颠簸
    var typeIconCache: [String: NSImage] = [:]
    /// 应用包自定义图标异步加载队列，确保主线程滚动零磁盘 I/O
    let iconLoadQueue = DispatchQueue(label: "com.lokii.results.iconLoad", qos: .userInitiated)
    var openWithAppNameCache: [String: String] = [:]
    var openWithAppIconCache: [String: NSImage] = [:]
    private let openWithMenuDelegate = OpenWithMenuDelegate()
    /// 表头右键列显隐菜单代理（展开时动态刷新勾选态与当前语言标题）
    private let columnHeaderMenuDelegate = OpenWithMenuDelegate()
    /// 强持有主表头视图，便于空态隐藏表头后无损恢复列头与右键列显隐菜单
    private(set) var savedHeaderView: NSTableHeaderView?

    static let hiddenColumnsDefaultsKey = "LokiiHiddenResultColumns"
    static let defaultHiddenColumnIdentifiers: Set<NSUserInterfaceItemIdentifier> = [
        .columnCreated,
        .columnExtension,
    ]
    private static let canonicalColumnDefinitions: [(id: NSUserInterfaceItemIdentifier, titleKey: String, width: CGFloat, sortKey: String)] = [
        (.columnName, "search.col.name", 280, "name"),
        (.columnPath, "search.col.path", 240, "path"),
        (.columnModified, "search.col.dateModified", 160, "modified"),
        (.columnCreated, "search.col.dateCreated", 160, "created"),
        (.columnExtension, "search.col.extension", 80, "extension"),
        (.columnSize, "search.col.size", 80, "size"),
    ]

    var lastReportedPath: String?
    var lastReportedOffline: Bool?
    private var lastRenderedBottomPath: String?
    private var lastRenderedBottomOffline: Bool = false
    private var hasRenderedBottomPath: Bool = false
    private(set) var currentFontSize: CGFloat = CGFloat(TableDensity.defaultFontSize)
    private(set) var fontCache = TableFontCache(fontSize: CGFloat(TableDensity.defaultFontSize))
    private(set) var currentIconSize: CGFloat = TableDensity.calculateIconSize(for: CGFloat(TableDensity.defaultFontSize))

    /// 注入式废纸篓操作闭包，默认委托 SafeTrashService 调用系统 Foundation 标准接口
    var trashItemHandler: @Sendable (URL) throws -> URL = { url in
        try SafeTrashService.defaultTrashItem(at: url)
    }

    /// 注入式永久删除操作闭包，默认委托 SafeTrashService 调用 FileManager.removeItem
    var removeItemHandler: @Sendable (URL) throws -> Void = { url in
        try SafeTrashService.defaultRemoveItem(at: url)
    }

    /// 注入式访达定位操作闭包，默认调用系统 NSWorkspace 接口在父级视窗选中高亮目标条目
    var revealFilesHandler: ([URL]) -> Void = { urls in
        NSWorkspace.shared.activateFileViewerSelecting(urls)
    }

    /// 注入式终端唤起操作闭包，默认调用 TerminalLauncher 在目标目录启动终端应用
    var openInTerminalHandler: ([URL]) -> Void = { urls in
        TerminalLauncher.openBatch(at: urls)
    }

    /// 注入式将目录加入排除配置操作闭包
    var onExcludeDirectory: ((String) -> Void)?

    /// 注入式在当前目录查看大文件清理操作闭包
    var onFindLargeFilesInDirectory: ((String) -> Void)?

    /// 注入式确认弹窗闭包，默认通过主视窗弹出原生确认 Sheet，返回用户是否确认执行
    var confirmTrashHandler: (@MainActor (Int, @escaping @MainActor (Bool) -> Void) -> Void)?

    /// 注入式仅云端占位文件检测闭包，默认通过 SafeTrashService 使用无触发按需下载的 `lstat(2)` 只读检测
    var datalessCheckHandler: @Sendable ([FfiSearchResult]) -> Int = { items in
        SafeTrashService.countDatalessFiles(items.map {
            SafeTrashTarget(path: $0.path, name: $0.name, isDir: $0.isDir)
        })
    }

    /// 注入式云端占位文件删除确认弹窗闭包（参数：总选中数、云端占位文件数、确认回调）
    var confirmDatalessTrashHandler: (@MainActor (Int, Int, @escaping @MainActor (Bool) -> Void) -> Void)?

    /// 注入式永久删除确认弹窗闭包（参数：待删除目标、云端占位文件数、确认回调）
    var confirmPermanentDeleteHandler: (@MainActor ([SafeTrashTarget], Int, @escaping @MainActor (Bool) -> Void) -> Void)?

    /// 注入式废纸篓失败后回退永久删除确认弹窗闭包（参数：全部失败项、可回退目标、确认回调）
    var confirmTrashFallbackDeleteHandler: (@MainActor ([SafeTrashFailure], [SafeTrashTarget], @escaping @MainActor (Bool) -> Void) -> Void)?

    /// 废纸篓删除前预检标记，避免连续快捷键重复触发并发弹窗
    var isTrashPreflightInFlight: Bool = false

    /// 程序化同步表头排序标记，避免内部清理/同步触发冗余后端重查
    var isApplyingProgrammaticSort: Bool = false

    /// 偏好设置中的默认全量排序策略，隐藏当前服务端排序列时回落到此策略
    var defaultServerSort: FfiSearchSort = .relevance

    /// 当前列表最近一次应用的服务端全量排序策略（即使对应列被隐藏也保持记录，以便取消隐藏时恢复箭头）
    var appliedServerSort: FfiSearchSort = .relevance

    /// 标识当前是否接入了全量索引服务端排序协作者；开启后点击服务端排序列直接等待后端 Top-K 下发，规避局部重排闪烁
    var handlesServerSortRemotely: Bool = false

    /// In-memory offline path predicate supplied by SearchEngine; avoids disk checks on UI events.
    var isPathOfflineHandler: ((String) -> Bool)?

    /// Injectable workspace icon lookup used for online entries; bypassed completely for offline entries.
    var workspaceIconProvider: (String) -> NSImage = { path in
        NSWorkspace.shared.icon(forFile: path)
    }

    struct AppleScriptOutcome {
        let succeeded: Bool
        let errorNumber: Int?
        let errorMessage: String?
    }

    static let automationPrivacySettingsURLs = [
        "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Automation",
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
    ]

    private static var isPresentingAutomationAlert = false

    static func openAutomationPrivacySettings() {
        for rawValue in automationPrivacySettingsURLs {
            guard let url = URL(string: rawValue) else { continue }
            if NSWorkspace.shared.open(url) {
                return
            }
        }
    }

    static func presentAutomationPermissionAlert() {
        guard !isPresentingAutomationAlert else { return }
        isPresentingAutomationAlert = true
        defer { isPresentingAutomationAlert = false }

        // System TCC prompts or Finder activation steal focus and hide SearchWindow when
        // hideOnBlur is enabled, so force-activate the app (consistent with SearchWindow /
        // AppDelegate) before running a modal alert even in accessory mode on macOS 14+.
        NSApp.activate(ignoringOtherApps: true)

        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = L("search.getInfo.automationDenied.title")
        alert.informativeText = L("search.getInfo.automationDenied.message")
        alert.addButton(withTitle: L("search.getInfo.automationDenied.openSettings"))
        alert.addButton(withTitle: L("fda.later"))
        if alert.runModal() == .alertFirstButtonReturn {
            openAutomationPrivacySettings()
        }
    }

    /// Injectable AppleScript runner for Finder Get Info actions.
    var appleScriptExecutor: (String) -> AppleScriptOutcome = { source in
        guard let script = NSAppleScript(source: source) else {
            return AppleScriptOutcome(
                succeeded: false,
                errorNumber: nil,
                errorMessage: nil
            )
        }
        var error: NSDictionary?
        script.executeAndReturnError(&error)
        if let error = error {
            return AppleScriptOutcome(
                succeeded: false,
                errorNumber: error[NSAppleScript.errorNumber] as? Int,
                errorMessage: error[NSAppleScript.errorMessage] as? String
            )
        }
        return AppleScriptOutcome(succeeded: true, errorNumber: nil, errorMessage: nil)
    }

    /// Invoked on main thread when Finder Automation permission (-1743) is denied.
    var automationPermissionDeniedHandler: () -> Void = {
        SearchResultsViewController.presentAutomationPermissionAlert()
    }

    /// 上下文作用域租约：当面包屑弹出右键菜单时临时接管有效载荷，规避与主列表选区发生交叉错位
    var activeContextMenuPayload: [URL]?

    // MARK: - Inline Volume Banner
    let volumeBannerContainer = VolumeBannerView()
    /// 提示条高度：隐藏时为 0，展示时为 `VolumeBannerView.barHeight`
    var volumeBannerHeightConstraint: NSLayoutConstraint?
    private var currentVolumeBannerState: VolumeBannerState = .hidden

    var onVolumeBannerConfirmAll: (() -> Void)?
    /// 前往索引设置为卷选择更新方式
    var onVolumeBannerConfigure: (() -> Void)?
    /// 为横幅列出的卷直接选择「保持不自动更新」
    var onVolumeBannerChooseRescan: (([FfiVolumeStatus], FfiVolumeRescanSetting) -> Void)?
    /// 收起当前横幅；回传被收起的状态，便于按类别记录
    var onVolumeBannerDismiss: ((VolumeBannerState) -> Void)?

    // MARK: - Volume Scan Progress (Bottom Bar)
    let volumeScanPopoverModel = VolumeScanPopoverModel()
    private lazy var volumeScanPopover: NSPopover = {
        let popover = NSPopover()
        popover.behavior = .transient
        popover.contentViewController = NSHostingController(rootView: VolumeScanPopoverView(model: volumeScanPopoverModel))
        return popover
    }()
    var onCancelVolumeScan: ((FfiVolumeStatus) -> Void)? {
        get { volumeScanPopoverModel.onCancel }
        set { volumeScanPopoverModel.onCancel = newValue }
    }

    // MARK: - Empty State View
    enum EmptyState: Equatable {
        case noMatches
        case excluded(rule: String)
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

    var emptyState: EmptyState = .noMatches {
        didSet {
            if oldValue != emptyState { renderEmptyState() }
        }
    }
    var onManageIndexRules: (() -> Void)?
    var onSelectSyntaxExample: ((String) -> Void)?
    var onSelectRecentSearch: ((String) -> Void)?
    var onRemoveRecentSearch: ((String) -> Void)?
    var onClearRecentSearches: (() -> Void)?
    var onFocusSearchField: (() -> Void)?
    var onEnableMatchPath: (() -> Void)?
    var onEnableFuzzyMode: (() -> Void)?
    var onOpenFilterPopover: (() -> Void)?

    let emptyStateContainer = NSStackView()
    private let emptyIconBadge = EmptyIconBadgeView()
    var emptyIconImageView: NSImageView { emptyIconBadge.imageView }
    let emptyTitleLabel = NSTextField(labelWithString: "")
    let emptySubtitleLabel = NSTextField(wrappingLabelWithString: "")
    let emptyRuleRow = NSStackView()
    private let emptyRuleTagLabel = NSTextField(labelWithString: "")
    let emptyRuleNameLabel = NSTextField(labelWithString: "")
    private let emptyManageRulesButton = NSButton()

    let emptySyntaxSection = NSStackView()
    private let emptySyntaxSectionTitle = NSTextField(labelWithString: "")
    let emptySyntaxGrid = NSStackView()
    private(set) var syntaxTipButtons: [SyntaxTipCardView] = []

    let emptyRecentSection = NSStackView()
    private let emptyRecentDivider = NSBox()
    private let emptyRecentHeaderRow = NSStackView()
    private let emptyRecentTitleLabel = NSTextField(labelWithString: "")
    private let emptyClearRecentButton = InteractiveHintButton()
    private let emptyRecentChipsContainer = FlowWrapView()
    private(set) var recentSearchChips: [RecentSearchChipView] = []
    private var recentSearchQueries: [String] = []
    private static let maxEmptyStateRecentChips = 5

    let emptyNoMatchActionsGrid = NSStackView()
    private(set) var noMatchActionCards: [EmptyActionCardView] = []
    private var emptyContextQuery: String = ""
    private var isFuzzyModeActive: Bool = false
    private var isMatchPathModeActive: Bool = false

    private static let idleSyntaxExamples: [(example: String, descKey: String)] = [
        ("*.pdf", "search.empty.idle.tip.wildcard"),
        ("ext:pdf,docx", "search.empty.idle.tip.ext"),
        ("foo | bar", "search.empty.idle.tip.or"),
        ("size:>10m", "search.empty.idle.tip.size"),
        ("!node_modules", "search.empty.idle.tip.exclude"),
        ("in:Desktop", "search.empty.idle.tip.scope"),
    ]

    private static let idleSearchSymbolImage = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 22, weight: .regular))
    private static let noMatchSymbolImage = NSImage(systemSymbolName: "doc.text.magnifyingglass", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 22, weight: .regular))
    private static let excludedSymbolImage = NSImage(systemSymbolName: "folder.badge.minus", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 22, weight: .regular))
    private static let indexingSymbolImage = NSImage(systemSymbolName: "arrow.triangle.2.circlepath", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 22, weight: .regular))

    /// 首次结果集是否已写入；建库完成到默认列表返回之间结果仍为空，此时不能把空态当成「未找到匹配项」闪出来
    private var hasAppliedResults = false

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

    private func rebuildRecentSearchChips() {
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

    private static func truncatedEmptyQueryDisplay(_ query: String) -> String {
        let maxLen = 36
        guard query.count > maxLen else { return query }
        let head = query.prefix(17)
        let tail = query.suffix(18)
        return "\(head)…\(tail)"
    }

    private func renderEmptyState() {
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

    /// 主检索列表右键上下文菜单代理：成对维护 NSApp.servicesMenu 状态机
    private let tableMenuDelegate = BreadcrumbMenuDelegate()

    /// 时间与体积的展示串只取决于原始数值与当前语言，按原始值缓存以规避滚动时对每个进入视口的行重复格式化
    var dateTextCache: [TimeInterval: String] = [:]
    var sizeTextCache: [UInt64: String] = [:]

    static let dateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateFormat = "yyyy/M/d, HH:mm"
        return formatter
    }()

    static let sizeFormatter: ByteCountFormatter = {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .file
        return formatter
    }()

    /// 供主列表与紧凑悬浮搜索条共用的文件体积格式化入口，保持单位与精度一致
    static func formatCompactFileSize(_ size: UInt64) -> String {
        sizeFormatter.string(fromByteCount: Int64(size))
    }

    init() {
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
    }

    deinit {
        temporaryStatusWorkItem?.cancel()
        statusFeedbackCapsule.stopSpin()
        NotificationCenter.default.removeObserver(self)
    }

    override func loadView() {
        let containerView = NSView()
        containerView.wantsLayer = true

        tableScrollView.translatesAutoresizingMaskIntoConstraints = false
        tableScrollView.documentView = tableView
        tableScrollView.hasVerticalScroller = true
        tableScrollView.hasHorizontalScroller = false
        tableScrollView.autohidesScrollers = true
        tableScrollView.borderType = .noBorder
        tableScrollView.drawsBackground = true
        // 显式禁用自动内容边距推导，由 safeAreaLayoutGuide 约束精确控制视口边界，
        // 彻底杜绝 AppKit 默认滚动边距机制导致数据行向上穿越表头并渗透进标题栏工具区
        tableScrollView.automaticallyAdjustsContentInsets = false
        tableScrollView.contentInsets = NSEdgeInsetsZero
        containerView.addSubview(tableScrollView)

        separator.translatesAutoresizingMaskIntoConstraints = false
        separator.boxType = .separator
        containerView.addSubview(separator)

        bottomBar.translatesAutoresizingMaskIntoConstraints = false
        bottomBar.wantsLayer = true
        containerView.addSubview(bottomBar)

        setupBottomBar()

        setupEmptyState(in: containerView)

        setupVolumeBanner(in: containerView)
        let bannerHeight = volumeBannerContainer.heightAnchor.constraint(equalToConstant: 0)
        volumeBannerHeightConstraint = bannerHeight

        NSLayoutConstraint.activate([
            // 提示条嵌在安全区顶缘与结果列表之间，展开时把列表整体下推，不遮挡任何结果
            volumeBannerContainer.topAnchor.constraint(equalTo: containerView.safeAreaLayoutGuide.topAnchor),
            volumeBannerContainer.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            volumeBannerContainer.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            bannerHeight,

            tableScrollView.topAnchor.constraint(equalTo: volumeBannerContainer.bottomAnchor),
            tableScrollView.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            tableScrollView.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            tableScrollView.bottomAnchor.constraint(equalTo: separator.topAnchor),

            separator.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            separator.bottomAnchor.constraint(equalTo: bottomBar.topAnchor),

            bottomBar.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            bottomBar.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            bottomBar.bottomAnchor.constraint(equalTo: containerView.bottomAnchor),
            bottomBar.heightAnchor.constraint(equalToConstant: 28),

            emptyStateContainer.centerXAnchor.constraint(equalTo: tableScrollView.centerXAnchor),
            emptyStateContainer.centerYAnchor.constraint(equalTo: tableScrollView.centerYAnchor, constant: -12),
            emptyStateContainer.widthAnchor.constraint(lessThanOrEqualTo: tableScrollView.widthAnchor, constant: -56),
        ])

        self.view = containerView
        renderVolumeBanner(animated: false)
    }

    private func setupVolumeBanner(in containerView: NSView) {
        volumeBannerContainer.translatesAutoresizingMaskIntoConstraints = false
        volumeBannerContainer.isHidden = true
        volumeBannerContainer.onPrimary = { [weak self] in self?.volumeBannerPrimaryClicked() }
        volumeBannerContainer.onSecondary = { [weak self] in self?.volumeBannerSecondaryClicked() }
        volumeBannerContainer.onClose = { [weak self] in
            guard let self else { return }
            self.onVolumeBannerDismiss?(self.currentVolumeBannerState)
        }
        containerView.addSubview(volumeBannerContainer)
    }

    /// 更新顶部内嵌提示条；高度平滑展开/收起，绝不抢占搜索框焦点。
    func updateVolumeBanner(state: VolumeBannerState) {
        let visibilityChanged = (currentVolumeBannerState == .hidden) != (state == .hidden)
        currentVolumeBannerState = state
        renderVolumeBanner(animated: visibilityChanged)
    }

    private func renderVolumeBanner(animated: Bool) {
        let isVisible = currentVolumeBannerState != .hidden
        if isVisible {
            volumeBannerContainer.render(currentVolumeBannerState)
            volumeBannerContainer.isHidden = false
        }
        let targetHeight = isVisible ? VolumeBannerView.barHeight : 0

        let shouldAnimate = animated && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion && view.window != nil
        guard shouldAnimate else {
            volumeBannerHeightConstraint?.constant = targetHeight
            volumeBannerContainer.isHidden = !isVisible
            view.needsLayout = true
            return
        }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.18
            ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            self.volumeBannerHeightConstraint?.animator().constant = targetHeight
            self.view.layoutSubtreeIfNeeded()
        }, completionHandler: { [weak self] in
            guard let self, self.currentVolumeBannerState == .hidden else { return }
            self.volumeBannerContainer.isHidden = true
        })
    }

    private func volumeBannerPrimaryClicked() {
        switch currentVolumeBannerState {
        case .needsConfirmation:
            onVolumeBannerConfirmAll?()
        case .manualUpdate:
            onVolumeBannerConfigure?()
        case .hidden:
            break
        }
    }

    private func volumeBannerSecondaryClicked() {
        if case let .manualUpdate(volumes) = currentVolumeBannerState {
            onVolumeBannerChooseRescan?(volumes, .off)
        }
    }

    /// 底栏展示的卷扫描列表；没有卷在扫描时收起气泡
    func updateVolumeScanProgress(_ syncing: [FfiVolumeStatus]) {
        if volumeScanPopoverModel.volumes != syncing {
            volumeScanPopoverModel.volumes = syncing
        }
        statusLabel.toolTip = syncing.isEmpty ? nil : L("volume.scanProgress.tooltip")
        if syncing.isEmpty, volumeScanPopover.isShown {
            volumeScanPopover.performClose(nil)
        }
    }

    @objc private func statusLabelClicked() {
        guard !volumeScanPopoverModel.volumes.isEmpty else { return }
        if volumeScanPopover.isShown {
            volumeScanPopover.performClose(nil)
        } else {
            volumeScanPopover.show(relativeTo: statusLabel.bounds, of: statusLabel, preferredEdge: .maxY)
        }
    }

    private func setupEmptyState(in containerView: NSView) {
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

    private func updateClearRecentButtonTitle() {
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

    @objc private func manageIndexRulesClicked() {
        onManageIndexRules?()
    }

    @objc private func clearRecentSearchesClicked() {
        onClearRecentSearches?()
    }

    private func setupBottomBar() {
        pathBar.translatesAutoresizingMaskIntoConstraints = false
        pathBar.pathStyle = .standard
        pathBar.isEditable = false
        pathBar.actionDelegate = self
        pathBar.font = .systemFont(ofSize: 12)
        pathBar.backgroundColor = .clear
        pathBar.focusRingType = .none
        pathBar.refusesFirstResponder = true
        pathBar.target = self
        pathBar.action = #selector(pathBarClicked)
        pathBar.url = nil
        pathBar.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        pathBar.setContentHuggingPriority(.defaultLow, for: .horizontal)
        bottomBar.addSubview(pathBar)

        fdaHintButton.translatesAutoresizingMaskIntoConstraints = false
        fdaHintButton.isBordered = false
        fdaHintButton.bezelStyle = .inline
        fdaHintButton.setButtonType(.momentaryPushIn)
        fdaHintButton.focusRingType = .none
        fdaHintButton.refusesFirstResponder = true
        fdaHintButton.target = self
        fdaHintButton.action = #selector(fdaHintButtonClicked)
        fdaHintButton.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        fdaHintButton.setContentHuggingPriority(.defaultLow, for: .horizontal)
        fdaHintButton.isHidden = true
        updateFDAButtonContent()
        bottomBar.addSubview(fdaHintButton)

        multiSelectionSummaryLabel.translatesAutoresizingMaskIntoConstraints = false
        multiSelectionSummaryLabel.font = .systemFont(ofSize: 12)
        multiSelectionSummaryLabel.textColor = .secondaryLabelColor
        multiSelectionSummaryLabel.lineBreakMode = .byTruncatingTail
        multiSelectionSummaryLabel.maximumNumberOfLines = 1
        multiSelectionSummaryLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        multiSelectionSummaryLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)
        multiSelectionSummaryLabel.isHidden = true
        bottomBar.addSubview(multiSelectionSummaryLabel)

        bottomBar.addSubview(inlineProgressIndicator)

        statusLabel.translatesAutoresizingMaskIntoConstraints = false
        statusLabel.font = .systemFont(ofSize: 12)
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.alignment = .right
        statusLabel.setContentHuggingPriority(.defaultHigh, for: .horizontal)
        bottomBar.addSubview(statusLabel)
        // 有卷在扫描时点按底栏状态文字弹出逐卷进度与取消入口
        statusLabel.addGestureRecognizer(NSClickGestureRecognizer(target: self, action: #selector(statusLabelClicked)))

        rebuildContainer.translatesAutoresizingMaskIntoConstraints = false
        bottomBar.addSubview(rebuildContainer)

        rebuildButton.translatesAutoresizingMaskIntoConstraints = true
        rebuildButton.frame = NSRect(x: 0, y: 0, width: 20, height: 20)
        rebuildButton.wantsLayer = true
        rebuildButton.image = NSImage(systemSymbolName: "arrow.clockwise", accessibilityDescription: "Rebuild Index")
        rebuildButton.bezelStyle = .toolbar
        rebuildButton.isBordered = false
        rebuildButton.toolTip = L("search.rebuildIndex.tooltip")
        rebuildButton.contentTintColor = .secondaryLabelColor
        rebuildButton.target = self
        rebuildButton.action = #selector(rebuildButtonClicked)
        rebuildButton.isEnabled = false
        rebuildContainer.addSubview(rebuildButton)

        statusFeedbackCapsule.translatesAutoresizingMaskIntoConstraints = false
        statusFeedbackCapsule.isHidden = true
        statusFeedbackCapsule.alphaValue = 0.0
        statusFeedbackCapsule.onClick = { [weak self] in
            self?.rebuildButtonClicked()
        }
        bottomBar.addSubview(statusFeedbackCapsule)

        NSLayoutConstraint.activate([
            pathBar.leadingAnchor.constraint(equalTo: bottomBar.leadingAnchor, constant: 14),
            pathBar.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
            pathBar.trailingAnchor.constraint(lessThanOrEqualTo: inlineProgressIndicator.leadingAnchor, constant: -8),

            fdaHintButton.leadingAnchor.constraint(equalTo: bottomBar.leadingAnchor, constant: 14),
            fdaHintButton.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
            fdaHintButton.trailingAnchor.constraint(lessThanOrEqualTo: inlineProgressIndicator.leadingAnchor, constant: -8),

            multiSelectionSummaryLabel.leadingAnchor.constraint(equalTo: bottomBar.leadingAnchor, constant: 14),
            multiSelectionSummaryLabel.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
            multiSelectionSummaryLabel.trailingAnchor.constraint(lessThanOrEqualTo: inlineProgressIndicator.leadingAnchor, constant: -8),

            inlineProgressIndicator.trailingAnchor.constraint(equalTo: statusLabel.leadingAnchor, constant: -4),
            inlineProgressIndicator.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
            inlineProgressIndicator.widthAnchor.constraint(equalToConstant: 16),
            inlineProgressIndicator.heightAnchor.constraint(equalToConstant: 16),

            statusLabel.trailingAnchor.constraint(equalTo: rebuildContainer.leadingAnchor, constant: -4),
            statusLabel.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),

            rebuildContainer.trailingAnchor.constraint(equalTo: bottomBar.trailingAnchor, constant: -14),
            rebuildContainer.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
            rebuildContainer.widthAnchor.constraint(equalToConstant: 20),
            rebuildContainer.heightAnchor.constraint(equalToConstant: 20),

            statusFeedbackCapsule.trailingAnchor.constraint(equalTo: bottomBar.trailingAnchor, constant: -14),
            statusFeedbackCapsule.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
        ])

        updateBottomBarVisibility()
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        setupTableView()
        addTableColumns()
        setupContextMenu()

        // 语言切换经主分栏中介统一转发（SearchWindow → SearchMainSplitViewController），
        // 此处不再自行订阅，避免同一通知触发两次整表刷新
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(onTableDensityChanged(_:)),
            name: .tableDensityDidChange,
            object: nil
        )
    }

    private func setupTableView() {
        tableView.style = .fullWidth
        let initialFontSize = TableDensity.savedFontSize
        currentFontSize = initialFontSize
        fontCache = TableFontCache(fontSize: initialFontSize)
        currentIconSize = TableDensity.calculateIconSize(for: initialFontSize)
        tableView.rowHeight = TableDensity.calculateRowHeight(for: initialFontSize)
        tableView.intercellSpacing = NSSize(width: 0, height: 0)
        tableView.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        tableView.allowsColumnReordering = true
        tableView.allowsColumnResizing = true
        tableView.allowsMultipleSelection = true
        tableView.allowsColumnSelection = false
        tableView.autosaveTableColumns = true
        tableView.autosaveName = "SearchResultsTable"
        tableView.gridStyleMask = []
        tableView.selectionHighlightStyle = .regular
        tableView.usesAlternatingRowBackgroundColors = true
        tableView.setDraggingSourceOperationMask([.copy, .link], forLocal: false)
        tableView.dataSource = self
        tableView.delegate = self
        tableView.doubleAction = #selector(tableDoubleClicked)
        tableView.target = self
        tableView.onMoveUpAtTop = { [weak self] in
            self?.delegate?.searchResultsDidRequestFocusSearchField()
        }
    }

    private func addTableColumns() {
        let nameCol = NSTableColumn(identifier: .columnName)
        nameCol.title = L("search.col.name")
        nameCol.width = 280
        nameCol.minWidth = 140
        nameCol.sortDescriptorPrototype = NSSortDescriptor(
            key: "name",
            ascending: true,
            selector: #selector(NSString.localizedStandardCompare(_:))
        )
        tableView.addTableColumn(nameCol)

        let pathCol = NSTableColumn(identifier: .columnPath)
        pathCol.title = L("search.col.path")
        pathCol.width = 240
        pathCol.minWidth = 100
        pathCol.sortDescriptorPrototype = NSSortDescriptor(
            key: "path",
            ascending: true,
            selector: #selector(NSString.localizedStandardCompare(_:))
        )
        tableView.addTableColumn(pathCol)

        let modifiedCol = NSTableColumn(identifier: .columnModified)
        modifiedCol.title = L("search.col.dateModified")
        modifiedCol.width = 160
        modifiedCol.minWidth = TableDensity.calculateDateMinWidth(for: currentFontSize)
        modifiedCol.sortDescriptorPrototype = NSSortDescriptor(key: "modified", ascending: false)
        tableView.addTableColumn(modifiedCol)

        let createdCol = NSTableColumn(identifier: .columnCreated)
        createdCol.title = L("search.col.dateCreated")
        createdCol.width = 160
        createdCol.minWidth = TableDensity.calculateDateMinWidth(for: currentFontSize)
        createdCol.sortDescriptorPrototype = NSSortDescriptor(key: "created", ascending: false)
        tableView.addTableColumn(createdCol)

        let extensionCol = NSTableColumn(identifier: .columnExtension)
        extensionCol.title = L("search.col.extension")
        extensionCol.width = 80
        extensionCol.minWidth = 56
        extensionCol.sortDescriptorPrototype = NSSortDescriptor(key: "extension", ascending: true)
        tableView.addTableColumn(extensionCol)

        let sizeCol = NSTableColumn(identifier: .columnSize)
        sizeCol.title = L("search.col.size")
        sizeCol.width = 80
        sizeCol.minWidth = 50
        sizeCol.sortDescriptorPrototype = NSSortDescriptor(key: "size", ascending: false)
        tableView.addTableColumn(sizeCol)

        setupColumnHeaderMenu()
        applySavedColumnVisibility()
        updateColumnAlignments()
    }

    private func setupColumnHeaderMenu() {
        let headerView = tableView.headerView ?? NSTableHeaderView()
        if tableView.headerView == nil {
            tableView.headerView = headerView
        }
        savedHeaderView = headerView

        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.delegate = columnHeaderMenuDelegate
        columnHeaderMenuDelegate.onNeedsUpdate = { [weak self] targetMenu in
            self?.populateColumnHeaderMenu(targetMenu)
        }
        headerView.menu = menu
    }

    private func populateColumnHeaderMenu(_ menu: NSMenu) {
        menu.removeAllItems()
        for def in Self.canonicalColumnDefinitions {
            let item = NSMenuItem(
                title: L(def.titleKey),
                action: #selector(toggleColumnVisibilityFromMenu(_:)),
                keyEquivalent: ""
            )
            item.target = self
            item.representedObject = def.id.rawValue
            let isHidden = tableView.tableColumn(withIdentifier: def.id)?.isHidden ?? false
            item.state = isHidden ? .off : .on
            // 名称列锁定不可隐藏，确保结果列表始终具备可辨识主列
            item.isEnabled = (def.id != .columnName)
            menu.addItem(item)
        }
        menu.addItem(NSMenuItem.separator())
        let resetItem = NSMenuItem(
            title: L("search.col.resetDefault"),
            action: #selector(resetColumnsMenuClicked),
            keyEquivalent: ""
        )
        resetItem.target = self
        menu.addItem(resetItem)
    }

    @objc private func toggleColumnVisibilityFromMenu(_ sender: NSMenuItem) {
        guard let rawId = sender.representedObject as? String else { return }
        let identifier = NSUserInterfaceItemIdentifier(rawId)
        guard let col = tableView.tableColumn(withIdentifier: identifier) else { return }
        setColumnHidden(!col.isHidden, for: identifier)
    }

    @objc private func resetColumnsMenuClicked() {
        resetColumnsToDefault()
    }

    private func loadHiddenColumnIdentifiers() -> Set<NSUserInterfaceItemIdentifier> {
        guard let stored = UserDefaults.standard.stringArray(forKey: Self.hiddenColumnsDefaultsKey) else {
            return Self.defaultHiddenColumnIdentifiers
        }
        var hidden = Set(stored.map { NSUserInterfaceItemIdentifier($0) })
        hidden.remove(.columnName)
        return hidden
    }

    private func persistHiddenColumnIdentifiers() {
        let hiddenRaw = tableView.tableColumns
            .filter { $0.isHidden && $0.identifier != .columnName }
            .map { $0.identifier.rawValue }
            .sorted()
        UserDefaults.standard.set(hiddenRaw, forKey: Self.hiddenColumnsDefaultsKey)
    }

    private func applySavedColumnVisibility() {
        let hidden = loadHiddenColumnIdentifiers()
        for col in tableView.tableColumns {
            col.isHidden = (col.identifier != .columnName) && hidden.contains(col.identifier)
        }
    }

    private func clearSortDescriptorsProgrammatically() {
        isApplyingProgrammaticSort = true
        tableView.sortDescriptors = []
        isApplyingProgrammaticSort = false
    }

    private func reloadDataPreservingSelection(_ selection: IndexSet) {
        tableView.reloadData()
        guard !selection.isEmpty else { return }
        let valid = IndexSet(selection.filter { $0 >= 0 && $0 < results.count })
        if !valid.isEmpty && tableView.selectedRowIndexes != valid {
            tableView.selectRowIndexes(valid, byExtendingSelection: false)
        }
    }

    private func applyProgrammaticSort(_ sort: FfiSearchSort) {
        appliedServerSort = sort
        let targetDescriptors: [NSSortDescriptor]
        if let descriptor = Self.sortDescriptor(for: sort),
           let key = descriptor.key,
           tableView.tableColumns.contains(where: { !$0.isHidden && $0.sortDescriptorPrototype?.key == key }) {
            targetDescriptors = [descriptor]
        } else {
            targetDescriptors = []
        }
        if tableView.sortDescriptors != targetDescriptors {
            isApplyingProgrammaticSort = true
            tableView.sortDescriptors = targetDescriptors
            isApplyingProgrammaticSort = false
        }
    }

    /// 切换指定结果列表列的可见性，并同步持久化、清理失效排序与刷新末列对齐
    func setColumnHidden(_ hidden: Bool, for identifier: NSUserInterfaceItemIdentifier) {
        guard identifier != .columnName,
              let col = tableView.tableColumn(withIdentifier: identifier) else { return }
        let previousSelection = tableView.selectedRowIndexes
        col.isHidden = hidden
        var shouldNotifySortReset = false
        if hidden,
           let activeDescriptor = tableView.sortDescriptors.first,
           let activeSortKey = activeDescriptor.key,
           let colSortKey = col.sortDescriptorPrototype?.key,
           activeSortKey == colSortKey {
            let previousServerSort = Self.serverSort(forKey: activeSortKey, ascending: activeDescriptor.ascending)
            applyProgrammaticSort(defaultServerSort)
            shouldNotifySortReset = (previousServerSort != defaultServerSort)
        } else if !hidden,
                  tableView.sortDescriptors.isEmpty,
                  appliedServerSort != .relevance,
                  Self.sortDescriptor(for: appliedServerSort)?.key == col.sortDescriptorPrototype?.key {
            applyProgrammaticSort(appliedServerSort)
        }
        persistHiddenColumnIdentifiers()
        updateColumnAlignments()
        if shouldNotifySortReset {
            tableView.reloadData()
            delegate?.searchResultsDidChangeServerSort(defaultServerSort)
        } else {
            reloadDataPreservingSelection(previousSelection)
        }
    }

    /// 恢复结果列表默认列序、默认宽度与默认可见状态（显示名称/路径/修改日期/大小，隐藏创建日期/扩展名）
    func resetColumnsToDefault() {
        let previousSelection = tableView.selectedRowIndexes
        UserDefaults.standard.removeObject(forKey: Self.hiddenColumnsDefaultsKey)
        UserDefaults.standard.removeObject(forKey: "NSTableView Columns SearchResultsTable")
        for (targetIndex, def) in Self.canonicalColumnDefinitions.enumerated() {
            let currentIndex = tableView.column(withIdentifier: def.id)
            if currentIndex >= 0 && currentIndex != targetIndex {
                tableView.moveColumn(currentIndex, toColumn: targetIndex)
            }
            if let col = tableView.tableColumn(withIdentifier: def.id) {
                col.width = def.width
                col.isHidden = Self.defaultHiddenColumnIdentifiers.contains(def.id)
            }
        }
        var shouldNotifySortReset = false
        if let activeDescriptor = tableView.sortDescriptors.first,
           let activeSortKey = activeDescriptor.key,
           let hiddenDef = Self.canonicalColumnDefinitions.first(where: { $0.sortKey == activeSortKey }),
           Self.defaultHiddenColumnIdentifiers.contains(hiddenDef.id) {
            let previousServerSort = Self.serverSort(forKey: activeSortKey, ascending: activeDescriptor.ascending)
            applyProgrammaticSort(defaultServerSort)
            shouldNotifySortReset = (previousServerSort != defaultServerSort)
        } else if tableView.sortDescriptors.isEmpty,
                  appliedServerSort != .relevance {
            applyProgrammaticSort(appliedServerSort)
        }
        updateColumnAlignments()
        if shouldNotifySortReset {
            tableView.reloadData()
            delegate?.searchResultsDidChangeServerSort(defaultServerSort)
        } else {
            reloadDataPreservingSelection(previousSelection)
        }
    }

    /// 动态刷新列头与单元格文本对齐方式：
    /// 仅大小、修改日期与创建日期列在处于当前可见末列时采用右对齐以贴合视窗边界，处于非末列时统一左对齐保持纵向对齐线整洁；
    /// 名称、路径与扩展名列始终保持左对齐。
    public func updateColumnAlignments() {
        guard let lastVisibleCol = tableView.tableColumns.last(where: { !$0.isHidden }) else { return }
        for col in tableView.tableColumns {
            let isLastVisible = (col === lastVisibleCol)
            let alignment: NSTextAlignment
            switch col.identifier {
            case .columnSize, .columnModified, .columnCreated:
                alignment = isLastVisible ? .right : .left
            default:
                alignment = .left
            }
            if col.headerCell.alignment != alignment {
                col.headerCell.alignment = alignment
            }
        }
        tableView.headerView?.needsDisplay = true
    }

    @objc private func onTableDensityChanged(_ notification: Notification) {
        let newSize = notification.userInfo?["fontSize"] as? CGFloat ?? TableDensity.savedFontSize
        applyFontSize(newSize)
    }

    func applyFontSize(_ fontSize: CGFloat) {
        currentFontSize = fontSize
        fontCache = TableFontCache(fontSize: fontSize)
        currentIconSize = TableDensity.calculateIconSize(for: fontSize)
        tableView.rowHeight = TableDensity.calculateRowHeight(for: fontSize)

        let dateMinWidth = TableDensity.calculateDateMinWidth(for: fontSize)
        for id in [NSUserInterfaceItemIdentifier.columnModified, .columnCreated] {
            if let dateCol = tableView.tableColumns.first(where: { $0.identifier == id }) {
                dateCol.minWidth = dateMinWidth
            }
        }
        tableView.reloadData()
    }

    private func setupContextMenu() {
        let menu = NSMenu()
        menu.addLocalizedItem("search.ctx.open", action: #selector(openSelected), keyEquivalent: "\r")

        let openWithItem = NSMenuItem(title: L("search.ctx.openWith"), action: nil, keyEquivalent: "")
        let openWithSubmenu = NSMenu(title: L("search.ctx.openWith"))
        openWithSubmenu.delegate = openWithMenuDelegate
        openWithMenuDelegate.onNeedsUpdate = { [weak self] submenu in
            self?.populateOpenWithSubmenu(submenu)
        }
        openWithItem.submenu = openWithSubmenu
        menu.addItem(openWithItem)

        let qlItem = menu.addLocalizedItem("search.ctx.quickLook", action: #selector(quickLookSelected), keyEquivalent: " ")
        qlItem.keyEquivalentModifierMask = []
        let revealItem = menu.addLocalizedItem("search.ctx.revealInFinder", action: #selector(revealSelected), keyEquivalent: "r")
        revealItem.keyEquivalentModifierMask = [.command]
        menu.addLocalizedItem("search.ctx.filterByDirectory", action: #selector(filterByDirectorySelected), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.openInTerminal", action: #selector(openInTerminalSelected), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.getInfo", action: #selector(showInfoSelected), keyEquivalent: "i")
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.copyFile", action: #selector(copyFile), keyEquivalent: "c")
        let copyPathItem = menu.addLocalizedItem("search.ctx.copyPath", action: #selector(copyPath), keyEquivalent: "C")
        copyPathItem.keyEquivalentModifierMask = [.command, .option]
        let copyNameItem = menu.addLocalizedItem("search.ctx.copyName", action: #selector(copyName), keyEquivalent: "C")
        copyNameItem.keyEquivalentModifierMask = [.command, .shift]
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.excludeDirectory", action: #selector(excludeDirectorySelected), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.findLargeFilesInDirectory", action: #selector(findLargeFilesInDirectorySelected), keyEquivalent: "")
        menu.addItem(NSMenuItem.separator())
        let trashItem = menu.addLocalizedItem(
            "search.ctx.moveToTrash",
            action: #selector(moveToTrashSelected),
            keyEquivalent: String(format: "%c", NSDeleteCharacter)
        )
        trashItem.keyEquivalentModifierMask = [.command]

        let deleteImmediatelyItem = menu.addLocalizedItem(
            "search.ctx.deleteImmediately",
            action: #selector(deleteImmediatelySelected),
            keyEquivalent: String(format: "%c", NSDeleteCharacter)
        )
        deleteImmediatelyItem.keyEquivalentModifierMask = [.command, .option]
        menu.allowsContextMenuPlugIns = true
        menu.delegate = tableMenuDelegate
        tableMenuDelegate.onMenuWillOpen = { [weak self] m in
            self?.updateOpenWithItemAvailability(in: m)
        }
        tableView.menu = menu
    }

    // MARK: - Public API

    /// 当前选中的首个条目
    var selectedResult: FfiSearchResult? {
        let row = tableView.selectedRow
        guard row >= 0, row < results.count else { return nil }
        return results[row]
    }

    /// 当前选中的全部条目集合
    var selectedResults: [FfiSearchResult] {
        let indices = tableView.selectedRowIndexes.filter { $0 >= 0 && $0 < results.count }
        return indices.map { results[$0] }
    }

    /// 右键作用域当前生效的目标 URL：面包屑临时租约优先，其次回落到主列表选区
    var contextualURLs: [URL] {
        if let payload = activeContextMenuPayload, !payload.isEmpty { return payload }
        return selectedResults.map { URL(fileURLWithPath: $0.path) }
    }

    private static func normalizeOfflineCheckPath(_ path: String) -> String {
        let expanded = (path as NSString).expandingTildeInPath
        guard expanded.count > 1 else { return expanded }
        var trimmed = expanded
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        return trimmed
    }

    private static func offlineVolumeMountRoot(for path: String) -> String? {
        let components = (path as NSString).pathComponents.filter { $0 != "/" }
        guard components.count >= 2,
              components[0].caseInsensitiveCompare("Volumes") == .orderedSame,
              !components[1].isEmpty else {
            return nil
        }
        return "/Volumes/" + components[1]
    }

    private static func isPath(_ target: String, insideOrEqual root: String) -> Bool {
        if target.caseInsensitiveCompare(root) == .orderedSame {
            return true
        }
        return target.lowercased().hasPrefix(root.lowercased() + "/")
    }

    /// Returns whether a search result belongs to an offline volume without querying the filesystem.
    func isResultOffline(_ result: FfiSearchResult) -> Bool {
        if result.isOffline { return true }
        return isPathOfflineHandler?(result.path) ?? false
    }

    /// Returns whether a given path belongs to an offline volume without querying disk.
    /// Root ("/") and bare "/Volumes" are never treated as offline due to descendant results.
    func isPathOffline(_ path: String) -> Bool {
        let normalized = Self.normalizeOfflineCheckPath(path)
        if normalized.isEmpty || normalized == "/" || normalized.caseInsensitiveCompare("/Volumes") == .orderedSame {
            return false
        }
        if let handler = isPathOfflineHandler {
            return handler(normalized)
        }
        return results.contains { item in
            guard item.isOffline else { return false }
            let itemPath = Self.normalizeOfflineCheckPath(item.path)
            if Self.isPath(normalized, insideOrEqual: itemPath) {
                return true
            }
            if let mountRoot = Self.offlineVolumeMountRoot(for: itemPath),
               Self.isPath(normalized, insideOrEqual: mountRoot) {
                return true
            }
            return false
        }
    }

    /// Returns true when `items` is non-empty and all selected items are online; otherwise shows status notice.
    func requireAllOnline(_ items: [FfiSearchResult]) -> Bool {
        guard !items.isEmpty else { return false }
        if items.contains(where: { isResultOffline($0) }) {
            showBlockedActionFeedback()
            return false
        }
        return true
    }

    /// Returns true when every active contextual target (breadcrumb URL or table selection) is online.
    var areAllContextualTargetsOnline: Bool {
        if let payload = activeContextMenuPayload, !payload.isEmpty {
            if pathBar.isOfflinePathMode { return false }
            return !payload.contains { isPathOffline($0.path) }
        }
        let selected = selectedResults
        guard !selected.isEmpty else { return false }
        return !selected.contains { isResultOffline($0) }
    }

    /// Re-render visible table cells and breadcrumb bar after volume status changes without clearing selection.
    func refreshOfflineStates() {
        let selected = tableView.selectedRowIndexes
        tableView.reloadData()
        if !selected.isEmpty {
            let valid = IndexSet(selected.filter { $0 >= 0 && $0 < results.count })
            if !valid.isEmpty {
                tableView.selectRowIndexes(valid, byExtendingSelection: false)
            }
        }
        hasRenderedBottomPath = false
        updateBottomPath(for: selectedResult)
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().reloadData()
        }
    }

    /// 更新并渲染检索结果集合
    func displayResults(
        _ results: [FfiSearchResult],
        preserveSelection: Bool,
        autoSelectFirstRow: Bool = false,
        preserveSortDescriptors: Bool = false,
        skipLocalSort: Bool = false,
        activeServerSort: FfiSearchSort? = nil
    ) {
        let previousPath = preserveSelection ? selectedResult?.path : nil
        self.results = results
        hasAppliedResults = true
        // 图标按类型稳定复用，跨检索保留；展示串缓存随结果集更替释放，避免无限增长
        dateTextCache.removeAll()
        sizeTextCache.removeAll()

        if let activeServerSort {
            applyProgrammaticSort(activeServerSort)
        } else if !preserveSelection && !preserveSortDescriptors {
            appliedServerSort = .relevance
            clearSortDescriptorsProgrammatically()
        } else if let descriptor = tableView.sortDescriptors.first, let key = descriptor.key {
            let activeIsServerSort = Self.serverSort(forKey: key, ascending: descriptor.ascending) != nil
            if !(skipLocalSort && activeIsServerSort) {
                sortResults(by: key, ascending: descriptor.ascending)
            }
        }

        // 高频击键刷新直接整表重绘，规避每次按键触发 150ms 离屏图层淡入合成与视觉残影
        tableView.reloadData()

        if let previousPath,
           let matchIndex = self.results.firstIndex(where: { $0.path == previousPath }) {
            tableView.selectRowIndexes(IndexSet(integer: matchIndex), byExtendingSelection: false)
            tableView.scrollRowToVisible(matchIndex)
        } else if !preserveSelection && autoSelectFirstRow && !self.results.isEmpty {
            // 活跃检索自动预选首行，便于用户直接按 Return 打开最佳匹配项并实时预览底栏路径，不抢占搜索框焦点
            tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
            tableView.scrollRowToVisible(0)
        } else {
            tableView.deselectAll(nil)
        }
        renderEmptyState()
        notifySelectionChanged()
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().reloadData()
        }
    }

    /// 选中首行并滚动至可见视野
    func selectFirstRow() {
        guard !results.isEmpty else { return }
        tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        tableView.scrollRowToVisible(0)
        notifySelectionChanged()
    }

    /// 激活检索结果列表键盘焦点，并根据指定行号或已有选区联动可视区域与状态反馈
    @discardableResult
    func focusResults(row: Int? = nil) -> Bool {
        guard !results.isEmpty else { return false }
        let targetRow: Int
        if let row = row, row >= 0 && row < results.count {
            targetRow = row
        } else if tableView.selectedRow >= 0 && tableView.selectedRow < results.count {
            targetRow = tableView.selectedRow
        } else {
            targetRow = 0
        }
        tableView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
        tableView.scrollRowToVisible(targetRow)
        notifySelectionChanged()
        view.window?.makeFirstResponder(tableView)
        return true
    }

    // MARK: - Bottom Bar Interface

    /// 直接依据已选中的检索条目 O(1) 更新底栏文件路径展示，消除结果集线性扫描
    func updateBottomPath(for result: FfiSearchResult?) {
        guard let result else {
            applyBottomPath(path: nil, isDir: false, fileExtension: nil, isOffline: false)
            return
        }
        applyBottomPath(
            path: result.path,
            isDir: result.isDir,
            fileExtension: result.extension,
            isOffline: isResultOffline(result)
        )
    }

    /// 更新底栏文件路径展示并协同控制与权限提示的互斥显隐
    func updateBottomPath(with path: String?) {
        guard let path else {
            applyBottomPath(path: nil, isDir: false, fileExtension: nil, isOffline: false)
            return
        }
        let matched = results.first(where: { $0.path == path })
        let isTargetOffline = matched.map { isResultOffline($0) } ?? isPathOffline(path)
        let isTargetDir = matched?.isDir ?? false
        applyBottomPath(
            path: path,
            isDir: isTargetDir,
            fileExtension: matched?.extension,
            isOffline: isTargetOffline
        )
    }

    private func applyBottomPath(path: String?, isDir: Bool, fileExtension: String?, isOffline: Bool) {
        if hasRenderedBottomPath,
           lastRenderedBottomPath == path,
           lastRenderedBottomOffline == isOffline {
            updateBottomBarVisibility()
            return
        }
        hasRenderedBottomPath = true
        lastRenderedBottomPath = path
        lastRenderedBottomOffline = isOffline

        if let path, isOffline {
            // 离线面包屑纯内存构建，绝不向 NSPathControl 写入 url 触发挂死挂载点 stat；
            // 图标使用系统 UTType 全彩图标并配合柔和降透明态，视觉与原生访达路径栏保持统一。
            applyOfflinePathItems(for: path, isDir: isDir, fileExtension: fileExtension)
            pathBar.alphaValue = 0.68
        } else {
            pathBar.clearOfflineState()
            if path == nil {
                pathBar.pathItems = []
            }
            pathBar.url = path.map { URL(fileURLWithPath: $0) }
            pathBar.alphaValue = 1.0
        }
        pathBar.toolTip = path
        updateBottomBarVisibility()
    }

    private static let bootVolumeDisplayName: String = {
        let name = FileManager.default.displayName(atPath: "/")
        return name.isEmpty ? "/" : name
    }()

    private func applyOfflinePathItems(for path: String, isDir isTargetDir: Bool, fileExtension: String?) {
        let folderIcon = nonBlockingTypeIcon(for: "", isDir: true)
        let volumeIcon = nonBlockingVolumeIcon()
        let components = (path as NSString).pathComponents.filter { $0 != "/" }
        var items: [NSPathControlItem] = []
        var urls: [URL] = []

        // `/Volumes/<卷名>/...` 与 macOS 访达路径栏保持一致：直接以卷名与磁盘图标起头，省去生硬的 `/ > Volumes >` 前缀
        let startIndex: Int
        var current: String
        if components.count >= 2 && components[0].caseInsensitiveCompare("Volumes") == .orderedSame {
            let volumeName = components[1]
            let volumePath = "/\(components[0])/\(volumeName)"
            let volumeItem = NSPathControlItem()
            volumeItem.title = volumeName
            volumeItem.image = volumeIcon
            items.append(volumeItem)
            urls.append(URL(fileURLWithPath: volumePath, isDirectory: true))
            startIndex = 2
            current = volumePath
        } else {
            let rootItem = NSPathControlItem()
            rootItem.title = Self.bootVolumeDisplayName
            rootItem.image = volumeIcon
            items.append(rootItem)
            urls.append(URL(fileURLWithPath: "/", isDirectory: true))
            startIndex = 0
            current = ""
        }

        if startIndex < components.count {
            for idx in startIndex..<components.count {
                let component = components[idx]
                current += "/" + component
                let isLast = idx == components.count - 1
                let itemIsDir = isLast ? isTargetDir : true
                let item = NSPathControlItem()
                item.title = component
                if itemIsDir {
                    item.image = (isLast && (Self.needsCustomBundleIcon(path: current) || Self.isPackageBundle(path: current)))
                        ? nonBlockingTypeIcon(for: current, isDir: true, fileExtension: fileExtension)
                        : folderIcon
                } else {
                    item.image = nonBlockingTypeIcon(
                        for: current,
                        isDir: false,
                        fileExtension: isLast ? fileExtension : nil
                    )
                }
                items.append(item)
                urls.append(URL(fileURLWithPath: current, isDirectory: itemIsDir))
            }
        }

        pathBar.setOfflineItems(items, urls: urls)
    }

    /// 更新当前完全磁盘访问权限状态并刷新底栏互斥展示
    func updateFDAStatus(hasFDA: Bool) {
        guard self.hasFullDiskAccess != hasFDA else { return }
        self.hasFullDiskAccess = hasFDA
        updateBottomBarVisibility()
    }

    /// 根据当前多选状态、文件路径选中状态与完全磁盘访问权限协同控制底栏左侧区域互斥显隐
    private func updateBottomBarVisibility() {
        let showMultiSummary = !multiSelectionSummaryLabel.stringValue.isEmpty
        if showMultiSummary {
            multiSelectionSummaryLabel.isHidden = false
            pathBar.isHidden = true
            fdaHintButton.isHidden = true
            return
        }
        multiSelectionSummaryLabel.isHidden = true
        // 路径展示优先级高于权限提示：有选中路径时始终让位给路径
        let hasBreadcrumb = pathBar.url != nil || !pathBar.pathItems.isEmpty
        let showFDAHint = !hasBreadcrumb && !hasFullDiskAccess
        pathBar.isHidden = showFDAHint
        fdaHintButton.isHidden = !showFDAHint
    }

    /// 多选（>= 2 项）时在底栏左侧汇总条目数量与文件累计体积；单选或无选区时清零并让位给路径栏
    func updateMultiSelectionSummary() {
        let selected = selectedResults
        guard selected.count > 1 else {
            multiSelectionSummaryLabel.stringValue = ""
            multiSelectionSummaryLabel.toolTip = nil
            updateBottomBarVisibility()
            return
        }

        let fileCount = selected.lazy.filter { !$0.isDir }.count
        let folderCount = selected.count - fileCount
        let totalBytes = selected.reduce(Int64(0)) { acc, item in
            guard !item.isDir else { return acc }
            let clamped = item.size > UInt64(Int64.max) ? Int64.max : Int64(item.size)
            return acc > Int64.max - clamped ? Int64.max : acc + clamped
        }
        let formattedSize = Self.sizeFormatter.string(fromByteCount: totalBytes)

        if fileCount == 0 {
            multiSelectionSummaryLabel.stringValue = String(format: L("search.selection.foldersOnly"), selected.count)
            multiSelectionSummaryLabel.toolTip = nil
        } else if folderCount > 0 {
            multiSelectionSummaryLabel.stringValue = String(
                format: L("search.selection.summaryWithFolders"),
                selected.count,
                formattedSize
            )
            multiSelectionSummaryLabel.toolTip = String(
                format: L("search.selection.summaryWithFoldersTooltip"),
                selected.count,
                folderCount
            )
        } else {
            multiSelectionSummaryLabel.stringValue = String(
                format: L("search.selection.summary"),
                selected.count,
                formattedSize
            )
            multiSelectionSummaryLabel.toolTip = nil
        }
        updateBottomBarVisibility()
    }

    /// 更新底栏状态统计文本（权威持久状态驱动，若正在展示临时状态则仅静默暂存最新进度）
    func updateStatusText(_ text: String) {
        persistedStatusText = text
        if !isShowingTemporaryStatus {
            statusLabel.stringValue = text
            statusLabel.textColor = .secondaryLabelColor
        }
    }

    /// 取消临时状态展示并立即恢复最新持久状态
    func cancelTemporaryStatus() {
        temporaryStatusWorkItem?.cancel()
        temporaryStatusWorkItem = nil
        isShowingTemporaryStatus = false
        statusFeedbackCapsule.stopSpin()
        statusFeedbackCapsule.isHidden = true
        statusFeedbackCapsule.alphaValue = 0.0
        statusLabel.alphaValue = 1.0
        rebuildContainer.alphaValue = 1.0
        statusLabel.stringValue = persistedStatusText
        statusLabel.textColor = .secondaryLabelColor
    }

    /// Display a brief non-blocking notice in the status bar when an offline or disallowed
    /// filesystem operation is blocked, then automatically restore persisted status.
    func showBlockedActionFeedback(_ message: String? = nil) {
        let displayMessage = message ?? L("search.offline.actionBlocked")
        isShowingTemporaryStatus = true
        statusFeedbackCapsule.stopSpin()
        statusFeedbackCapsule.isHidden = true
        statusFeedbackCapsule.alphaValue = 0.0
        statusLabel.alphaValue = 1.0
        rebuildContainer.alphaValue = 1.0
        statusLabel.stringValue = displayMessage
        statusLabel.textColor = .systemOrange

        temporaryStatusWorkItem?.cancel()
        let workItem = DispatchWorkItem { [weak self] in
            self?.cancelTemporaryStatus()
        }
        temporaryStatusWorkItem = workItem
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.5, execute: workItem)
    }

    /// 当后台正在增量索引或扫描时，点击刷新按钮触发的状态栏微反馈
    func notifyBackgroundIndexingActive() {
        // 1. 同步底层无障碍与持久语义状态
        statusLabel.stringValue = L("search.backgroundRefresh")
        statusLabel.textColor = .controlAccentColor

        // 2. 配置轻量微气泡与持续旋转微动效
        isShowingTemporaryStatus = true
        statusFeedbackCapsule.label.stringValue = L("search.backgroundRefresh")
        statusFeedbackCapsule.isHidden = false
        statusFeedbackCapsule.startSpin()
        statusFeedbackCapsule.pulse()

        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.18
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            statusLabel.animator().alphaValue = 0.0
            rebuildContainer.animator().alphaValue = 0.0
            statusFeedbackCapsule.animator().alphaValue = 1.0
        }

        // 3. 取消前序计时器并重新调度 2.0 秒平滑恢复
        temporaryStatusWorkItem?.cancel()
        let workItem = DispatchWorkItem { [weak self] in
            guard let self = self else { return }
            self.isShowingTemporaryStatus = false
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.22
                ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                self.statusFeedbackCapsule.animator().alphaValue = 0.0
                self.statusLabel.animator().alphaValue = 1.0
                self.rebuildContainer.animator().alphaValue = 1.0
            }, completionHandler: {
                self.statusFeedbackCapsule.isHidden = true
                self.statusFeedbackCapsule.stopSpin()
            })
            self.statusLabel.stringValue = self.persistedStatusText
            self.statusLabel.textColor = .secondaryLabelColor
            self.temporaryStatusWorkItem = nil
        }
        temporaryStatusWorkItem = workItem
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0, execute: workItem)
    }

    /// 控制底栏内联进度指示器显隐与动画
    func setInlineProgressVisible(_ visible: Bool) {
        inlineProgressIndicator.isHidden = !visible
        if visible {
            inlineProgressIndicator.startAnimation(nil)
        } else {
            inlineProgressIndicator.stopAnimation(nil)
        }
    }

    /// 控制索引重建按钮交互可用性
    func setRebuildEnabled(_ enabled: Bool) {
        rebuildButton.isEnabled = enabled
    }

    /// 控制索引重建按钮旋转微动效
    func setRebuildSpinning(_ spinning: Bool) {
        if spinning {
            cancelTemporaryStatus()
            startRebuildButtonAnimation()
        } else {
            stopRebuildButtonAnimation()
        }
    }

    // MARK: - Notifications

    @objc func onLanguageChanged() {
        for def in Self.canonicalColumnDefinitions {
            tableView.tableColumn(withIdentifier: def.id)?.title = L(def.titleKey)
        }
        tableView.headerView?.needsDisplay = true
        tableView.menu?.refreshLocalizedTitles()
        // 格式化结果与应用本地化显示名随语言环境变化，缓存需整体失效
        dateTextCache.removeAll()
        sizeTextCache.removeAll()
        openWithAppNameCache.removeAll()
        tableView.reloadData()
        rebuildButton.toolTip = L("search.rebuildIndex.tooltip")
        rebuildButton.setAccessibilityLabel(L("search.rebuildIndex"))
        if isShowingTemporaryStatus {
            statusLabel.stringValue = L("search.backgroundRefresh")
            statusFeedbackCapsule.label.stringValue = L("search.backgroundRefresh")
        }
        renderEmptyState()
        renderVolumeBanner(animated: false)
        updateFDAButtonContent()
        updateMultiSelectionSummary()
    }

    // MARK: - Bottom Bar Actions & Animation

    @objc private func fdaHintButtonClicked() {
        onOpenFDAGuide?()
    }

    private func updateFDAButtonContent() {
        let font = NSFont.systemFont(ofSize: 11.5, weight: .regular)
        let config = NSImage.SymbolConfiguration(pointSize: 11, weight: .medium)
            .applying(.init(paletteColors: [.systemOrange]))
        let image = NSImage(systemSymbolName: "exclamationmark.triangle.fill", accessibilityDescription: nil)?
            .withSymbolConfiguration(config)

        fdaHintButton.image = image
        fdaHintButton.imagePosition = .imageLeading
        fdaHintButton.imageHugsTitle = true

        let paragraphStyle = NSMutableParagraphStyle()
        paragraphStyle.lineBreakMode = .byTruncatingTail

        let attributedTitle = NSAttributedString(
            string: " " + L("fda.restrictedHint"),
            attributes: [
                .font: font,
                .foregroundColor: NSColor.secondaryLabelColor,
                .paragraphStyle: paragraphStyle,
            ]
        )
        fdaHintButton.attributedTitle = attributedTitle
    }

    @objc private func pathBarClicked() {
        guard !pathBar.isOfflinePathMode else {
            showBlockedActionFeedback()
            return
        }
        if let url = pathBar.clickedPathItem?.url ?? pathBar.url {
            guard !isPathOffline(url.path) else {
                showBlockedActionFeedback()
                return
            }
            delegate?.searchResultsDidConsumeResult()
            revealFilesHandler([url])
        }
    }

    @objc private func rebuildButtonClicked() {
        delegate?.searchResultsDidRequestRebuild()
    }

    private func startRebuildButtonAnimation() {
        rebuildButton.layer?.addInfiniteSpin()
    }

    private func stopRebuildButtonAnimation() {
        guard let layer = rebuildButton.layer else { return }
        layer.removeAnimation(forKey: "spin")
        layer.removeAnimation(forKey: "stopSpin")
        layer.transform = CATransform3DIdentity
        rebuildButton.contentTintColor = .secondaryLabelColor
    }

}
