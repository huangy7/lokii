import Cocoa
import Quartz

// MARK: - NSServicesMenuRequestor

extension SearchResultsViewController: NSServicesMenuRequestor {
    override func validRequestor(forSendType sendType: NSPasteboard.PasteboardType?, returnType: NSPasteboard.PasteboardType?) -> Any? {
        if actionCoordinator.canHandleService(sendType: sendType, returnType: returnType) {
            return self
        }
        return super.validRequestor(forSendType: sendType, returnType: returnType)
    }

    @objc(writeSelectionToPasteboard:types:)
    func writeSelection(to pboard: NSPasteboard, types: [NSPasteboard.PasteboardType]) -> Bool {
        actionCoordinator.writeSelection(to: pboard, types: types)
    }
}

// MARK: - ResultsActionHost

extension SearchResultsViewController: ResultsActionHost {
    var actionWindow: NSWindow? { view.window }
    var actionResults: [FfiSearchResult] { results }
    var actionSelectedResults: [FfiSearchResult] { selectedResults }
    var actionSelectedResult: FfiSearchResult? { selectedResult }
    var isPathBarOfflineMode: Bool { bottomBarController.pathBar.isOfflinePathMode }

    func actionDidConsumeResult() {
        surfaceDelegate?.searchResultsDidConsumeResult()
    }

    func actionDidOpenItems(_ items: [FfiSearchResult]) {
        for item in items {
            surfaceDelegate?.searchResultsDidDoubleClick(result: item)
        }
    }

    func actionDidRequestOfflineReconnect(item: FfiSearchResult, action: OfflineReconnectAction) {
        surfaceDelegate?.searchResultsDidRequestOfflineReconnect(item: item, action: action)
    }

    func actionDidRequestQuickLook() {
        if view.window?.firstResponder !== tableView {
            view.window?.makeFirstResponder(tableView)
        }
        let panel = QLPreviewPanel.shared()
        panel?.makeKeyAndOrderFront(nil)
        panel?.reloadData()
    }

    func actionDidRequestScopeFilter(directory: String) {
        splitDelegate?.searchResultsDidRequestScopeFilter(path: directory)
    }

    func actionDidRequestFocusDirectory(directory: String) {
        surfaceDelegate?.searchResultsDidRequestFocusDirectory(path: directory)
    }

    func actionDidRequestExcludeDirectory(directory: String) {
        surfaceDelegate?.searchResultsDidRequestExcludeDirectory(path: directory)
    }

    func actionDidRequestFindLargeFiles(directory: String) {
        surfaceDelegate?.searchResultsDidRequestFindLargeFiles(directory: directory)
    }

    func actionDidTrashPaths(_ paths: Set<String>) {
        applyTrashedItems(paths)
    }

    func actionShowBlockedFeedback(_ message: String?) {
        bottomBarController.showBlockedActionFeedback(message)
    }
}

// MARK: - ResultsBottomBarDelegate

extension SearchResultsViewController: ResultsBottomBarDelegate {
    func bottomBarDidRequestRebuild() {
        surfaceDelegate?.searchResultsDidRequestRebuild()
    }

    func bottomBarDidRequestLoadMore() {
        surfaceDelegate?.searchResultsDidRequestLoadMore()
    }

    func bottomBarDidRequestOpenFDAGuide() {
        surfaceDelegate?.searchResultsDidRequestOpenFDAGuide()
    }

    func bottomBarDidRequestCancelVolumeScan(_ status: FfiVolumeStatus) {
        surfaceDelegate?.searchResultsDidRequestCancelVolumeScan(status)
    }

    func bottomBarDidClickOnlinePath(_ url: URL) {
        surfaceDelegate?.searchResultsDidConsumeResult()
        actionCoordinator.environment.revealFiles([url])
    }

