import AppKit
import Quartz
import XCTest
@testable import LokiiAppLib

final class FloatingSearchBarTests: XCTestCase {
    private let standardScreen = ScreenMetrics(
        frame: NSRect(x: 0, y: 0, width: 1512, height: 982),
        visibleFrame: NSRect(x: 0, y: 58, width: 1512, height: 900)
    )

    private let secondaryScreen = ScreenMetrics(
        frame: NSRect(x: 1512, y: 0, width: 1920, height: 1080),
        visibleFrame: NSRect(x: 1512, y: 0, width: 1920, height: 1055)
    )

    private let narrowScreen = ScreenMetrics(
        frame: NSRect(x: 0, y: 0, width: 420, height: 500),
        visibleFrame: NSRect(x: 0, y: 40, width: 420, height: 430)
    )

    func testWindowPresentationModeStorePersistenceAndNotifications() {
        let suiteName = "FloatingSearchBarTests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let center = NotificationCenter()
        let store = WindowPresentationModeStore(defaults: defaults, notificationCenter: center)

        XCTAssertEqual(store.currentMode, .standardWindow)

        var receivedCount = 0
        let observer = center.addObserver(
            forName: WindowPresentationModeStore.didChangeNotification,
            object: store,
            queue: nil
        ) { _ in
            receivedCount += 1
        }
        defer { center.removeObserver(observer) }

        store.currentMode = .standardWindow
        XCTAssertEqual(receivedCount, 0)

        store.currentMode = .floatingBar
        XCTAssertEqual(store.currentMode, .floatingBar)
        XCTAssertEqual(receivedCount, 1)

        store.currentMode = .floatingBar
        XCTAssertEqual(receivedCount, 1)

        let reloaded = WindowPresentationModeStore(defaults: defaults, notificationCenter: center)
        XCTAssertEqual(reloaded.currentMode, .floatingBar)
    }

    func testFloatingBarPositionStoreSaveLoadAndClear() {
        let suiteName = "FloatingBarPositionStoreTests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let store = FloatingBarPositionStore(defaults: defaults)
        XCTAssertNil(store.savedTopLeft())

        store.saveTopLeft(NSPoint(x: 312.4, y: 745.6))
        XCTAssertEqual(store.savedTopLeft(), NSPoint(x: 312, y: 746))

        let reloaded = FloatingBarPositionStore(defaults: defaults)
        XCTAssertEqual(reloaded.savedTopLeft(), NSPoint(x: 312, y: 746))

        store.clearTopLeft()
        XCTAssertNil(store.savedTopLeft())
    }

