import Cocoa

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

    /// 行高、图标与日期列宽随字号连续缩放，三者共享同一套分档边界
    static func tier(for fontSize: CGFloat) -> Int {
        switch Int(fontSize) {
        case ...11: return 0
        case 12...13: return 1
        case 14...15: return 2
        case 16...17: return 3
        default: return 4
        }
    }

    static let rowHeights: [CGFloat] = [21, 24, 27, 30, 33]
    static let iconSizes: [CGFloat] = [14, 16, 18, 20, 22]
    static let dateColumnMinWidths: [CGFloat] = [130, 150, 170, 190, 210]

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

extension SearchResultsViewController {
    func setupTableView() {
        tableView.style = .fullWidth
        let initialFontSize = TableDensity.savedFontSize
        fontCache = TableFontCache(fontSize: initialFontSize)
        setFontMetrics(fontSize: initialFontSize, iconSize: TableDensity.calculateIconSize(for: initialFontSize))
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
            self?.surfaceDelegate?.searchResultsDidRequestFocusSearchField()
        }
        tableView.onQuickLook = { [weak self] in
            self?.actionCoordinator.quickLookSelected()
        }
        tableView.onMoveToTrash = { [weak self] in
            self?.actionCoordinator.moveToTrashSelected()
        }
        tableView.onDeleteImmediately = { [weak self] in
            self?.actionCoordinator.deleteImmediatelySelected()
        }
    }

    func addTableColumns() {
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

        configureColumnSizingPolicy()
        setupColumnHeaderMenu()
        applySavedColumnVisibility()
        updateColumnAlignments()
    }

    private func fixedColumnMaxWidth(for identifier: NSUserInterfaceItemIdentifier) -> CGFloat? {
        switch identifier {
        case .columnModified, .columnCreated:
            return TableDensity.calculateDateMinWidth(for: currentFontSize) + 70
        case .columnExtension, .columnSize:
            return 120
        default:
            return nil
        }
    }

    /// 仅名称与路径列吸收视口剩余宽度；日期、扩展名与大小列使用内容对应的固定上限，避免拉宽窗口时均分产生大块空白。
    func configureColumnSizingPolicy() {
        for col in tableView.tableColumns {
            switch col.identifier {
            case .columnName, .columnPath:
                col.resizingMask = [.autoresizingMask, .userResizingMask]
            case .columnModified, .columnCreated:
                col.minWidth = TableDensity.calculateDateMinWidth(for: currentFontSize)
                if let maxWidth = fixedColumnMaxWidth(for: col.identifier) {
                    col.maxWidth = maxWidth
                }
                col.resizingMask = [.userResizingMask]
            case .columnExtension:
                col.minWidth = 56
                if let maxWidth = fixedColumnMaxWidth(for: col.identifier) {
                    col.maxWidth = maxWidth
                }
                col.resizingMask = [.userResizingMask]
            case .columnSize:
                col.minWidth = 50
                if let maxWidth = fixedColumnMaxWidth(for: col.identifier) {
                    col.maxWidth = maxWidth
                }
                col.resizingMask = [.userResizingMask]
            default:
                break
            }
        }
        clampFixedColumnWidths()
    }

    /// 将固定列宽钳制在内容上限内（覆盖历史 autosave 留下的过大列宽与手动越界），返回是否发生改动。
    @discardableResult
    func clampFixedColumnWidths() -> Bool {
        var changed = false
        for col in tableView.tableColumns {
            guard let upper = fixedColumnMaxWidth(for: col.identifier) else { continue }
            let clamped = min(max(col.width, col.minWidth), max(col.minWidth, upper))
            if abs(col.width - clamped) > 0.5 {
                col.width = clamped
                changed = true
            }
        }
        return changed
    }

    /// 让弹性列（名称 / 路径）按当前视口宽度吸收剩余空间，避免重置列、显隐列或钳制固定列宽后右侧留白。
    func refitColumnsToViewport() {
        let viewportWidth = tableScrollView.contentSize.width
        guard viewportWidth > 0, !tableView.tableColumns.isEmpty else { return }
        tableView.sizeToFit()
    }

    func setupColumnHeaderMenu() {
        let headerView = tableView.headerView ?? NSTableHeaderView()
        if tableView.headerView == nil {
            tableView.headerView = headerView
        }
        setSavedHeaderView(headerView)

        let menu = NSMenu()
        menu.autoenablesItems = false
        let headerMenuDelegate = getColumnHeaderMenuDelegate()
        menu.delegate = headerMenuDelegate
        headerMenuDelegate.onNeedsUpdate = { [weak self] targetMenu in
            self?.populateColumnHeaderMenu(targetMenu)
        }
        headerView.menu = menu
    }

    func populateColumnHeaderMenu(_ menu: NSMenu) {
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

    @objc func toggleColumnVisibilityFromMenu(_ sender: NSMenuItem) {
        guard let rawId = sender.representedObject as? String else { return }
        let identifier = NSUserInterfaceItemIdentifier(rawId)
        guard let col = tableView.tableColumn(withIdentifier: identifier) else { return }
        setColumnHidden(!col.isHidden, for: identifier)
    }

    @objc func resetColumnsMenuClicked() {
        resetColumnsToDefault()
    }

    func loadHiddenColumnIdentifiers() -> Set<NSUserInterfaceItemIdentifier> {
        guard let stored = UserDefaults.standard.stringArray(forKey: Self.hiddenColumnsDefaultsKey) else {
            return Self.defaultHiddenColumnIdentifiers
        }
        var hidden = Set(stored.map { NSUserInterfaceItemIdentifier($0) })
        hidden.remove(.columnName)
        return hidden
    }

    func persistHiddenColumnIdentifiers() {
        let hiddenRaw = tableView.tableColumns
            .filter { $0.isHidden && $0.identifier != .columnName }
            .map { $0.identifier.rawValue }
            .sorted()
        UserDefaults.standard.set(hiddenRaw, forKey: Self.hiddenColumnsDefaultsKey)
    }

    func applySavedColumnVisibility() {
        let hidden = loadHiddenColumnIdentifiers()
        for col in tableView.tableColumns {
            col.isHidden = (col.identifier != .columnName) && hidden.contains(col.identifier)
        }
    }

    func clearSortDescriptorsProgrammatically() {
        isApplyingProgrammaticSort = true
        tableView.sortDescriptors = []
        isApplyingProgrammaticSort = false
    }

    func reloadWithFade() {
        let transition = CATransition()
        transition.type = .fade
        transition.duration = 0.15
        transition.timingFunction = CAMediaTimingFunction(name: .easeOut)
        tableView.layer?.add(transition, forKey: "fade")
        tableView.reloadData()
    }

    func reloadDataPreservingSelection(_ selection: IndexSet) {
        tableView.reloadData()
        guard !selection.isEmpty else { return }
        let valid = IndexSet(selection.filter { $0 >= 0 && $0 < results.count })
        if !valid.isEmpty && tableView.selectedRowIndexes != valid {
            tableView.selectRowIndexes(valid, byExtendingSelection: false)
        }
    }

    func applyProgrammaticSort(_ sort: FfiSearchSort) {
        setAppliedServerSort(sort)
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
        refitColumnsToViewport()
        if shouldNotifySortReset {
            tableView.reloadData()
            splitDelegate?.searchResultsDidChangeServerSort(defaultServerSort)
        } else {
            reloadDataPreservingSelection(previousSelection)
        }
    }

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
        configureColumnSizingPolicy()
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
        refitColumnsToViewport()
        if shouldNotifySortReset {
            tableView.reloadData()
            splitDelegate?.searchResultsDidChangeServerSort(defaultServerSort)
        } else {
            reloadDataPreservingSelection(previousSelection)
        }
    }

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

    func sortResults(by key: String, ascending: Bool) {
        var sorted = results
        sorted.sort { a, b in
            let cmp: ComparisonResult
            switch key {
            case "name":
                cmp = a.name.localizedStandardCompare(b.name)
            case "path":
                let pathA = (a.path as NSString).deletingLastPathComponent
                let pathB = (b.path as NSString).deletingLastPathComponent
                cmp = pathA.localizedStandardCompare(pathB)
            case "modified":
                if a.modified < b.modified { cmp = .orderedAscending }
                else if a.modified > b.modified { cmp = .orderedDescending }
                else { cmp = .orderedSame }
            case "created":
                if a.created < b.created { cmp = .orderedAscending }
                else if a.created > b.created { cmp = .orderedDescending }
                else { cmp = .orderedSame }
            case "extension":
                let extA = a.isDir ? "" : a.extension
                let extB = b.isDir ? "" : b.extension
                if extA.isEmpty != extB.isEmpty {
                    return !extA.isEmpty
                }
                if extA.isEmpty {
                    return a.name.localizedStandardCompare(b.name) == .orderedAscending
                }
                let extCmp = extA.localizedCaseInsensitiveCompare(extB)
                if extCmp == .orderedSame {
                    return a.name.localizedStandardCompare(b.name) == .orderedAscending
                }
                return ascending ? extCmp == .orderedAscending : extCmp == .orderedDescending
            case "size":
                if a.size < b.size { cmp = .orderedAscending }
                else if a.size > b.size { cmp = .orderedDescending }
                else { cmp = .orderedSame }
            default:
                cmp = .orderedSame
            }
            return ascending ? cmp == .orderedAscending : cmp == .orderedDescending
        }
        displaySortedBuffer(sorted)
    }

    @objc func onTableDensityChanged(_ notification: Notification) {
        let newSize = notification.userInfo?["fontSize"] as? CGFloat ?? TableDensity.savedFontSize
        applyFontSize(newSize)
    }

    func applyFontSize(_ fontSize: CGFloat) {
        fontCache = TableFontCache(fontSize: fontSize)
        setFontMetrics(fontSize: fontSize, iconSize: TableDensity.calculateIconSize(for: fontSize))
        tableView.rowHeight = TableDensity.calculateRowHeight(for: fontSize)

        configureColumnSizingPolicy()
        refitColumnsToViewport()
        tableView.reloadData()
    }
}
