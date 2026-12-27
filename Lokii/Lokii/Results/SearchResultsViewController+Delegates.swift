import Cocoa
import UniformTypeIdentifiers
import Quartz
import SwiftUI


// MARK: - NSServicesMenuRequestor

extension SearchResultsViewController: NSServicesMenuRequestor {
    @objc(writeSelectionToPasteboard:types:)
    func writeSelection(to pboard: NSPasteboard, types: [NSPasteboard.PasteboardType]) -> Bool {
        let targetURLs = contextualURLs
        guard !targetURLs.isEmpty else { return false }
        let allowFileObjects = areAllContextualTargetsOnline

        var didWrite = false
        pboard.clearContents()

        let paths = targetURLs.map(\.path)
        let pathString = paths.joined(separator: "\n")

        if allowFileObjects && types.contains(where: { ServicesPasteboard.fileObjectTypes.contains($0) }) {
            pboard.writeObjects(targetURLs as [NSURL])
            didWrite = true
        }

        if allowFileObjects && types.contains(ServicesPasteboard.filenamesType) {
            pboard.setPropertyList(paths, forType: ServicesPasteboard.filenamesType)
            didWrite = true
        }

        if types.contains(.string) {
            pboard.setString(pathString, forType: .string)
            didWrite = true
        }

        let plainTextType = NSPasteboard.PasteboardType("public.plain-text")
        if types.contains(plainTextType) {
            pboard.setString(pathString, forType: plainTextType)
            didWrite = true
        }

        if didWrite {
            delegate?.searchResultsDidConsumeResult()
        }
        return didWrite
    }
}

// MARK: - NSTableViewDataSource

extension SearchResultsViewController: NSTableViewDataSource {
    func numberOfRows(in tableView: NSTableView) -> Int {
        results.count
    }

    func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
        guard row >= 0, row < results.count else { return nil }
        let result = results[row]
        if isResultOffline(result) {
            return nil
        }
        return NSURL(fileURLWithPath: result.path)
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forRowIndexes rowIndexes: IndexSet) {
        delegate?.searchResultsDidConsumeResult()
    }

    /// 将列排序键映射为全量索引服务端排序枚举（仅大小、修改时间、创建时间触发跨全量索引 Top-K 重排）
    static func serverSort(forKey key: String, ascending: Bool) -> FfiSearchSort? {
        switch key {
        case "size":
            return ascending ? .sizeAsc : .sizeDesc
        case "modified":
            return ascending ? .modifiedAsc : .modifiedDesc
        case "created":
            return ascending ? .createdAsc : .createdDesc
        default:
            return nil
        }
    }

    /// 将服务端全量排序枚举映射为列排序描述符；`.relevance` 返回 `nil`（不显示列排序箭头）。
    static func sortDescriptor(for serverSort: FfiSearchSort) -> NSSortDescriptor? {
        switch serverSort {
        case .relevance:
            return nil
        case .sizeDesc:
            return NSSortDescriptor(key: "size", ascending: false)
        case .sizeAsc:
            return NSSortDescriptor(key: "size", ascending: true)
        case .modifiedDesc:
            return NSSortDescriptor(key: "modified", ascending: false)
        case .modifiedAsc:
            return NSSortDescriptor(key: "modified", ascending: true)
        case .createdDesc:
            return NSSortDescriptor(key: "created", ascending: false)
        case .createdAsc:
            return NSSortDescriptor(key: "created", ascending: true)
        }
    }

    /// 通过 `lstat(2)` 只读标志位检测云端未下载占位文件（`SF_DATALESS = 0x4000_0000`），避免触发系统按需下载
    static func isCloudDatalessFile(atPath path: String) -> Bool {
        SafeTrashService.isCloudDatalessFile(atPath: path)
    }

    func tableView(_ tableView: NSTableView, sortDescriptorsDidChange oldDescriptors: [NSSortDescriptor]) {
        guard !isApplyingProgrammaticSort else { return }
        guard let descriptor = tableView.sortDescriptors.first,
              let key = descriptor.key else { return }

        if let serverSort = Self.serverSort(forKey: key, ascending: descriptor.ascending) {
            appliedServerSort = serverSort
            if handlesServerSortRemotely, let delegate = delegate {
                tableView.deselectAll(nil)
                notifySelectionChanged()
                delegate.searchResultsDidChangeServerSort(serverSort)
                return
            }
            sortResults(by: key, ascending: descriptor.ascending)
            tableView.deselectAll(nil)
            reloadWithFade()
            notifySelectionChanged()
            delegate?.searchResultsDidChangeServerSort(serverSort)
            return
        }

        appliedServerSort = .relevance
        delegate?.searchResultsDidSwitchToClientSort()
        sortResults(by: key, ascending: descriptor.ascending)

        tableView.deselectAll(nil)

        reloadWithFade()
        notifySelectionChanged()
    }
}