    func testFloatingSearchBarLayoutHeightCornerRadiusAndTopAnchoredResize() {
        XCTAssertEqual(FloatingSearchBarLayout.expandedChromeHeight, 73)
        XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .collapsed), 29)
        XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .results(count: 3)), 24)
        XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .message), 24)

        let collapsedHeight = FloatingSearchBarLayout.targetHeight(
            for: .collapsed,
            maxVisibleHeight: standardScreen.visibleFrame.height
        )
        XCTAssertEqual(collapsedHeight, 58)

        let oneResultHeight = FloatingSearchBarLayout.targetHeight(
            for: .results(count: 1),
            maxVisibleHeight: standardScreen.visibleFrame.height
        )
        XCTAssertEqual(oneResultHeight, 73 + 54)

        let fourResultHeight = FloatingSearchBarLayout.targetHeight(
            for: .results(count: 4),
            maxVisibleHeight: standardScreen.visibleFrame.height
        )
        XCTAssertEqual(fourResultHeight, 73 + 4 * 54)

        let sevenResultHeight = FloatingSearchBarLayout.targetHeight(
            for: .results(count: 7),
            maxVisibleHeight: standardScreen.visibleFrame.height
        )
        let fiftyResultHeight = FloatingSearchBarLayout.targetHeight(
            for: .results(count: 50),
            maxVisibleHeight: standardScreen.visibleFrame.height
        )
        XCTAssertEqual(sevenResultHeight, 73 + 7 * 54)
        XCTAssertEqual(fiftyResultHeight, sevenResultHeight)

        // 短屏幕应向下取整显示完整整数行，绝不在首屏露出半行
        XCTAssertEqual(
            FloatingSearchBarLayout.visibleRowCount(for: 20, maxVisibleHeight: narrowScreen.visibleFrame.height),
            4
        )
        XCTAssertEqual(
            FloatingSearchBarLayout.targetHeight(for: .results(count: 20), maxVisibleHeight: narrowScreen.visibleFrame.height),
            73 + 4 * 54
        )

        let messageHeight = FloatingSearchBarLayout.targetHeight(
            for: .message,
            maxVisibleHeight: standardScreen.visibleFrame.height
        )
        XCTAssertEqual(messageHeight, 73 + 76)

        // 展开内联玻璃筛选条时的高度与整数行对齐（单细分隔线）
        XCTAssertEqual(FloatingSearchBarLayout.expandedChromeHeight(filterBarExpanded: true), 111)
        XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .collapsed, filterBarExpanded: true), 24)
        XCTAssertEqual(
            FloatingSearchBarLayout.targetHeight(
                for: .collapsed,
                maxVisibleHeight: standardScreen.visibleFrame.height,
                filterBarExpanded: true
            ),
            103
        )
        XCTAssertEqual(
            FloatingSearchBarLayout.targetHeight(
                for: .results(count: 1),
                maxVisibleHeight: standardScreen.visibleFrame.height,
                filterBarExpanded: true
            ),
            111 + 54
        )
        XCTAssertEqual(
            FloatingSearchBarLayout.targetHeight(
                for: .results(count: 7),
                maxVisibleHeight: standardScreen.visibleFrame.height,
                filterBarExpanded: true
            ),
            111 + 7 * 54
        )
        XCTAssertEqual(
            FloatingSearchBarLayout.visibleRowCount(
                for: 20,
                maxVisibleHeight: narrowScreen.visibleFrame.height,
                filterBarExpanded: true
            ),
            3
        )

        let initial = FloatingSearchBarLayout.initialFrame(on: standardScreen, state: .collapsed)
        XCTAssertEqual(initial.width, 580)
        XCTAssertEqual(initial.height, 58)
        XCTAssertEqual(initial.midX, standardScreen.visibleFrame.midX, accuracy: 1)

        let expanded = FloatingSearchBarLayout.resizedFrame(
            preservingTopOf: initial,
            newHeight: sevenResultHeight,
            on: standardScreen
        )
        XCTAssertEqual(expanded.maxY, initial.maxY, accuracy: 1)
        XCTAssertEqual(expanded.height, sevenResultHeight)

        // 贴近屏幕底部时应防止底边溢出可见区域
        let nearBottom = NSRect(x: 200, y: 120, width: 580, height: 58)
        let clampedBottom = FloatingSearchBarLayout.resizedFrame(
            preservingTopOf: nearBottom,
            newHeight: sevenResultHeight,
            on: standardScreen
        )
        XCTAssertGreaterThanOrEqual(
            clampedBottom.minY,
            standardScreen.visibleFrame.minY + FloatingSearchBarLayout.bottomScreenMargin
        )

        // 窄屏宽度应自适应收缩
        let narrowWidth = FloatingSearchBarLayout.panelWidth(for: narrowScreen)
        XCTAssertEqual(narrowWidth, 388)
    }

    func testSnappedScrollOffsetYAlignsToRowBoundaries() {
        let rowHeight: CGFloat = 54
        let viewportHeight = rowHeight * 7

        // 不足一页时不产生滚动偏移
        XCTAssertEqual(
            FloatingSearchBarLayout.snappedScrollOffsetY(
                currentY: 18,
                contentHeight: rowHeight * 3,
                viewportHeight: viewportHeight
            ),
            0
        )

        // 半行偏移就近吸附至整行边界
        XCTAssertEqual(
            FloatingSearchBarLayout.snappedScrollOffsetY(
                currentY: 20,
                contentHeight: rowHeight * 12,
                viewportHeight: viewportHeight
            ),
            0
        )
        XCTAssertEqual(
            FloatingSearchBarLayout.snappedScrollOffsetY(
                currentY: 32,
                contentHeight: rowHeight * 12,
                viewportHeight: viewportHeight
            ),
            54
        )

        // 底部边界钳制
        XCTAssertEqual(
            FloatingSearchBarLayout.snappedScrollOffsetY(
                currentY: 999,
                contentHeight: rowHeight * 12,
                viewportHeight: viewportHeight
            ),
            rowHeight * 5
        )
    }

    func testResolveShowFramePositionMemoryAndTrayAnchoring() {
        let screens = [standardScreen, secondaryScreen]
        let trayAnchorNearRight = NSRect(x: 1420, y: 958, width: 28, height: 24)
        let savedTopLeft = NSPoint(x: 180, y: 720)

        // 1. 开启记住位置且有合法记录时，优先恢复上次顶边与左缘坐标
        let rememberedCollapsed = FloatingSearchBarLayout.resolveShowFrame(
            state: .collapsed,
            rememberPosition: true,
            savedTopLeft: savedTopLeft,
            anchorRect: trayAnchorNearRight,
            targetScreen: standardScreen,
            allScreens: screens
        )
        XCTAssertEqual(rememberedCollapsed.minX, 180)
        XCTAssertEqual(rememberedCollapsed.maxY, 720)
        XCTAssertEqual(rememberedCollapsed.height, 58)

        let rememberedExpanded = FloatingSearchBarLayout.resolveShowFrame(
            state: .results(count: 3),
            rememberPosition: true,
            savedTopLeft: savedTopLeft,
            anchorRect: trayAnchorNearRight,
            targetScreen: standardScreen,
            allScreens: screens
        )
        XCTAssertEqual(rememberedExpanded.minX, 180)
        XCTAssertEqual(rememberedExpanded.maxY, 720)

        // 2. 开启记住位置但记录落在已断开显示器时，回退至托盘锚点停靠
        let disconnectedSaved = NSPoint(x: -1400, y: 800)
        let fallbackToTray = FloatingSearchBarLayout.resolveShowFrame(
            state: .collapsed,
            rememberPosition: true,
            savedTopLeft: disconnectedSaved,
            anchorRect: trayAnchorNearRight,
            targetScreen: standardScreen,
            allScreens: screens
        )
        XCTAssertEqual(
            fallbackToTray.maxX,
            standardScreen.visibleFrame.maxX - FloatingSearchBarLayout.horizontalScreenMargin
        )
        XCTAssertEqual(
            fallbackToTray.maxY,
            trayAnchorNearRight.minY - FloatingSearchBarLayout.trayAnchorGap
        )

        // 3. 关闭记住位置时忽略已保存坐标，点击托盘直接贴在托盘图标下方
        let trayDropped = FloatingSearchBarLayout.resolveShowFrame(
            state: .collapsed,
            rememberPosition: false,
            savedTopLeft: savedTopLeft,
            anchorRect: trayAnchorNearRight,
            targetScreen: standardScreen,
            allScreens: screens
        )
        XCTAssertEqual(
            trayDropped.maxY,
            trayAnchorNearRight.minY - FloatingSearchBarLayout.trayAnchorGap
        )
        XCTAssertLessThanOrEqual(
            trayDropped.maxX,
            standardScreen.visibleFrame.maxX - FloatingSearchBarLayout.horizontalScreenMargin
        )

        // 4. 快捷键唤起（无托盘锚点且未记住位置）回归中上居中
        let hotkeyDefault = FloatingSearchBarLayout.resolveShowFrame(
            state: .collapsed,
            rememberPosition: false,
            savedTopLeft: savedTopLeft,
            anchorRect: nil,
            targetScreen: standardScreen,
            allScreens: screens
        )
        XCTAssertEqual(
            hotkeyDefault,
            FloatingSearchBarLayout.initialFrame(on: standardScreen, state: .collapsed)
        )
    }

    func testFloatingSearchPanelIsBorderlessFloatingAndExcludedFromDockCount() {
        let panel = FloatingSearchPanel(contentRect: NSRect(x: 100, y: 100, width: 580, height: 58))
        XCTAssertFalse(panel.styleMask.contains(.titled))
        XCTAssertFalse(panel.styleMask.contains(.fullSizeContentView))
        XCTAssertTrue(panel.styleMask.contains(.borderless))
        XCTAssertEqual(panel.styleMask, [.borderless])
        XCTAssertTrue(panel.canBecomeKey)
        XCTAssertTrue(panel.canBecomeMain)
        XCTAssertEqual(panel.level, .floating)

        let snapshot = DockWindowSnapshot(
            className: NSStringFromClass(type(of: panel)),
            level: panel.level,
            isVisible: true,
            isMiniaturized: false,
            hasTitledStyle: panel.styleMask.contains(.titled),
            isExcludedAuxiliary: false
        )
        XCTAssertFalse(snapshot.countsAsOpenUserWindow)
    }

    func testFloatingSearchResultCellViewTwoLineAndSelectionHintConfiguration() {
        let home = NSHomeDirectory()
        let fileResult = TestFixture.searchResult(
            name: "ReportFinal.pdf",
            path: "\(home)/Documents/Finance/ReportFinal.pdf",
            extension: "pdf",
            isDir: false,
            size: 2048,
            modified: 1_762_609_500,
            matchPositions: [FfiMatchRange(start: 0, end: 6)],
            parentMatchPositions: [FfiMatchRange(start: UInt32((home + "/Documents/").utf8.count), end: UInt32((home + "/Documents/Finance").utf8.count))]
        )

        let cell = FloatingSearchResultCellView(frame: NSRect(x: 0, y: 0, width: 540, height: 54))
        cell.configure(result: fileResult, icon: nil, isOffline: false)
        cell.setRowSelected(false)
        cell.layoutSubtreeIfNeeded()

        XCTAssertEqual(cell.nameLabel.stringValue, "ReportFinal.pdf")
        XCTAssertTrue(cell.pathLabel.stringValue.contains("Finance"))
        XCTAssertTrue(cell.pathLabel.stringValue.contains(" · "))
        XCTAssertFalse(cell.pathLabel.stringValue.contains("~/…/"))
        XCTAssertTrue(cell.volumeBadgeView.isHidden)
        XCTAssertEqual(cell.toolTip, fileResult.path)
        XCTAssertFalse(cell.isRowSelected)
        XCTAssertEqual(cell.nameLabel.alphaValue, 1.0, accuracy: 0.001)
        // 验证本机在线行隐藏右侧卷标后，文件名横跨完整内容区宽度
        XCTAssertGreaterThan(cell.nameLabel.frame.width, 400)

        // 选中行切入强调态高对比白色字样
        cell.setRowSelected(true)
        XCTAssertTrue(cell.isRowSelected)
        XCTAssertEqual(
            cell.nameLabel.attributedStringValue.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor,
            AppearanceTokens.selectedForegroundColor()
        )
        var actualNameColor: NSColor?
        var expectedNameColor: NSColor?
        cell.effectiveAppearance.performAsCurrentDrawingAppearance {
            actualNameColor = (cell.nameLabel.attributedStringValue.attribute(.foregroundColor, at: 7, effectiveRange: nil) as? NSColor)?
                .usingColorSpace(.sRGB)
            expectedNameColor = AppearanceTokens.selectedForegroundColor(alpha: 0.94).usingColorSpace(.sRGB)
        }
        XCTAssertEqual(actualNameColor?.redComponent ?? -1, expectedNameColor?.redComponent ?? -2, accuracy: 0.01)
        XCTAssertEqual(actualNameColor?.greenComponent ?? -1, expectedNameColor?.greenComponent ?? -2, accuracy: 0.01)
        XCTAssertEqual(actualNameColor?.blueComponent ?? -1, expectedNameColor?.blueComponent ?? -2, accuracy: 0.01)
        XCTAssertEqual(actualNameColor?.alphaComponent ?? -1, expectedNameColor?.alphaComponent ?? -2, accuracy: 0.01)

        // 在线外置盘与网络卷在右侧显示轻量卷标胶囊，次行保持原版紧凑格式
        let ssdOnline = TestFixture.searchResult(
            name: "财务报表.xlsx",
            path: "/Volumes/LokiiMockSSD/Backup/2025/财务报表.xlsx",
            extension: "xlsx",
            size: 4096,
            isOffline: false,
            volumeName: "LokiiMockSSD"
        )
        cell.configure(result: ssdOnline, icon: nil, isOffline: false, volumeKind: "local_external")
        cell.setRowSelected(false)
        XCTAssertFalse(cell.volumeBadgeView.isHidden)
        XCTAssertEqual(cell.volumeBadgeLabel.stringValue, "LokiiMockSSD")
        XCTAssertTrue(cell.pathLabel.stringValue.hasSuffix(" · 2025"))
        XCTAssertFalse(cell.pathLabel.stringValue.contains("LokiiMockSSD"))
        XCTAssertFalse(cell.pathLabel.stringValue.contains("~/…/"))
        XCTAssertEqual(cell.toolTip, ssdOnline.path)

        let nasOnline = TestFixture.searchResult(
            name: "财务报表.xlsx",
            path: "/Volumes/SynologyNAS/Backup/2025/财务报表.xlsx",
            extension: "xlsx",
            size: 4096,
            isOffline: false,
            volumeName: "SynologyNAS"
        )
        cell.configure(result: nasOnline, icon: nil, isOffline: false, volumeKind: "network")
        XCTAssertFalse(cell.volumeBadgeView.isHidden)
        XCTAssertEqual(cell.volumeBadgeLabel.stringValue, "SynologyNAS")
        XCTAssertTrue(cell.pathLabel.stringValue.hasSuffix(" · 2025"))
        XCTAssertFalse(cell.pathLabel.stringValue.contains("SynologyNAS"))

        // 离线条目在右侧卷标呈现离线状态与卷名，主体降透明而卷标保持可读
        let dirOfflineResult = TestFixture.searchResult(
            name: "Archive",
            path: "/Volumes/NAS/Archive",
            isDir: true,
            size: 0,
            isOffline: true
        )
        cell.configure(result: dirOfflineResult, icon: nil, isOffline: true)
        cell.setRowSelected(true)

        XCTAssertEqual(cell.nameLabel.stringValue, "Archive")
        XCTAssertFalse(cell.volumeBadgeView.isHidden)
        XCTAssertEqual(cell.volumeBadgeLabel.stringValue, "\(L("search.result.offline")) · NAS")
        var actualBadgeTextColor: NSColor?
        var expectedBadgeTextColor: NSColor?
        cell.effectiveAppearance.performAsCurrentDrawingAppearance {
            actualBadgeTextColor = cell.volumeBadgeLabel.textColor?.usingColorSpace(.sRGB)
            expectedBadgeTextColor = AppearanceTokens.selectedForegroundColor(alpha: 0.92).usingColorSpace(.sRGB)
        }
        XCTAssertEqual(actualBadgeTextColor?.redComponent ?? -1, expectedBadgeTextColor?.redComponent ?? -2, accuracy: 0.01)
        XCTAssertEqual(actualBadgeTextColor?.greenComponent ?? -1, expectedBadgeTextColor?.greenComponent ?? -2, accuracy: 0.01)
        XCTAssertEqual(actualBadgeTextColor?.blueComponent ?? -1, expectedBadgeTextColor?.blueComponent ?? -2, accuracy: 0.01)
        XCTAssertEqual(actualBadgeTextColor?.alphaComponent ?? -1, expectedBadgeTextColor?.alphaComponent ?? -2, accuracy: 0.01)
        XCTAssertEqual(cell.iconView.alphaValue, 0.55, accuracy: 0.001)
        XCTAssertGreaterThanOrEqual(cell.volumeBadgeView.alphaValue, 0.9)

        // 两块离线卷同名子目录通过右侧卷标胶囊清晰区分，次行不堆砌卷名前缀
        let diskA = TestFixture.searchResult(
            name: "doc.pdf",
            path: "/Volumes/DiskA/Backup/2025/doc.pdf",
            extension: "pdf",
            size: 1024,
            isOffline: true,
            volumeName: "DiskA"
        )
        let diskB = TestFixture.searchResult(
            name: "doc.pdf",
            path: "/Volumes/DiskB/Backup/2025/doc.pdf",
            extension: "pdf",
            size: 1024,
            isOffline: true,
            volumeName: "DiskB"
        )
        cell.configure(result: diskA, icon: nil, isOffline: true)
        XCTAssertEqual(cell.volumeBadgeLabel.stringValue, "\(L("search.result.offline")) · DiskA")
        XCTAssertFalse(cell.pathLabel.stringValue.contains(L("search.result.offline")))
        XCTAssertTrue(cell.pathLabel.stringValue.hasSuffix(" · 2025"))

        cell.configure(result: diskB, icon: nil, isOffline: true)
        XCTAssertEqual(cell.volumeBadgeLabel.stringValue, "\(L("search.result.offline")) · DiskB")
        XCTAssertFalse(cell.pathLabel.stringValue.contains(L("search.result.offline")))
        XCTAssertTrue(cell.pathLabel.stringValue.hasSuffix(" · 2025"))

        // 离线卷带父目录高亮时，高亮偏移量必须精确落在目标子串字节范围
        let offlineParent = "/Volumes/NAS/Projects/Design"
        let designStart = UInt32("/Volumes/NAS/Projects/".utf8.count)
        let designEnd = UInt32(offlineParent.utf8.count)
        let highlightedOffline = TestFixture.searchResult(
            name: "logo.svg",
            path: "\(offlineParent)/logo.svg",
            extension: "svg",
            size: 512,
            parentMatchPositions: [FfiMatchRange(start: designStart, end: designEnd)],
            isOffline: true,
            volumeName: "NAS"
        )
        cell.configure(result: highlightedOffline, icon: nil, isOffline: true)
        let attr = cell.pathLabel.attributedStringValue
        var highlighted = ""
        attr.enumerateAttribute(.font, in: NSRange(location: 0, length: attr.length)) { value, range, _ in
            if let font = value as? NSFont, font.fontDescriptor.symbolicTraits.contains(.bold) {
                highlighted += (attr.string as NSString).substring(with: range)
            }
        }
        XCTAssertEqual(highlighted, "Design")
    }

    func testFloatingInlineFilterBarAndGlassEmptyState() {
        let filterBar = FloatingInlineFilterBarView(frame: NSRect(x: 0, y: 0, width: 580, height: 38))
        filterBar.layoutSubtreeIfNeeded()

        let pillButtons = filterBar.allFilterPillButtonsForTesting
        let sizeButton = filterBar.sizeFilterButtonForTesting
        XCTAssertEqual(pillButtons.count, 7)
        XCTAssertEqual(pillButtons[0].visualStyle, .neutralActive)
        for typeButton in pillButtons.dropFirst() {
            XCTAssertEqual(typeButton.visualStyle, .inactive)
        }
        XCTAssertEqual(sizeButton.visualStyle, .inactive)

        // 验证初始状态视觉样式，并在中英文真实文案下校验全部 7 颗筛选胶囊与右侧大小按钮均完整可见且不重叠
        let localizedCases: [([String], String)] = [
            (["全部", "代码", "文档", "图片", "多媒体", "压缩包", "文件夹"], "大小"),
            (["All", "Code", "Documents", "Images", "Media", "Archives", "Folders"], "Size"),
        ]
        for (chipTitles, sizeTitle) in localizedCases {
            for (idx, title) in chipTitles.enumerated() {
                pillButtons[idx].title = title
            }
            sizeButton.title = sizeTitle
            filterBar.layoutSubtreeIfNeeded()

            let sizeFrameInBar = sizeButton.convert(sizeButton.bounds, to: filterBar)
            for button in pillButtons + [sizeButton] {
                XCTAssertFalse(button.isHidden)
                let frameInBar = button.convert(button.bounds, to: filterBar)
                XCTAssertGreaterThan(frameInBar.width, 20)
                XCTAssertGreaterThanOrEqual(frameInBar.width, button.intrinsicContentSize.width - 0.5)
                XCTAssertGreaterThanOrEqual(frameInBar.height, 24)
                XCTAssertGreaterThanOrEqual(frameInBar.minX, 0)
                XCTAssertLessThanOrEqual(frameInBar.maxX, filterBar.bounds.width)
            }
            if let lastPillFrame = pillButtons.last.map({ $0.convert($0.bounds, to: filterBar) }) {
                XCTAssertLessThanOrEqual(lastPillFrame.maxX, sizeFrameInBar.minX - 4)
            }
        }
        filterBar.refreshLocalization()

        var lastEmitted: FilterState?
        filterBar.onStateChanged = { lastEmitted = $0 }

        XCTAssertTrue(filterBar.state.isUnconstrained)

        filterBar.toggleType(.code)
        XCTAssertEqual(lastEmitted?.selectedTypes, [.code])
        XCTAssertEqual(pillButtons[0].visualStyle, .inactive)
        XCTAssertEqual(pillButtons[1].visualStyle, .accentActive)

        filterBar.toggleType(.document)
        XCTAssertEqual(lastEmitted?.selectedTypes, [.code, .document])

        filterBar.selectAllTypes()
        XCTAssertEqual(lastEmitted?.selectedTypes, [])
        XCTAssertEqual(pillButtons[0].visualStyle, .neutralActive)

        // 选中全部 6 种具体类型时自动规约为无类型约束
        for type in FilterState.concreteFileTypes {
            filterBar.toggleType(type)
        }
        XCTAssertFalse(filterBar.state.hasTypeConstraint)

        filterBar.applySizePreset(minBytes: 10_000_000, maxBytes: nil)
        XCTAssertEqual(lastEmitted?.minSizeBytes, 10_000_000)
        XCTAssertNil(lastEmitted?.maxSizeBytes)
        XCTAssertEqual(sizeButton.visualStyle, .accentActive)
        XCTAssertTrue(FloatingInlineFilterBarView.sizeButtonTitle(for: filterBar.state).hasPrefix("> "))
        XCTAssertEqual(FloatingInlineFilterBarView.sizeButtonTitle(for: FilterState()), L("floatingBar.filter.size"))

        filterBar.clearAllFilters()
        XCTAssertTrue(filterBar.state.isUnconstrained)
        XCTAssertEqual(sizeButton.visualStyle, .inactive)

        // 横向玻璃空态视图：去除了圆形底衬，右侧强调按钮与双行提示清晰对齐
        let emptyView = FloatingGlassEmptyStateView(frame: NSRect(x: 0, y: 0, width: 580, height: 76))
        var actionFired = false
        emptyView.apply(.init(
            symbolName: "magnifyingglass",
            title: "没有找到匹配项",
            subtitle: "当前搜索条件没有匹配的文件，试试调整关键词或筛选条件。",
            actionTitle: "清除筛选条件",
            onAction: { actionFired = true }
        ))
        emptyView.layoutSubtreeIfNeeded()

        XCTAssertTrue(emptyView.iconView.superview === emptyView)
        XCTAssertEqual(emptyView.titleLabel.stringValue, "没有找到匹配项")
        XCTAssertFalse(emptyView.subtitleLabel.isHidden)
        XCTAssertFalse(emptyView.actionButton.isHidden)

        let titleFrame = emptyView.titleLabel.convert(emptyView.titleLabel.bounds, to: emptyView)
        let subtitleFrame = emptyView.subtitleLabel.convert(emptyView.subtitleLabel.bounds, to: emptyView)
        let actionFrame = emptyView.actionButton.convert(emptyView.actionButton.bounds, to: emptyView)
        XCTAssertGreaterThan(titleFrame.width, 60)
        XCTAssertGreaterThan(subtitleFrame.width, 100)
        XCTAssertLessThanOrEqual(subtitleFrame.maxX, actionFrame.minX - 12)
        XCTAssertEqual(actionFrame.maxX, emptyView.bounds.width - 20, accuracy: 1.5)

        emptyView.triggerActionForTesting()
        XCTAssertTrue(actionFired)

        // 双动作胶囊布局：主动作靠右、次动作居左不重叠且皆可独立触发
        var primaryFired = false
        var secondaryFired = false
        emptyView.apply(.init(
            symbolName: "magnifyingglass",
            title: "没有找到匹配项",
            subtitle: "当前仅检索文件名，可开启路径匹配连同目录名一起搜索。",
            actionTitle: "开启路径匹配",
            onAction: { primaryFired = true },
            secondaryActionTitle: "尝试模糊搜索",
            onSecondaryAction: { secondaryFired = true }
        ))
        emptyView.layoutSubtreeIfNeeded()
        XCTAssertFalse(emptyView.actionButton.isHidden)
        XCTAssertFalse(emptyView.secondaryActionButton.isHidden)
        let primaryFrameDual = emptyView.actionButton.convert(emptyView.actionButton.bounds, to: emptyView)
        let secondaryFrameDual = emptyView.secondaryActionButton.convert(emptyView.secondaryActionButton.bounds, to: emptyView)
        XCTAssertLessThan(secondaryFrameDual.maxX, primaryFrameDual.minX)
        emptyView.triggerActionForTesting()
        emptyView.triggerSecondaryActionForTesting()
        XCTAssertTrue(primaryFired)
        XCTAssertTrue(secondaryFired)

        emptyView.apply(.init(
            symbolName: "magnifyingglass",
            title: "没有找到匹配项",
            subtitle: "当前搜索条件没有匹配的文件，试试调整关键词或筛选条件。",
            actionTitle: nil,
            onAction: nil
        ))
        emptyView.layoutSubtreeIfNeeded()
        XCTAssertTrue(emptyView.actionButton.isHidden)
        XCTAssertTrue(emptyView.secondaryActionButton.isHidden)
        let expandedSubtitleFrame = emptyView.subtitleLabel.convert(emptyView.subtitleLabel.bounds, to: emptyView)
        XCTAssertGreaterThan(expandedSubtitleFrame.maxX, actionFrame.minX)
    }

    func testFloatingBarNoMatchActionsAdaptToQueryShapeAndMode() {
        let defaults = UserDefaults.standard
        let hadPrevious = defaults.object(forKey: SearchSession.matchPathDefaultsKey) != nil
        let previousValue = defaults.bool(forKey: SearchSession.matchPathDefaultsKey)
        defaults.set(false, forKey: SearchSession.matchPathDefaultsKey)
        defer {
            if hadPrevious {
                defaults.set(previousValue, forKey: SearchSession.matchPathDefaultsKey)
            } else {
                defaults.removeObject(forKey: SearchSession.matchPathDefaultsKey)
            }
        }

        let controller = FloatingSearchWindowController(engine: SearchEngine())
        _ = controller.window
        let emptyResponse = FfiSearchResponse(
            results: [],
            error: nil,
            isCaseSensitive: false,
            effectiveMode: .auto,
            hint: nil,
            hasMore: false
        )

        // 1. 多词非斜杠查询：主动作优先推荐「开启路径匹配」，次动作「尝试模糊搜索」，点击主动作应激活 Match Path
        controller.searchField.stringValue = "docs report"
        controller.configureMessageView(for: emptyResponse)
        XCTAssertEqual(controller.emptyStateViewForTesting.actionButton.title, L("floatingBar.enableMatchPath"))
        XCTAssertEqual(controller.emptyStateViewForTesting.secondaryActionButton.title, L("floatingBar.enableFuzzy"))
        XCTAssertFalse(controller.session.matchPath)

        // 1b. 含 `in:` 路径作用域语法但未开启 Match Path 时，仍应推荐「开启路径匹配」而非误报已开启
        controller.searchField.stringValue = "in:Desktop docs report"
        controller.configureMessageView(for: emptyResponse)
        XCTAssertEqual(controller.emptyStateViewForTesting.actionButton.title, L("floatingBar.enableMatchPath"))
        XCTAssertEqual(controller.emptyStateViewForTesting.secondaryActionButton.title, L("floatingBar.enableFuzzy"))

        // 点击主动作应激活 Match Path
        controller.emptyStateViewForTesting.triggerActionForTesting()
        XCTAssertTrue(controller.session.matchPath)

        // 切换完整路径匹配应同步更新会话与有效状态属性
        XCTAssertTrue(controller.isMatchPathEffectivelyActive)
        controller.searchInput.toggleMatchPath()
        XCTAssertFalse(controller.session.matchPath)
        XCTAssertFalse(controller.isMatchPathEffectivelyActive)
        controller.searchInput.toggleMatchPath()
        XCTAssertTrue(controller.session.matchPath)
        XCTAssertTrue(controller.isMatchPathEffectivelyActive)

        // 2. 已激活 Match Path 后再无结果：提示 pathHint 并推荐唯一动作「尝试模糊搜索」
        controller.configureMessageView(for: emptyResponse)
        XCTAssertEqual(controller.emptyStateViewForTesting.actionButton.title, L("floatingBar.enableFuzzy"))
        XCTAssertTrue(controller.emptyStateViewForTesting.secondaryActionButton.isHidden)

        // 3. 单词查询且未开启 Match Path：主动作优先「尝试模糊搜索」，次动作「开启路径匹配」
        controller.session.setMatchPath(false)
        controller.searchField.stringValue = "nonexistent"
        controller.configureMessageView(for: emptyResponse)
        XCTAssertEqual(controller.emptyStateViewForTesting.actionButton.title, L("floatingBar.enableFuzzy"))
        XCTAssertEqual(controller.emptyStateViewForTesting.secondaryActionButton.title, L("floatingBar.enableMatchPath"))

        // 4. 模糊模式下无结果：提供「开启路径匹配」，点击后自动退出模糊并激活 Match Path
        controller.emptyStateViewForTesting.triggerActionForTesting()
        XCTAssertEqual(controller.session.mode, .fuzzy)
        controller.configureMessageView(for: emptyResponse)
        XCTAssertEqual(controller.emptyStateViewForTesting.actionButton.title, L("floatingBar.enableMatchPath"))
        controller.emptyStateViewForTesting.triggerActionForTesting()
        XCTAssertEqual(controller.session.mode, .auto)
        XCTAssertTrue(controller.session.matchPath)
    }

    func testFloatingBarLocalizationKeysParity() throws {
        let zhContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings")
        let enContent = try TestFixture.readRepoFile("Lokii/Lokii/Resources/en.lproj/Localizable.strings")

        let requiredKeys = [
            "menu.switchToFloatingBar",
            "menu.switchToStandardWindow",
            "window.switchToFloatingBar",
            "tray.switchToFloatingBar",
            "tray.switchToStandardWindow",
            "prefs.windowMode",
            "prefs.windowMode.standard",
            "prefs.windowMode.floatingBar",
            "prefs.windowMode.description.standard",
            "prefs.windowMode.description.floatingBar",
            "floatingBar.placeholder",
            "floatingBar.expandToStandard",
            "floatingBar.clear",
            "floatingBar.noMatches",
            "floatingBar.enableFuzzy",
            "floatingBar.enableMatchPath",
            "floatingBar.clearFilters",
            "floatingBar.noMatches.filteredHint",
            "floatingBar.noMatches.fuzzyHint",
            "floatingBar.noMatches.multiWordHint",
            "floatingBar.noMatches.pathHint",
            "floatingBar.noMatches.genericHint",
            "floatingBar.filter.size",
            "floatingBar.filter.sizeAny",
            "floatingBar.filter.sizeOver1MB",
            "floatingBar.filter.sizeOver10MB",
            "floatingBar.filter.sizeOver100MB",
            "floatingBar.filter.sizeUnder1MB",
            "floatingBar.ctx.openInStandard",
            "search.ctx.open",
            "search.ctx.revealInFinder",
            "search.ctx.openInTerminal",
            "search.ctx.quickLook",
            "search.ctx.copyPath",
            "search.ctx.copyName",
            "search.empty.excluded.title",
            "search.empty.excluded.tag",
            "search.empty.manageRules",
            "search.error.syntax",
        ]

        for key in requiredKeys {
            XCTAssertTrue(zhContent.contains("\"\(key)\""), "zh-Hans 必须包含 \(key)")
            XCTAssertTrue(enContent.contains("\"\(key)\""), "en 必须包含 \(key)")
        }

        // 自动扫描悬浮条目录全部源码中使用的多语言 Key，防止新增/拆分文件后漏配或拼写错误
        let auditedFiles = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii/FloatingBar") + [
            "Lokii/Lokii/App/WindowPresentationMode.swift",
        ]
        let keyRegex = try NSRegularExpression(pattern: #"(?:L\(|localizedKey:\s*|titleKey:\s*)"([^"]+)""#)
        for file in auditedFiles {
            let source = try TestFixture.readRepoFile(file)
            let range = NSRange(source.startIndex..<source.endIndex, in: source)
            for match in keyRegex.matches(in: source, range: range) {
                if let keyRange = Range(match.range(at: 1), in: source) {
                    let key = String(source[keyRange])
                    XCTAssertTrue(zhContent.contains("\"\(key)\""), "\(file) 使用的 Key 缺失于 zh-Hans: \(key)")
                    XCTAssertTrue(enContent.contains("\"\(key)\""), "\(file) 使用的 Key 缺失于 en: \(key)")
                }
            }
        }

        XCTAssertTrue(zhContent.contains("没有找到匹配项"))
        XCTAssertTrue(zhContent.contains("当前搜索条件没有匹配的文件，试试调整关键词或筛选条件。"))
        XCTAssertTrue(zhContent.contains("清除筛选条件"))

        let controllerSource = try TestFixture.readRepoSwiftFiles(inDirectory: "Lokii/Lokii/FloatingBar")
        XCTAssertFalse(controllerSource.contains("\"search.ctx.reveal\""))
        XCTAssertFalse(controllerSource.contains("\"search.empty.excludedTitle\""))
        XCTAssertFalse(controllerSource.contains("FilterPopoverController"))
        XCTAssertFalse(controllerSource.contains("\"line.3.horizontal.decrease\",\n                title: L(\"floatingBar.noMatches\")"))

        let hostController = FloatingSearchWindowController(engine: SearchEngine())
        hostController.shouldReduceMotion = { true }
        defer { hostController.window?.orderOut(nil) }
        XCTAssertEqual(hostController.glassHostView.layer?.cornerCurve, .continuous)
        XCTAssertEqual(hostController.glassHostView.layer?.masksToBounds, true)
    }

    func testFloatingSearchQuickLookArrowNavigation() {
        let controller = FloatingSearchWindowController(engine: SearchEngine())
        _ = controller.window

        let items = [
            TestFixture.searchResult(name: "one.txt", path: "/tmp/fb_one.txt", extension: "txt"),
            TestFixture.searchResult(name: "off.txt", path: "/Volumes/NAS/fb_off.txt", extension: "txt", isOffline: true),
            TestFixture.searchResult(name: "two.txt", path: "/tmp/fb_two.txt", extension: "txt"),
        ]
        controller.results = items
        controller.tableView.reloadData()
        controller.tableView.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        XCTAssertEqual((controller.previewPanel(nil, previewItemAt: 0) as? NSURL)?.path, "/tmp/fb_one.txt")

        let down = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.numericPad, .function],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 125
        )!
        let up = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [.numericPad, .function],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: "",
            charactersIgnoringModifiers: "",
            isARepeat: false,
            keyCode: 126
        )!
        let space = NSEvent.keyEvent(
            with: .keyDown,
            location: .zero,
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            characters: " ",
            charactersIgnoringModifiers: " ",
            isARepeat: false,
            keyCode: 49
        )!

        // 跳过离线行到第 2 行，到底部继续按 Down 原地停住，按 Up 回到第 0 行
        XCTAssertTrue(controller.previewPanel(nil, handle: down))
        XCTAssertEqual(controller.tableView.selectedRow, 2)
        XCTAssertEqual((controller.previewPanel(nil, previewItemAt: 0) as? NSURL)?.path, "/tmp/fb_two.txt")

        XCTAssertTrue(controller.previewPanel(nil, handle: down))
        XCTAssertEqual(controller.tableView.selectedRow, 2)

        XCTAssertTrue(controller.previewPanel(nil, handle: up))
        XCTAssertEqual(controller.tableView.selectedRow, 0)
        XCTAssertEqual((controller.previewPanel(nil, previewItemAt: 0) as? NSURL)?.path, "/tmp/fb_one.txt")

        XCTAssertFalse(controller.previewPanel(nil, handle: space))
    }

    private func waitForCondition(
        timeout: TimeInterval = 2.0,
        step: TimeInterval = 0.02,
        _ condition: () -> Bool
    ) {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(step))
        }
    }

    func testFloatingBarShowDoesNotScaleContentLayerAndRestoresOpacityOnReopen() throws {
        _ = NSApplication.shared
        let controller = FloatingSearchWindowController(engine: SearchEngine())
        controller.shouldReduceMotion = { false }
        let panel = try XCTUnwrap(controller.window)
        defer { panel.orderOut(nil) }

        controller.showWindow(anchorRect: nil)

        XCTAssertTrue(panel.isVisible)
        XCTAssertNil(controller.contentContainer.layer?.animation(forKey: "floatingSpringScale"))
        XCTAssertTrue(CATransform3DIsIdentity(controller.contentContainer.layer?.transform ?? CATransform3DIdentity))

        waitForCondition { abs(panel.alphaValue - 1.0) <= 0.01 }
        XCTAssertEqual(panel.alphaValue, 1.0, accuracy: 0.01)

        controller.hideWindow(animated: true)
        RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        controller.showWindow(anchorRect: nil)
        RunLoop.main.run(until: Date().addingTimeInterval(0.25))
        waitForCondition { abs(panel.alphaValue - 1.0) <= 0.01 }

        XCTAssertTrue(panel.isVisible)
        XCTAssertEqual(panel.alphaValue, 1.0, accuracy: 0.01)
    }

    func testFloatingBarRespectsReduceMotionOnShowAndHide() throws {
        _ = NSApplication.shared
        let controller = FloatingSearchWindowController(engine: SearchEngine())
        controller.shouldReduceMotion = { true }
        let panel = try XCTUnwrap(controller.window)
        defer { panel.orderOut(nil) }

        controller.showWindow(anchorRect: nil)

        XCTAssertTrue(panel.isVisible)
        XCTAssertEqual(panel.alphaValue, 1.0, accuracy: 0.01)
        XCTAssertTrue(CATransform3DIsIdentity(controller.contentContainer.layer?.transform ?? CATransform3DIdentity))

        controller.hideWindow(animated: true)

        XCTAssertFalse(panel.isVisible)
        XCTAssertEqual(panel.alphaValue, 1.0, accuracy: 0.01)
    }

    func testFloatingSearchResultCellViewRendersLocalizedDisplayNameWithDualHighlights() {
        let cell = FloatingSearchResultCellView(frame: NSRect(x: 0, y: 0, width: 520, height: 54))
        let result = TestFixture.searchResult(
            name: "WeChat.app",
            path: "/Applications/WeChat.app",
            extension: "app",
            isDir: true,
            matchPositions: [FfiMatchRange(start: 0, end: 2)],
            displayName: "微信",
            displayMatchPositions: [FfiMatchRange(start: 0, end: 6)]
        )
        cell.configure(result: result, icon: nil, isOffline: false)

        XCTAssertEqual(cell.nameLabel.stringValue, "微信  WeChat.app")
        XCTAssertEqual(cell.toolTip, "微信 (WeChat.app) · /Applications/WeChat.app")

        let attr = cell.nameLabel.attributedStringValue
        let primaryFont = attr.attribute(.font, at: 0, effectiveRange: nil) as? NSFont
        let secondaryHitFont = attr.attribute(.font, at: 4, effectiveRange: nil) as? NSFont
        let secondaryTailFont = attr.attribute(.font, at: 7, effectiveRange: nil) as? NSFont
        XCTAssertEqual(primaryFont?.pointSize, 14.5)
        XCTAssertTrue(primaryFont?.fontDescriptor.symbolicTraits.contains(.bold) ?? false)
        XCTAssertEqual(secondaryHitFont?.pointSize, 12.5)
        XCTAssertTrue(secondaryHitFont?.fontDescriptor.symbolicTraits.contains(.bold) ?? false)
        XCTAssertEqual(secondaryTailFont?.pointSize, 12.5)
        XCTAssertFalse(secondaryTailFont?.fontDescriptor.symbolicTraits.contains(.bold) ?? true)
    }

    private final class StubIMETextView: NSTextView {
        var stubHasMarkedText = false
        override func hasMarkedText() -> Bool {
            stubHasMarkedText
        }
    }

    func testFloatingScopePillVisibilityHandoffAndVolumeRemovalFallback() throws {
        _ = NSApplication.shared
        let core = InMemoryCoreAdapter()
        let engine = SearchEngine.makeInMemoryForTesting(core: core)
        let controller = FloatingSearchWindowController(engine: engine)
        controller.shouldReduceMotion = { true }
        let panel = try XCTUnwrap(controller.window)
        defer { panel.orderOut(nil) }

        controller.contentContainer.layoutSubtreeIfNeeded()
        XCTAssertTrue(controller.scopePillView.isHidden)
        XCTAssertEqual(controller.scopePillView.frame.width, 0, accuracy: 0.5)

        // 1. 移交卷作用域与子目录作用域时正确显示胶囊、截断标题与完整路径提示
        let onlineVolume = TestFixture.volumeStatus(
            volumeId: "vol-home2",
            configuredPath: "/Volumes/Home2",
            activePath: "/Volumes/Home2",
            displayName: "Home2",
            kind: "network",
            state: .online,
            entryCount: 120
        )
        core.volumeStatuses = [onlineVolume]
        engine.refreshVolumeStatusesSync()
        waitForCondition { engine.getVolumeStatuses().count == 1 }

        let dirScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video/系统架构",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        controller.applyHandoffState(
            SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto, scope: dirScope)
        )
        controller.inputBarContainer.layoutSubtreeIfNeeded()

        XCTAssertFalse(controller.scopePillView.isHidden)
        XCTAssertGreaterThan(controller.scopePillView.frame.width, 0)
        XCTAssertLessThanOrEqual(controller.scopePillView.frame.width, FloatingScopePillView.maxWidth + 0.5)
        XCTAssertEqual(controller.scopePillView.titleLabel.stringValue, "Home2/系统架构")
        XCTAssertTrue(controller.scopePillView.toolTip?.contains("/Volumes/Home2/video/系统架构") ?? false)
        XCTAssertFalse(controller.scopePillView.isOffline)
        XCTAssertEqual(controller.currentHandoffState().scope, dirScope)

        // 2. 卷切换为离线时胶囊呈现弱化离线样式且保留缓存提示
        let offlineVolume = TestFixture.volumeStatus(
            volumeId: "vol-home2",
            configuredPath: "/Volumes/Home2",
            activePath: nil,
            displayName: "Home2",
            kind: "network",
            state: .offline,
            entryCount: 120,
            hasCache: true
        )
        core.volumeStatuses = [offlineVolume]
        engine.refreshVolumeStatusesSync()
        waitForCondition { controller.scopePillView.isOffline }
        XCTAssertTrue(controller.scopePillView.toolTip?.contains(L("search.scopeBar.offlineCache")) ?? false)
        XCTAssertEqual(controller.session.scope, dirScope)

        // 3. 点击胶囊清除按钮后归零作用域并保持搜索框聚焦
        controller.showWindow(anchorRect: nil)
        controller.focusSearchField()
        controller.scopePillView.clearButton.performClick(nil)
        controller.inputBarContainer.layoutSubtreeIfNeeded()

        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)
        XCTAssertEqual(controller.scopePillView.frame.width, 0, accuracy: 0.5)
        let responderAfterClear = panel.firstResponder
        XCTAssertTrue(
            responderAfterClear === controller.searchField || responderAfterClear === controller.searchField.currentEditor()
        )

        // 4. 外部深链接携带新查询时重置作用域
        controller.applyHandoffState(
            SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto, scope: dirScope)
        )
        XCTAssertFalse(controller.scopePillView.isHidden)
        controller.applyExternalSearchRequest(ExternalSearchRequest(query: "readme"))
        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)

        // 5. 已选卷从 engine.volumeStatuses 中彻底移除时自动回落至 .all
        controller.applyHandoffState(
            SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto, scope: dirScope)
        )
        XCTAssertEqual(controller.session.scope, dirScope)
        core.volumeStatuses = []
        engine.refreshVolumeStatusesSync()
        waitForCondition { controller.session.scope == .all }
        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)

        // 6. .localOnly 标题动态读取当前语言，不沿用旧的 locationDisplayName
        let staleLocalScope = SearchScope(
            location: .localOnly,
            directoryPath: nil,
            locationDisplayName: "STALE_LOCAL_NAME",
            focusedDirectoryRoot: nil
        )
        controller.scopePillView.update(scope: staleLocalScope, isOffline: false)
        XCTAssertEqual(controller.scopePillView.titleLabel.stringValue, L("search.sidebar.location.local"))
    }

    func testFloatingBarBackspaceEscAndIMEGuardWithScope() throws {
        _ = NSApplication.shared
        let controller = FloatingSearchWindowController(engine: SearchEngine())
        controller.shouldReduceMotion = { true }
        let panel = try XCTUnwrap(controller.window)
        defer { panel.orderOut(nil) }

        let deepScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video/系统架构",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: "/Volumes/Home2/video"
        )
        controller.applyHandoffState(
            SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto, scope: deepScope)
        )
        controller.showWindow(anchorRect: nil)

        let textView = StubIMETextView(frame: .zero)
        textView.string = ""

        // 1. IME 组字态下空框 Backspace 不得退栈作用域
        XCTAssertTrue(controller.searchField.delegate === controller.searchInput)
        textView.stubHasMarkedText = true
        let consumedByIME = controller.searchInput.control(
            controller.searchField,
            textView: textView,
            doCommandBy: #selector(NSResponder.deleteBackward(_:))
        )
        XCTAssertFalse(consumedByIME)
        XCTAssertEqual(controller.session.scope, deepScope)

        // 2. 非 IME 空框 Backspace 按「子目录 -> 聚焦根 -> 位置 -> 全部位置」逐级退栈
        textView.stubHasMarkedText = false
        XCTAssertTrue(
            controller.searchInput.control(
                controller.searchField,
                textView: textView,
                doCommandBy: #selector(NSResponder.deleteBackward(_:))
            )
        )
        XCTAssertEqual(controller.session.scope.directoryPath, "/Volumes/Home2/video")
        XCTAssertEqual(controller.session.scope.focusedDirectoryRoot, "/Volumes/Home2/video")
        XCTAssertEqual(controller.session.scope.location, .volume(volumeId: "vol-home2"))

        XCTAssertTrue(
            controller.searchInput.control(
                controller.searchField,
                textView: textView,
                doCommandBy: #selector(NSResponder.deleteBackward(_:))
            )
        )
        XCTAssertNil(controller.session.scope.directoryPath)
        XCTAssertNil(controller.session.scope.focusedDirectoryRoot)
        XCTAssertEqual(controller.session.scope.location, .volume(volumeId: "vol-home2"))

        XCTAssertTrue(
            controller.searchInput.control(
                controller.searchField,
                textView: textView,
                doCommandBy: #selector(NSResponder.deleteBackward(_:))
            )
        )
        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)

        // 3. 分层 Esc：有词时先清空词并保留作用域，空词有作用域时先清作用域，最后才关闭窗口
        let volumeScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: nil,
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        controller.applyHandoffState(
            SearchHandoffState(query: "architecture", mode: .auto, caseSensitivity: .auto, scope: volumeScope)
        )
        controller.handleEscape()
        XCTAssertEqual(controller.searchField.stringValue, "")
        XCTAssertEqual(controller.session.scope, volumeScope)
        XCTAssertFalse(controller.scopePillView.isHidden)
        XCTAssertTrue(panel.isVisible)

        controller.handleEscape()
        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)
        XCTAssertTrue(panel.isVisible)

        controller.handleEscape()
        XCTAssertFalse(panel.isVisible)

        // 4. dismissAfterAction 彻底复位回折叠 .all 状态
        controller.showWindow(anchorRect: nil)
        controller.applyHandoffState(
            SearchHandoffState(query: "notes", mode: .auto, caseSensitivity: .auto, scope: volumeScope)
        )
        controller.dismissAfterAction()
        XCTAssertFalse(panel.isVisible)
        XCTAssertEqual(controller.searchField.stringValue, "")
        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)
        XCTAssertEqual(controller.expansionState, .collapsed)
    }

    func testFloatingBarScopedZeroMatchRecovery() throws {
        _ = NSApplication.shared
        let controller = FloatingSearchWindowController(engine: SearchEngine())
        controller.shouldReduceMotion = { true }
        let panel = try XCTUnwrap(controller.window)
        defer { panel.orderOut(nil) }

        let volumeScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: nil,
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        controller.applyHandoffState(
            SearchHandoffState(query: "nonexistent", mode: .auto, caseSensitivity: .auto, scope: volumeScope)
        )
        controller.showWindow(anchorRect: nil)

        let emptyResponse = FfiSearchResponse(
            results: [],
            error: nil,
            isCaseSensitive: false,
            effectiveMode: .auto,
            hint: nil,
            hasMore: false
        )
        controller.configureMessageView(for: emptyResponse)
        XCTAssertEqual(controller.emptyStateViewForTesting.actionButton.title, L("search.empty.searchAllLocations"))
        XCTAssertEqual(
            controller.emptyStateViewForTesting.subtitleLabel.stringValue,
            String(format: L("search.empty.subtitleWithScope"), "nonexistent", "Home2")
        )

        // 叠加行内 in: 条件时给出冲突提示
        controller.searchField.stringValue = "in:/tmp nonexistent"
        controller.configureMessageView(for: emptyResponse)
        XCTAssertEqual(
            controller.emptyStateViewForTesting.subtitleLabel.stringValue,
            String(format: L("search.empty.subtitleWithScopeAndInlineIn"), "in:/tmp nonexistent", "Home2")
        )

        // syntax error 与 exclusion hint 优先级高于作用域零命中按钮
        let hintResponse = FfiSearchResponse(
            results: [],
            error: nil,
            isCaseSensitive: false,
            effectiveMode: .auto,
            hint: "node_modules",
            hasMore: false
        )
        controller.configureMessageView(for: hintResponse)
        XCTAssertEqual(controller.emptyStateViewForTesting.actionButton.title, L("search.empty.manageRules"))

        // 恢复正常零命中并点击「在全部位置中搜索」：清除作用域且保留焦点
        controller.searchField.stringValue = "nonexistent"
        controller.configureMessageView(for: emptyResponse)
        controller.emptyStateViewForTesting.triggerActionForTesting()
        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)
        let responder = panel.firstResponder
        XCTAssertTrue(responder === controller.searchField || responder === controller.searchField.currentEditor())
    }

    func testFloatingBarInitialVolumeStatusesReplayDoesNotClearHandedOffVolumeScope() throws {
        _ = NSApplication.shared
        let core = InMemoryCoreAdapter(volumeStatuses: [])
        let engine = SearchEngine(core: core)
        XCTAssertTrue(engine.volumeStatuses.isEmpty)

        let controller = FloatingSearchWindowController(engine: engine)
        controller.shouldReduceMotion = { true }
        let panel = try XCTUnwrap(controller.window)
        defer { panel.orderOut(nil) }

        let volumeScope = SearchScope(
            location: .volume(volumeId: "vol-home2"),
            directoryPath: "/Volumes/Home2/video",
            locationDisplayName: "Home2",
            focusedDirectoryRoot: nil
        )
        controller.applyHandoffState(
            SearchHandoffState(query: "", mode: .auto, caseSensitivity: .auto, scope: volumeScope)
        )

        // 推进主 RunLoop，确保初始化订阅时排队的异步初始快照重放已执行完毕
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))

        XCTAssertEqual(controller.session.scope, volumeScope)
        XCTAssertFalse(controller.scopePillView.isHidden)

        // 后续真实发布的卷状态移除事件（不含 vol-home2）仍应正常触发回落
        let otherVol = TestFixture.volumeStatus(
            volumeId: "vol-other",
            configuredPath: "/Volumes/Other",
            displayName: "Other",
            kind: "external",
            state: .online,
            entryCount: 1,
            hasCache: true
        )
        core.volumeStatuses = [otherVol]
        engine.refreshVolumeStatusesSync()
        waitForCondition { controller.session.scope == .all }
        XCTAssertEqual(controller.session.scope, .all)
        XCTAssertTrue(controller.scopePillView.isHidden)
    }

    func testSelectRecentSearchUpdatesFilterBadgeAndInlineBarImmediately() {
        _ = NSApplication.shared
        let controller = FloatingSearchWindowController(engine: SearchEngine())
        controller.shouldReduceMotion = { true }
        defer { controller.window?.orderOut(nil) }

        controller.isFilterBarExpanded = true
        controller.selectRecentSearch("type:code notes")

        XCTAssertEqual(controller.searchInput.controlsView.filterButton.activeCount, 1)
        XCTAssertEqual(controller.inlineFilterBar.state.selectedTypes, [.code])
    }

    func testFloatingBarRecordsViewedQueryOnHideClearAndEscapeAndSkipsHandoff() throws {
        _ = NSApplication.shared
        let suiteName = "FloatingBarHistoryTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let syncScheduler = SearchSession.Scheduler(
            background: { $0() },
            main: { $0() },
            mainAfter: { _, work in work.perform() }
        )
        var nextResults: [FfiSearchResult] = []
        let session = SearchSession(
            search: { _ in
                FfiSearchResponse(
                    results: nextResults,
                    error: nil,
                    isCaseSensitive: false,
                    effectiveMode: .auto,
                    hint: nil,
                    hasMore: false
                )
            },
            history: RecentSearchHistory(defaults: defaults),
            scheduler: syncScheduler,
            defaults: defaults
        )
        let controller = FloatingSearchWindowController(engine: SearchEngine(), session: session)
        controller.shouldReduceMotion = { true }
        let panel = try XCTUnwrap(controller.window)
        defer {
            session.invalidate()
            panel.orderOut(nil)
        }

        // 1. 点击清除按钮归档当前有结果查询
        nextResults = [TestFixture.searchResult(name: "report.pdf", path: "/tmp/report.pdf")]
        controller.searchField.stringValue = "report.pdf"
        _ = session.noteQuery("report.pdf")
        controller.performSearch(query: "report.pdf")
        controller.clearButtonClicked()
        XCTAssertEqual(session.history.entries, ["report.pdf"])

        // 2. 按 Esc 清空归档当前有结果查询
        controller.searchField.stringValue = "nginx.conf"
        _ = session.noteQuery("nginx.conf")
        controller.performSearch(query: "nginx.conf")
        controller.handleEscape()
        XCTAssertEqual(session.history.entries, ["nginx.conf", "report.pdf"])

        // 3. 窗口可见时隐藏归档当前有结果查询
        panel.orderFront(nil)
        controller.searchField.stringValue = "Makefile"
        _ = session.noteQuery("Makefile")
        controller.performSearch(query: "Makefile")
        controller.hideWindow(animated: false)
        XCTAssertEqual(session.history.entries, ["Makefile", "nginx.conf", "report.pdf"])

        // 4. 模式切换隐藏（endReason: .modeHandoff）不归档并丢弃候选
        panel.orderFront(nil)
        controller.searchField.stringValue = "handoff_query"
        _ = session.noteQuery("handoff_query")
        controller.performSearch(query: "handoff_query")
        controller.hideWindow(animated: false, endReason: .modeHandoff)
        XCTAssertEqual(session.history.entries, ["Makefile", "nginx.conf", "report.pdf"])
        XCTAssertNil(session.pendingHistoryQuery)

        // 5. 零结果查询关窗/清空均不污染历史
        nextResults = []
        panel.orderFront(nil)
        controller.searchField.stringValue = "nonexistent_xyz"
        _ = session.noteQuery("nonexistent_xyz")
        controller.performSearch(query: "nonexistent_xyz")
        controller.hideWindow(animated: false)
        XCTAssertEqual(session.history.entries, ["Makefile", "nginx.conf", "report.pdf"])

        // 6. 显式删除/清空后隐藏不得复活已删条目
        nextResults = [TestFixture.searchResult(name: "Cargo.toml", path: "/tmp/Cargo.toml")]
        panel.orderFront(nil)
        controller.searchField.stringValue = "Cargo.toml"
        _ = session.noteQuery("Cargo.toml")
        controller.performSearch(query: "Cargo.toml")
        controller.removeRecentSearch("Cargo.toml")
        controller.hideWindow(animated: false)
        XCTAssertFalse(session.history.entries.contains("Cargo.toml"))

        panel.orderFront(nil)
        controller.searchField.stringValue = "Package.swift"
        _ = session.noteQuery("Package.swift")
        controller.performSearch(query: "Package.swift")
        controller.clearRecentSearches()
        controller.hideWindow(animated: false)
        XCTAssertTrue(session.history.entries.isEmpty)
    }

    func testInlineButtonsRefuseFocus() {
        _ = NSApplication.shared
        let pill = FloatingGlassPillButton()
        XCTAssertFalse(pill.acceptsFirstResponder)
        XCTAssertFalse(pill.canBecomeKeyView)
        XCTAssertFalse(pill.needsPanelToBecomeKey)
        XCTAssertTrue(pill.refusesFirstResponder)

        let filterTrigger = FilterTriggerButton()
        XCTAssertFalse(filterTrigger.acceptsFirstResponder)
        XCTAssertFalse(filterTrigger.canBecomeKeyView)
        XCTAssertFalse(filterTrigger.needsPanelToBecomeKey)
        XCTAssertTrue(filterTrigger.refusesFirstResponder)
    }

    func testFloatingSearchFieldCentersTextAndEditorVertically() throws {
        _ = NSApplication.shared
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 400, height: 100),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        defer { window.close() }

        let field = VerticallyCenteredSearchField(frame: NSRect(x: 20, y: 35, width: 300, height: 30))
        field.isBordered = false
        field.isBezeled = false
        field.drawsBackground = false
        field.font = .systemFont(ofSize: 20, weight: .regular)
        let cell = try XCTUnwrap(field.cell as? VerticallyCenteredSearchFieldCell)
        cell.searchButtonCell = nil
        cell.cancelButtonCell = nil
        cell.isScrollable = true
        cell.wraps = false
        window.contentView?.addSubview(field)

        let textRect = cell.searchTextRect(forBounds: field.bounds)
        XCTAssertEqual(textRect.midY, field.bounds.midY, accuracy: 1.0)

        window.makeFirstResponder(field)
        let editor = try XCTUnwrap(field.currentEditor())
        XCTAssertEqual(editor.frame.origin.y, textRect.origin.y, accuracy: 0.5)
        XCTAssertEqual(editor.frame.size.height, textRect.size.height, accuracy: 0.5)
    }
}
