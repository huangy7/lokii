import Cocoa
import UniformTypeIdentifiers
import Quartz
import SwiftUI

extension SearchResultsViewController {
    func setupVolumeBanner(in containerView: NSView) {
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

    func renderVolumeBanner(animated: Bool) {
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

    /// 更新结果列表上方内联范围条状态；未受限时高度收起为 0，零侵入默认浏览视口。
    func updateScopeBar(
        scope: SearchScope,
        isOffline: Bool,
        canExpandSubtree: Bool,
        animated: Bool = false
    ) {
        let wasVisible = scopeBarView.isScopeVisible
        scopeBarView.update(scope: scope, isOffline: isOffline, canExpandSubtree: canExpandSubtree)
        let isVisible = scopeBarView.isScopeVisible
        if isVisible {
            scopeBarView.isHidden = false
        }
        let targetHeight = isVisible ? SearchScopeBarView.barHeight : 0
        let shouldAnimate = animated
            && wasVisible != isVisible
            && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
            && view.window != nil

        guard shouldAnimate else {
            scopeBarHeightConstraint?.constant = targetHeight
            scopeBarView.isHidden = !isVisible
            view.needsLayout = true
            return
        }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.16
            ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            self.scopeBarHeightConstraint?.animator().constant = targetHeight
            self.view.layoutSubtreeIfNeeded()
        }, completionHandler: { [weak self] in
            guard let self, !self.scopeBarView.isScopeVisible else { return }
            self.scopeBarView.isHidden = true
        })
    }

    func volumeBannerPrimaryClicked() {
        switch currentVolumeBannerState {
        case .needsConfirmation:
            onVolumeBannerConfirmAll?()
        case .manualUpdate:
            onVolumeBannerConfigure?()
        case .hidden:
            break
        }
    }

    func volumeBannerSecondaryClicked() {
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

    @objc func statusLabelClicked() {
        guard !volumeScanPopoverModel.volumes.isEmpty else { return }
        if volumeScanPopover.isShown {
            volumeScanPopover.performClose(nil)
        } else {
            volumeScanPopover.show(relativeTo: statusLabel.bounds, of: statusLabel, preferredEdge: .maxY)
        }
    }


    func setupBottomBar() {
        pathBar.translatesAutoresizingMaskIntoConstraints = false
        pathBar.pathStyle = .standard
        pathBar.isEditable = false
        pathBar.actionDelegate = self
        pathBar.font = SonomaStyle.small()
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
        fdaHintButton.target = self
        fdaHintButton.action = #selector(fdaHintButtonClicked)
        fdaHintButton.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        fdaHintButton.setContentHuggingPriority(.defaultLow, for: .horizontal)
        fdaHintButton.isHidden = true
        updateFDAButtonContent()
        bottomBar.addSubview(fdaHintButton)

        multiSelectionSummaryLabel.translatesAutoresizingMaskIntoConstraints = false
        multiSelectionSummaryLabel.font = SonomaStyle.small()
        multiSelectionSummaryLabel.textColor = .secondaryLabelColor
        multiSelectionSummaryLabel.lineBreakMode = .byTruncatingTail
        multiSelectionSummaryLabel.maximumNumberOfLines = 1
        multiSelectionSummaryLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        multiSelectionSummaryLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)
        multiSelectionSummaryLabel.isHidden = true
        bottomBar.addSubview(multiSelectionSummaryLabel)

        bottomBar.addSubview(inlineProgressIndicator)

        statusLabel.translatesAutoresizingMaskIntoConstraints = false
        statusLabel.font = SonomaStyle.small()
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.alignment = .right
        statusLabel.setContentHuggingPriority(.defaultHigh, for: .horizontal)
        bottomBar.addSubview(statusLabel)
        // 有卷在扫描时点按底栏状态文字弹出逐卷进度与取消入口
        statusLabel.addGestureRecognizer(NSClickGestureRecognizer(target: self, action: #selector(statusLabelClicked)))

        loadMoreButton.translatesAutoresizingMaskIntoConstraints = false
        loadMoreButton.target = self
        loadMoreButton.action = #selector(loadMoreButtonClicked)
        loadMoreButton.setContentHuggingPriority(.required, for: .horizontal)
        loadMoreButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        loadMoreButton.isHidden = true
        bottomBar.addSubview(loadMoreButton)

        rebuildContainer.translatesAutoresizingMaskIntoConstraints = false
        bottomBar.addSubview(rebuildContainer)

        rebuildButton.translatesAutoresizingMaskIntoConstraints = true
        rebuildButton.frame = NSRect(x: 0, y: 0, width: 20, height: 20)
        rebuildButton.wantsLayer = true
        rebuildButton.image = NSImage(systemSymbolName: "arrow.clockwise", accessibilityDescription: "Rebuild Index")
        rebuildButton.bezelStyle = .toolbar
        rebuildButton.isBordered = true
        rebuildButton.toolTip = L("search.rebuildIndex.tooltip")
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
        bottomBar.addSubview(statusFeedbackCapsule)

        let loadMoreLeading = loadMoreButton.leadingAnchor.constraint(equalTo: statusLabel.trailingAnchor, constant: 0)
        let loadMoreTrailing = rebuildContainer.leadingAnchor.constraint(equalTo: loadMoreButton.trailingAnchor, constant: 4)
        let loadMoreWidth = loadMoreButton.widthAnchor.constraint(equalToConstant: 0)
        loadMoreLeadingConstraint = loadMoreLeading
        loadMoreTrailingConstraint = loadMoreTrailing
        loadMoreWidthConstraint = loadMoreWidth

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

            statusLabel.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),

            loadMoreLeading,
            loadMoreWidth,
            loadMoreButton.heightAnchor.constraint(equalToConstant: 22),
            loadMoreButton.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
            loadMoreTrailing,

            rebuildContainer.trailingAnchor.constraint(equalTo: bottomBar.trailingAnchor, constant: -14),
            rebuildContainer.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
            rebuildContainer.widthAnchor.constraint(equalToConstant: 20),
            rebuildContainer.heightAnchor.constraint(equalToConstant: 20),

            statusFeedbackCapsule.trailingAnchor.constraint(equalTo: bottomBar.trailingAnchor, constant: -14),
            statusFeedbackCapsule.centerYAnchor.constraint(equalTo: bottomBar.centerYAnchor),
        ])