// MARK: - NSTableViewDelegate

extension SearchResultsViewController: NSTableViewDelegate {
    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard row < results.count, let column = tableColumn else { return nil }
        let result = results[row]
        let offline = isResultOffline(result)
        let colID = column.identifier
        let isLastVisibleColumn = tableView.tableColumns.last(where: { !$0.isHidden })?.identifier == colID

        switch colID {
        case .columnName:
            return nameCell(for: result, isOffline: offline, in: tableView)
        case .columnPath:
            return pathCell(for: result, isOffline: offline, in: tableView)
        case .columnModified:
            return textCell(
                string: dateText(for: TimeInterval(result.modified)),
                font: fontCache.regular,
                color: offline ? NSColor.labelColor.withAlphaComponent(0.55) : .labelColor,
                alignment: isLastVisibleColumn ? .right : .left,
                identifier: colID,
                in: tableView
            )
        case .columnCreated:
            let createdStr = result.created == 0 ? "--" : dateText(for: TimeInterval(result.created))
            return textCell(
                string: createdStr,
                font: fontCache.monospacedDigit,
                color: offline ? NSColor.labelColor.withAlphaComponent(0.55) : .labelColor,
                alignment: isLastVisibleColumn ? .right : .left,
                identifier: colID,
                in: tableView
            )
        case .columnExtension:
            let extStr = (result.isDir || result.extension.isEmpty) ? "--" : result.extension
            return textCell(
                string: extStr,
                font: fontCache.regular,
                color: offline ? NSColor.secondaryLabelColor.withAlphaComponent(0.55) : .secondaryLabelColor,
                alignment: .left,
                identifier: colID,
                in: tableView
            )
        case .columnSize:
            let str = result.isDir ? "--" : sizeText(for: result.size)
            return textCell(
                string: str,
                font: fontCache.monospacedDigit,
                color: offline ? NSColor.secondaryLabelColor.withAlphaComponent(0.55) : .secondaryLabelColor,
                alignment: isLastVisibleColumn ? .right : .left,
                identifier: colID,
                in: tableView
            )
        default:
            return nil
        }
    }

    /// 用户拖拽调整列顺序回调：动态计算末列并刷新表头及单元格对齐方式
    public func tableViewColumnDidMove(_ notification: Notification) {
        updateColumnAlignments()
        tableView.reloadData()
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        notifySelectionChanged()
        if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
            QLPreviewPanel.shared().reloadData()
        }
    }

    /// 修改时间展示串；按原始时间戳命中缓存，避免滚动时逐行重复格式化
    private func dateText(for modified: TimeInterval) -> String {
        if let cached = dateTextCache[modified] { return cached }
        let text = Self.dateFormatter.string(from: Date(timeIntervalSince1970: modified))
        dateTextCache[modified] = text
        return text
    }

    /// 文件体积展示串；按原始字节数命中缓存，避免滚动时逐行重复格式化
    private func sizeText(for size: UInt64) -> String {
        if let cached = sizeTextCache[size] { return cached }
        let text = Self.sizeFormatter.string(fromByteCount: Int64(size))
        sizeTextCache[size] = text
        return text
    }

    private func nameCell(for result: FfiSearchResult, isOffline: Bool, in tableView: NSTableView) -> NSTableCellView {
        let id = NSUserInterfaceItemIdentifier("NameCell")
        if let reused = tableView.makeView(withIdentifier: id, owner: nil) as? SearchNameTableCellView {
            reused.imageView?.image = iconForFile(at: result.path, isDir: result.isDir, isOffline: isOffline, fileExtension: result.extension)
            reused.updateIconSize(currentIconSize)
            reused.applyFonts(regular: fontCache.regular, bold: fontCache.bold)
            reused.configure(
                name: result.name,
                matchPositions: result.matchPositions,
                displayName: result.displayName,
                displayMatchPositions: result.displayMatchPositions,
                isOffline: isOffline
            )
            loadCustomBundleIconIfNeeded(for: result, isOffline: isOffline, into: reused)
            return reused
        }

        let cell = SearchNameTableCellView()
        cell.identifier = id

        let imageView = NSImageView()
        imageView.translatesAutoresizingMaskIntoConstraints = false
        imageView.imageScaling = .scaleProportionallyUpOrDown
        imageView.image = iconForFile(at: result.path, isDir: result.isDir, isOffline: isOffline, fileExtension: result.extension)
        cell.addSubview(imageView)
        cell.imageView = imageView

        let textField = NSTextField(labelWithString: "")
        textField.translatesAutoresizingMaskIntoConstraints = false
        textField.font = fontCache.regular
        textField.lineBreakMode = .byTruncatingTail
        textField.maximumNumberOfLines = 1
        textField.cell?.wraps = false
        textField.cell?.isScrollable = false
        textField.isEditable = false
        textField.isBezeled = false
        textField.drawsBackground = false
        cell.addSubview(textField)
        cell.textField = textField

        let widthConstraint = imageView.widthAnchor.constraint(equalToConstant: currentIconSize)
        let heightConstraint = imageView.heightAnchor.constraint(equalToConstant: currentIconSize)

        NSLayoutConstraint.activate([
            imageView.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 4),
            imageView.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
            widthConstraint,
            heightConstraint,
            textField.leadingAnchor.constraint(equalTo: imageView.trailingAnchor, constant: 4),
            textField.trailingAnchor.constraint(equalTo: cell.trailingAnchor, constant: -2),
            textField.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
        ])

        cell.setIconConstraints(width: widthConstraint, height: heightConstraint)
        cell.applyFonts(regular: fontCache.regular, bold: fontCache.bold)
        cell.configure(
            name: result.name,
            matchPositions: result.matchPositions,
            displayName: result.displayName,
            displayMatchPositions: result.displayMatchPositions,
            isOffline: isOffline
        )
        loadCustomBundleIconIfNeeded(for: result, isOffline: isOffline, into: cell)

        return cell
    }

    private func pathCell(for result: FfiSearchResult, isOffline: Bool, in tableView: NSTableView) -> NSTableCellView {
        let id = NSUserInterfaceItemIdentifier("PathCell")
        if let reused = tableView.makeView(withIdentifier: id, owner: nil) as? SearchPathTableCellView {
            reused.applyFonts(regular: fontCache.regular, bold: fontCache.bold)
            reused.configure(fullPath: result.path, parentMatchPositions: result.parentMatchPositions, isOffline: isOffline)
            return reused
        }

        let cell = SearchPathTableCellView()
        cell.identifier = id

        let textField = NSTextField(labelWithString: "")
        textField.translatesAutoresizingMaskIntoConstraints = false
        textField.font = fontCache.regular
        textField.alignment = .left
        textField.lineBreakMode = .byTruncatingMiddle
        textField.maximumNumberOfLines = 1
        textField.cell?.wraps = false
        textField.cell?.isScrollable = false
        textField.isEditable = false
        textField.isBezeled = false
        textField.drawsBackground = false
        cell.addSubview(textField)
        cell.textField = textField

        NSLayoutConstraint.activate([
            textField.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 4),
            textField.trailingAnchor.constraint(equalTo: cell.trailingAnchor, constant: -4),
            textField.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
        ])

        cell.applyFonts(regular: fontCache.regular, bold: fontCache.bold)
        cell.configure(fullPath: result.path, parentMatchPositions: result.parentMatchPositions, isOffline: isOffline)
        return cell
    }

    private func textCell(
        string: String,
        font: NSFont,
        color: NSColor,
        alignment: NSTextAlignment,
        identifier: NSUserInterfaceItemIdentifier,
        in tableView: NSTableView
    ) -> NSView {
        let cellID = NSUserInterfaceItemIdentifier(identifier.rawValue + "Cell")
        if let reused = tableView.makeView(withIdentifier: cellID, owner: nil) as? NSTableCellView {
            reused.textField?.stringValue = string
            reused.textField?.font = font
            reused.textField?.textColor = color
            reused.textField?.alignment = alignment
            return reused
        }

        let cell = NSTableCellView()
        cell.identifier = cellID

        let textField = NSTextField(labelWithString: string)
        textField.translatesAutoresizingMaskIntoConstraints = false
        textField.font = font
        textField.textColor = color
        textField.alignment = alignment
        textField.lineBreakMode = .byTruncatingTail
        textField.isEditable = false
        textField.isBezeled = false
        textField.drawsBackground = false
        cell.addSubview(textField)
        cell.textField = textField

        NSLayoutConstraint.activate([
            textField.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 4),
            textField.trailingAnchor.constraint(equalTo: cell.trailingAnchor, constant: -4),
            textField.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
        ])

        return cell
    }
}

