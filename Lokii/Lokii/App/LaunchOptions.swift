import AppKit

/// 统一解析应用启动命令行参数与登录项启动事件，
/// 确保 `--background` 与 `--check-disk-access` 在启动入口与单实例锁间共享同一套判定并跳过 `argv[0]`。
struct LaunchOptions: Equatable {
    static let backgroundFlag = "--background"
    static let diskAccessProbeFlag = "--check-disk-access"

    private let flags: [String]

    init(arguments: [String] = CommandLine.arguments) {
        self.flags = Array(arguments.dropFirst())
    }

    var isDiskAccessProbe: Bool {
        flags.contains(Self.diskAccessProbeFlag)
    }

    var hasBackgroundFlag: Bool {
        flags.contains(Self.backgroundFlag)
    }

    var shouldActivateExistingInstance: Bool {
        !hasBackgroundFlag
    }

    func shouldLaunchInBackground(event: NSAppleEventDescriptor?) -> Bool {
        if hasBackgroundFlag { return true }
        guard let event, event.eventClass == kCoreEventClass, event.eventID == kAEOpenApplication else {
            return false
        }
        return event.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue == keyAELaunchedAsLogInItem
    }
}
