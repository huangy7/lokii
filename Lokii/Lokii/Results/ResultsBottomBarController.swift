import Cocoa
import SwiftUI

/// 结果区底栏交互代理协议
protocol ResultsBottomBarDelegate: AnyObject {
    func bottomBarDidRequestRebuild()
    func bottomBarDidRequestLoadMore()
    func bottomBarDidRequestOpenFDAGuide()
    func bottomBarDidRequestCancelVolumeScan(_ status: FfiVolumeStatus)
    func bottomBarDidClickOnlinePath(_ url: URL)
    func bottomBar(_ controller: ResultsBottomBarController, breadcrumbMenuFor url: URL) -> NSMenu?
}

extension ResultsBottomBarDelegate {
    func bottomBarDidRequestRebuild() {}
    func bottomBarDidRequestLoadMore() {}
    func bottomBarDidRequestOpenFDAGuide() {}
    func bottomBarDidRequestCancelVolumeScan(_ status: FfiVolumeStatus) {}
    func bottomBarDidClickOnlinePath(_ url: URL) {}
    func bottomBar(_ controller: ResultsBottomBarController, breadcrumbMenuFor url: URL) -> NSMenu? { nil }
}

/// 检索结果区底栏独立控制器
///
/// 统一托管面包屑路径栏（含纯内存离线构建）、多选统计摘要、完全磁盘访问提示、
/// 渐进「加载更多」胶囊、索引重建按钮以及临时状态反馈胶囊。
final class ResultsBottomBarController: NSViewController, BreadcrumbPathControlDelegate {
    enum TemporaryStatusKind: Equatable {
        case none
        case backgroundIndexing
        case blockedAction
        case reconnecting(volumeName: String?)
    }

    weak var delegate: ResultsBottomBarDelegate?
    var isPathOffline: (String) -> Bool = { _ in false }

    private(set) var separator = NSBox()
    private(set) var barView = NSView()
    private(set) var pathBar = BreadcrumbPathControl()
    private(set) var multiSelectionSummaryLabel = NSTextField(labelWithString: "")
    private(set) var fdaHintButton: NSButton = InteractiveHintButton()
    private(set) var inlineProgressIndicator: NSProgressIndicator = {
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
    private(set) var statusLabel = NSTextField(labelWithString: "")
    private(set) var loadMoreButton: NSButton = LoadMorePillButton()
    private(set) var loadMoreWidthConstraint: NSLayoutConstraint?
    private(set) var rebuildContainer = SearchResultsCenterSpinContainerView()
    private(set) var rebuildButton = NSButton()
    private(set) var statusFeedbackCapsule = StatusFeedbackCapsuleView()
    let volumeScanPopoverModel = VolumeScanPopoverModel()
    private(set) var temporaryStatusKind: TemporaryStatusKind = .none

    private var loadMoreLeadingConstraint: NSLayoutConstraint?
    private var loadMoreTrailingConstraint: NSLayoutConstraint?
    private var loadMoreHasMore: Bool = false
    private var loadMoreNextStepDelta: UInt64? = nil
    private var loadMoreCap: UInt64 = SearchPaginationPolicy.maxResultsCap
    private var loadMoreIsLoading: Bool = false
    private var persistedStatusText: String = ""
    private var isShowingTemporaryStatus: Bool { temporaryStatusKind != .none }
    private var temporaryStatusGeneration: UInt64 = 0
    private var temporaryStatusWorkItem: DispatchWorkItem?
    private var lastRenderedBottomPath: String?
    private var lastRenderedBottomOffline: Bool = false
    private var hasRenderedBottomPath: Bool = false
    private var hasFullDiskAccess: Bool = true
    private let iconResolver = FileIconResolver.shared

    private lazy var volumeScanPopover: NSPopover = {
        let popover = NSPopover()
        popover.behavior = .transient
        popover.contentViewController = NSHostingController(rootView: VolumeScanPopoverView(model: volumeScanPopoverModel))
        return popover
    }()

    private static let bootVolumeDisplayName: String = {
        let name = FileManager.default.displayName(atPath: "/")
        return name.isEmpty ? "/" : name
    }()

    init() {
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        temporaryStatusWorkItem?.cancel()
        statusFeedbackCapsule.stopSpin()
    }

    override func loadView() {
        let containerView = NSView()
        containerView.translatesAutoresizingMaskIntoConstraints = false

        separator.translatesAutoresizingMaskIntoConstraints = false
        separator.boxType = .separator
        containerView.addSubview(separator)

        barView.translatesAutoresizingMaskIntoConstraints = false
        barView.wantsLayer = true
        containerView.addSubview(barView)

        setupBarSubviews()

        NSLayoutConstraint.activate([
            separator.topAnchor.constraint(equalTo: containerView.topAnchor),
            separator.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),

            barView.topAnchor.constraint(equalTo: separator.bottomAnchor),
            barView.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            barView.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            barView.bottomAnchor.constraint(equalTo: containerView.bottomAnchor),
            barView.heightAnchor.constraint(equalToConstant: 28),
        ])

        self.view = containerView
    }

