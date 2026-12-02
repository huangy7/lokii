import AppKit
import SwiftUI

private extension View {
    @ViewBuilder
    func removeToolkitSidebarToggleIfAvailable() -> some View {
        if #available(macOS 14.0, *) {
            self.toolbar(removing: .sidebarToggle)
        } else {
            self
        }
    }
}

/// 工具箱主窗口的导航状态容器，用于支持控制器外部切换当前工具页签。
@MainActor
final class ToolkitNavigationState: ObservableObject {
    @Published var selectedSection: ToolkitSection = .duplicates
}

/// 工具箱主视图：左侧展示功能区导航栏，右侧承载对应工具面板。
struct ToolkitView: View {
    @ObservedObject var navigationState: ToolkitNavigationState
    @ObservedObject var duplicatesViewModel: DuplicatesViewModel
    let hostWindowProvider: @MainActor () -> NSWindow?

    @State private var localizationRevision = 0

    var body: some View {
        let _ = localizationRevision

        NavigationSplitView(columnVisibility: .constant(.all)) {
            List(selection: Binding<ToolkitSection?>(
                get: { navigationState.selectedSection },
                set: { navigationState.selectedSection = $0 ?? .duplicates }
            )) {
                ForEach(ToolkitSection.allCases) { section in
                    Label {
                        Text(section.title)
                            .lineLimit(1)
                    } icon: {
                        SidebarItemIcon(item: SidebarItem(
                            id: section.id,
                            title: section.title,
                            icon: section.iconName,
                            iconColor: section.iconColor
                        ))
                    }
                    .tag(section)
                }
            }
            .listStyle(.sidebar)
            .navigationSplitViewColumnWidth(min: 170, ideal: 190, max: 230)
        } detail: {
            detailPane
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .navigationSplitViewStyle(.balanced)
        .navigationTitle(navigationState.selectedSection.title)
        .removeToolkitSidebarToggleIfAvailable()
        .frame(minWidth: 780, idealWidth: 940, minHeight: 520, idealHeight: 640)
        .onReceive(NotificationCenter.default.publisher(for: L10n.languageChangedNotification)) { _ in
            localizationRevision &+= 1
        }
    }

    @ViewBuilder
    private var detailPane: some View {
        switch navigationState.selectedSection {
        case .duplicates:
            DuplicatesPane(viewModel: duplicatesViewModel, hostWindowProvider: hostWindowProvider)
        }
    }
}
