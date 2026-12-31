import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// 工具箱主窗口的导航状态容器，用于支持控制器外部切换当前工具页签。
@MainActor
final class ToolkitNavigationState: ObservableObject {
    @Published var selectedSection: ToolkitSection = .largeFiles
}

/// 仿 macOS 系统设置风格的高光圆角方标图标，供工具箱侧边栏与分类空间分布共用。
struct ToolkitSquircleIcon: View {
    let symbol: String
    let topColor: Color
    let bottomColor: Color
    var size: CGFloat = 22
    var iconSize: CGFloat = 11.5
    var cornerRadius: CGFloat = 6
    var isDimmed: Bool = false

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                .fill(
                    LinearGradient(
                        colors: [topColor, bottomColor],
                        startPoint: .top,
                        endPoint: .bottom
                    )
                )
                .overlay(
                    RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                        .strokeBorder(
                            LinearGradient(
                                colors: [Color.white.opacity(0.35), Color.clear],
                                startPoint: .top,
                                endPoint: .bottom
                            ),
                            lineWidth: 0.75
                        )
                )

            Image(systemName: symbol)
                .font(.system(size: iconSize, weight: .semibold))
                .foregroundStyle(.white)
        }
        .frame(width: size, height: size)
        .opacity(isDimmed ? 0.72 : 1.0)
    }
}

/// 仅订阅总占用体积的轻量边栏角标，隔离清单内部选中/聚焦变更对整个 `NavigationSplitView` 的级联重绘。
private struct SidebarLargeFilesSizeBadge: View {
    @ObservedObject var viewModel: LargeFilesViewModel

    var body: some View {
        let totalBytes = viewModel.allFilesTotalBytes
        if totalBytes > 0 {
            Text(LargeFilesPane.formatBytes(totalBytes))
                .font(.system(size: 11).monospacedDigit())
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .fixedSize(horizontal: true, vertical: false)
                .layoutPriority(1)
        }
    }
}

/// 工具箱主视图：采用系统设置风格的可折叠通顶边栏，右侧承载三栏大文件清理主面板或规划占位视图。
struct ToolkitView: View {
    @ObservedObject var navigationState: ToolkitNavigationState
    let largeFilesViewModel: LargeFilesViewModel
    let hostWindowProvider: @MainActor () -> NSWindow?
    let onOpenPreferences: @MainActor () -> Void

    @State private var columnVisibility: NavigationSplitViewVisibility = .all
    @State private var localizationRevision = 0
    @Environment(\.colorScheme) private var colorScheme

    private static let sidebarLogoImage: NSImage = {
        let app: NSApplication? = NSApp
        if let appIcon = app?.applicationIconImage {
            return appIcon
        }
        return NSWorkspace.shared.icon(for: .applicationBundle)
    }()

    var body: some View {
        let _ = localizationRevision

        NavigationSplitView(columnVisibility: $columnVisibility) {
            sidebarContent
                .navigationSplitViewColumnWidth(min: 196, ideal: 208, max: 232)
        } detail: {
            detailPane
                .frame(minWidth: 840, maxWidth: .infinity, maxHeight: .infinity)
        }
        .navigationSplitViewStyle(.balanced)
        .navigationTitle(navigationState.selectedSection.title)
        .onReceive(NotificationCenter.default.publisher(for: L10n.languageChangedNotification)) { _ in
            localizationRevision &+= 1
        }
    }

