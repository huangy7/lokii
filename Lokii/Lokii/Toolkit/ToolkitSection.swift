import SwiftUI

/// 工具箱侧边栏功能区枚举；仅收录已完整落地的工具模块。
enum ToolkitSection: String, CaseIterable, Identifiable {
    case duplicates

    var id: String { rawValue }

    var title: String {
        switch self {
        case .duplicates:
            return L("toolkit.section.duplicates")
        }
    }

    var iconName: String {
        switch self {
        case .duplicates:
            return "doc.on.doc"
        }
    }

    var iconColor: Color {
        switch self {
        case .duplicates:
            return .blue
        }
    }
}
