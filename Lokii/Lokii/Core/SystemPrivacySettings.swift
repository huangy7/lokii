import AppKit
import Foundation

/// 统一管理 macOS「系统设置 → 隐私与安全性」各子面板的深链接与兼容回退，
/// 避免各处硬编码 URL 产生版本漂移，并提供可注入的打开器供单测验证。
enum SystemPrivacySettings {
    enum Pane: String, CaseIterable, Equatable {
        case fullDiskAccess = "Privacy_AllFiles"
        case filesAndFolders = "Privacy_FilesAndFolders"
        case automation = "Privacy_Automation"
        case inputMonitoring = "Privacy_ListenEvent"

        var candidateURLStrings: [String] {
            [
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?\(rawValue)",
                "x-apple.systempreferences:com.apple.preference.security?\(rawValue)",
            ]
        }
    }

    @discardableResult
    static func open(
        _ pane: Pane,
        openURL: (URL) -> Bool = { NSWorkspace.shared.open($0) }
    ) -> Bool {
        for rawValue in pane.candidateURLStrings {
            guard let url = URL(string: rawValue) else { continue }
            if openURL(url) {
                return true
            }
        }
        return false
    }
}
