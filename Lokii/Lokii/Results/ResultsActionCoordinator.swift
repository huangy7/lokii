import Cocoa
import UniformTypeIdentifiers

/// 结果条目外部交互依赖集合，生产环境使用系统默认实现，单测可直接注入替身验证边界行为。
struct ResultsActionEnvironment {
    var trashItem: @Sendable (URL) throws -> URL = { url in
        try SafeTrashService.defaultTrashItem(at: url)
    }
    var removeItem: @Sendable (URL) throws -> Void = { url in
        try SafeTrashService.defaultRemoveItem(at: url)
    }
    var revealFiles: ([URL]) -> Void = { urls in
        NSWorkspace.shared.activateFileViewerSelecting(urls)
    }
    var openInTerminal: ([URL]) -> Void = { urls in
        TerminalLauncher.openBatch(at: urls)
    }
    var datalessCheck: @Sendable ([FfiSearchResult]) -> Int = { items in
        SafeTrashService.countDatalessFiles(items.map {
            SafeTrashTarget(path: $0.path, name: $0.name, isDir: $0.isDir)
        })
    }
    var confirmTrash: (@MainActor (Int, @escaping @MainActor (Bool) -> Void) -> Void)?
    var confirmDatalessTrash: (@MainActor (Int, Int, @escaping @MainActor (Bool) -> Void) -> Void)?
    var confirmPermanentDelete: (@MainActor ([SafeTrashTarget], Int, @escaping @MainActor (Bool) -> Void) -> Void)?
    var confirmTrashFallbackDelete: (@MainActor ([SafeTrashFailure], [SafeTrashTarget], @escaping @MainActor (Bool) -> Void) -> Void)?
    var isPathOffline: ((String) -> Bool)?
    var canReconnectOfflinePath: ((String) -> Bool)?
    var appleScriptExecutor: (String) -> ResultsActionCoordinator.AppleScriptOutcome = ResultsActionCoordinator.defaultAppleScriptExecutor
    var automationPermissionDenied: () -> Void = {
        ResultsActionCoordinator.presentAutomationPermissionAlert()
    }
}

/// 动作协调器对宿主列表控制器的最小只读/回调接缝
protocol ResultsActionHost: AnyObject {
    var actionWindow: NSWindow? { get }
    var actionResults: [FfiSearchResult] { get }
    var actionSelectedResults: [FfiSearchResult] { get }
    var actionSelectedResult: FfiSearchResult? { get }
    var isPathBarOfflineMode: Bool { get }
    func actionDidConsumeResult()
    func actionDidOpenItems(_ items: [FfiSearchResult])
    func actionDidRequestOfflineReconnect(item: FfiSearchResult, action: OfflineReconnectAction)
    func actionDidRequestQuickLook()
    func actionDidRequestScopeFilter(directory: String)
    func actionDidRequestFocusDirectory(directory: String)
    func actionDidRequestExcludeDirectory(directory: String)
    func actionDidRequestFindLargeFiles(directory: String)
    func actionDidTrashPaths(_ paths: Set<String>)
    func actionShowBlockedFeedback(_ message: String?)
}

/// 检索结果条目动作与上下文菜单协调器
///
/// 收敛主列表与面包屑右键菜单构建、菜单校验、剪贴板/系统服务写盘、访达简介 AppleScript、
/// 打开方式缓存、安全废纸篓/永久删除预检以及纯内存离线路径判定。
final class ResultsActionCoordinator: NSObject, NSMenuItemValidation {
    struct AppleScriptOutcome {
        let succeeded: Bool
        let errorNumber: Int?
        let errorMessage: String?
    }

    static let automationPrivacySettingsURLs = [
        "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Automation",
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
    ]

    private static var isPresentingAutomationAlert = false

    static func defaultAppleScriptExecutor(_ source: String) -> AppleScriptOutcome {
        guard let script = NSAppleScript(source: source) else {
            return AppleScriptOutcome(succeeded: false, errorNumber: nil, errorMessage: nil)
        }
        var error: NSDictionary?
        script.executeAndReturnError(&error)
        if let error {
            return AppleScriptOutcome(
                succeeded: false,
                errorNumber: error[NSAppleScript.errorNumber] as? Int,
                errorMessage: error[NSAppleScript.errorMessage] as? String
            )
        }
        return AppleScriptOutcome(succeeded: true, errorNumber: nil, errorMessage: nil)
    }