    private func setupBarSubviews() {
        volumeScanPopoverModel.onCancel = { [weak self] status in
            self?.delegate?.bottomBarDidRequestCancelVolumeScan(status)
        }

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
        barView.addSubview(pathBar)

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
        barView.addSubview(fdaHintButton)

        multiSelectionSummaryLabel.translatesAutoresizingMaskIntoConstraints = false
        multiSelectionSummaryLabel.font = .systemFont(ofSize: 12)
        multiSelectionSummaryLabel.textColor = .secondaryLabelColor
        multiSelectionSummaryLabel.lineBreakMode = .byTruncatingTail
        multiSelectionSummaryLabel.maximumNumberOfLines = 1
        multiSelectionSummaryLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        multiSelectionSummaryLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)
        multiSelectionSummaryLabel.isHidden = true
        barView.addSubview(multiSelectionSummaryLabel)

        barView.addSubview(inlineProgressIndicator)

        statusLabel.translatesAutoresizingMaskIntoConstraints = false
        statusLabel.font = .systemFont(ofSize: 12)
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.alignment = .right
        statusLabel.setContentHuggingPriority(.defaultHigh, for: .horizontal)
        barView.addSubview(statusLabel)
        statusLabel.addGestureRecognizer(NSClickGestureRecognizer(target: self, action: #selector(statusLabelClicked)))

        loadMoreButton.translatesAutoresizingMaskIntoConstraints = false
        loadMoreButton.target = self
        loadMoreButton.action = #selector(loadMoreButtonClicked)
        loadMoreButton.setContentHuggingPriority(.required, for: .horizontal)
        loadMoreButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        loadMoreButton.isHidden = true
        barView.addSubview(loadMoreButton)

        rebuildContainer.translatesAutoresizingMaskIntoConstraints = false
        barView.addSubview(rebuildContainer)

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
            guard let self, self.temporaryStatusKind == .backgroundIndexing else { return }
            self.rebuildButtonClicked()
        }
        barView.addSubview(statusFeedbackCapsule)

        let loadMoreLeading = loadMoreButton.leadingAnchor.constraint(equalTo: statusLabel.trailingAnchor, constant: 0)
        let loadMoreTrailing = rebuildContainer.leadingAnchor.constraint(equalTo: loadMoreButton.trailingAnchor, constant: 4)
        let loadMoreWidth = loadMoreButton.widthAnchor.constraint(equalToConstant: 0)
        loadMoreLeadingConstraint = loadMoreLeading
        loadMoreTrailingConstraint = loadMoreTrailing
        loadMoreWidthConstraint = loadMoreWidth

        NSLayoutConstraint.activate([
            pathBar.leadingAnchor.constraint(equalTo: barView.leadingAnchor, constant: 14),
            pathBar.centerYAnchor.constraint(equalTo: barView.centerYAnchor),
            pathBar.trailingAnchor.constraint(lessThanOrEqualTo: inlineProgressIndicator.leadingAnchor, constant: -8),

            fdaHintButton.leadingAnchor.constraint(equalTo: barView.leadingAnchor, constant: 14),
            fdaHintButton.centerYAnchor.constraint(equalTo: barView.centerYAnchor),
            fdaHintButton.trailingAnchor.constraint(lessThanOrEqualTo: inlineProgressIndicator.leadingAnchor, constant: -8),

            multiSelectionSummaryLabel.leadingAnchor.constraint(equalTo: barView.leadingAnchor, constant: 14),
            multiSelectionSummaryLabel.centerYAnchor.constraint(equalTo: barView.centerYAnchor),
            multiSelectionSummaryLabel.trailingAnchor.constraint(lessThanOrEqualTo: inlineProgressIndicator.leadingAnchor, constant: -8),

            inlineProgressIndicator.trailingAnchor.constraint(equalTo: statusLabel.leadingAnchor, constant: -4),
            inlineProgressIndicator.centerYAnchor.constraint(equalTo: barView.centerYAnchor),
            inlineProgressIndicator.widthAnchor.constraint(equalToConstant: 16),
            inlineProgressIndicator.heightAnchor.constraint(equalToConstant: 16),

            statusLabel.centerYAnchor.constraint(equalTo: barView.centerYAnchor),

            loadMoreLeading,
            loadMoreWidth,
            loadMoreButton.heightAnchor.constraint(equalToConstant: 19),
            loadMoreButton.centerYAnchor.constraint(equalTo: barView.centerYAnchor),
            loadMoreTrailing,

            rebuildContainer.trailingAnchor.constraint(equalTo: barView.trailingAnchor, constant: -14),
            rebuildContainer.centerYAnchor.constraint(equalTo: barView.centerYAnchor),
            rebuildContainer.widthAnchor.constraint(equalToConstant: 20),
            rebuildContainer.heightAnchor.constraint(equalToConstant: 20),

            statusFeedbackCapsule.trailingAnchor.constraint(equalTo: barView.trailingAnchor, constant: -14),
            statusFeedbackCapsule.centerYAnchor.constraint(equalTo: barView.centerYAnchor),
        ])

        applyLoadMorePresentation()
        updateBottomBarVisibility()
    }

