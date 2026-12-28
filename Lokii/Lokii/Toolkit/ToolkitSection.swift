import SwiftUI

/// 工具箱侧边栏功能区枚举；区分已可用模块与规划中的占位模块。
enum ToolkitSection: String, CaseIterable, Identifiable {
    case largeFiles
    case uninstaller

    var id: String { rawValue }

    var isAvailable: Bool {
        self == .largeFiles
    }

    var title: String {
        switch self {
        case .largeFiles:
            return L("toolkit.section.largeFiles")
        case .uninstaller:
            return L("toolkit.section.uninstaller")
        }
    }

    var subtitle: String {
        switch self {
        case .largeFiles:
            return L("toolkit.section.largeFiles.subtitle")
        case .uninstaller:
            return L("toolkit.section.uninstaller.subtitle")
        }
    }

    var iconName: String {
        switch self {
        case .largeFiles:
            return "square.stack.3d.up.fill"
        case .uninstaller:
            return "trash"
        }
    }

    var iconColor: Color {
        switch self {
        case .largeFiles:
            return .blue
        case .uninstaller:
            return .orange
        }
    }

    var iconGradientColors: (top: Color, bottom: Color) {
        switch self {
        case .largeFiles:
            return (Color(nsColor: .systemBlue), Color(nsColor: .systemBlue))
        case .uninstaller:
            return (Color(nsColor: .systemOrange), Color(nsColor: .systemOrange))
        }
        }
}
