import AppKit
import XCTest
@testable import LokiiAppLib

final class AppearanceTokensTests: XCTestCase {
    func testAppearanceToneAndCardSurfaceTokensAcrossLightAndDark() {
        let lightNormal = AppearanceTokens.cardSurface(for: .normal, tone: .light)
        let darkNormal = AppearanceTokens.cardSurface(for: .normal, tone: .dark)
        XCTAssertNotEqual(lightNormal, darkNormal)

        let lightHover = AppearanceTokens.cardSurface(for: .hovered, tone: .light)
        let lightPressed = AppearanceTokens.cardSurface(for: .pressed, tone: .light)
        let lightDisabled = AppearanceTokens.cardSurface(for: .disabled, tone: .light)
        XCTAssertNotEqual(lightHover, lightNormal)
        XCTAssertNotEqual(lightPressed, lightHover)
        XCTAssertNotEqual(lightDisabled, lightNormal)

        let idleAccentDark = AppearanceTokens.cardSurface(for: .normal, accentBorderWhenIdle: true, tone: .dark)
        XCTAssertNotEqual(idleAccentDark.border, darkNormal.border)

        XCTAssertEqual(AppearanceTokens.matchHighlightColor(isSelected: true, tone: .light), AppearanceTokens.selectedForegroundColor())
        XCTAssertEqual(AppearanceTokens.matchHighlightColor(isSelected: true, tone: .dark), AppearanceTokens.selectedForegroundColor())
        XCTAssertEqual(AppearanceTokens.matchHighlightColor(isSelected: false, tone: .light), .labelColor)
        XCTAssertEqual(AppearanceTokens.matchHighlightColor(isSelected: false, tone: .dark), .labelColor)

        XCTAssertNil(AppearanceTokens.nativeGlassTintColor(tone: .light))
        XCTAssertNotNil(AppearanceTokens.nativeGlassTintColor(tone: .dark))
        XCTAssertEqual(
            AppearanceTokens.floatingGlassPillForeground(tone: .prominentAction, appearance: .dark),
            AppearanceTokens.selectedForegroundColor()
        )
        XCTAssertEqual(
            AppearanceTokens.floatingGlassPillForeground(tone: .prominentAction, appearance: .light),
            .controlAccentColor
        )

        func resolveSRGB(_ color: NSColor, under appearanceName: NSAppearance.Name) -> (CGFloat, CGFloat, CGFloat, CGFloat) {
            var rgba: (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
            NSAppearance(named: appearanceName)?.performAsCurrentDrawingAppearance {
                let srgb = color.usingColorSpace(.sRGB)!
                rgba = (srgb.redComponent, srgb.greenComponent, srgb.blueComponent, srgb.alphaComponent)
            }
            return rgba
        }

        let dynamicLabel = AppearanceTokens.dynamic(.labelColor, alpha: 0.78)
        let lightRGBA = resolveSRGB(dynamicLabel, under: .aqua)
        let darkRGBA = resolveSRGB(dynamicLabel, under: .darkAqua)
        XCTAssertNotEqual(lightRGBA.0, darkRGBA.0, accuracy: 0.2)
        XCTAssertEqual(lightRGBA.3, 0.78, accuracy: 0.01)
        XCTAssertEqual(darkRGBA.3, 0.78, accuracy: 0.01)

        // 验证带透明度的 selectedForegroundColor 与 sidebarSelectedBadgeFill 按绘制外观惰性解析
        let selToken = AppearanceTokens.selectedForegroundColor(alpha: 0.82)
        let selBadge = AppearanceTokens.sidebarSelectedBadgeFill()
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            var expectedSel: (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
            var expectedBadge: (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
            NSAppearance(named: name)?.performAsCurrentDrawingAppearance {
                let s1 = NSColor.alternateSelectedControlTextColor.withAlphaComponent(0.82).usingColorSpace(.sRGB)!
                expectedSel = (s1.redComponent, s1.greenComponent, s1.blueComponent, s1.alphaComponent)
                let s2 = NSColor.alternateSelectedControlTextColor.withAlphaComponent(0.22).usingColorSpace(.sRGB)!
                expectedBadge = (s2.redComponent, s2.greenComponent, s2.blueComponent, s2.alphaComponent)
            }
            let actualSel = resolveSRGB(selToken, under: name)
            let actualBadge = resolveSRGB(selBadge, under: name)
            XCTAssertEqual(actualSel.0, expectedSel.0, accuracy: 0.01)
            XCTAssertEqual(actualSel.3, expectedSel.3, accuracy: 0.01)
            XCTAssertEqual(actualBadge.0, expectedBadge.0, accuracy: 0.01)
            XCTAssertEqual(actualBadge.3, expectedBadge.3, accuracy: 0.01)
        }

        // 验证环境外观与视图 effectiveAppearance 不一致时，徽章底色仍按视图自身外观解析，不被环境固化
        var darkBadgeFromLightEnv: (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
        var lightBadgeFromDarkEnv: (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
        NSAppearance(named: .aqua)?.performAsCurrentDrawingAppearance {
            let darkFill = AppearanceTokens.resultVolumeBadgeFill(isSelected: false, tone: .dark)
            darkBadgeFromLightEnv = resolveSRGB(darkFill, under: .darkAqua)
        }
        NSAppearance(named: .darkAqua)?.performAsCurrentDrawingAppearance {
            let lightFill = AppearanceTokens.resultVolumeBadgeFill(isSelected: false, tone: .light)
            lightBadgeFromDarkEnv = resolveSRGB(lightFill, under: .aqua)
        }
        XCTAssertNotEqual(darkBadgeFromLightEnv.0, lightBadgeFromDarkEnv.0, accuracy: 0.2)
        XCTAssertEqual(darkBadgeFromLightEnv.3, 0.09, accuracy: 0.01)
        XCTAssertEqual(lightBadgeFromDarkEnv.3, 0.055, accuracy: 0.01)

        // 侧栏单元非选中徽章底色在相反环境外观下仍应解析为视图有效外观颜色
        let sidebarCell = SidebarTreeCellView(frame: NSRect(x: 0, y: 0, width: 200, height: 28))
        sidebarCell.appearance = NSAppearance(named: .darkAqua)
        NSAppearance(named: .aqua)?.performAsCurrentDrawingAppearance {
            sidebarCell.configure(
                title: "NAS",
                countText: "",
                icon: nil,
                badgeText: "Offline",
                isOffline: true,
                isSyncing: false
            )
        }
        let pillCGColor = sidebarCell.badgePillView.layer?.backgroundColor
        let pillColor = pillCGColor.flatMap { NSColor(cgColor: $0)?.usingColorSpace(.sRGB) }
        var expectedDarkPill: (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
        NSAppearance(named: .darkAqua)?.performAsCurrentDrawingAppearance {
            let srgb = NSColor.secondaryLabelColor.withAlphaComponent(0.14).usingColorSpace(.sRGB)!
            expectedDarkPill = (srgb.redComponent, srgb.greenComponent, srgb.blueComponent, srgb.alphaComponent)
        }
        XCTAssertEqual(pillColor?.redComponent ?? -1, expectedDarkPill.0, accuracy: 0.02)
        XCTAssertEqual(pillColor?.alphaComponent ?? -1, expectedDarkPill.3, accuracy: 0.01)

        XCTAssertNotEqual(
            AppearanceTokens.transientToastStyle(tone: .light),
            AppearanceTokens.transientToastStyle(tone: .dark)
        )

        XCTAssertEqual(AppearanceTone(colorScheme: .dark), .dark)
        XCTAssertEqual(AppearanceTone(colorScheme: .light), .light)
    }

    func testGlassMaterialHostViewSupportsBothNativeAndFallbackAdapters() throws {
        let fallbackHost = GlassMaterialHostView(
            frame: NSRect(x: 0, y: 0, width: 320, height: 60),
            configuration: .init(
                cornerRadius: 20,
                fallbackMaterial: .hudWindow,
                addsFallbackSpecularRim: true,
                forceFallback: true
            )
        )
        let fallbackContent = NSView()
        fallbackHost.installContentView(fallbackContent)
        XCTAssertFalse(fallbackHost.usesNativeGlass)
        let fallbackAdapter = try XCTUnwrap(fallbackHost.adapter as? VisualEffectGlassAdapter)
        XCTAssertEqual(fallbackAdapter.visualEffectView.material, .hudWindow)
        XCTAssertNotNil(fallbackAdapter.specularRimView)
        XCTAssertEqual(fallbackHost.layer?.cornerCurve, .continuous)
        XCTAssertEqual(fallbackHost.layer?.masksToBounds, true)
        XCTAssertEqual(fallbackHost.layer?.allowsEdgeAntialiasing, true)
        XCTAssertNotEqual(fallbackAdapter.visualEffectView.layer?.masksToBounds, true)
        XCTAssertTrue(fallbackContent.isDescendant(of: fallbackAdapter.visualEffectView))

        fallbackHost.updateCornerRadius(14)
        XCTAssertEqual(fallbackHost.layer?.cornerRadius ?? -1, 14, accuracy: 0.001)
        XCTAssertNotEqual(fallbackAdapter.visualEffectView.layer?.masksToBounds, true)
        XCTAssertEqual(fallbackAdapter.specularRimView?.cornerRadius ?? -1, 14, accuracy: 0.001)

        #if compiler(>=6.2)
        if #available(macOS 26.0, *) {
            let nativeHost = GlassMaterialHostView(
                frame: NSRect(x: 0, y: 0, width: 320, height: 60),
                configuration: .init(cornerRadius: 16, fallbackMaterial: .popover)
            )
            let nativeContent = NSView()
            nativeHost.installContentView(nativeContent)
            XCTAssertTrue(nativeHost.usesNativeGlass)
            let nativeAdapter = try XCTUnwrap(nativeHost.adapter as? NativeLiquidGlassAdapter)
            XCTAssertTrue(nativeContent.isDescendant(of: try XCTUnwrap(nativeAdapter.glassView.contentView)))
            nativeHost.updateCornerRadius(24)
            XCTAssertEqual(nativeAdapter.glassView.cornerRadius, 24, accuracy: 0.001)

            nativeHost.appearance = NSAppearance(named: .aqua)
            nativeHost.viewDidChangeEffectiveAppearance()
            XCTAssertNil(nativeAdapter.glassView.tintColor)

            nativeHost.appearance = NSAppearance(named: .darkAqua)
            nativeHost.viewDidChangeEffectiveAppearance()
            XCTAssertNotNil(nativeAdapter.glassView.tintColor)
        }
        #endif
    }

    func testInteractiveSurfaceCardButtonRefusesFocusAndPreservesCardSemantics() {
        let syntaxCard = SyntaxTipCardView(syntaxExample: "type:pdf", descriptionKey: "search.empty.idle.tip.type")
        let recentChip = RecentSearchChipView(query: "report.pdf")
        let actionCard = EmptyActionCardView(
            symbol: "magnifyingglass",
            titleKey: "search.empty.action.tryMatchPath.title",
            subtitleKey: "search.empty.action.tryMatchPath.subtitle"
        )
        let offlineVolume = IdleVolumeChipView(item: IdleVolumeChipItem(
            id: "/volumes/nas",
            displayName: "NAS",
            targetPath: "/Volumes/NAS",
            kind: "network",
            status: .offline(entryCount: 42),
            volumeId: "vol-nas"
        ))

        let allCards: [NSView] = [syntaxCard, recentChip, actionCard, offlineVolume]
        for card in allCards {
            guard let base = card as? InteractiveSurfaceCardButton else {
                return XCTFail("\(type(of: card)) 必须继承 InteractiveSurfaceCardButton")
            }
            XCTAssertFalse(base.acceptsFirstResponder)
            XCTAssertFalse(base.canBecomeKeyView)
            XCTAssertFalse(base.needsPanelToBecomeKey)
            XCTAssertTrue(base.refusesFirstResponder)
        }

        XCTAssertTrue(recentChip.translatesAutoresizingMaskIntoConstraints)
        XCTAssertTrue(offlineVolume.translatesAutoresizingMaskIntoConstraints)
        XCTAssertFalse(syntaxCard.translatesAutoresizingMaskIntoConstraints)
        XCTAssertFalse(actionCard.translatesAutoresizingMaskIntoConstraints)

        // 禁用透明度与离线透明度必须在深浅外观切换后保持
        actionCard.appearance = NSAppearance(named: .darkAqua)
        actionCard.isCardEnabled = false
        actionCard.updateLayer()
        XCTAssertEqual(actionCard.alphaValue, 0.58, accuracy: 0.001)

        offlineVolume.appearance = NSAppearance(named: .aqua)
        offlineVolume.updateLayer()
        XCTAssertEqual(offlineVolume.alphaValue, 0.72, accuracy: 0.001)

        // 悬停状态触发删除按钮显隐且点击模拟不丢失回调
        var clickedQuery: String?
        recentChip.onSelect = { clickedQuery = $0 }
        XCTAssertFalse(recentChip.isRemoveIconActive)
        recentChip.setHoveredForTesting(true)
        XCTAssertTrue(recentChip.isRemoveIconActive)
        recentChip.simulateClick()
        XCTAssertEqual(clickedQuery, "report.pdf")
    }

    func testAppearanceForksAndGlassEffectStayContainedInAppearanceModule() throws {
        let allPaths = try TestFixture.repoSwiftFilePaths(inDirectory: "Lokii/Lokii")
        for path in allPaths where !path.hasPrefix("Lokii/Lokii/Appearance/") {
            let source = try TestFixture.readRepoFile(path)
            XCTAssertFalse(source.contains("bestMatch(from:"), "\(path) 不得包含直接深浅外观分支，应使用 AppearanceTokens / AppearanceTone")
            XCTAssertFalse(source.contains("colorScheme == .dark"), "\(path) 不得包含直接 colorScheme 分支，应使用 AppearanceTokens.SwiftUISurface")
            XCTAssertFalse(source.contains("NSGlassEffectView"), "\(path) 不得直接使用 NSGlassEffectView，应使用 GlassMaterialHostView")
        }

        let tokenManagedFiles = [
            "Lokii/Lokii/Results/SearchResultsTableViews.swift",
            "Lokii/Lokii/FloatingBar/FloatingSearchResultCellView.swift",
            "Lokii/Lokii/SearchWindow/SidebarTreeViewController.swift",
            "Lokii/Lokii/FloatingBar/FloatingSearchWindowController.swift",
        ]
        for path in tokenManagedFiles {
            let source = try TestFixture.readRepoFile(path)
            XCTAssertFalse(source.contains("NSColor.white"), "\(path) 不得硬编码 NSColor.white，应使用 AppearanceTokens")
            XCTAssertFalse(source.contains("NSColor.black"), "\(path) 不得硬编码 NSColor.black，应使用 AppearanceTokens")
            XCTAssertFalse(source.contains("textColor = .white"), "\(path) 不得硬编码 textColor = .white，应使用 AppearanceTokens")
            XCTAssertFalse(source.contains("contentTintColor = .white"), "\(path) 不得硬编码 contentTintColor = .white，应使用 AppearanceTokens")
        }
    }
}