    // MARK: - BreadcrumbPathControlDelegate

    func breadcrumbPathControl(_ control: BreadcrumbPathControl, menuFor url: URL) -> NSMenu? {
        delegate?.bottomBar(self, breadcrumbMenuFor: url)
    }

    // MARK: - Public API

    func updatePath(for result: FfiSearchResult?, isOffline: Bool) {
        guard let result else {
            updatePath(nil, isDir: false, fileExtension: nil, isOffline: false)
            return
        }
        updatePath(result.path, isDir: result.isDir, fileExtension: result.extension, isOffline: isOffline)
    }

    func updatePath(_ path: String?, isDir: Bool, fileExtension: String?, isOffline: Bool) {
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
            // 离线面包屑纯内存构建，绝不向 NSPathControl 写入 url 触发挂死挂载点 stat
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

    func invalidatePathCache() {
        hasRenderedBottomPath = false
    }

    func updateFDAStatus(hasFDA: Bool) {
        guard self.hasFullDiskAccess != hasFDA else { return }
        self.hasFullDiskAccess = hasFDA
        updateBottomBarVisibility()
    }

    func updateMultiSelectionSummary(for selected: [FfiSearchResult]) {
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
        let formattedSize = formatCompactFileSize(totalBytes)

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

    func updateStatusText(_ text: String) {
        persistedStatusText = text
        if !isShowingTemporaryStatus {
            statusLabel.stringValue = text
            statusLabel.textColor = .secondaryLabelColor
        }
    }

    func updateLoadMoreState(
        hasMore: Bool,
        nextStepDelta: UInt64?,
        cap: UInt64,
        isLoading: Bool
    ) {
        loadMoreHasMore = hasMore
        loadMoreNextStepDelta = nextStepDelta
        loadMoreCap = cap
        loadMoreIsLoading = isLoading
        applyLoadMorePresentation()
    }

    func updateVolumeScanProgress(_ syncing: [FfiVolumeStatus]) {
        if volumeScanPopoverModel.volumes != syncing {
            volumeScanPopoverModel.volumes = syncing
        }
        statusLabel.toolTip = syncing.isEmpty ? nil : L("volume.scanProgress.tooltip")
        if syncing.isEmpty, volumeScanPopover.isShown {
            volumeScanPopover.performClose(nil)
        }
    }

    func setInlineProgressVisible(_ visible: Bool) {
        inlineProgressIndicator.isHidden = !visible
        if visible {
            inlineProgressIndicator.startAnimation(nil)
        } else {
            inlineProgressIndicator.stopAnimation(nil)
        }
    }

    func setRebuildEnabled(_ enabled: Bool) {
        rebuildButton.isEnabled = enabled
    }

    func setRebuildSpinning(_ spinning: Bool) {
        if spinning {
            if case .reconnecting = temporaryStatusKind {
                // 保持重连提示不被后台重建覆盖
            } else {
                cancelTemporaryStatus()
            }
            rebuildButton.layer?.addInfiniteSpin()
        } else {
            guard let layer = rebuildButton.layer else { return }
            layer.removeAnimation(forKey: "spin")
            layer.removeAnimation(forKey: "stopSpin")
            layer.transform = CATransform3DIdentity
            rebuildButton.contentTintColor = .secondaryLabelColor
        }
    }

    func cancelTemporaryStatus() {
        temporaryStatusGeneration &+= 1
        temporaryStatusWorkItem?.cancel()
        temporaryStatusWorkItem = nil
        temporaryStatusKind = .none
        statusFeedbackCapsule.isInteractive = false
        statusFeedbackCapsule.stopSpin()
        statusFeedbackCapsule.isHidden = true
        statusFeedbackCapsule.alphaValue = 0.0
        statusLabel.alphaValue = 1.0
        rebuildContainer.alphaValue = 1.0
        statusLabel.stringValue = persistedStatusText
        statusLabel.textColor = .secondaryLabelColor
        applyLoadMorePresentation()
    }

    func showBlockedActionFeedback(_ message: String? = nil) {
        let displayMessage = message ?? L("search.offline.actionBlocked")
        temporaryStatusGeneration &+= 1
        temporaryStatusKind = .blockedAction
        statusFeedbackCapsule.isInteractive = false
        statusFeedbackCapsule.stopSpin()
        statusFeedbackCapsule.isHidden = true
        statusFeedbackCapsule.alphaValue = 0.0
        statusLabel.alphaValue = 1.0
        rebuildContainer.alphaValue = 1.0
        statusLabel.stringValue = displayMessage
        statusLabel.textColor = .systemOrange
        applyLoadMorePresentation()

        temporaryStatusWorkItem?.cancel()
        let workItem = DispatchWorkItem { [weak self] in
            self?.cancelTemporaryStatus()
        }
        temporaryStatusWorkItem = workItem
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.5, execute: workItem)
    }

    func showProgressActionFeedback(_ message: String, volumeName: String? = nil) {
        temporaryStatusGeneration &+= 1
        temporaryStatusWorkItem?.cancel()
        temporaryStatusWorkItem = nil
        temporaryStatusKind = .reconnecting(volumeName: volumeName)
        statusFeedbackCapsule.isInteractive = false
        statusFeedbackCapsule.label.stringValue = message
        statusFeedbackCapsule.isHidden = false
        statusFeedbackCapsule.alphaValue = 1.0
        statusFeedbackCapsule.startSpin()
        statusLabel.alphaValue = 0.0
        statusLabel.stringValue = message
        rebuildContainer.alphaValue = 0.0
        applyLoadMorePresentation()
    }

    func notifyBackgroundIndexingActive() {
        if case .reconnecting = temporaryStatusKind {
            return
        }
        temporaryStatusGeneration &+= 1
        let gen = temporaryStatusGeneration

        statusLabel.stringValue = L("search.backgroundRefresh")
        statusLabel.textColor = .controlAccentColor

        temporaryStatusKind = .backgroundIndexing
        statusFeedbackCapsule.isInteractive = true
        statusFeedbackCapsule.label.stringValue = L("search.backgroundRefresh")
        statusFeedbackCapsule.isHidden = false
        statusFeedbackCapsule.startSpin()
        statusFeedbackCapsule.pulse()
        loadMoreButton.isEnabled = false

        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.18
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            statusLabel.animator().alphaValue = 0.0
            rebuildContainer.animator().alphaValue = 0.0
            loadMoreButton.animator().alphaValue = 0.0
            statusFeedbackCapsule.animator().alphaValue = 1.0
        }

        temporaryStatusWorkItem?.cancel()
        let workItem = DispatchWorkItem { [weak self] in
            guard let self, self.temporaryStatusGeneration == gen else { return }
            self.temporaryStatusKind = .none
            self.statusFeedbackCapsule.isInteractive = false
            self.applyLoadMorePresentation()
            let shouldRevealLoadMore = !self.loadMoreButton.isHidden
            let targetLoadMoreAlpha = self.loadMoreButton.alphaValue
            if shouldRevealLoadMore {
                self.loadMoreButton.alphaValue = 0.0
            }
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.22
                ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                self.statusFeedbackCapsule.animator().alphaValue = 0.0
                self.statusLabel.animator().alphaValue = 1.0
                self.rebuildContainer.animator().alphaValue = 1.0
                if shouldRevealLoadMore {
                    self.loadMoreButton.animator().alphaValue = targetLoadMoreAlpha
                }
            }, completionHandler: { [weak self] in
                guard let self, self.temporaryStatusGeneration == gen else { return }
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

    func refreshLocalization() {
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
        applyLoadMorePresentation()
        updateFDAButtonContent()
    }

    // MARK: - Private Helpers

    private func applyOfflinePathItems(for path: String, isDir isTargetDir: Bool, fileExtension: String?) {
        let folderIcon = iconResolver.nonBlockingTypeIcon(for: "", isDir: true)
        let volumeIcon = iconResolver.nonBlockingVolumeIcon()
        let components = (path as NSString).pathComponents.filter { $0 != "/" }
        var items: [NSPathControlItem] = []
        var urls: [URL] = []

        // `/Volumes/<卷名>/...` 直接以卷名与磁盘图标起头，避免出现多余的 `/ > Volumes >` 前缀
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
                    item.image = (isLast && (FileIconResolver.needsCustomBundleIcon(path: current) || FileIconResolver.isPackageBundle(path: current)))
                        ? iconResolver.nonBlockingTypeIcon(for: current, isDir: true, fileExtension: fileExtension)
                        : folderIcon
                } else {
                    item.image = iconResolver.nonBlockingTypeIcon(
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

    private func updateBottomBarVisibility() {
        let showMultiSummary = !multiSelectionSummaryLabel.stringValue.isEmpty
        if showMultiSummary {
            multiSelectionSummaryLabel.isHidden = false
            pathBar.isHidden = true
            fdaHintButton.isHidden = true
            return
        }
        multiSelectionSummaryLabel.isHidden = true
        let hasBreadcrumb = pathBar.url != nil || !pathBar.pathItems.isEmpty
        let showFDAHint = !hasBreadcrumb && !hasFullDiskAccess
        pathBar.isHidden = showFDAHint
        fdaHintButton.isHidden = !showFDAHint
    }

    private func applyLoadMorePresentation() {
        guard loadMoreHasMore, !isShowingTemporaryStatus else {
            loadMoreButton.isHidden = true
            loadMoreButton.isEnabled = false
            loadMoreButton.alphaValue = isShowingTemporaryStatus ? 0.0 : 1.0
            loadMoreLeadingConstraint?.constant = 0
            loadMoreWidthConstraint?.constant = 0
            loadMoreTrailingConstraint?.constant = 4
            return
        }

        let formattedCap = NumberFormatter.localizedString(from: NSNumber(value: loadMoreCap), number: .decimal)
        let title: String
        let style: LoadMorePillButton.VisualStyle
        let tip: String?

        if loadMoreIsLoading {
            title = L("search.loadMore.title")
            style = .loading
            tip = loadMoreNextStepDelta.flatMap { delta -> String? in
                guard delta > 0 else { return nil }
                let formattedDelta = NumberFormatter.localizedString(from: NSNumber(value: delta), number: .decimal)
                return String(format: L("search.loadMore.tooltip"), formattedDelta, formattedCap)
            }
        } else if let delta = loadMoreNextStepDelta, delta > 0 {
            title = L("search.loadMore.title")
            style = .action
            let formattedDelta = NumberFormatter.localizedString(from: NSNumber(value: delta), number: .decimal)
            tip = String(format: L("search.loadMore.tooltip"), formattedDelta, formattedCap)
        } else {
            title = L("search.loadMore.capReached")
            style = .capReached
            tip = String(format: L("search.loadMore.capReached.tooltip"), formattedCap)
        }

        if let pill = loadMoreButton as? LoadMorePillButton {
            pill.applyContent(title: title, style: style, toolTip: tip)
        } else {
            loadMoreButton.title = title
            loadMoreButton.toolTip = tip
            loadMoreButton.isEnabled = (style == .action)
            loadMoreButton.alphaValue = style == .loading ? 0.65 : 1.0
        }
        loadMoreButton.isHidden = false
        loadMoreLeadingConstraint?.constant = 6
        loadMoreWidthConstraint?.constant = ceil(loadMoreButton.fittingSize.width)
        loadMoreTrailingConstraint?.constant = 6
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

        fdaHintButton.attributedTitle = NSAttributedString(
            string: " " + L("fda.restrictedHint"),
            attributes: [
                .font: font,
                .foregroundColor: NSColor.secondaryLabelColor,
                .paragraphStyle: paragraphStyle,
            ]
        )
    }

    // MARK: - Actions

    @objc private func statusLabelClicked() {
        guard !volumeScanPopoverModel.volumes.isEmpty else { return }
        if volumeScanPopover.isShown {
            volumeScanPopover.performClose(nil)
        } else {
            volumeScanPopover.show(relativeTo: statusLabel.bounds, of: statusLabel, preferredEdge: .maxY)
        }
    }

    @objc private func loadMoreButtonClicked() {
        guard loadMoreHasMore, !loadMoreIsLoading, let delta = loadMoreNextStepDelta, delta > 0 else {
            return
        }
        delegate?.bottomBarDidRequestLoadMore()
    }

    @objc private func fdaHintButtonClicked() {
        delegate?.bottomBarDidRequestOpenFDAGuide()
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
            delegate?.bottomBarDidClickOnlinePath(url)
        }
    }

    @objc private func rebuildButtonClicked() {
        delegate?.bottomBarDidRequestRebuild()
    }
}