// MARK: - NSMenuItemValidation

extension SearchResultsViewController: NSMenuItemValidation {
    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.representedObject as? String == "search.ctx.services" || menuItem.hasSubmenu {
            return areAllContextualTargetsOnline
        }
        switch menuItem.action {
        case #selector(openSelected):
            if !areAllContextualTargetsOnline {
                if selectedResults.count == 1,
                   let item = selectedResults.first,
                   canReconnectOfflinePathHandler?(item.path) == true {
                    menuItem.title = L("search.ctx.reconnectAndOpen")
                    return true
                }
                menuItem.title = L("search.ctx.open")
                return false
            }
            menuItem.title = L("search.ctx.open")
            return true
        case #selector(revealSelected):
            if !areAllContextualTargetsOnline {
                if selectedResults.count == 1,
                   let item = selectedResults.first,
                   canReconnectOfflinePathHandler?(item.path) == true {
                    menuItem.title = L("search.ctx.reconnectAndReveal")
                    return true
                }
                menuItem.title = L("search.ctx.revealInFinder")
                return false
            }
            menuItem.title = L("search.ctx.revealInFinder")
            return true
        case #selector(quickLookSelected),
             #selector(openInTerminalSelected),
             #selector(showInfoSelected),
             #selector(copyFile),
             #selector(moveToTrashSelected),
             #selector(deleteImmediatelySelected),
             #selector(openWithApp(_:)),
             #selector(chooseOtherAppToOpen(_:)):
            return areAllContextualTargetsOnline
        case #selector(copyPath),
             #selector(copyName),
             #selector(excludeDirectorySelected(_:)):
            return !contextualURLs.isEmpty
        case #selector(filterByDirectorySelected),
             #selector(focusDirectorySelected):
            guard selectedResults.count == 1, let item = selectedResults.first else { return false }
            return scopeFilterDirectory(for: item) != nil
        case #selector(findLargeFilesInDirectorySelected):
            guard selectedResults.count == 1,
                  let item = selectedResults.first,
                  !isResultOffline(item) else {
                return false
            }
            return scopeFilterDirectory(for: item) != nil
        case #selector(breadcrumbRevealInFinder(_:)),
             #selector(breadcrumbOpenItem(_:)),
             #selector(breadcrumbOpenInTerminal(_:)),
             #selector(breadcrumbShowInfo(_:)):
            guard let url = menuItem.representedObject as? URL else { return false }
            guard !pathBar.isOfflinePathMode, !isPathOffline(url.path) else { return false }
            if Self.isUnderVolumesNamespace(url.path) {
                return true
            }
            return FileManager.default.fileExists(atPath: url.path)
        case #selector(breadcrumbFilterByDirectory(_:)),
             #selector(breadcrumbFocusDirectory(_:)):
            guard let url = menuItem.representedObject as? URL else { return false }
            if pathBar.isOfflinePathMode || isPathOffline(url.path) || Self.isUnderVolumesNamespace(url.path) {
                return selectedResult?.path != url.path || selectedResult?.isDir == true
            }
            var isDir: ObjCBool = false
            return FileManager.default.fileExists(atPath: url.path, isDirectory: &isDir) && isDir.boolValue
        case #selector(breadcrumbCopyPath(_:)),
             #selector(breadcrumbCopyName(_:)):
            return menuItem.representedObject is URL
        default:
            return true
        }
    }
}

