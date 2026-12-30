import AppKit
import XCTest
@testable import LokiiAppLib

final class SonomaConvergenceTests: XCTestCase {
    func testSonomaStyleTokens() {
        XCTAssertEqual(SonomaStyle.Radius.control, 5)
        XCTAssertEqual(SonomaStyle.Radius.button, 6)
        XCTAssertEqual(SonomaStyle.Radius.card, 8)
        XCTAssertEqual(SonomaStyle.Radius.hud, 10)
        XCTAssertEqual(SonomaStyle.Radius.panel, 12)
        XCTAssertEqual(SonomaStyle.FontSize.emptyTitle, 17)
        XCTAssertEqual(SonomaStyle.FontSize.body, NSFont.systemFontSize)
        XCTAssertEqual(SonomaStyle.FontSize.callout, 12)
        XCTAssertEqual(SonomaStyle.FontSize.small, NSFont.smallSystemFontSize)
        XCTAssertEqual(SonomaStyle.body().pointSize, 13)
        XCTAssertEqual(SonomaStyle.small(.medium).pointSize, 11)
        XCTAssertEqual(SonomaStyle.selectionTextColor(emphasized: true), .alternateSelectedControlTextColor)
        XCTAssertEqual(SonomaStyle.selectionTextColor(emphasized: false), .labelColor)
        XCTAssertEqual(SonomaStyle.secondarySelectionTextColor(emphasized: false), .secondaryLabelColor)
    }

    func testNoGlassEffectViewReferencesRemain() throws {
        let files = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii")
        for file in files {
            let src = try TestFixture.readRepoFile(file)
            XCTAssertFalse(src.contains("NSGlassEffectView"), "\(file) 仍引用 NSGlassEffectView")
        }
    }

