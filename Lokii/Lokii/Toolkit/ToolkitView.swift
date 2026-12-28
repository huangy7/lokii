import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// 工具箱主窗口的导航状态容器，用于支持控制器外部切换当前工具页签。
@MainActor
final class ToolkitNavigationState: ObservableObject {
    @Published var selectedSection: ToolkitSection = .largeFiles
}

/// 仿 macOS 系统设置风格的扁平语义色圆角方标图标，供工具箱侧边栏与分类空间分布共用。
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
                .fill(topColor)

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
        }
    }
}

/// 工具箱主视图：采用系统设置风格的可折叠通顶边栏，右侧承载大文件清理主面板或规划占位视图。
struct ToolkitView: View {
    @ObservedObject var navigationState: ToolkitNavigationState
    let largeFilesViewModel: LargeFilesViewModel
    let hostWindowProvider: @MainActor () -> NSWindow?
    let onOpenPreferences: @MainActor () -> Void

    @State private var columnVisibility: NavigationSplitViewVisibility = .all
    @State private var localizationRevision = 0

    var body: some View {
        let _ = localizationRevision

        NavigationSplitView(columnVisibility: $columnVisibility) {
            sidebarContent
                .navigationSplitViewColumnWidth(min: 188, ideal: 200, max: 224)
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
            }

            Section {
                Button {
                    onOpenPreferences()
                } label: {
                    Label(L("toolkit.sidebar.scanSettings"), systemImage: "gearshape")
                        .font(.system(size: 13))
                        .lineLimit(1)
                }
                .buttonStyle(.plain)
            }
        }
        .listStyle(.sidebar)
    }

    private func sidebarRow(for section: ToolkitSection) -> some View {
        HStack(spacing: 9) {
            ToolkitSquircleIcon(
                symbol: section.iconName,
                topColor: section.iconGradientColors.top,
                bottomColor: section.iconGradientColors.bottom,
                isDimmed: !section.isAvailable
            )

            Text(section.title)
                .font(.system(size: 13))
                .foregroundStyle(section.isAvailable ? Color.primary : Color.secondary)
                .lineLimit(1)

            Spacer(minLength: 6)

            if section == .largeFiles {
                SidebarLargeFilesSizeBadge(viewModel: largeFilesViewModel)
            } else {
                Text(L("toolkit.badge.comingSoon"))
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 2)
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

/// 尚未启用的扩展工具占位页：优先使用 Sonoma 原生 ContentUnavailableView。
private struct ToolkitComingSoonPane: View {
    let section: ToolkitSection
    let onBackToLargeFiles: @MainActor () -> Void

    var body: some View {
        Group {
            if #available(macOS 14.0, *) {
                ContentUnavailableView {
                    Label(section.title, systemImage: section.iconName)
                } description: {
                    Text(section.subtitle)
                } actions: {
                    Button(L("toolkit.action.backToLargeFiles")) {
                        onBackToLargeFiles()
                    }
                    .buttonStyle(.bordered)
                }
            } else {
                VStack(spacing: 14) {
                    ToolkitSquircleIcon(
                        symbol: section.iconName,
                        topColor: section.iconGradientColors.top,
                        bottomColor: section.iconGradientColors.bottom
                    )
                    Text(section.title)
                        .font(.system(size: 16, weight: .semibold))
                    Text(section.subtitle)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 340)
                    Button(L("toolkit.action.backToLargeFiles")) {
                        onBackToLargeFiles()
                    }
                    .buttonStyle(.bordered)
                }
                .padding(24)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(nsColor: .windowBackgroundColor))
    }
}