// MARK: - Quick Look Keyboard Navigation

enum QuickLookKeyAction: Equatable {
    case step(Int)
}

enum QuickLookNavigation {
    /// 解析快速查看面板收到的键盘事件：仅拦截无修饰键（忽略方向键自带的 `.numericPad`/`.function`）
    /// 的上下方向键用于切换条目，空格、Esc、左右键与 Command+C 等均交由 Quick Look 原生处理。
    static func action(for event: NSEvent) -> QuickLookKeyAction? {
        guard event.type == .keyDown else { return nil }
        let modifiers = event.modifierFlags.intersection([.command, .option, .control, .shift])
        guard modifiers.isEmpty else { return nil }
        switch event.keyCode {
        case 126: return .step(-1)
        case 125: return .step(1)
        default: return nil
        }
    }

    /// 沿指定方向寻找下一个可预览（在线）条目的索引；跳过离线项，到达边界或该方向无在线项时返回 `nil`。
    static func nextPreviewableIndex(
        from currentIndex: Int,
        delta: Int,
        count: Int,
        isPreviewable: (Int) -> Bool
    ) -> Int? {
        guard count > 0, delta != 0 else { return nil }
        var candidate = currentIndex < 0 ? (delta > 0 ? 0 : count - 1) : (currentIndex + delta)
        while candidate >= 0 && candidate < count {
            if isPreviewable(candidate) {
                return candidate
            }
            candidate += delta
        }
        return nil
    }
}