        applyLoadMorePresentation()
        updateBottomBarVisibility()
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

    func applyBottomPath(path: String?, isDir: Bool, fileExtension: String?, isOffline: Bool) {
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

    static let bootVolumeDisplayName: String = {
        let name = FileManager.default.displayName(atPath: "/")
        return name.isEmpty ? "/" : name
    }()

    func applyOfflinePathItems(for path: String, isDir isTargetDir: Bool, fileExtension: String?) {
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
    func updateBottomBarVisibility() {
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

    /// 更新底栏内联渐进「加载更多」胶囊状态；隐藏时折叠至 0 宽与 0 额外间距，保持状态文本与重建按钮原有贴合对齐。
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

    func applyLoadMorePresentation() {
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
        let isAction: Bool
        let isLoading: Bool
        let tip: String?

        if loadMoreIsLoading {
            title = L("search.loadMore.title")
            isAction = false
            isLoading = true
            tip = loadMoreNextStepDelta.flatMap { delta -> String? in
                guard delta > 0 else { return nil }
                let formattedDelta = NumberFormatter.localizedString(from: NSNumber(value: delta), number: .decimal)
                return String(format: L("search.loadMore.tooltip"), formattedDelta, formattedCap)
            }
        } else if let delta = loadMoreNextStepDelta, delta > 0 {
            title = L("search.loadMore.title")
            isAction = true
            isLoading = false
            let formattedDelta = NumberFormatter.localizedString(from: NSNumber(value: delta), number: .decimal)
            tip = String(format: L("search.loadMore.tooltip"), formattedDelta, formattedCap)
        } else {
            title = L("search.loadMore.capReached")
            isAction = false
            isLoading = false
            tip = String(format: L("search.loadMore.capReached.tooltip"), formattedCap)
        }

        let buttonColor: NSColor = isAction || isLoading ? .controlAccentColor : .secondaryLabelColor
        loadMoreButton.attributedTitle = NSAttributedString(
            string: title,
            attributes: [
                .font: SonomaStyle.small(.medium),
                .foregroundColor: buttonColor,
            ]
        )
        loadMoreButton.title = title
        loadMoreButton.toolTip = tip
        loadMoreButton.setAccessibilityLabel(title)
        loadMoreButton.isEnabled = isAction
        loadMoreButton.alphaValue = isLoading ? 0.65 : 1.0
        loadMoreButton.isHidden = false
        loadMoreLeadingConstraint?.constant = 6
        loadMoreWidthConstraint?.constant = ceil(loadMoreButton.fittingSize.width)
        loadMoreTrailingConstraint?.constant = 6
    }

    @objc func loadMoreButtonClicked() {
        guard loadMoreHasMore, !loadMoreIsLoading, let delta = loadMoreNextStepDelta, delta > 0 else {
            return
        }
        onRequestLoadMore?()
    }

    /// 取消临时状态展示并立即恢复最新持久状态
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

    /// Display a brief non-blocking notice in the status bar when an offline or disallowed
    /// filesystem operation is blocked, then automatically restore persisted status.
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

    /// Display a persistent spinning indicator in the status bar while an offline network volume reconnects.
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

    /// 当后台正在增量索引或扫描时，点击刷新按钮触发的状态栏微反馈
    func notifyBackgroundIndexingActive() {
        if case .reconnecting = temporaryStatusKind {
            return
        }
        temporaryStatusGeneration &+= 1
        let gen = temporaryStatusGeneration

        // 1. 同步底层无障碍与持久语义状态
        statusLabel.stringValue = L("search.backgroundRefresh")
        statusLabel.textColor = .controlAccentColor

        // 2. 配置轻量微气泡与持续旋转微动效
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

        // 3. 取消前序计时器并重新调度 2.0 秒平滑恢复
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
            if case .reconnecting = temporaryStatusKind {
                // 保持重连提示不被后台重建覆盖
            } else {
                cancelTemporaryStatus()
            }
            startRebuildButtonAnimation()
        } else {
            stopRebuildButtonAnimation()
        }
    }


    // MARK: - Bottom Bar Actions & Animation

    @objc func fdaHintButtonClicked() {
        onOpenFDAGuide?()
    }

    func updateFDAButtonContent() {
        let font = SonomaStyle.small()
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

    @objc func pathBarClicked() {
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

    @objc func rebuildButtonClicked() {
        delegate?.searchResultsDidRequestRebuild()
    }

    func startRebuildButtonAnimation() {
        rebuildButton.layer?.addInfiniteSpin()
    }

    func stopRebuildButtonAnimation() {
        guard let layer = rebuildButton.layer else { return }
        layer.removeAnimation(forKey: "spin")
        layer.removeAnimation(forKey: "stopSpin")
        layer.transform = CATransform3DIdentity
        rebuildButton.contentTintColor = .secondaryLabelColor
    }

}

/// 底栏状态反馈按钮：标准小号圆角按钮承载后台扫描提示与原生进度指示器。
final class StatusFeedbackCapsuleView: NSButton {
    let label = NSTextField(labelWithString: "")
    private let spinner = NSProgressIndicator()
    var onClick: (() -> Void)?
    var isInteractive: Bool = true {
        didSet { isEnabled = isInteractive }
    }
    private(set) var isSpinning = false

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupView()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var intrinsicContentSize: NSSize {
        let labelWidth = ceil(label.intrinsicContentSize.width)
        return NSSize(width: labelWidth + 8 + 4 + 12 + 6, height: 22)
    }

    override func accessibilityLabel() -> String? {
        label.stringValue.isEmpty ? super.accessibilityLabel() : label.stringValue
    }

    private func setupView() {
        translatesAutoresizingMaskIntoConstraints = false
        isBordered = true
        bezelStyle = .rounded
        controlSize = .small
        setButtonType(.momentaryPushIn)
        title = ""
        target = self
        action = #selector(clicked)

        label.translatesAutoresizingMaskIntoConstraints = false
        label.font = SonomaStyle.small(.medium)
        label.textColor = .secondaryLabelColor
        label.alignment = .right
        label.isEditable = false
        label.isBezeled = false
        label.drawsBackground = false
        addSubview(label)

        spinner.translatesAutoresizingMaskIntoConstraints = false
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isIndeterminate = true
        spinner.isDisplayedWhenStopped = false
        addSubview(spinner)

        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
            spinner.leadingAnchor.constraint(equalTo: label.trailingAnchor, constant: 4),
            spinner.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            spinner.centerYAnchor.constraint(equalTo: centerYAnchor),
            spinner.widthAnchor.constraint(equalToConstant: 12),
            spinner.heightAnchor.constraint(equalToConstant: 12),
        ])
    }

    @objc private func clicked() {
        guard isInteractive else { return }
        onClick?()
    }

    func startSpin() {
        spinner.startAnimation(nil)
        isSpinning = true
    }

    func stopSpin() {
        spinner.stopAnimation(nil)
        isSpinning = false
    }

    func pulse() {
        // Sonoma：移除弹簧缩放装饰动效，状态由原生进度指示器与按钮状态表达。
    }
}
