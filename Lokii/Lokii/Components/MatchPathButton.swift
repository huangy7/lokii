import AppKit

/// 搜索框内联完整路径匹配模式控制按钮。
/// 三态视觉：幽灵浅灰（未开启）/ 柔和微光（查询显式含 `/` 或 `in:`）/ 强调色实心（锁定开启匹配完整路径）。
final class MatchPathButton: InlinePillButton {
    override var buttonText: String { "/" }
    override var labelFont: NSFont { .monospacedSystemFont(ofSize: 11, weight: .semibold) }
    override var slashReversed: Bool { true }

    override func tooltipText(for state: VisualState) -> String {
        switch state {
        case .inactive:
            return L("search.matchPath.inactive")
        case .inactiveSlashed:
            return L("search.matchPath.pausedInFuzzy")
        case .autoActive:
            return L("search.matchPath.autoActive")
        case .locked:
            return L("search.matchPath.locked")
        }
    }
}