    static func openAutomationPrivacySettings() {
        for rawValue in automationPrivacySettingsURLs {
            guard let url = URL(string: rawValue) else { continue }
            if NSWorkspace.shared.open(url) {
                return
            }
        }
    }

    static func presentAutomationPermissionAlert() {
        guard !isPresentingAutomationAlert else { return }
        isPresentingAutomationAlert = true
        defer { isPresentingAutomationAlert = false }

        NSApp.activate(ignoringOtherApps: true)

        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = L("search.getInfo.automationDenied.title")
        alert.informativeText = L("search.getInfo.automationDenied.message")
        alert.addButton(withTitle: L("search.getInfo.automationDenied.openSettings"))
        alert.addButton(withTitle: L("fda.later"))
        if alert.runModal() == .alertFirstButtonReturn {
            openAutomationPrivacySettings()
        }
    }

    var environment = ResultsActionEnvironment()
    weak var host: ResultsActionHost?

    private var openWithAppNameCache: [String: String] = [:]
    private let openWithAppIconCache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 128
        return cache
    }()
    private let openWithMenuDelegate = OpenWithMenuDelegate()
    private let tableMenuDelegate = BreadcrumbMenuDelegate()
    /// 上下文作用域租约：面包屑弹出右键菜单时临时接管目标载荷，规避与主列表选区错位
    private var activeContextMenuPayload: [URL]?
    private var isTrashPreflightInFlight: Bool = false

    // MARK: - Derived Target & Offline State

    var contextualURLs: [URL] {
        if let payload = activeContextMenuPayload, !payload.isEmpty {
            return payload
        }
        return (host?.actionSelectedResults ?? []).map { URL(fileURLWithPath: $0.path) }
    }

    var areAllContextualTargetsOnline: Bool {
        if let payload = activeContextMenuPayload, !payload.isEmpty {
            if host?.isPathBarOfflineMode == true { return false }
            return !payload.contains { isPathOffline($0.path) }
        }
        let selected = host?.actionSelectedResults ?? []
        guard !selected.isEmpty else { return false }
        return !selected.contains { isResultOffline($0) }
    }

    func isResultOffline(_ result: FfiSearchResult) -> Bool {
        if result.isOffline { return true }
        return environment.isPathOffline?(result.path) ?? false
    }

    /// 离线路径纯内存判定（委派至 `VolumePath`，避免任何磁盘探测）。
    func isPathOffline(_ path: String) -> Bool {
        let normalized = VolumePath.normalize(path)
        if normalized.isEmpty || normalized == "/" || normalized.caseInsensitiveCompare("/Volumes") == .orderedSame {
            return false
        }
        if let handler = environment.isPathOffline {
            return handler(normalized)
        }
        let results = host?.actionResults ?? []
        return results.contains { item in
            guard item.isOffline else { return false }
            let itemPath = VolumePath.normalize(item.path)
            if VolumePath.isPath(normalized, insideOrEqual: itemPath) {
                return true
            }
            if let mountRoot = VolumePath.volumeMountRoot(for: itemPath),
               VolumePath.isPath(normalized, insideOrEqual: mountRoot) {
                return true
            }
            return false
        }
    }

    func requireAllOnline(_ items: [FfiSearchResult]) -> Bool {
        guard !items.isEmpty else { return false }
        if items.contains(where: { isResultOffline($0) }) {
            host?.actionShowBlockedFeedback(nil)
            return false
        }
        return true
    }

    func scopeFilterDirectory(for result: FfiSearchResult) -> String? {
        let path = VolumePath.normalize(result.path)
        guard !path.isEmpty else { return nil }
        if result.isDir {
            return path
        }
        guard path != "/" else { return nil }
        let parent = (path as NSString).deletingLastPathComponent
        return parent.isEmpty ? nil : parent
    }

    func invalidateLocalizationCaches() {
        openWithAppNameCache.removeAll()
    }

    // MARK: - Context Menus

    func makeTableContextMenu() -> NSMenu {
        let menu = NSMenu()
        menu.addLocalizedItem("search.ctx.open", action: #selector(openSelected(_:)), keyEquivalent: "\r")

        let openWithItem = NSMenuItem(title: L("search.ctx.openWith"), action: nil, keyEquivalent: "")
        let openWithSubmenu = NSMenu(title: L("search.ctx.openWith"))
        openWithSubmenu.delegate = openWithMenuDelegate
        openWithMenuDelegate.onNeedsUpdate = { [weak self] submenu in
            self?.populateOpenWithSubmenu(submenu)
        }
        openWithItem.submenu = openWithSubmenu
        menu.addItem(openWithItem)

        let qlItem = menu.addLocalizedItem("search.ctx.quickLook", action: #selector(quickLookSelected(_:)), keyEquivalent: " ")
        qlItem.keyEquivalentModifierMask = []
        let revealItem = menu.addLocalizedItem("search.ctx.revealInFinder", action: #selector(revealSelected(_:)), keyEquivalent: "r")
        revealItem.keyEquivalentModifierMask = [.command]
        menu.addLocalizedItem("search.ctx.filterByDirectory", action: #selector(filterByDirectorySelected(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.focusDirectory", action: #selector(focusDirectorySelected(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.openInTerminal", action: #selector(openInTerminalSelected(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.getInfo", action: #selector(showInfoSelected(_:)), keyEquivalent: "i")
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.copyFile", action: #selector(copyFile(_:)), keyEquivalent: "c")
        let copyPathItem = menu.addLocalizedItem("search.ctx.copyPath", action: #selector(copyPath(_:)), keyEquivalent: "C")
        copyPathItem.keyEquivalentModifierMask = [.command, .option]
        let copyNameItem = menu.addLocalizedItem("search.ctx.copyName", action: #selector(copyName(_:)), keyEquivalent: "C")
        copyNameItem.keyEquivalentModifierMask = [.command, .shift]
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.excludeDirectory", action: #selector(excludeDirectorySelected(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.findLargeFilesInDirectory", action: #selector(findLargeFilesInDirectorySelected(_:)), keyEquivalent: "")
        menu.addItem(NSMenuItem.separator())
        let trashItem = menu.addLocalizedItem(
            "search.ctx.moveToTrash",
            action: #selector(moveToTrashSelected(_:)),
            keyEquivalent: String(format: "%c", NSDeleteCharacter)
        )
        trashItem.keyEquivalentModifierMask = [.command]

        let deleteImmediatelyItem = menu.addLocalizedItem(
            "search.ctx.deleteImmediately",
            action: #selector(deleteImmediatelySelected(_:)),
            keyEquivalent: String(format: "%c", NSDeleteCharacter)
        )
        deleteImmediatelyItem.keyEquivalentModifierMask = [.command, .option]

        for item in menu.items where !item.isSeparatorItem && item.action != nil {
            item.target = self
        }

        menu.allowsContextMenuPlugIns = true
        menu.delegate = tableMenuDelegate
        tableMenuDelegate.onMenuWillOpen = { [weak self] m in
            self?.updateOpenWithItemAvailability(in: m)
        }
        return menu
    }

    func makeBreadcrumbMenu(for url: URL, control: BreadcrumbPathControl) -> NSMenu {
        activeContextMenuPayload = [url]
        control.menuDelegate.onClose = { [weak self] in
            self?.activeContextMenuPayload = nil
        }

        let menu = NSMenu()
        menu.addLocalizedItem("search.ctx.open", action: #selector(breadcrumbOpenItem(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.revealInFinder", action: #selector(breadcrumbRevealInFinder(_:)), keyEquivalent: "")
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.copyPath", action: #selector(breadcrumbCopyPath(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.copyName", action: #selector(breadcrumbCopyName(_:)), keyEquivalent: "")
        menu.addItem(NSMenuItem.separator())
        menu.addLocalizedItem("search.ctx.openInTerminal", action: #selector(breadcrumbOpenInTerminal(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.filterByDirectory", action: #selector(breadcrumbFilterByDirectory(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.focusDirectory", action: #selector(breadcrumbFocusDirectory(_:)), keyEquivalent: "")
        menu.addLocalizedItem("search.ctx.getInfo", action: #selector(breadcrumbShowInfo(_:)), keyEquivalent: "")

        for item in menu.items where !item.isSeparatorItem {
            item.target = self
            item.representedObject = url
        }

        menu.allowsContextMenuPlugIns = true
        return menu
    }

    // MARK: - NSMenuItemValidation

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.representedObject as? String == "search.ctx.services" || menuItem.hasSubmenu {
            return areAllContextualTargetsOnline
        }
        let selected = host?.actionSelectedResults ?? []
        switch menuItem.action {
        case #selector(openSelected(_:)):
            if !areAllContextualTargetsOnline {
                if selected.count == 1,
                   let item = selected.first,
                   environment.canReconnectOfflinePath?(item.path) == true {
                    menuItem.title = L("search.ctx.reconnectAndOpen")
                    return true
                }
                menuItem.title = L("search.ctx.open")
                return false
            }
            menuItem.title = L("search.ctx.open")
            return true
        case #selector(revealSelected(_:)):
            if !areAllContextualTargetsOnline {
                if selected.count == 1,
                   let item = selected.first,
                   environment.canReconnectOfflinePath?(item.path) == true {
                    menuItem.title = L("search.ctx.reconnectAndReveal")
                    return true
                }
                menuItem.title = L("search.ctx.revealInFinder")
                return false
            }
            menuItem.title = L("search.ctx.revealInFinder")
            return true
        case #selector(quickLookSelected(_:)),
             #selector(openInTerminalSelected(_:)),
             #selector(showInfoSelected(_:)),
             #selector(copyFile(_:)),
             #selector(moveToTrashSelected(_:)),
             #selector(deleteImmediatelySelected(_:)),
             #selector(openWithApp(_:)),
             #selector(chooseOtherAppToOpen(_:)):
            return areAllContextualTargetsOnline
        case #selector(copyPath(_:)),
             #selector(copyName(_:)),
             #selector(excludeDirectorySelected(_:)):
            return !contextualURLs.isEmpty
        case #selector(filterByDirectorySelected(_:)),
             #selector(focusDirectorySelected(_:)):
            guard selected.count == 1, let item = selected.first else { return false }
            return scopeFilterDirectory(for: item) != nil
        case #selector(findLargeFilesInDirectorySelected(_:)):
            guard selected.count == 1,
                  let item = selected.first,
                  !isResultOffline(item) else {
                return false
            }
            return scopeFilterDirectory(for: item) != nil
        case #selector(breadcrumbRevealInFinder(_:)),
             #selector(breadcrumbOpenItem(_:)),
             #selector(breadcrumbOpenInTerminal(_:)),
             #selector(breadcrumbShowInfo(_:)):
            guard let url = menuItem.representedObject as? URL else { return false }
            guard host?.isPathBarOfflineMode != true, !isPathOffline(url.path) else { return false }
            if VolumePath.isUnderVolumesNamespace(url.path) {
                return true
            }
            return FileManager.default.fileExists(atPath: url.path)
        case #selector(breadcrumbFilterByDirectory(_:)),
             #selector(breadcrumbFocusDirectory(_:)):
            guard let url = menuItem.representedObject as? URL else { return false }
            if host?.isPathBarOfflineMode == true || isPathOffline(url.path) || VolumePath.isUnderVolumesNamespace(url.path) {
                return host?.actionSelectedResult?.path != url.path || host?.actionSelectedResult?.isDir == true
            }
            var isDir: ObjCBool = false
            return FileManager.default.fileExists(atPath: url.path, isDirectory: &isDir) && isDir.boolValue
        case #selector(breadcrumbCopyPath(_:)),
             #selector(breadcrumbCopyName(_:)):
            return menuItem.representedObject is URL
        default:
            return true
        }
    }

    // MARK: - NSServices Support

    func canHandleService(sendType: NSPasteboard.PasteboardType?, returnType: NSPasteboard.PasteboardType?) -> Bool {
        guard returnType == nil,
              let sendType,
              ServicesPasteboard.allTypes.contains(sendType),
              !contextualURLs.isEmpty else {
            return false
        }

        if ServicesPasteboard.fileObjectTypes.contains(sendType) || ServicesPasteboard.directoryTypes.contains(sendType) {
            guard areAllContextualTargetsOnline else {
                return false
            }
        }

        if ServicesPasteboard.directoryTypes.contains(sendType) {
            let results = host?.actionResults ?? []
            let containsDirectory: Bool
            if let payload = activeContextMenuPayload, !payload.isEmpty {
                containsDirectory = payload.contains { url in
                    guard !isPathOffline(url.path) else { return false }
                    if let matched = results.first(where: { $0.path == url.path }) {
                        return matched.isDir
                    }
                    if VolumePath.isUnderVolumesNamespace(url.path) {
                        return url.hasDirectoryPath || url.pathExtension.isEmpty
                    }
                    var isDir: ObjCBool = false
                    if FileManager.default.fileExists(atPath: url.path, isDirectory: &isDir) {
                        return isDir.boolValue
                    }
                    return url.hasDirectoryPath || url.pathExtension.isEmpty
                }
            } else {
                containsDirectory = (host?.actionSelectedResults ?? []).contains { $0.isDir && !isResultOffline($0) }
            }
            guard containsDirectory else {
                return false
            }
        }

        return true
    }

    func writeSelection(to pboard: NSPasteboard, types: [NSPasteboard.PasteboardType]) -> Bool {
        let targetURLs = contextualURLs
        guard !targetURLs.isEmpty else { return false }
        let allowFileObjects = areAllContextualTargetsOnline

        var didWrite = false
        pboard.clearContents()

        let paths = targetURLs.map(\.path)
        let pathString = paths.joined(separator: "\n")

        if allowFileObjects && types.contains(where: { ServicesPasteboard.fileObjectTypes.contains($0) }) {
            pboard.writeObjects(targetURLs as [NSURL])
            didWrite = true
        }

        if allowFileObjects && types.contains(ServicesPasteboard.filenamesType) {
            pboard.setPropertyList(paths, forType: ServicesPasteboard.filenamesType)
            didWrite = true
        }

        if types.contains(.string) {
            pboard.setString(pathString, forType: .string)
            didWrite = true
        }

        let plainTextType = NSPasteboard.PasteboardType("public.plain-text")
        if types.contains(plainTextType) {
            pboard.setString(pathString, forType: plainTextType)
            didWrite = true
        }

        if didWrite {
            host?.actionDidConsumeResult()
        }
        return didWrite
    }

    // MARK: - File Actions

    @objc func copyFile(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard requireAllOnline(selected) else { return }
        host?.actionDidConsumeResult()
        let urls = selected.map { NSURL(fileURLWithPath: $0.path) }
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.writeObjects(urls)
        pasteboard.setString(selected.map(\.path).joined(separator: "\n"), forType: .string)
    }

    @objc func quickLookSelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard requireAllOnline(selected) else { return }
        host?.actionDidConsumeResult()
        host?.actionDidRequestQuickLook()
    }

    @objc func showInfoSelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard requireAllOnline(selected) else { return }
        openFinderInfoWindow(for: selected.map(\.path))
    }

    func openFinderInfoWindow(for paths: [String]) {
        guard !paths.contains(where: { isPathOffline($0) }) else {
            host?.actionShowBlockedFeedback(nil)
            return
        }
        let candidatePaths = Array(paths.prefix(10))
        guard !candidatePaths.isEmpty else { return }
        let executor = environment.appleScriptExecutor
        host?.actionDidConsumeResult()

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let targets = candidatePaths.filter { FileManager.default.fileExists(atPath: $0) }
            guard !targets.isEmpty else {
                DispatchQueue.main.async {
                    self?.host?.actionShowBlockedFeedback(L("search.getInfo.notFound"))
                }
                return
            }
            let statements = targets.map { path -> String in
                let escaped = path
                    .replacingOccurrences(of: "\\", with: "\\\\")
                    .replacingOccurrences(of: "\"", with: "\\\"")
                return "open information window of (POSIX file \"\(escaped)\" as alias)"
            }.joined(separator: "\n            ")

            let scriptSource = """
            tell application "Finder"
                \(statements)
                activate
            end tell
            """

            let outcome = executor(scriptSource)
            guard !outcome.succeeded else { return }

            if outcome.errorNumber == -128 {
                return
            }

            if outcome.errorNumber == -1743 {
                NSLog("[Lokii] Finder Automation permission denied (-1743)")
                DispatchQueue.main.async {
                    self?.host?.actionShowBlockedFeedback(L("search.getInfo.automationDenied.title"))
                    self?.environment.automationPermissionDenied()
                }
                return
            }

            let rawErrorMessage = outcome.errorMessage
            NSLog("[Lokii] Finder Get Info AppleScript failed (%@): %@",
                  outcome.errorNumber.map(String.init) ?? "unknown",
                  rawErrorMessage ?? "unknown error")
            DispatchQueue.main.async {
                let trimmed = rawErrorMessage?.trimmingCharacters(in: .whitespacesAndNewlines)
                let displayMessage = (trimmed?.isEmpty == false) ? trimmed! : L("search.getInfo.failed")
                self?.host?.actionShowBlockedFeedback(displayMessage)
            }
        }
    }

    func writeStringToPasteboard(_ string: String) {
        host?.actionDidConsumeResult()
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(string, forType: .string)
    }

    @objc func copyPath(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard !selected.isEmpty else { return }
        writeStringToPasteboard(selected.map(\.path).joined(separator: "\n"))
    }

    @objc func copyName(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard !selected.isEmpty else { return }
        writeStringToPasteboard(selected.map(\.name).joined(separator: "\n"))
    }

    @objc func openSelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        if selected.count == 1,
           let item = selected.first,
           isResultOffline(item),
           let host {
            host.actionDidConsumeResult()
            host.actionDidRequestOfflineReconnect(item: item, action: .open)
            return
        }
        guard requireAllOnline(selected) else { return }
        host?.actionDidOpenItems(selected)
    }

    @objc func revealSelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        if selected.count == 1,
           let item = selected.first,
           isResultOffline(item),
           let host {
            host.actionDidConsumeResult()
            host.actionDidRequestOfflineReconnect(item: item, action: .reveal)
            return
        }
        guard requireAllOnline(selected) else { return }
        host?.actionDidConsumeResult()
        environment.revealFiles(selected.map { URL(fileURLWithPath: $0.path) })
    }

    @objc func openInTerminalSelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard requireAllOnline(selected) else { return }
        host?.actionDidConsumeResult()
        environment.openInTerminal(selected.map { URL(fileURLWithPath: $0.path) })
    }

    func updateOpenWithItemAvailability(in menu: NSMenu) {
        guard let openWithItem = menu.items.first(where: {
            $0.submenu?.title == L("search.ctx.openWith") || $0.title == L("search.ctx.openWith")
        }) else { return }
        openWithItem.isEnabled = areAllContextualTargetsOnline && !contextualURLs.isEmpty
    }

    func populateOpenWithSubmenu(_ submenu: NSMenu) {
        submenu.removeAllItems()
        guard areAllContextualTargetsOnline, let firstURL = contextualURLs.first else {
            return
        }

        let appURLs = NSWorkspace.shared.urlsForApplications(toOpen: firstURL)
        let defaultAppURL = NSWorkspace.shared.urlForApplication(toOpen: firstURL)

        for appURL in appURLs {
            let appPath = appURL.path
            let appName: String
            if let cachedName = openWithAppNameCache[appPath] {
                appName = cachedName
            } else {
                let resolved = FileManager.default.displayName(atPath: appPath)
                openWithAppNameCache[appPath] = resolved
                appName = resolved
            }

            let item = NSMenuItem(title: appName, action: #selector(openWithApp(_:)), keyEquivalent: "")
            item.target = self
            item.representedObject = appURL

            let icon: NSImage
            let iconKey = appPath as NSString
            if let cachedIcon = openWithAppIconCache.object(forKey: iconKey) {
                icon = cachedIcon
            } else {
                let loaded = NSWorkspace.shared.icon(forFile: appPath)
                loaded.size = NSSize(width: 16, height: 16)
                openWithAppIconCache.setObject(loaded, forKey: iconKey)
                icon = loaded
            }
            item.image = icon
            if let defaultURL = defaultAppURL, defaultURL.path == appPath {
                item.state = .on
            }
            submenu.addItem(item)
        }

        if !appURLs.isEmpty {
            submenu.addItem(NSMenuItem.separator())
        }

        let otherItem = NSMenuItem(title: L("search.ctx.openWith.other"), action: #selector(chooseOtherAppToOpen(_:)), keyEquivalent: "")
        otherItem.target = self
        submenu.addItem(otherItem)
    }

    @objc func openWithApp(_ sender: NSMenuItem) {
        guard let appURL = sender.representedObject as? URL else { return }
        let urls = contextualURLs
        guard !urls.isEmpty else { return }
        guard areAllContextualTargetsOnline else {
            host?.actionShowBlockedFeedback(nil)
            return
        }
        host?.actionDidConsumeResult()
        let config = NSWorkspace.OpenConfiguration()
        config.activates = true
        NSWorkspace.shared.open(urls, withApplicationAt: appURL, configuration: config, completionHandler: nil)
    }

    @objc func chooseOtherAppToOpen(_ sender: Any? = nil) {
        let urls = contextualURLs
        guard !urls.isEmpty else { return }
        guard areAllContextualTargetsOnline else {
            host?.actionShowBlockedFeedback(nil)
            return
        }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.directoryURL = URL(fileURLWithPath: "/Applications")
        panel.allowedContentTypes = [UTType.application, UTType.applicationBundle]
        panel.begin { [weak self] response in
            guard response == .OK, let appURL = panel.url else { return }
            self?.host?.actionDidConsumeResult()
            let config = NSWorkspace.OpenConfiguration()
            config.activates = true
            NSWorkspace.shared.open(urls, withApplicationAt: appURL, configuration: config, completionHandler: nil)
        }
    }

    @objc func filterByDirectorySelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard selected.count == 1,
              let item = selected.first,
              let targetDir = scopeFilterDirectory(for: item) else {
            return
        }
        host?.actionDidConsumeResult()
        host?.actionDidRequestScopeFilter(directory: targetDir)
    }

    @objc func focusDirectorySelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard selected.count == 1,
              let item = selected.first,
              let targetDir = scopeFilterDirectory(for: item) else {
            return
        }
        host?.actionDidConsumeResult()
        host?.actionDidRequestFocusDirectory(directory: targetDir)
    }

    private func resolveExcludedDirectoryURL(for url: URL) -> URL {
        let results = host?.actionResults ?? []
        if let matched = results.first(where: { $0.path == url.path }) {
            return matched.isDir ? url : url.deletingLastPathComponent()
        }
        if isPathOffline(url.path)
            || !areAllContextualTargetsOnline
            || host?.isPathBarOfflineMode == true
            || VolumePath.isUnderVolumesNamespace(url.path) {
            return url.hasDirectoryPath ? url : url.deletingLastPathComponent()
        }
        return TerminalLauncher.directoryURL(for: url)
    }

    @objc func excludeDirectorySelected(_ sender: Any? = nil) {
        guard let url = contextualURLs.first else { return }
        let dirURL = resolveExcludedDirectoryURL(for: url)
        host?.actionDidRequestExcludeDirectory(directory: dirURL.path)
    }

    @objc func findLargeFilesInDirectorySelected(_ sender: Any? = nil) {
        let selected = host?.actionSelectedResults ?? []
        guard selected.count == 1,
              let item = selected.first,
              !isResultOffline(item),
              let targetDir = scopeFilterDirectory(for: item) else {
            return
        }
        host?.actionDidRequestFindLargeFiles(directory: targetDir)
    }

    @MainActor
    @objc func moveToTrashSelected(_ sender: Any? = nil) {
        guard !isTrashPreflightInFlight else { return }
        let selected = host?.actionSelectedResults ?? []
        guard requireAllOnline(selected) else { return }

        let targets = selected.map { SafeTrashTarget(path: $0.path, name: $0.name, isDir: $0.isDir) }
        let datalessChecker = environment.datalessCheck
        let trashHandler = environment.trashItem
        let removeHandler = environment.removeItem
        let customConfirmTrash = environment.confirmTrash
        let customConfirmDataless = environment.confirmDatalessTrash
        let customConfirmFallback = environment.confirmTrashFallbackDelete

        isTrashPreflightInFlight = true
        SafeTrashService.executeTrashBatch(
            targets: targets,
            in: host?.actionWindow,
            alwaysConfirmMessage: customConfirmTrash != nil ? L("search.trash.confirmMessage") : nil,
            datalessCounter: { _ in
                datalessChecker(selected)
            },
            trashHandler: trashHandler,
            confirmStandard: customConfirmTrash.map { handler in
                { count, _, proceed in
                    handler(count, proceed)
                }
            },
            confirmDataless: customConfirmDataless.map { handler in
                { totalCount, datalessCount, proceed in
                    handler(totalCount, datalessCount, proceed)
                }
            },
            onPreflightCompleted: { [weak self] in
                self?.isTrashPreflightInFlight = false
            },
            completion: { [weak self] outcome in
                guard let self else { return }
                if !outcome.trashedPaths.isEmpty {
                    self.host?.actionDidTrashPaths(outcome.trashedPaths)
                    SafeTrashService.playTrashSound()
                }
                if !outcome.failures.isEmpty {
                    SafeTrashService.handleTrashFailures(
                        outcome.failures,
                        in: self.host?.actionWindow,
                        removeHandler: removeHandler,
                        confirmFallback: customConfirmFallback,
                        onPermanentDeleteCompleted: { [weak self] fallbackOutcome in
                            self?.handlePermanentDeleteOutcome(fallbackOutcome)
                        }
                    )
                }
            }
        )
    }

    @MainActor
    @objc func deleteImmediatelySelected(_ sender: Any? = nil) {
        guard !isTrashPreflightInFlight else { return }
        let selected = host?.actionSelectedResults ?? []
        guard requireAllOnline(selected) else { return }

        let targets = selected.map { SafeTrashTarget(path: $0.path, name: $0.name, isDir: $0.isDir) }
        let datalessChecker = environment.datalessCheck
        let removeHandler = environment.removeItem
        let customConfirmPermanentDelete = environment.confirmPermanentDelete

        isTrashPreflightInFlight = true
        SafeTrashService.executePermanentDeleteBatch(
            targets: targets,
            in: host?.actionWindow,
            datalessCounter: { _ in
                datalessChecker(selected)
            },
            removeHandler: removeHandler,
            confirmPermanentDelete: customConfirmPermanentDelete,
            onPreflightCompleted: { [weak self] in
                self?.isTrashPreflightInFlight = false
            },
            completion: { [weak self] outcome in
                self?.handlePermanentDeleteOutcome(outcome)
            }
        )
    }

    @MainActor
    private func handlePermanentDeleteOutcome(_ outcome: SafeTrashOutcome) {
        if !outcome.trashedPaths.isEmpty {
            host?.actionDidTrashPaths(outcome.trashedPaths)
            SafeTrashService.playTrashSound()
        }
        if !outcome.failures.isEmpty {
            SafeTrashService.showPermanentDeleteErrors(outcome.failures, in: host?.actionWindow)
        }
    }

    // MARK: - Breadcrumb Actions

    @objc private func breadcrumbRevealInFinder(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard host?.isPathBarOfflineMode != true, !isPathOffline(url.path) else {
            host?.actionShowBlockedFeedback(nil)
            return
        }
        host?.actionDidConsumeResult()
        environment.revealFiles([url])
    }

    @objc private func breadcrumbOpenItem(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard host?.isPathBarOfflineMode != true, !isPathOffline(url.path) else {
            host?.actionShowBlockedFeedback(nil)
            return
        }
        host?.actionDidConsumeResult()
        NSWorkspace.shared.open(url)
    }

    @objc private func breadcrumbCopyPath(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        writeStringToPasteboard(url.path)
    }

    @objc private func breadcrumbCopyName(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        writeStringToPasteboard(url.lastPathComponent)
    }

    @objc private func breadcrumbOpenInTerminal(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard host?.isPathBarOfflineMode != true, !isPathOffline(url.path) else {
            host?.actionShowBlockedFeedback(nil)
            return
        }
        host?.actionDidConsumeResult()
        environment.openInTerminal([url])
    }

    @objc private func breadcrumbFilterByDirectory(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        host?.actionDidConsumeResult()
        host?.actionDidRequestScopeFilter(directory: url.path)
    }

    @objc private func breadcrumbFocusDirectory(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        host?.actionDidConsumeResult()
        host?.actionDidRequestFocusDirectory(directory: url.path)
    }

    @objc private func breadcrumbShowInfo(_ sender: NSMenuItem) {
        guard let url = sender.representedObject as? URL else { return }
        guard host?.isPathBarOfflineMode != true, !isPathOffline(url.path) else {
            host?.actionShowBlockedFeedback(nil)
            return
        }
        openFinderInfoWindow(for: [url.path])
    }
}
