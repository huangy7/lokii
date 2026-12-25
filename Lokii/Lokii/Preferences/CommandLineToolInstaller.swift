import Foundation

/// 负责 `/usr/local/bin/lokii` 软链接的探测、安装与卸载，支持注入提权命令执行器以便单测。
struct CommandLineToolInstaller {
    enum PrivilegedOutcome {
        case success
        case cancelled
        case failed(detail: String)
    }

    let source: String
    let target: String
    let fileManager: FileManager
    let runPrivilegedShell: (String) -> PrivilegedOutcome

    init(
        source: String,
        target: String = "/usr/local/bin/lokii",
        fileManager: FileManager = .default,
        runPrivilegedShell: @escaping (String) -> PrivilegedOutcome = Self.defaultAppleScriptRunner
    ) {
        self.source = source
        self.target = target
        self.fileManager = fileManager
        self.runPrivilegedShell = runPrivilegedShell
    }

    private func escapeForAppleScript(_ value: String) -> String {
        value.replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
    }

    static func defaultAppleScriptRunner(shellCommand: String) -> PrivilegedOutcome {
        let script = "do shell script \(shellCommand) with administrator privileges"
        guard let appleScript = NSAppleScript(source: script) else {
            return .failed(detail: "Failed to initialize AppleScript")
        }
        var errorInfo: NSDictionary?
        appleScript.executeAndReturnError(&errorInfo)
        guard let errorInfo else { return .success }
        if (errorInfo[NSAppleScript.errorNumber] as? Int) == -128 {
            return .cancelled
        }
        return .failed(detail: errorInfo[NSAppleScript.errorMessage] as? String ?? "Unknown error")
    }

    func isOurCliLink(_ destination: String) -> Bool {
        destination == source || destination.hasSuffix("/Contents/Helpers/lokii")
    }

    func isInstalled() -> Bool {
        guard let attrs = try? fileManager.attributesOfItem(atPath: target),
              attrs[.type] as? FileAttributeType == .typeSymbolicLink,
              let dest = try? fileManager.destinationOfSymbolicLink(atPath: target) else {
            return false
        }
        return isOurCliLink(dest) && fileManager.fileExists(atPath: target)
    }

    func install() -> CliInstallState {
        guard fileManager.isExecutableFile(atPath: source) else {
            return .failed(
                message: L("prefs.cli.error.notFound"),
                detail: String(format: L("prefs.cli.missing"), source)
            )
        }
        if let attrs = try? fileManager.attributesOfItem(atPath: target) {
            let dest = try? fileManager.destinationOfSymbolicLink(atPath: target)
            let isOurs = attrs[.type] as? FileAttributeType == .typeSymbolicLink
                && dest.map(isOurCliLink) == true
            if !isOurs {
                return .failed(
                    message: L("prefs.cli.error.conflict"),
                    detail: String(format: L("prefs.cli.conflict"), target)
                )
            }
        }
        let targetDir = (target as NSString).deletingLastPathComponent
        do {
            if !targetDir.isEmpty {
                try fileManager.createDirectory(atPath: targetDir, withIntermediateDirectories: true)
            }
            try? fileManager.removeItem(atPath: target)
            try fileManager.createSymbolicLink(atPath: target, withDestinationPath: source)
            return .installed
        } catch {
            let escapedSource = escapeForAppleScript(source)
            let escapedTarget = escapeForAppleScript(target)
            let escapedDir = escapeForAppleScript(targetDir.isEmpty ? "/" : targetDir)
            let cmd = "\"mkdir -p \" & quoted form of \"\(escapedDir)\" & \" && ln -sfh \" & quoted form of \"\(escapedSource)\" & \" \" & quoted form of \"\(escapedTarget)\""
            switch runPrivilegedShell(cmd) {
            case .success:
                return .installed
            case .cancelled:
                return .notInstalled
            case let .failed(detail):
                return .failed(message: L("prefs.cli.error.permission"), detail: detail)
            }
        }
    }

    func uninstall() -> CliInstallState {
        guard let attrs = try? fileManager.attributesOfItem(atPath: target) else {
            return .notInstalled
        }
        guard attrs[.type] as? FileAttributeType == .typeSymbolicLink else {
            return .failed(
                message: L("prefs.cli.error.conflict"),
                detail: String(format: L("prefs.cli.conflict"), target)
            )
        }
        guard let dest = try? fileManager.destinationOfSymbolicLink(atPath: target) else {
            return .failed(
                message: L("prefs.cli.error.uninstallFailed"),
                detail: String(format: L("prefs.cli.readLinkFailed"), target)
            )
        }
        guard isOurCliLink(dest) else {
            return .failed(
                message: L("prefs.cli.error.notOurSymlink"),
                detail: String(format: L("prefs.cli.notOurSymlink"), dest)
            )
        }
        do {
            try fileManager.removeItem(atPath: target)
            return .notInstalled
        } catch {
            let escapedTarget = escapeForAppleScript(target)
            switch runPrivilegedShell("\"rm -f \" & quoted form of \"\(escapedTarget)\"") {
            case .success:
                return .notInstalled
            case .cancelled:
                return .installed
            case let .failed(detail):
                return .failed(message: L("prefs.cli.error.uninstallFailed"), detail: detail)
            }
        }
    }
}
