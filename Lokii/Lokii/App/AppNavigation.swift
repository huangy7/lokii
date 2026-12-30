import Foundation

/// 偏好设置侧栏页签标识，供跨窗口导航与原子化打开接口共享，避免散落裸字符串。
enum PreferencesTab: String, Equatable {
    case general
    case shortcuts
    case index
    case privacy
    case about
}

/// 应用级跨窗口导航接缝：让搜索窗口、悬浮搜索条、偏好设置与工具箱在不强转 `AppDelegate` 的前提下请求全局导航与权限引导。
protocol AppNavigation: AnyObject {
    func openPreferences(tab: PreferencesTab?, diagnosticPath: String?)
    func showFDAGuide()
    func checkAndPromptFDA()
    @MainActor func openToolkit(section: ToolkitSection, scopePath: String?)
}

extension AppNavigation {
    func openPreferences() {
        openPreferences(tab: nil, diagnosticPath: nil)
    }

    func openIndexPreferences(diagnosticPath: String? = nil) {
        openPreferences(tab: .index, diagnosticPath: diagnosticPath)
    }
}
