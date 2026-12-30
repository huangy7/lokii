import SwiftUI
import AppKit
import Combine
import ServiceManagement

extension PreferencesViewModel {
    func refreshLaunchAtLoginStatus() {
        if #available(macOS 13.0, *) {
            let wasLoading = isLoading
            isLoading = true
            defer { isLoading = wasLoading }
            self.launchAtLogin = SMAppService.mainApp.status == .enabled
        }
    }

    func setLaunchAtLogin(enabled: Bool) {
        if #available(macOS 13.0, *) {
            do {
                if enabled {
                    if SMAppService.mainApp.status == .enabled { return }
                    try SMAppService.mainApp.register()
                } else {
                    if SMAppService.mainApp.status == .notFound { return }
                    try SMAppService.mainApp.unregister()
                }
            } catch {
                NSLog("Failed to update SMAppService launch at login: \(error.localizedDescription)")
                refreshLaunchAtLoginStatus()
            }
        }
    }

    /// 纯函数：委托 Rust 核心判断路径是否落入当前无权访问的受保护目录（含 `/System/Volumes/Data` 别名），
    /// 避免重复维护目录列表或后台存在性探测触发系统权限弹窗。
    static func isUnderBlockedProtectedFolder(
        _ normalizedPath: String,
        hasFullDiskAccess: Bool,
        folderAccessEntries: [FfiFolderAccessEntry],
        homeDirectory: String = NSHomeDirectory()
    ) -> Bool {
        let grantedDirs = folderAccessEntries
            .filter { $0.status == .granted }
            .map(\.path)
        return isPathUnderBlockedProtectedFolder(
            path: normalizedPath,
            hasFda: hasFullDiskAccess,
            grantedProtectedDirs: grantedDirs,
            homeOverride: homeDirectory
        )
    }

    func refreshInputMonitoringStatus() {
        let granted = InputMonitoringPermission.isGranted
        let usesDoubleTap = KeyboardShortcuts.getShortcut(for: .toggleWindow)?.isDoubleTapModifier ?? false
        if hasInputMonitoringAccess != granted {
            hasInputMonitoringAccess = granted
        }
        if isDoubleTapGlobalShortcut != usesDoubleTap {
            isDoubleTapGlobalShortcut = usesDoubleTap
        }
        if granted {
            KeyboardShortcuts.refreshDoubleTapMonitorIfNeeded()
        }
    }

    func requestInputMonitoringAccess() {
        let granted = InputMonitoringPermission.requestAccess()
        refreshInputMonitoringStatus()
        if !granted && !hasInputMonitoringAccess {
            InputMonitoringPermission.openSystemSettings()
        }
    }

    func updateFDAStatus() {
        permissionProbeGeneration &+= 1
        let generation = permissionProbeGeneration
        let engine = self.engine
        pathProbeQueue.async { [weak self] in
            let state = engine.checkDiskAccess()
            DispatchQueue.main.async {
                guard let self, self.permissionProbeGeneration == generation else { return }
                let changed = self.hasFullDiskAccess != state.hasFda
                    || self.folderAccessEntries != state.folders
                self.hasFullDiskAccess = state.hasFda
                self.folderAccessEntries = state.folders
                if changed {
                    engine.refreshPermissions()
                }
                self.recomputePendingSaveRequiresRebuild()
                self.refreshDiagnosticIfNeeded()
                self.refreshLocalPathChecks()
            }
        }
    }

    /// 仅当请求未获授权且系统状态仍停留于未决定（系统未弹出授权确认框）时，兜底跳转系统设置。
    /// 若用户明确点击了“不允许”，状态会变为 `.denied` 并由行内按钮引导前往设置，避免打断当前操作。
    static func shouldOpenFilesAndFoldersFallback(
        requestResult: FfiFolderAccessStatus,
        resolvedStatus: FfiFolderAccessStatus
    ) -> Bool {
        requestResult != .granted && resolvedStatus == .notDetermined
    }

    /// 在独立并发队列发起单目录系统授权框，避免阻塞主线程或串行探测队列。
    func requestFolderAccess(_ kind: FfiProtectedFolderKind) {
        guard !requestingFolders.contains(kind) else { return }
        requestingFolders.insert(kind)
        let engine = self.engine
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = engine.requestFolderAccess(kind)
            let latest = engine.checkDiskAccess()
            let resolvedStatus: FfiFolderAccessStatus = latest.hasFda
                ? .granted
                : (latest.folders.first(where: { $0.kind == kind })?.status ?? result)
            DispatchQueue.main.async {
                guard let self else { return }
                self.requestingFolders.remove(kind)
                self.permissionProbeGeneration &+= 1
                self.hasFullDiskAccess = latest.hasFda
                self.folderAccessEntries = latest.folders
                self.recomputePendingSaveRequiresRebuild()
                self.refreshDiagnosticIfNeeded()
                self.refreshLocalPathChecks()
                if Self.shouldOpenFilesAndFoldersFallback(
                    requestResult: result,
                    resolvedStatus: resolvedStatus
                ) {
                    FDAGuideWindowController.openFilesAndFoldersSettingsPage()
                }
            }
        }
    }

    func refreshAvailableTerminals() {
        self.availableTerminals = TerminalLauncher.installedTerminals(selectedId: terminalBundleId)
    }

    func chooseCustomTerminal(window: NSWindow? = nil) {
        TerminalLauncher.chooseCustomTerminal(window: window) { [weak self] item in
            guard let self = self, let item = item else { return }
            self.terminalBundleId = item.id
        }
    }

    /// 后台异步校验并刷新 /usr/local/bin/lokii 软链接状态，避免激活设置窗口时在主线程同步执行磁盘探测
    func refreshCliStatus() {
        if case .installing = cliState {
            return
        }
        cliProbeGeneration &+= 1
        let generation = cliProbeGeneration
        let installer = CommandLineToolInstaller(source: cliSource, target: cliTarget)

        pathProbeQueue.async { [weak self] in
            let isInstalled = installer.isInstalled()
            DispatchQueue.main.async {
                guard let self, self.cliProbeGeneration == generation else { return }
                if case .installing = self.cliState {
                    return
                }
                if isInstalled {
                    self.cliState = .installed
                } else if case .failed = self.cliState {
                    // 保留失败信息供用户重试或查看日志
                } else {
                    self.cliState = .notInstalled
                }
            }
        }
    }

    /// 安装 App 内置的 `lokii` CLI 软链接到 /usr/local/bin
    func installCommandLineTool() {
        guard cliState != .installing else { return }
        lastCliActionWasUninstall = false
        cliState = .installing
        let installer = CommandLineToolInstaller(source: cliSource, target: cliTarget)
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let nextState = installer.install()
            DispatchQueue.main.async {
                self?.cliState = nextState
            }
        }
    }

    /// 移除 /usr/local/bin/lokii 软链接；严格校验目标确实指向当前应用的 Helpers/lokii，避免误删用户文件
    func uninstallCommandLineTool() {
        guard cliState != .installing else { return }
        lastCliActionWasUninstall = true
        cliState = .installing
        let installer = CommandLineToolInstaller(source: cliSource, target: cliTarget)
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let nextState = installer.uninstall()
            DispatchQueue.main.async {
                self?.cliState = nextState
            }
        }
    }
}