    func bottomBar(_ controller: ResultsBottomBarController, breadcrumbMenuFor url: URL) -> NSMenu? {
        actionCoordinator.makeBreadcrumbMenu(for: url, control: controller.pathBar)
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
        if actionCoordinator.isResultOffline(result) {
            return nil
        }
        return NSURL(fileURLWithPath: result.path)
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forRowIndexes rowIndexes: IndexSet) {
        surfaceDelegate?.searchResultsDidConsumeResult()
    }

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

    func tableView(_ tableView: NSTableView, sortDescriptorsDidChange oldDescriptors: [NSSortDescriptor]) {
        guard !isApplyingProgrammaticSort else { return }
        guard let descriptor = tableView.sortDescriptors.first,
              let key = descriptor.key else { return }

        if let serverSort = Self.serverSort(forKey: key, ascending: descriptor.ascending) {
            setAppliedServerSort(serverSort)
            if handlesServerSortRemotely, let splitDelegate {
                tableView.deselectAll(nil)
                notifySelectionChanged()
                splitDelegate.searchResultsDidChangeServerSort(serverSort)
                return
            }
            sortResults(by: key, ascending: descriptor.ascending)
            tableView.deselectAll(nil)
            reloadWithFade()
            notifySelectionChanged()
            splitDelegate?.searchResultsDidChangeServerSort(serverSort)
            return
        }

        setAppliedServerSort(.relevance)
        splitDelegate?.searchResultsDidSwitchToClientSort()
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
        let offline = actionCoordinator.isResultOffline(result)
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
                color: offline ? AppearanceTokens.dynamic(.labelColor, alpha: 0.55) : .labelColor,
                alignment: isLastVisibleColumn ? .right : .left,
                identifier: colID,
                in: tableView
            )
        case .columnCreated:
            let createdStr = result.created == 0 ? "--" : dateText(for: TimeInterval(result.created))
            return textCell(
                string: createdStr,
                font: fontCache.monospacedDigit,
                color: offline ? AppearanceTokens.dynamic(.labelColor, alpha: 0.55) : .labelColor,
                alignment: isLastVisibleColumn ? .right : .left,
                identifier: colID,
                in: tableView
            )
        case .columnExtension:
            let extStr = (result.isDir || result.extension.isEmpty) ? "--" : result.extension
            return textCell(
                string: extStr,
                font: fontCache.regular,
                color: offline ? AppearanceTokens.dynamic(.secondaryLabelColor, alpha: 0.55) : .secondaryLabelColor,
                alignment: .left,
                identifier: colID,
                in: tableView
            )
        case .columnSize:
            let str = result.isDir ? "--" : sizeText(for: result.size)
            return textCell(
                string: str,
                font: fontCache.monospacedDigit,
                color: offline ? AppearanceTokens.dynamic(.secondaryLabelColor, alpha: 0.55) : .secondaryLabelColor,
                alignment: isLastVisibleColumn ? .right : .left,
                identifier: colID,
                in: tableView
            )
        default:
            return nil
        }
    }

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

    private func dateText(for modified: TimeInterval) -> String {
        if let cached = dateTextCache[modified] { return cached }
        let text = Self.dateFormatter.string(from: Date(timeIntervalSince1970: modified))
        dateTextCache[modified] = text
        return text
    }

    private func sizeText(for size: UInt64) -> String {
        if let cached = sizeTextCache[size] { return cached }
        let text = formatCompactFileSize(size)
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

// MARK: - Quick Look Keyboard Navigation

enum QuickLookKeyAction: Equatable {
    case step(Int)
}

enum QuickLookNavigation {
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
        guard !selected.isEmpty, !selected.contains(where: { actionCoordinator.isResultOffline($0) }) else {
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
                isPreviewable: { !actionCoordinator.isResultOffline(results[$0]) }
            ) {
                tableView.selectRowIndexes(IndexSet(integer: targetRow), byExtendingSelection: false)
                tableView.scrollRowToVisible(targetRow)
            }
            return true
        }
    }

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
