import Cocoa
import UniformTypeIdentifiers
import Quartz
import SwiftUI


// MARK: - Notification & Density Model

extension Notification.Name {
    static let tableDensityDidChange = Notification.Name("LokiiTableDensityDidChange")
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
    /// 请求聚焦指定目录作为下区目录树新根回调
    func searchResultsDidRequestFocusDirectory(path: String)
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
    func searchResultsDidRequestFocusDirectory(path: String) {}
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
    let loadMoreButton: NSButton = {
        let button = NSButton()
        button.bezelStyle = .rounded
        button.controlSize = .small
        button.setButtonType(.momentaryPushIn)
        button.font = SonomaStyle.small(.medium)
        return button
    }()
    var loadMoreLeadingConstraint: NSLayoutConstraint?
    var loadMoreTrailingConstraint: NSLayoutConstraint?
    var loadMoreWidthConstraint: NSLayoutConstraint?
    var loadMoreHasMore: Bool = false
    var loadMoreNextStepDelta: UInt64? = nil
    var loadMoreCap: UInt64 = SearchPaginationPolicy.maxResultsCap
    var loadMoreIsLoading: Bool = false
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
    var hasFullDiskAccess: Bool = true
    /// 完全磁盘访问受限指引点击回调
    var onOpenFDAGuide: (() -> Void)?

    enum TemporaryStatusKind: Equatable {
        case none
        case backgroundIndexing
        case blockedAction
        case reconnecting(volumeName: String?)
    }

    // MARK: - Status Bar State & Temporary Feedback
    /// 权威持久状态文本（由业务层或后台进度广播实时驱动）
    var persistedStatusText: String = ""
    /// 当前临时状态反馈类型，避免重连进度被重建/切语言/后台刷新动画误覆盖
    var temporaryStatusKind: TemporaryStatusKind = .none
    var isShowingTemporaryStatus: Bool { temporaryStatusKind != .none }
    var temporaryStatusGeneration: UInt64 = 0
    /// 临时状态自动恢复任务
    var temporaryStatusWorkItem: DispatchWorkItem?