// MARK: - QLPreviewPanelDataSource & QLPreviewPanelDelegate

extension SearchResultsViewController: QLPreviewPanelDataSource, QLPreviewPanelDelegate {
    private var previewableResults: [FfiSearchResult] {
        let selected = selectedResults
        guard !selected.isEmpty, !selected.contains(where: { isResultOffline($0) }) else {
            return []
        }
        return selected
    }

    override func acceptsPreviewPanelControl(_ panel: QLPreviewPanel!) -> Bool {
        !previewableResults.isEmpty
    }

    override func beginPreviewPanelControl(_ panel: QLPreviewPanel!) {
        panel.delegate = self
        panel.dataSource = self
    }

    override func endPreviewPanelControl(_ panel: QLPreviewPanel!) {
        panel.delegate = nil
        panel.dataSource = nil
    }

    func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int {
        previewableResults.count
    }

    func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> QLPreviewItem! {
        let items = previewableResults
        guard index >= 0, index < items.count else { return nil }
        return NSURL(fileURLWithPath: items[index].path)
    }

    func previewPanel(_ panel: QLPreviewPanel!, handle event: NSEvent!) -> Bool {
        guard let event,
              let action = QuickLookNavigation.action(for: event),
              !results.isEmpty else {
            return false
        }
        switch action {
        case .step(let delta):
            let selected = tableView.selectedRowIndexes
            let anchorRow: Int
            if selected.count > 1, let panel {
                let rows = Array(selected)
                let previewIdx = panel.currentPreviewItemIndex
                if previewIdx >= 0 && previewIdx < rows.count {
                    anchorRow = rows[previewIdx]
                } else {
                    anchorRow = tableView.selectedRow
                }
            } else {
                anchorRow = tableView.selectedRow
            }
            if let targetRow = QuickLookNavigation.nextPreviewableIndex(
                from: anchorRow,
                delta: delta,
                count: results.count,
                isPreviewable: { !isResultOffline(results[$0]) }
            ) {
                // `selectRowIndexes` 同步触发 `tableViewSelectionDidChange`，由其刷新预览面板避免重复 reloadData。
                tableView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
                tableView.scrollRowToVisible(targetRow)
            }
            return true
        }
    }