    func testFloatingPanelUsesSonomaMaterialAndFixedRadius() throws {
        XCTAssertEqual(FloatingSearchBarLayout.panelCornerRadius, 12)
        XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .collapsed), 12)
        XCTAssertEqual(FloatingSearchBarLayout.cornerRadius(for: .results(count: 3)), 12)

        let layout = try TestFixture.readRepoFile("Lokii/Lokii/App/WindowPresentationMode.swift")
        XCTAssertFalse(layout.contains("collapsedCornerRadius"))
        XCTAssertFalse(layout.contains("expandedCornerRadius"))

        let controller = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift")
        XCTAssertTrue(controller.contains("visualView.material = .popover"))
        XCTAssertFalse(controller.contains("visualView.material = .hudWindow"))
        XCTAssertFalse(controller.contains("FloatingBarSpecularRimView"))

        let backing = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingBarBackingViews.swift")
        XCTAssertFalse(backing.contains("FloatingBarSpecularRimView"))
    }

    func testInlinePillAndFilterTriggerUseSonomaPaletteWithoutPulse() throws {
        let pill = InlinePillButton()
        XCTAssertEqual(pill.intrinsicContentSize, NSSize(width: 28, height: 22))
        XCTAssertFalse(pill.acceptsFirstResponder)

        let trigger = FilterTriggerButton()
        XCTAssertEqual(trigger.intrinsicContentSize, NSSize(width: 32, height: 24))
        XCTAssertFalse(trigger.acceptsFirstResponder)
        XCTAssertFalse(trigger.canBecomeKeyView)

        let src = try TestFixture.readRepoFile("Lokii/Lokii/Components/InlinePillButton.swift")
        XCTAssertFalse(src.contains("func pulse()"))
        XCTAssertFalse(src.contains("NSColor.white"))
        XCTAssertTrue(src.contains("alternateSelectedControlTextColor"))
        XCTAssertTrue(src.contains("SonomaStyle.Radius.button"))

        let toolbarSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift")
        XCTAssertFalse(toolbarSrc.contains("xRadius: 6"))
        XCTAssertTrue(toolbarSrc.contains("SonomaStyle.Radius.button"))
    }

    func testFloatingFilterPillsUseSonomaControlGeometry() throws {
        let small = FloatingGlassPillButton()
        small.title = "PDF"
        small.visualStyle = .inactive
        XCTAssertEqual(small.intrinsicContentSize.height, 26)

        let prominent = FloatingGlassPillButton()
        prominent.title = "继续"
        prominent.visualStyle = .prominentAction
        XCTAssertEqual(prominent.intrinsicContentSize.height, 28)

        let inlineSrc = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingBarInlineViews.swift")
        XCTAssertFalse(inlineSrc.contains("cornerRadius: 6.5"))
        XCTAssertFalse(inlineSrc.contains("bestMatch(from: [.darkAqua, .aqua])"))
        XCTAssertTrue(inlineSrc.contains("separatorColor"))

        let scopeSrc = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingScopePillView.swift")
        XCTAssertFalse(scopeSrc.contains("withAlphaComponent(0.20)"))
        XCTAssertTrue(scopeSrc.contains("SonomaStyle.Radius.button"))
    }

    func testFloatingResultCellUsesSonomaTypographyAndSelection() throws {
        let cell = FloatingSearchResultCellView()
        XCTAssertEqual(cell.nameLabel.font?.pointSize, 14.5)
        XCTAssertEqual(cell.pathLabel.font?.pointSize, 12)

        let src = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingSearchResultCellView.swift")
        XCTAssertFalse(src.contains("NSColor.white"))
        XCTAssertTrue(src.contains("alternateSelectedControlTextColor"))
        XCTAssertTrue(src.contains("selectedContentBackgroundColor"))
        XCTAssertTrue(src.contains("insetBy(dx: 8, dy: 1)"))
        XCTAssertTrue(src.contains("SonomaStyle.Radius.button"))
    }

    func testHistoryDropdownAndToastAreSonomaNative() throws {
        let dropdown = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/RecentSearchDropdownController.swift")
        XCTAssertTrue(dropdown.contains("SonomaStyle.Radius.panel"))
        XCTAssertFalse(dropdown.contains("RecentSearchDropdownRimView"))
        XCTAssertFalse(dropdown.contains("addCursorRect(bounds, cursor: .pointingHand)"))
        XCTAssertTrue(dropdown.contains("selectedContentBackgroundColor"))

        let toastSources = try TestFixture.readRepoFiles([
            "Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift",
            "Lokii/Lokii/FloatingBar/FloatingSearchWindowController+Search.swift",
        ])
        XCTAssertTrue(toastSources.contains("material = .hudWindow"))
        XCTAssertTrue(toastSources.contains("blendingMode = .withinWindow"))
        XCTAssertFalse(toastSources.contains("NSColor.black.withAlphaComponent(0.72)"))
    }

    func testFilterPopoverUsesNativeControlsAndNoHandPickedBackground() throws {
        let src = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/FilterPopoverView.swift")
        XCTAssertFalse(src.contains("Color(red: 0.14, green: 0.145, blue: 0.165)"))
        XCTAssertFalse(src.contains("Color(red: 0.965, green: 0.968, blue: 0.978)"))
        XCTAssertTrue(src.contains("toggleStyle(.checkbox)"))
        XCTAssertTrue(src.contains("Picker("))
        XCTAssertFalse(src.contains("RoundedRectangle(cornerRadius: 14"))
        XCTAssertFalse(src.contains("checkboxIndicator"))
    }

    func testMainSearchFieldAndSidebarUseSonomaDefaults() throws {
        let windowSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SearchWindow.swift")
        XCTAssertTrue(windowSrc.contains("SonomaStyle.body()"))
        XCTAssertTrue(windowSrc.contains("focusRingType = .default"))
        XCTAssertFalse(windowSrc.contains("searchDivider"))
        XCTAssertFalse(windowSrc.contains("contentView?.wantsLayer = true"))

        XCTAssertTrue(windowSrc.contains("pinButton.state = isPinned ? .on : .off"))

        let toolbarSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SearchWindowToolbar.swift")
        XCTAssertTrue(toolbarSrc.contains("pinButton.isBordered = true"))
        XCTAssertFalse(toolbarSrc.contains("pinButton.isBordered = false"))

        let sidebarSrc = try TestFixture.readRepoFile("Lokii/Lokii/SearchWindow/SidebarTreeViewController.swift")
        XCTAssertFalse(sidebarSrc.contains("outlineView.rowHeight = 24"))
        XCTAssertFalse(sidebarSrc.contains("textColor = .white"))
        XCTAssertTrue(sidebarSrc.contains("rowSizeStyle = .default"))
    }

    func testResultTableUsesNativeZebraAndSemanticSelection() throws {
        let tableSrc = try TestFixture.readRepoFile("Lokii/Lokii/Results/SearchResultsTableViews.swift")
        XCTAssertFalse(tableSrc.contains("lastRowRect"))
        XCTAssertFalse(tableSrc.contains("textColor = .white"))
        XCTAssertFalse(tableSrc.contains("bestMatch(from: [.darkAqua, .aqua])"))
        XCTAssertTrue(tableSrc.contains("SonomaStyle.selectionTextColor"))
        XCTAssertTrue(tableSrc.contains("SonomaStyle.secondarySelectionTextColor"))

        let bottomSrc = try TestFixture.readRepoFile("Lokii/Lokii/Results/SearchResultsViewController+BottomBar.swift")
        XCTAssertFalse(bottomSrc.contains("LoadMorePillButton"))
        XCTAssertFalse(bottomSrc.contains("StatusFeedbackCapsuleView()"))
        XCTAssertTrue(bottomSrc.contains("SonomaStyle.small()"))

        let scopeSrc = try TestFixture.readRepoFile("Lokii/Lokii/Results/SearchScopeBarView.swift")
        XCTAssertFalse(scopeSrc.contains("pointingHand"))
        XCTAssertFalse(scopeSrc.contains("class LoadMorePillButton"))
    }

    func testEmptyStateAndBannerAreSonomaConverged() throws {
        let emptySources = try TestFixture.readRepoFiles([
            "Lokii/Lokii/Results/SearchResultsEmptyStateViews.swift",
            "Lokii/Lokii/Results/SearchResultsViewController+EmptyState.swift",
        ])
        XCTAssertFalse(emptySources.contains("pointingHand"))
        XCTAssertFalse(emptySources.contains("bestMatch(from: [.darkAqua, .aqua])"))
        XCTAssertFalse(emptySources.contains("class StatusFeedbackCapsuleView"))
        XCTAssertTrue(emptySources.contains("SonomaStyle.FontSize.emptyTitle"))

        let bannerSrc = try TestFixture.readRepoFile("Lokii/Lokii/Components/VolumeBannerView.swift")
        XCTAssertFalse(bannerSrc.contains("pointingHand"))
        XCTAssertFalse(bannerSrc.contains("bezelColor = .controlAccentColor"))
        XCTAssertTrue(bannerSrc.contains("SonomaStyle.body()"))
    }

    func testPreferencesUseNativeControls() throws {
        let pwc = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/PreferencesWindowController.swift")
        XCTAssertTrue(pwc.contains("toolbarStyle = .preference"))

        let general = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/PreferencesGeneralPane.swift")
        XCTAssertFalse(general.contains("SettingsSegmentedControl"))
        XCTAssertFalse(general.contains("SettingsNumberStepper"))
        XCTAssertTrue(general.contains("pickerStyle(.segmented)"))

        let components = try TestFixture.readRepoFile("Lokii/Lokii/Components/SettingsComponents.swift")
        XCTAssertFalse(components.contains("struct SettingsSegmentedControl"))
        XCTAssertFalse(components.contains("struct SettingsNumberStepper"))
    }

    func testIndexPreferencesUseSonomaSurfaces() throws {
        let sources = try TestFixture.readRepoFiles([
            "Lokii/Lokii/Preferences/PreferencesIndexPane.swift",
            "Lokii/Lokii/Preferences/SettingsPathRow.swift",
            "Lokii/Lokii/Preferences/ManagedVolumeRows.swift",
            "Lokii/Lokii/Preferences/IndexPathDiagnosticSection.swift",
        ])
        XCTAssertFalse(sources.contains("frame(width: 2.5"))
        XCTAssertFalse(sources.contains("size: 9)"))
        XCTAssertFalse(sources.contains("size: 9.5"))
        XCTAssertFalse(sources.contains("size: 10)"))
        XCTAssertFalse(sources.contains("size: 10.5"))
        XCTAssertFalse(sources.contains("monospaced"))
        XCTAssertTrue(sources.contains("SonomaStyle"))
    }

    func testToolkitUsesSonomaSurfaces() throws {
        let pane = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/LargeFilesPane.swift")
        XCTAssertFalse(pane.contains("textBackgroundColor"))
        XCTAssertFalse(pane.contains("clipShape(Capsule())"))
        XCTAssertTrue(pane.contains("windowBackgroundColor"))
        XCTAssertTrue(pane.contains("ContentUnavailableView"))

        let support = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/LargeFilesSupportingViews.swift")
        XCTAssertFalse(support.contains("minHeight: 54"))
        XCTAssertTrue(support.contains("minHeight: 44"))

        let toolkit = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/ToolkitView.swift")
        XCTAssertFalse(toolkit.contains("LinearGradient"))
        XCTAssertFalse(toolkit.contains("safeAreaInset(edge: .top)"))
        XCTAssertTrue(toolkit.contains("ContentUnavailableView"))
    }

    func testGlobalSonomaInvariants() throws {
        let files = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii")
        for file in files {
            let src = try TestFixture.readRepoFile(file)
            XCTAssertFalse(src.contains("pointingHand"), "\(file) 仍使用手型光标")
            XCTAssertFalse(src.contains("NSGlassEffectView"), "\(file) 仍引用 NSGlassEffectView")
        }

        let recorder = try TestFixture.readRepoFile("Lokii/Lokii/KeyboardShortcuts/RecorderCocoa.swift")
        XCTAssertTrue(recorder.contains("SonomaStyle") || recorder.contains("bezelStyle = .rounded"))

        let scan = try TestFixture.readRepoFile("Lokii/Lokii/Components/VolumeScanPopoverView.swift")
        XCTAssertFalse(scan.contains("size: 10.5"))
        XCTAssertTrue(scan.contains("ProgressView"))

        let icon = try TestFixture.readRepoFile("Lokii/Lokii/Core/FileIconResolver.swift")
        XCTAssertFalse(icon.contains("bestMatch(from: [.darkAqua, .aqua])"))
        XCTAssertTrue(icon.contains("quaternaryLabelColor") || icon.contains("controlBackgroundColor"))

        let fda = try TestFixture.readRepoFile("Lokii/Lokii/Components/FDAGuideView.swift")
        XCTAssertFalse(fda.contains("NSCursor.pointingHand"))
        XCTAssertFalse(fda.contains("shimmer"))
    }

    func testRecentSearchChipRemoveButtonReceivesHitTest() {
        _ = NSApplication.shared
        let chip = RecentSearchChipView(query: "report")
        chip.frame = NSRect(x: 0, y: 0, width: 220, height: 28)
        chip.setHoveredForTesting(true)
        chip.layoutSubtreeIfNeeded()
        let removeButton = chip.subviews.compactMap { $0 as? RecentSearchRemoveButton }.first
        XCTAssertNotNil(removeButton)
        guard let removeButton else { return }
        XCTAssertFalse(removeButton.isHidden)
        let point = chip.convert(NSPoint(x: removeButton.bounds.midX, y: removeButton.bounds.midY), from: removeButton)
        let hit = chip.hitTest(point)
        XCTAssertTrue(hit === removeButton || hit?.isDescendant(of: removeButton) == true, "点击移除按钮应命中内部按钮而不是外层搜索胶囊")
    }

    func testFloatingResultCellUnemphasizedSelectedOfflineColors() {
        let cell = FloatingSearchResultCellView(frame: NSRect(x: 0, y: 0, width: 540, height: 44))
        let offline = TestFixture.searchResult(
            name: "Archive",
            path: "/Volumes/NAS/Archive",
            isDir: true,
            size: 0,
            isOffline: true
        )
        cell.configure(result: offline, icon: nil, isOffline: true)
        cell.setRowSelection(selected: false, emphasized: false)
        XCTAssertEqual(cell.nameLabel.textColor, .secondaryLabelColor)
        cell.setRowSelection(selected: true, emphasized: false)
        XCTAssertEqual(cell.nameLabel.textColor, .labelColor)
        XCTAssertEqual(cell.pathLabel.textColor, .secondaryLabelColor)
        cell.setRowSelection(selected: true, emphasized: true)
        XCTAssertEqual(cell.nameLabel.textColor, .alternateSelectedControlTextColor)
    }

    func testSearchTextTableCellViewSelectionColors() {
        let cell = SearchTextTableCellView()
        let field = NSTextField(labelWithString: "2026")
        cell.addSubview(field)
        cell.textField = field
        cell.applyContent(string: "2026", font: .systemFont(ofSize: 13), color: .secondaryLabelColor, alignment: .right)
        XCTAssertEqual(field.textColor, .secondaryLabelColor)
        cell.backgroundStyle = .emphasized
        XCTAssertEqual(field.textColor, .alternateSelectedControlTextColor)
        cell.backgroundStyle = .normal
        XCTAssertEqual(field.textColor, .secondaryLabelColor)
    }

    func testFloatingFilterPillDoesNotStealFocus() {
        _ = NSApplication.shared
        let pill = FloatingGlassPillButton()
        XCTAssertFalse(pill.acceptsFirstResponder)
        XCTAssertFalse(pill.canBecomeKeyView)
    }

    func testNoHandMixedAppearanceSwitchesRemain() throws {
        let files = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii")
        for file in files {
            let src = try TestFixture.readRepoFile(file)
            XCTAssertFalse(src.contains("bestMatch(from:"), "\(file) 仍手算深浅外观")
            XCTAssertFalse(src.contains("colorScheme == .dark"), "\(file) 仍手算深浅外观")
        }
    }

    func testRemainingResidualStylesAreConverged() throws {
        let inlineFloat = try TestFixture.readRepoFile("Lokii/Lokii/FloatingBar/FloatingBarInlineViews.swift")
        XCTAssertFalse(inlineFloat.contains("size: 13.5"))

        let support = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/LargeFilesSupportingViews.swift")
        XCTAssertFalse(support.contains("cornerRadius: 6.5"))

        let pane = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/LargeFilesPane.swift")
        XCTAssertFalse(pane.contains("yyyy/M/d HH:mm"))
        XCTAssertTrue(pane.contains("dateStyle = .medium"))
        XCTAssertFalse(pane.contains("useInlineStyle"))

        let diag = try TestFixture.readRepoFile("Lokii/Lokii/Preferences/IndexPathDiagnosticSection.swift")
        XCTAssertFalse(diag.contains("Capsule()"))

        let fda = try TestFixture.readRepoFile("Lokii/Lokii/Components/FDAGuideView.swift")
        XCTAssertFalse(fda.contains("LinearGradient"))
        XCTAssertFalse(fda.contains("Capsule()"))

        let volPicker = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/VolumeScopePicker.swift")
        XCTAssertFalse(volPicker.contains("useInlineStyle"))
        let sizePicker = try TestFixture.readRepoFile("Lokii/Lokii/Toolkit/ToolkitMinSizePicker.swift")
        XCTAssertFalse(sizePicker.contains("useInlineStyle"))
        XCTAssertTrue(sizePicker.contains(".pickerStyle(.radioGroup)"))
    }

    @MainActor
    func testResultColumnsCapFixedColumnWidths() {
        let controller = SearchResultsViewController()
        _ = controller.view
        controller.view.frame = NSRect(x: 0, y: 0, width: 1038, height: 622)
        controller.view.layoutSubtreeIfNeeded()
        let columns = controller.tableView.tableColumns
        func col(_ id: NSUserInterfaceItemIdentifier) -> NSTableColumn? {
            columns.first { $0.identifier == id }
        }
        let name = col(.columnName)
        let path = col(.columnPath)
        let size = col(.columnSize)
        let modified = col(.columnModified)
        let created = col(.columnCreated)
        let ext = col(.columnExtension)
        XCTAssertNotNil(name); XCTAssertNotNil(path); XCTAssertNotNil(size); XCTAssertNotNil(modified)
        XCTAssertTrue(name?.resizingMask.contains(.autoresizingMask) == true)
        XCTAssertTrue(path?.resizingMask.contains(.autoresizingMask) == true)
        XCTAssertFalse(size?.resizingMask.contains(.autoresizingMask) == true)
        XCTAssertFalse(modified?.resizingMask.contains(.autoresizingMask) == true)
        XCTAssertLessThanOrEqual(size?.maxWidth ?? 999, 120)
        XCTAssertLessThanOrEqual(ext?.maxWidth ?? 999, 120)
        XCTAssertLessThanOrEqual(modified?.maxWidth ?? 999, 220)
        XCTAssertLessThanOrEqual(created?.maxWidth ?? 999, 220)
        XCTAssertLessThanOrEqual(size?.width ?? 999, 120)
        XCTAssertLessThanOrEqual(modified?.width ?? 999, 220)
        let visible = columns.filter { !$0.isHidden }
        let totalWidth = visible.reduce(CGFloat(0)) { $0 + $1.width }
        XCTAssertLessThanOrEqual(totalWidth, controller.tableView.bounds.width + 1.0, "可见列宽总和不得超过表格宽度，不能把末列挤出视口")
        XCTAssertGreaterThanOrEqual(totalWidth, controller.tableView.bounds.width - 16.0, "可见列宽总和应基本铺满表格宽度")
    }
}