    var results: [FfiSearchResult] = []
    /// 共享的文件类型图标与自定义应用包图标缓存（与浮窗复用同一实例）
    let iconResolver = FileIconResolver.shared
    var openWithAppNameCache: [String: String] = [:]
    let openWithAppIconCache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 128
        return cache
    }()
    let openWithMenuDelegate = OpenWithMenuDelegate()
    /// 表头右键列显隐菜单代理（展开时动态刷新勾选态与当前语言标题）
    let columnHeaderMenuDelegate = OpenWithMenuDelegate()
    /// 强持有主表头视图，便于空态隐藏表头后无损恢复列头与右键列显隐菜单
    var savedHeaderView: NSTableHeaderView?

    static let hiddenColumnsDefaultsKey = "LokiiHiddenResultColumns"
    static let defaultHiddenColumnIdentifiers: Set<NSUserInterfaceItemIdentifier> = [
        .columnCreated,
        .columnExtension,
    ]
    static let canonicalColumnDefinitions: [(id: NSUserInterfaceItemIdentifier, titleKey: String, width: CGFloat, sortKey: String)] = [
        (.columnName, "search.col.name", 280, "name"),
        (.columnPath, "search.col.path", 240, "path"),
        (.columnModified, "search.col.dateModified", 160, "modified"),
        (.columnCreated, "search.col.dateCreated", 160, "created"),
        (.columnExtension, "search.col.extension", 80, "extension"),
        (.columnSize, "search.col.size", 80, "size"),
    ]

    var lastReportedPath: String?
    var lastReportedOffline: Bool?
    var lastRenderedBottomPath: String?
    var lastRenderedBottomOffline: Bool = false
    var hasRenderedBottomPath: Bool = false
    var currentFontSize: CGFloat = CGFloat(TableDensity.defaultFontSize)
    var fontCache = TableFontCache(fontSize: CGFloat(TableDensity.defaultFontSize))
    var currentIconSize: CGFloat = TableDensity.calculateIconSize(for: CGFloat(TableDensity.defaultFontSize))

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

    /// In-memory predicate indicating whether an offline path belongs to a network volume with a saved mount URL.
    var canReconnectOfflinePathHandler: ((String) -> Bool)?

    /// Invoked when the user triggers Open or Reveal on a single offline item to reconnect or explain why it is unavailable.
    var onRequestReconnectOfflineAction: ((FfiSearchResult, OfflineReconnectAction) -> Void)?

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

    static var isPresentingAutomationAlert = false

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
    var currentVolumeBannerState: VolumeBannerState = .hidden

    // MARK: - Inline Scope Bar
    let scopeBarView = SearchScopeBarView()
    /// 范围条高度：未受限时为 0，展开时为 `SearchScopeBarView.barHeight`
    var scopeBarHeightConstraint: NSLayoutConstraint?

    var onVolumeBannerConfirmAll: (() -> Void)?
    /// 前往索引设置为卷选择更新方式
    var onVolumeBannerConfigure: (() -> Void)?
    /// 为横幅列出的卷直接选择「保持不自动更新」
    var onVolumeBannerChooseRescan: (([FfiVolumeStatus], FfiVolumeRescanSetting) -> Void)?
    /// 收起当前横幅；回传被收起的状态，便于按类别记录
    var onVolumeBannerDismiss: ((VolumeBannerState) -> Void)?

    // MARK: - Volume Scan Progress (Bottom Bar)
    let volumeScanPopoverModel = VolumeScanPopoverModel()
    lazy var volumeScanPopover: NSPopover = {
        let popover = NSPopover()
        popover.behavior = .transient
        popover.contentViewController = NSHostingController(rootView: VolumeScanPopoverView(model: volumeScanPopoverModel))
        return popover
    }()
    var onCancelVolumeScan: ((FfiVolumeStatus) -> Void)? {
        get { volumeScanPopoverModel.onCancel }
        set { volumeScanPopoverModel.onCancel = newValue }
    }


    static func formatCompactFileSize(_ size: UInt64) -> String {
        sizeFormatter.string(fromByteCount: Int64(size))
    }

    init() {
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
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
    var onSelectVolumeScope: ((IdleVolumeChipItem) -> Void)?
    var onRequestLoadMore: (() -> Void)?
    var onBrowseScopedRecent: (() -> Void)?
    var onSwitchToAllLocations: (() -> Void)?
    var onEnableMatchPath: (() -> Void)?
    var onEnableFuzzyMode: (() -> Void)?
    var onOpenFilterPopover: (() -> Void)?

    let emptyStateScrollView = EmptyStateScrollView()
    let emptyStateContainer = NSStackView()
    let emptyIconBadge = EmptyIconBadgeView()
    var emptyIconImageView: NSImageView { emptyIconBadge.imageView }
    let emptyTitleLabel = NSTextField(labelWithString: "")
    let emptySubtitleLabel = NSTextField(wrappingLabelWithString: "")
    let emptyRuleRow = NSStackView()
    let emptyRuleTagLabel = NSTextField(labelWithString: "")
    let emptyRuleNameLabel = NSTextField(labelWithString: "")
    let emptyManageRulesButton = NSButton()

    let emptySyntaxSection = NSStackView()
    let emptySyntaxSectionTitle = NSTextField(labelWithString: "")
    let emptySyntaxGrid = NSStackView()
    var syntaxTipButtons: [SyntaxTipCardView] = []

    let emptyRecentSection = NSStackView()
    let emptyRecentDivider = NSBox()
    let emptyRecentHeaderRow = NSStackView()
    let emptyRecentTitleLabel = NSTextField(labelWithString: "")
    let emptyClearRecentButton = InteractiveHintButton()
    let emptyRecentChipsContainer = FlowWrapView()
    var recentSearchChips: [RecentSearchChipView] = []
    var recentSearchQueries: [String] = []
    static let maxEmptyStateRecentChips = 5

    let emptyVolumesSection = NSStackView()
    let emptyVolumesDivider = NSBox()
    let emptyVolumesHeaderRow = NSStackView()
    let emptyVolumesTitleLabel = NSTextField(labelWithString: "")
    let emptyManageVolumesButton = InteractiveHintButton()
    let emptyVolumesChipsContainer = FlowWrapView()
    var idleVolumeChips: [IdleVolumeChipView] = []
    var trackedVolumeStatuses: [FfiVolumeStatus] = []

    let emptyNoMatchActionsGrid = NSStackView()
    var noMatchActionCards: [EmptyActionCardView] = []
    let emptyScopedButtonsRow = NSStackView()
    let emptyScopedBrowseRecentButton = NSButton()
    let emptyScopedAllLocationsButton = NSButton()
    let emptyNoMatchScopeRow = NSStackView()
    let emptyNoMatchAllLocationsButton = NSButton()
    var emptyScopeName: String? = nil
    var emptyHasInlineScope: Bool = false
    var unindexedExternalVolumes: [MountedVolumeEntry] = []
    var emptyContextQuery: String = ""
    var isFuzzyModeActive: Bool = false
    var isMatchPathModeActive: Bool = false

    static let idleSyntaxExamples: [(example: String, descKey: String)] = [
        ("*.pdf", "search.empty.idle.tip.wildcard"),
        ("ext:pdf,docx", "search.empty.idle.tip.ext"),
        ("foo | bar", "search.empty.idle.tip.or"),
        ("size:>10m", "search.empty.idle.tip.size"),
        ("!node_modules", "search.empty.idle.tip.exclude"),
        ("in:Desktop", "search.empty.idle.tip.scope"),
    ]

    static let idleSearchSymbolImage = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 34, weight: .light))
    static let noMatchSymbolImage = NSImage(systemSymbolName: "doc.text.magnifyingglass", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 34, weight: .light))
    static let excludedSymbolImage = NSImage(systemSymbolName: "folder.badge.minus", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 34, weight: .light))
    static let indexingSymbolImage = NSImage(systemSymbolName: "arrow.triangle.2.circlepath", accessibilityDescription: nil)?
        .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 34, weight: .light))

    /// 首次结果集是否已写入；建库完成到默认列表返回之间结果仍为空，此时不能把空态当成「未找到匹配项」闪出来
    var hasAppliedResults = false


    /// 主检索列表右键上下文菜单代理：成对维护 NSApp.servicesMenu 状态机
    let tableMenuDelegate = BreadcrumbMenuDelegate()

    /// 时间与体积的展示串只取决于原始数值与当前语言，按原始值缓存以规避滚动时对每个进入视口的行重复格式化
    var dateTextCache: [TimeInterval: String] = [:]
    var sizeTextCache: [UInt64: String] = [:]

    static let dateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateStyle = .medium
        formatter.timeStyle = .short
        return formatter
    }()

    static let sizeFormatter: ByteCountFormatter = {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .file
        return formatter
    }()

    /// 供主列表与紧凑悬浮搜索条共用的文件体积格式化入口，保持单位与精度一致
    deinit {
        temporaryStatusWorkItem?.cancel()
        statusFeedbackCapsule.stopSpin()
        NotificationCenter.default.removeObserver(self)
    }

    override func viewDidLayout() {
        super.viewDidLayout()
        // 首次布局后 autosave 可能恢复旧版过大列宽，这里按内容上限重新钳制固定列并重排弹性列。
        _ = clampFixedColumnWidths()
        if !tableView.tableColumns.isEmpty {
            tableView.tile()
        }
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

        scopeBarView.translatesAutoresizingMaskIntoConstraints = false
        scopeBarView.isHidden = true
        containerView.addSubview(scopeBarView)
        let scopeHeight = scopeBarView.heightAnchor.constraint(equalToConstant: 0)
        scopeBarHeightConstraint = scopeHeight

        NSLayoutConstraint.activate([
            // 提示条与范围条依次嵌在安全区顶缘与结果列表之间，展开时把列表整体下推，不遮挡任何结果
            volumeBannerContainer.topAnchor.constraint(equalTo: containerView.safeAreaLayoutGuide.topAnchor),
            volumeBannerContainer.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            volumeBannerContainer.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            bannerHeight,

            scopeBarView.topAnchor.constraint(equalTo: volumeBannerContainer.bottomAnchor),
            scopeBarView.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            scopeBarView.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            scopeHeight,

            tableScrollView.topAnchor.constraint(equalTo: scopeBarView.bottomAnchor),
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

            emptyStateScrollView.topAnchor.constraint(equalTo: tableScrollView.topAnchor),
            emptyStateScrollView.leadingAnchor.constraint(equalTo: tableScrollView.leadingAnchor),
            emptyStateScrollView.trailingAnchor.constraint(equalTo: tableScrollView.trailingAnchor),
            emptyStateScrollView.bottomAnchor.constraint(equalTo: tableScrollView.bottomAnchor),
        ])

        self.view = containerView
        renderVolumeBanner(animated: false)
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

    static func normalizeOfflineCheckPath(_ path: String) -> String {
        let expanded = (path as NSString).expandingTildeInPath
        guard expanded.count > 1 else { return expanded }
        var trimmed = expanded
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        return trimmed
    }

    static func offlineVolumeMountRoot(for path: String) -> String? {
        let components = (path as NSString).pathComponents.filter { $0 != "/" }
        guard components.count >= 2,
              components[0].caseInsensitiveCompare("Volumes") == .orderedSame,
              !components[1].isEmpty else {
            return nil
        }
        return "/Volumes/" + components[1]
    }

    static func isPath(_ target: String, insideOrEqual root: String) -> Bool {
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
        activeServerSort: FfiSearchSort? = nil,
        preferredSelectionPath: String? = nil,
        preserveScrollOrigin: Bool = false
    ) {
        let shouldKeepScroll = preserveSelection && preserveScrollOrigin
        let savedOrigin = shouldKeepScroll ? tableScrollView.contentView.bounds.origin : .zero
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

        if let preferredSelectionPath,
           let matchIndex = LokiiDeepLink.matchingRowIndex(forPath: preferredSelectionPath, in: self.results) {
            tableView.selectRowIndexes(IndexSet(integer: matchIndex), byExtendingSelection: false)
            scrollRowToCenterIfNeeded(matchIndex)
        } else if let previousPath,
                  let matchIndex = self.results.firstIndex(where: { $0.path == previousPath }) {
            tableView.selectRowIndexes(IndexSet(integer: matchIndex), byExtendingSelection: false)
            if !shouldKeepScroll {
                tableView.scrollRowToVisible(matchIndex)
            }
        } else if !preserveSelection && autoSelectFirstRow && !self.results.isEmpty {
            // 活跃检索自动预选首行，便于用户直接按 Return 打开最佳匹配项并实时预览底栏路径，不抢占搜索框焦点
            tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
            tableView.scrollRowToVisible(0)
        } else {
            tableView.deselectAll(nil)
        }

        if shouldKeepScroll {
            // 渐进式加载更多时按新结果总高度钳制原纵向偏移量，避免表格跳回首行打断浏览
            tableView.tile()
            tableView.layoutSubtreeIfNeeded()
            let clipView = tableScrollView.contentView
            let viewportHeight = clipView.bounds.height
            let contentHeight = tableView.bounds.height
            let maxScrollY = max(0, contentHeight - viewportHeight)
            let clampedY = max(0, min(savedOrigin.y, maxScrollY))
            clipView.setBoundsOrigin(NSPoint(x: 0, y: clampedY))
            tableScrollView.reflectScrolledClipView(clipView)
        }

        renderEmptyState()
        notifySelectionChanged()
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().reloadData()
        }
    }

    private func scrollRowToCenterIfNeeded(_ row: Int) {
        guard row >= 0, row < results.count else { return }
        tableView.layoutSubtreeIfNeeded()
        let clipView = tableScrollView.contentView
        let viewportHeight = clipView.bounds.height
        let contentHeight = tableView.bounds.height
        guard viewportHeight > 0, contentHeight > viewportHeight else {
            tableView.scrollRowToVisible(row)
            return
        }
        let rowRect = tableView.rect(ofRow: row)
        guard !rowRect.isEmpty else {
            tableView.scrollRowToVisible(row)
            return
        }
        if clipView.bounds.contains(rowRect) {
            return
        }
        let maxScrollY = max(0, contentHeight - viewportHeight)
        let targetY = max(0, min(rowRect.midY - viewportHeight / 2.0, maxScrollY))
        clipView.setBoundsOrigin(NSPoint(x: clipView.bounds.origin.x, y: targetY))
        tableScrollView.reflectScrolledClipView(clipView)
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
        switch temporaryStatusKind {
        case .backgroundIndexing:
            statusLabel.stringValue = L("search.backgroundRefresh")
            statusFeedbackCapsule.label.stringValue = L("search.backgroundRefresh")
        case .reconnecting(let volumeName):
            if let volumeName, !volumeName.isEmpty {
                let text = String(format: L("search.offline.reconnecting"), volumeName)
                statusLabel.stringValue = text
                statusFeedbackCapsule.label.stringValue = text
            }
        case .none, .blockedAction:
            break
        }
        rebuildIdleVolumeChips(force: true)
        scopeBarView.refreshLocalization()
        applyLoadMorePresentation()
        renderEmptyState()
        renderVolumeBanner(animated: false)
        updateFDAButtonContent()
        updateMultiSelectionSummary()
    }

}