    private var sidebarContent: some View {
        List(selection: Binding<ToolkitSection?>(
            get: { navigationState.selectedSection },
            set: { navigationState.selectedSection = $0 ?? .largeFiles }
        )) {
            Section {
                ForEach(ToolkitSection.allCases) { section in
                    sidebarRow(for: section)
                        .tag(section)
                }
            } header: {
                Text(L("toolkit.sidebar.sectionCleanup"))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.secondary)
            }
        }
        .listStyle(.sidebar)
        .safeAreaInset(edge: .top, spacing: 0) {
            sidebarHeaderBlock
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            sidebarFooterPreferences
        }
    }

    private var sidebarHeaderBlock: some View {
        HStack(spacing: 10) {
            Image(nsImage: Self.sidebarLogoImage)
                .resizable()
                .scaledToFit()
                .frame(width: 36, height: 36)
                .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))

            VStack(alignment: .leading, spacing: 2) {
                Text(L("toolkit.windowTitle"))
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.primary)
                    .lineLimit(1)

                Text(L("toolkit.sidebar.subtitle"))
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }

            Spacer(minLength: 0)
        }
        .padding(.horizontal, 14)
        .padding(.top, 8)
        .padding(.bottom, 14)
    }

    private func sidebarRow(for section: ToolkitSection) -> some View {
        let isSelected = navigationState.selectedSection == section
        let surface = AppearanceTokens.SwiftUISurface(colorScheme: colorScheme)

        return HStack(spacing: 9) {
            ToolkitSquircleIcon(
                symbol: section.iconName,
                topColor: section.iconGradientColors.top,
                bottomColor: section.iconGradientColors.bottom,
                isDimmed: !section.isAvailable && !isSelected
            )

            Text(section.title)
                .font(.system(size: 13))
                .foregroundStyle((section.isAvailable || isSelected) ? Color.primary : Color.secondary)
                .lineLimit(1)

            Spacer(minLength: 6)

            if section == .largeFiles {
                SidebarLargeFilesSizeBadge(viewModel: largeFilesViewModel)
            } else {
                Text(L("toolkit.badge.comingSoon"))
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(isSelected ? Color.white.opacity(0.90) : Color.secondary)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(
                        Capsule()
                            .fill(surface.sidebarComingSoonBadgeFill(isSelected: isSelected))
                    )
            }
        }
        .padding(.vertical, 2)
    }

    private var sidebarFooterPreferences: some View {
        VStack(spacing: 0) {
            Divider()

            Button {
                onOpenPreferences()
            } label: {
                HStack(spacing: 9) {
                    Image(systemName: "gearshape")
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(.secondary)
                        .frame(width: 20)

                    Text(L("toolkit.sidebar.scanSettings"))
                        .font(.system(size: 12.5))
                        .foregroundStyle(.primary)
                        .lineLimit(1)

                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .background(AppearanceTokens.SwiftUISurface(colorScheme: colorScheme).sidebarBackdrop)
    }

    @ViewBuilder
    private var detailPane: some View {
        switch navigationState.selectedSection {
        case .largeFiles:
            LargeFilesPane(viewModel: largeFilesViewModel, hostWindowProvider: hostWindowProvider)
        case .uninstaller:
            ToolkitComingSoonPane(section: navigationState.selectedSection) {
                navigationState.selectedSection = .largeFiles
            }
        }
    }
}

/// 尚未启用的扩展工具占位页：采用居中层次化特性预览布局，展示核心能力规划、预计覆盖目录与主操作入口。
private struct ToolkitComingSoonPane: View {
    private struct PlannedCapability: Identifiable {
        let id: String
        let symbol: String
        let topColor: Color
        let bottomColor: Color
        let title: String
        let description: String
    }

    let section: ToolkitSection
    let onBackToLargeFiles: @MainActor () -> Void

    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        let surface = AppearanceTokens.SwiftUISurface(colorScheme: colorScheme)
        let capabilities = Self.capabilities(for: section)
        let coveragePaths = Self.plannedCoveragePaths(for: section)

        GeometryReader { proxy in
            ScrollView(.vertical, showsIndicators: false) {
                VStack(spacing: 28) {
                    heroHeader(surface: surface)

                    if !capabilities.isEmpty {
                        capabilityGrid(capabilities, surface: surface)
                    }

                    if !coveragePaths.isEmpty {
                        coverageStrip(coveragePaths, surface: surface)
                    }

                    primaryActionButton
                }
                .padding(.horizontal, 36)
                .padding(.vertical, 32)
                .frame(maxWidth: .infinity, minHeight: proxy.size.height)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(nsColor: .textBackgroundColor))
    }

    private func heroHeader(surface: AppearanceTokens.SwiftUISurface) -> some View {
        VStack(spacing: 14) {
            // 原生尺寸绘制徽标并叠加柔光底晕，避免缩放栅格化失真，确保视网膜屏边缘锐利。
            ZStack {
                RoundedRectangle(cornerRadius: 20, style: .continuous)
                    .fill(surface.comingSoonHaloFill(accent: section.iconColor))
                    .frame(width: 76, height: 76)
                    .overlay(
                        RoundedRectangle(cornerRadius: 20, style: .continuous)
                            .strokeBorder(surface.comingSoonHaloBorder(accent: section.iconColor), lineWidth: 1)
                    )

                ToolkitSquircleIcon(
                    symbol: section.iconName,
                    topColor: section.iconGradientColors.top,
                    bottomColor: section.iconGradientColors.bottom,
                    size: 56,
                    iconSize: 25,
                    cornerRadius: 14
                )
                .shadow(
                    color: section.iconGradientColors.bottom.opacity(surface.isDark ? 0.36 : 0.26),
                    radius: 12,
                    x: 0,
                    y: 5
                )
            }
            .background {
                RadialGradient(
                    colors: [
                        section.iconGradientColors.top.opacity(surface.isDark ? 0.16 : 0.10),
                        section.iconGradientColors.bottom.opacity(surface.isDark ? 0.05 : 0.03),
                        Color.clear,
                    ],
                    center: .center,
                    startRadius: 18,
                    endRadius: 220
                )
                .frame(width: 560, height: 340)
                .allowsHitTesting(false)
            }
            .padding(.bottom, 2)

            HStack(spacing: 6) {
                Circle()
                    .fill(section.iconColor)
                    .frame(width: 5.5, height: 5.5)

                Text(L("toolkit.comingSoon.statusBadge"))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(section.iconColor)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 4)
            .background(
                Capsule()
                    .fill(surface.comingSoonStatusFill(accent: section.iconColor))
            )
            .overlay(
                Capsule()
                    .strokeBorder(surface.comingSoonStatusBorder(accent: section.iconColor), lineWidth: 0.75)
            )

            VStack(spacing: 8) {
                Text(section.title)
                    .font(.system(size: 22, weight: .semibold))
                    .foregroundStyle(.primary)

                Text(section.subtitle)
                    .font(.system(size: 13.5))
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .lineSpacing(3.5)
                    .frame(maxWidth: 460)
            }
        }
    }

    private func capabilityGrid(
        _ capabilities: [PlannedCapability],
        surface: AppearanceTokens.SwiftUISurface
    ) -> some View {
        HStack(alignment: .top, spacing: 14) {
            ForEach(capabilities) { capability in
                VStack(alignment: .leading, spacing: 10) {
                    ToolkitSquircleIcon(
                        symbol: capability.symbol,
                        topColor: capability.topColor,
                        bottomColor: capability.bottomColor,
                        size: 30,
                        iconSize: 13.5,
                        cornerRadius: 8
                    )

                    Text(capability.title)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.primary)

                    Text(capability.description)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineSpacing(2.5)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(16)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                .background(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(surface.comingSoonCardFill)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(surface.comingSoonCardBorder, lineWidth: 1)
                )
                .shadow(color: surface.comingSoonCardShadow, radius: 10, x: 0, y: 3)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: 680)
    }

    private func coverageStrip(
        _ paths: [String],
        surface: AppearanceTokens.SwiftUISurface
    ) -> some View {
        VStack(spacing: 8) {
            Text(L("toolkit.uninstaller.coverageLabel"))
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(.tertiary)

            HStack(spacing: 8) {
                ForEach(paths, id: \.self) { path in
                    Text(path)
                        .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .fixedSize(horizontal: true, vertical: false)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(
                            Capsule()
                                .fill(surface.comingSoonPathChipFill)
                        )
                        .overlay(
                            Capsule()
                                .strokeBorder(surface.comingSoonPathChipBorder, lineWidth: 0.75)
                        )
                }
            }
        }
        .frame(maxWidth: 680)
    }

    private var primaryActionButton: some View {
        Button {
            onBackToLargeFiles()
        } label: {
            HStack(spacing: 6) {
                Image(systemName: "arrow.left")
                    .font(.system(size: 11.5, weight: .semibold))
                Text(L("toolkit.action.backToLargeFiles"))
                    .font(.system(size: 13, weight: .semibold))
            }
            .padding(.horizontal, 18)
            .frame(minHeight: 34)
        }
        .buttonStyle(.borderedProminent)
        .tint(.accentColor)
        .clipShape(Capsule())
    }

    private static func capabilities(for section: ToolkitSection) -> [PlannedCapability] {
        switch section {
        case .uninstaller:
            return [
                PlannedCapability(
                    id: "remnants",
                    symbol: "doc.text.magnifyingglass",
                    topColor: Color(red: 1.00, green: 0.67, blue: 0.22),
                    bottomColor: Color(red: 0.96, green: 0.51, blue: 0.00),
                    title: L("toolkit.uninstaller.feature.remnants.title"),
                    description: L("toolkit.uninstaller.feature.remnants.description")
                ),
                PlannedCapability(
                    id: "index",
                    symbol: "bolt.fill",
                    topColor: Color(red: 0.22, green: 0.58, blue: 1.00),
                    bottomColor: Color(red: 0.04, green: 0.44, blue: 0.98),
                    title: L("toolkit.uninstaller.feature.index.title"),
                    description: L("toolkit.uninstaller.feature.index.description")
                ),
                PlannedCapability(
                    id: "safeTrash",
                    symbol: "arrow.uturn.backward.circle.fill",
                    topColor: Color(red: 0.24, green: 0.80, blue: 0.44),
                    bottomColor: Color(red: 0.11, green: 0.66, blue: 0.30),
                    title: L("toolkit.uninstaller.feature.safeTrash.title"),
                    description: L("toolkit.uninstaller.feature.safeTrash.description")
                ),
            ]
        case .largeFiles:
            return []
        }
    }

    private static func plannedCoveragePaths(for section: ToolkitSection) -> [String] {
        switch section {
        case .uninstaller:
            return [
                "~/Library/Containers",
                "~/Library/Caches",
                "~/Library/Preferences",
                "~/Library/Application Support",
            ]
        case .largeFiles:
            return []
        }
    }
}