    /// 当前选中项对应的文件图标视图，用作快速预览等比缩放动画的屏幕锚点与过渡位图
    private var selectedIconImageView: NSImageView? {
        let row = tableView.selectedRow
        guard row >= 0, row < tableView.numberOfRows else { return nil }
        let col = tableView.column(withIdentifier: .columnName)
        guard col >= 0,
              let cellView = tableView.view(atColumn: col, row: row, makeIfNecessary: false) as? NSTableCellView else {
            return nil
        }
        return cellView.imageView
    }

    func previewPanel(_ panel: QLPreviewPanel!, sourceFrameOnScreenFor item: QLPreviewItem!) -> NSRect {
        guard let imageView = selectedIconImageView,
              let window = imageView.window,
              imageView.visibleRect.height > 0 else {
            return .zero
        }
        let rectInWindow = imageView.convert(imageView.bounds, to: nil)
        return window.convertToScreen(rectInWindow)
    }

    func previewPanel(_ panel: QLPreviewPanel!, transitionImageFor item: QLPreviewItem!, contentRect: UnsafeMutablePointer<NSRect>!) -> Any! {
        guard let image = selectedIconImageView?.image else { return nil }
        contentRect?.pointee = NSRect(origin: .zero, size: image.size)
        return image
    }
}

// MARK: - BreadcrumbPathControlDelegate

extension SearchResultsViewController: BreadcrumbPathControlDelegate {
    func breadcrumbPathControl(_ control: BreadcrumbPathControl, menuFor url: URL) -> NSMenu? {
        activeContextMenuPayload = [url]
        control.menuDelegate.onClose = { [weak self] in
            self?.activeContextMenuPayload = nil
        }

        let menu = NSMenu()
        menu.addLocalizedItem("search.ctx.open", action: #selector(breadcrumbOpenItem(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.revealInFinder", action: #selector(breadcrumbRevealInFinder(_:)), keyEquivalent: "")
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.copyPath", action: #selector(breadcrumbCopyPath(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.copyName", action: #selector(breadcrumbCopyName(_:)), keyEquivalent: "")
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.openInTerminal", action: #selector(breadcrumbOpenInTerminal(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.filterByDirectory", action: #selector(breadcrumbFilterByDirectory(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.focusDirectory", action: #selector(breadcrumbFocusDirectory(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.getInfo", action: #selector(breadcrumbShowInfo(_:)), keyEquivalent: "")

        for item in menu.items where !item.isSeparatorItem {
            item.target = self
            item.representedObject = url
        }

        menu.allowsContextMenuPlugIns = true
        return menu
    }

    // MARK: - Breadcrumb Actions

    @objc private func breadcrumbRevealInFinder(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard !pathBar.isOfflinePathMode, !isPathOffline(url.path) else {
            showBlockedActionFeedback()
            return
        }
        delegate?.searchResultsDidConsumeResult()
        revealFilesHandler([url])
    }

    @objc private func breadcrumbOpenItem(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard !pathBar.isOfflinePathMode, !isPathOffline(url.path) else {
            showBlockedActionFeedback()
            return
        }
        delegate?.searchResultsDidConsumeResult()
        NSWorkspace.shared.open(url)
    }

    @objc private func breadcrumbCopyPath(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        writeStringToPasteboard(url.path)
    }

    @objc private func breadcrumbCopyName(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        writeStringToPasteboard(url.lastPathComponent)
    }

    @objc private func breadcrumbOpenInTerminal(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard !pathBar.isOfflinePathMode, !isPathOffline(url.path) else {
            showBlockedActionFeedback()
            return
        }
        delegate?.searchResultsDidConsumeResult()
        openInTerminalHandler([url])
    }

    @objc private func breadcrumbFilterByDirectory(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        delegate?.searchResultsDidConsumeResult()
        delegate?.searchResultsDidRequestScopeFilter(path: url.path)
    }

    @objc private func breadcrumbFocusDirectory(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        delegate?.searchResultsDidConsumeResult()
        if let onFocusDirectory {
            onFocusDirectory(url.path)
        } else {
            delegate?.searchResultsDidRequestFocusDirectory(path: url.path)
        }
    }

    @objc private func breadcrumbShowInfo(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard !pathBar.isOfflinePathMode, !isPathOffline(url.path) else {
            showBlockedActionFeedback()
            return
        }
        openFinderInfoWindow(for: [url.path])
    }
}

