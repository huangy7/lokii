import Cocoa
import UniformTypeIdentifiers
import Quartz

// MARK: - Selection, Actions & NSServicesRequests

extension SearchResultsViewController {
    // MARK: - Private Selection & Actions

    /// 整表刷新并叠加淡入过渡，规避结果集整体跳变
    func reloadWithFade() {
        let transition = CATransition()
        transition.type = .fade
        transition.duration = 0.15
        transition.timingFunction = CAMediaTimingFunction(name: .easeOut)
        tableView.layer?.add(transition, forKey: "fade")
        tableView.reloadData()
    }

    func notifySelectionChanged() {
        updateMultiSelectionSummary()
        let current = selectedResult
        let currentPath = current?.path
        let currentOffline = current.map { isResultOffline($0) }
        if currentPath != lastReportedPath || currentOffline != lastReportedOffline {
            lastReportedPath = currentPath
            lastReportedOffline = currentOffline
            delegate?.searchResultsDidSelect(result: current)
        }
    }

    @objc func tableDoubleClicked() {
        let row = tableView.clickedRow
        guard row >= 0, row < results.count else { return }
        let result = results[row]
        delegate?.searchResultsDidDoubleClick(result: result)
    }

    @objc func copyFile(_ sender: Any? = nil) {
        let selected = selectedResults
        guard requireAllOnline(selected) else { return }
        delegate?.searchResultsDidConsumeResult()
        let urls = selected.map { NSURL(fileURLWithPath: $0.path) }
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.writeObjects(urls)
        let joinedPaths = selected.map(\.path).joined(separator: "\n")
        pasteboard.setString(joinedPaths, forType: .string)
    }

    @objc func quickLookSelected(_ sender: Any? = nil) {
        let selected = selectedResults
        guard requireAllOnline(selected) else { return }
        delegate?.searchResultsDidConsumeResult()
        let panel = QLPreviewPanel.shared()
        // 先显示，让面板经响应链接管 dataSource（显示时同步挂载 controller），再刷新
        panel?.makeKeyAndOrderFront(nil)
        panel?.reloadData()
    }

    @objc func showInfoSelected(_ sender: Any? = nil) {
        let selected = selectedResults
        guard requireAllOnline(selected) else { return }
        openFinderInfoWindow(for: selected.map(\.path))
    }

    func openFinderInfoWindow(for paths: [String]) {
        guard !paths.contains(where: { isPathOffline($0) }) else {
            showBlockedActionFeedback()
            return
        }
        let candidatePaths = Array(paths.prefix(10))
        guard !candidatePaths.isEmpty else { return }
        let executor = appleScriptExecutor
        delegate?.searchResultsDidConsumeResult()

        // 将 fileExists 过滤也放入后台队列，避免失联网络挂载点在点击“显示简介”时阻塞主线程
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let targets = candidatePaths.filter { FileManager.default.fileExists(atPath: $0) }
            guard !targets.isEmpty else {
                DispatchQueue.main.async {
                    self?.showBlockedActionFeedback(L("search.getInfo.notFound"))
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
                // User dismissed or cancelled the system authorization / AppleScript prompt.
                return
            }

            if outcome.errorNumber == -1743 {
                NSLog("[Lokii] Finder Automation permission denied (-1743)")
                DispatchQueue.main.async {
                    self?.showBlockedActionFeedback(L("search.getInfo.automationDenied.title"))
                    self?.automationPermissionDeniedHandler()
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
                self?.showBlockedActionFeedback(displayMessage)
            }
        }
    }

    /// 以纯文本写入系统剪贴板，供路径与名称复制动作共用
    func writeStringToPasteboard(_ string: String) {
        delegate?.searchResultsDidConsumeResult()
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(string, forType: .string)
    }

    @objc func copyPath(_ sender: Any? = nil) {
        let selected = selectedResults
        guard !selected.isEmpty else { return }
        writeStringToPasteboard(selected.map(\.path).joined(separator: "\n"))
    }

    @objc func copyName(_ sender: Any? = nil) {
        let selected = selectedResults
        guard !selected.isEmpty else { return }
        writeStringToPasteboard(selected.map(\.name).joined(separator: "\n"))
    }

    @objc func openSelected(_ sender: Any? = nil) {
        let selected = selectedResults
        guard requireAllOnline(selected) else { return }
        for item in selected {
            delegate?.searchResultsDidDoubleClick(result: item)
        }
    }

    @objc func revealSelected(_ sender: Any? = nil) {
        let selected = selectedResults
        guard requireAllOnline(selected) else { return }
        delegate?.searchResultsDidConsumeResult()
        // 统一调用 activateFileViewerSelecting 接口，无论单选或多选、文件或文件夹，
        // 均在父级视窗中精准定位并高亮目标项，规避 selectFile(nil, ...) 导致的直接打开文档或穿透进入文件夹缺陷
        let urls = selected.map { URL(fileURLWithPath: $0.path) }
        revealFilesHandler(urls)
    }

    @objc func openInTerminalSelected(_ sender: Any? = nil) {
        let selected = selectedResults
        guard requireAllOnline(selected) else { return }
        delegate?.searchResultsDidConsumeResult()
        let urls = selected.map { URL(fileURLWithPath: $0.path) }
        openInTerminalHandler(urls)
    }

    /// 主右键菜单展开时仅执行纯内存可用性判定，不阻塞查询 LaunchServices
    func updateOpenWithItemAvailability(in menu: NSMenu) {
        guard let openWithItem = menu.items.first(where: {
            $0.submenu?.title == L("search.ctx.openWith") || $0.title == L("search.ctx.openWith")
        }) else { return }
        openWithItem.isEnabled = areAllContextualTargetsOnline && !contextualURLs.isEmpty
    }

    /// 仅在用户真正悬停展开“打开方式”子菜单时按需填充候选应用，并对显示名与 16pt 图标做内存复用
    func populateOpenWithSubmenu(_ submenu: NSMenu) {
        submenu.removeAllItems()

        // Skip NSWorkspace queries entirely when target paths are offline so Finder/LaunchServices never block.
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
            if let cachedIcon = openWithAppIconCache[appPath] {
                icon = cachedIcon
            } else {
                let loaded = NSWorkspace.shared.icon(forFile: appPath)
                loaded.size = NSSize(width: 16, height: 16)
                openWithAppIconCache[appPath] = loaded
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
            showBlockedActionFeedback()
            return
        }
        delegate?.searchResultsDidConsumeResult()
        let config = NSWorkspace.OpenConfiguration()
        config.activates = true
        NSWorkspace.shared.open(urls, withApplicationAt: appURL, configuration: config, completionHandler: nil)
    }

    @objc func chooseOtherAppToOpen(_ sender: Any? = nil) {
        let urls = contextualURLs
        guard !urls.isEmpty else { return }
        guard areAllContextualTargetsOnline else {
            showBlockedActionFeedback()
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
            self?.delegate?.searchResultsDidConsumeResult()
            let config = NSWorkspace.OpenConfiguration()
            config.activates = true
            NSWorkspace.shared.open(urls, withApplicationAt: appURL, configuration: config, completionHandler: nil)
        }
    }

    @objc func filterByDirectorySelected(_ sender: Any? = nil) {
        guard selectedResults.count == 1,
              let item = selectedResults.first,
              let targetDir = scopeFilterDirectory(for: item) else {
            return
        }
        delegate?.searchResultsDidConsumeResult()
        delegate?.searchResultsDidRequestScopeFilter(path: targetDir)
    }

    func scopeFilterDirectory(for result: FfiSearchResult) -> String? {
        var path = result.path
        while path.count > 1 && path.hasSuffix("/") {
            path.removeLast()
        }
        guard !path.isEmpty else { return nil }
        if result.isDir {
            return path
        }
        guard path != "/" else { return nil }
        let parent = (path as NSString).deletingLastPathComponent
        return parent.isEmpty ? nil : parent
    }

    /// 判定路径是否位于 `/Volumes/<entry>` 挂载卷命名空间内，供主线程免磁盘探测守卫使用
    static func isUnderVolumesNamespace(_ path: String) -> Bool {
        let lower = path.lowercased()
        guard lower.hasPrefix("/volumes/") else { return false }
        let remainder = lower.dropFirst("/volumes/".count)
        return !remainder.isEmpty && !remainder.allSatisfy { $0 == "/" }
    }

    /// Resolve target directory vs parent folder without probing disconnected or mounted `/Volumes/*` paths on disk.
    private func resolveExcludedDirectoryURL(for url: URL) -> URL {
        if let matched = results.first(where: { $0.path == url.path }) {
            return matched.isDir ? url : url.deletingLastPathComponent()
        }
        if isPathOffline(url.path) || !areAllContextualTargetsOnline || pathBar.isOfflinePathMode || Self.isUnderVolumesNamespace(url.path) {
            return url.hasDirectoryPath ? url : url.deletingLastPathComponent()
        }
        return TerminalLauncher.directoryURL(for: url)
    }

    @objc func excludeDirectorySelected(_ sender: Any? = nil) {
        guard let url = contextualURLs.first else { return }
        let dirURL = resolveExcludedDirectoryURL(for: url)
        onExcludeDirectory?(dirURL.path)
    }

    @objc func moveToTrashSelected(_ sender: Any? = nil) {
        guard !isTrashPreflightInFlight else { return }
        let selected = selectedResults
        guard requireAllOnline(selected) else { return }

        let datalessChecker = self.datalessCheckHandler
        isTrashPreflightInFlight = true
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let datalessCount = datalessChecker(selected)
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                self.isTrashPreflightInFlight = false
                let proceedToTrash: (Bool) -> Void = { [weak self] confirmed in
                    guard let self = self, confirmed else { return }
                    self.performMoveToTrash(selected)
                }
                if datalessCount > 0 {
                    self.confirmDatalessTrashIfNeeded(
                        totalCount: selected.count,
                        datalessCount: datalessCount,
                        completion: proceedToTrash
                    )
                } else {
                    self.confirmTrashIfNeeded(count: selected.count, completion: proceedToTrash)
                }
            }
        }
    }

    private func performMoveToTrash(_ selected: [FfiSearchResult]) {
        let handler = self.trashItemHandler
        // 调度至后台用户交互队列执行同步阻塞式文件系统 I/O，规避大目录或外接磁盘下的主线程掉帧
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            var trashedPaths = Set<String>()
            var errors: [(String, Error)] = []

            for item in selected {
                let url = URL(fileURLWithPath: item.path)
                do {
                    _ = try handler(url)
                    trashedPaths.insert(item.path)
                } catch {
                    let nsError = error as NSError
                    if nsError.domain == NSCocoaErrorDomain && nsError.code == NSFileNoSuchFileError {
                        // 边界守卫与自愈容错：若目标文件在物理文件系统上已不存在（如已在终端被清理），
                        // 表明该项目在源路径消除的业务诉求已达成，直接顺势将其作为已移除项从视图与结果集中剔除，
                        // 规避误报弹窗打扰用户
                        trashedPaths.insert(item.path)
                    } else {
                        errors.append((item.name, error))
                    }
                }
            }

            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                if !trashedPaths.isEmpty {
                    self.applyTrashedItems(trashedPaths)
                    self.playTrashSound()
                }
                if !errors.isEmpty {
                    self.showTrashErrors(errors)
                }
            }
        }
    }

    /// 批量删除安全阈值确认：超过 5 项时弹出原生警示表单，防止误触全选造成破坏性删除
    private func confirmTrashIfNeeded(count: Int, completion: @escaping (Bool) -> Void) {
        if let customHandler = confirmTrashHandler {
            customHandler(count, completion)
            return
        }
        guard count > 5, let window = view.window else {
            completion(true)
            return
        }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = String(format: L("search.trash.confirmTitle"), count)
        alert.informativeText = L("search.trash.confirmMessage")
        alert.addButton(withTitle: L("search.trash.confirmButton"))
        alert.addButton(withTitle: L("search.trash.cancelButton"))
        alert.beginSheetModal(for: window) { response in
            completion(response == .alertFirstButtonReturn)
        }
    }

    /// 仅云端占位文件删除警示：提醒用户移入废纸篓不会释放本地空间且会删除云端副本
    private func confirmDatalessTrashIfNeeded(
        totalCount: Int,
        datalessCount: Int,
        completion: @escaping (Bool) -> Void
    ) {
        if let customHandler = confirmDatalessTrashHandler {
            customHandler(totalCount, datalessCount, completion)
            return
        }
        guard let window = view.window else {
            completion(true)
            return
        }
        let alert = NSAlert()
        alert.alertStyle = .warning
        if totalCount == 1 {
            alert.messageText = L("search.trash.dataless.singleTitle")
        } else if datalessCount == 1 {
            alert.messageText = String(format: L("search.trash.dataless.multiOneTitle"), totalCount)
        } else {
            alert.messageText = String(format: L("search.trash.dataless.multiTitle"), totalCount, datalessCount)
        }
        alert.informativeText = L("search.trash.dataless.message")
        let confirmButton = alert.addButton(withTitle: L("search.trash.dataless.confirmButton"))
        confirmButton.hasDestructiveAction = true
        alert.addButton(withTitle: L("search.trash.cancelButton"))
        alert.beginSheetModal(for: window) { response in
            completion(response == .alertFirstButtonReturn)
        }
    }

    /// 乐观更新：在主列表内使用原生行滑动与淡出动画即时剔除已移入废纸篓的项目，并自动维护选区顺延
    private func applyTrashedItems(_ trashedPaths: Set<String>) {
        let selectedRow = tableView.selectedRow
        let indexSet = NSMutableIndexSet()
        for (idx, item) in results.enumerated() {
            if trashedPaths.contains(item.path) {
                indexSet.add(idx)
            }
        }

        results.removeAll { trashedPaths.contains($0.path) }

        if indexSet.count > 0 {
            tableView.beginUpdates()
            tableView.removeRows(at: indexSet as IndexSet, withAnimation: [.slideUp, .effectFade])
            tableView.endUpdates()
        }

        if !results.isEmpty {
            let nextRow = min(max(0, selectedRow), results.count - 1)
            tableView.selectRowIndexes(IndexSet(integer: nextRow), byExtendingSelection: false)
            tableView.scrollRowToVisible(nextRow)
        } else {
            tableView.deselectAll(nil)
        }

        notifySelectionChanged()
        delegate?.searchResultsDidTrashItems(paths: trashedPaths)
    }

    private func showTrashErrors(_ errors: [(String, Error)]) {
        guard let window = view.window else { return }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = L("search.trash.failedTitle")
        let detail = errors.map { "\($0.0): \($0.1.localizedDescription)" }.joined(separator: "\n")
        alert.informativeText = String(format: L("search.trash.failedMessage"), errors.count, detail)
        alert.addButton(withTitle: L("ok"))
        alert.beginSheetModal(for: window, completionHandler: nil)
    }

    private static let trashSound: NSSound? = {
        let soundPath = "/System/Library/Components/CoreAudio.component/Contents/SharedSupport/SystemSounds/dock/drag to trash.aif"
        guard FileManager.default.fileExists(atPath: soundPath) else { return nil }
        return NSSound(contentsOfFile: soundPath, byReference: true)
    }()

    private func playTrashSound() {
        Self.trashSound?.stop()
        Self.trashSound?.play()
    }

    func sortResults(by key: String, ascending: Bool) {
        results.sort { a, b in
            let cmp: ComparisonResult
            switch key {
            case "name":
                cmp = a.name.localizedStandardCompare(b.name)
            case "path":
                let pathA = (a.path as NSString).deletingLastPathComponent
                let pathB = (b.path as NSString).deletingLastPathComponent
                cmp = pathA.localizedStandardCompare(pathB)
            case "modified":
                if a.modified < b.modified { cmp = .orderedAscending }
                else if a.modified > b.modified { cmp = .orderedDescending }
                else { cmp = .orderedSame }
            case "created":
                if a.created < b.created { cmp = .orderedAscending }
                else if a.created > b.created { cmp = .orderedDescending }
                else { cmp = .orderedSame }
            case "extension":
                let extA = a.isDir ? "" : a.extension
                let extB = b.isDir ? "" : b.extension
                // 无论升降序，有效扩展名始终排在文件夹或无扩展名文件之前，保证有意义后缀立即可见
                if extA.isEmpty != extB.isEmpty {
                    return !extA.isEmpty
                }
                if extA.isEmpty {
                    return a.name.localizedStandardCompare(b.name) == .orderedAscending
                }
                let extCmp = extA.localizedCaseInsensitiveCompare(extB)
                if extCmp == .orderedSame {
                    return a.name.localizedStandardCompare(b.name) == .orderedAscending
                }
                return ascending ? extCmp == .orderedAscending : extCmp == .orderedDescending
            case "size":
                if a.size < b.size { cmp = .orderedAscending }
                else if a.size > b.size { cmp = .orderedDescending }
                else { cmp = .orderedSame }
            default:
                cmp = .orderedSame
            }
            return ascending ? cmp == .orderedAscending : cmp == .orderedDescending
        }
    }

    private static func fileExtensionLowercased(of path: String) -> String {
        let lastSlash = path.lastIndex(of: "/")
        let nameStart = lastSlash.map { path.index(after: $0) } ?? path.startIndex
        guard nameStart < path.endIndex,
              let dot = path[nameStart...].lastIndex(of: "."),
              dot > nameStart else {
            return ""
        }
        let extStart = path.index(after: dot)
        guard extStart < path.endIndex else { return "" }
        return path[extStart...].lowercased()
    }

    enum CloudBadgeKind: String {
        case icloud
        case cloudStorage
    }

    /// 仅应用程序包与系统偏好面板具有独立自定义图标，普通文件与常规目录统一复用扩展名/类型纯内存图标
    static func needsCustomBundleIcon(path: String) -> Bool {
        let ext = fileExtensionLowercased(of: path)
        return ext == "app" || ext == "prefpane"
    }

    /// 在访达中表现为单个文件的文档与媒体目录包，直接按包扩展名取原生应用图标
    static func isPackageBundle(path: String) -> Bool {
        let ext = fileExtensionLowercased(of: path)
        switch ext {
        case "key", "numbers", "pages", "rtfd", "photoslibrary", "fcpbundle", "logicx", "band", "garageband":
            return true
        default:
            return false
        }
    }

    /// 识别位于 iCloud 或 File Provider 云盘目录下的路径，用于叠加自适应云朵角标
    static func cloudBadgeKind(for path: String) -> CloudBadgeKind? {
        let lower = path.lowercased()
        if lower.contains("/library/mobile documents/") || lower.hasSuffix("/library/mobile documents") {
            return .icloud
        }
        if lower.contains("/library/cloudstorage/") || lower.hasSuffix("/library/cloudstorage") {
            return .cloudStorage
        }
        return nil
    }

    /// 在基础类型图标右下角叠加适配浅/深色外观的云盘状态角标，纯内存按外观动态绘制，零磁盘 I/O
    private func cloudBadgedIcon(base: NSImage, baseKey: String, kind: CloudBadgeKind) -> NSImage {
        let badgedKey = "\(baseKey)__cloud_\(kind.rawValue)"
        if let cached = typeIconCache[badgedKey] { return cached }
        let size = NSSize(width: 18, height: 18)
        let symbolName = kind == .icloud ? "icloud.fill" : "cloud.fill"
        let composed = NSImage(size: size, flipped: false) { rect in
            base.draw(in: rect)
            let pillRect = NSRect(x: 7.5, y: 0.0, width: 10.5, height: 8.0)
            let isDark = NSAppearance.currentDrawing().bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            let pillBg = isDark ? NSColor(calibratedWhite: 0.16, alpha: 0.94) : NSColor.white.withAlphaComponent(0.94)
            let pillBorder = isDark ? NSColor.white.withAlphaComponent(0.14) : NSColor.black.withAlphaComponent(0.08)
            let pillPath = NSBezierPath(roundedRect: pillRect, xRadius: 3.5, yRadius: 3.5)
            pillBg.setFill()
            pillPath.fill()
            pillBorder.setStroke()
            pillPath.lineWidth = 0.75
            pillPath.stroke()
            if let symbol = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil) {
                let cfg = NSImage.SymbolConfiguration(paletteColors: [.systemBlue])
                let styled = symbol.withSymbolConfiguration(cfg) ?? symbol
                styled.draw(in: pillRect.insetBy(dx: 1.0, dy: 0.8))
            }
            return true
        }
        typeIconCache[badgedKey] = composed
        return composed
    }

    func nonBlockingVolumeIcon() -> NSImage {
        let key = "__type_icon_volume__"
        if let cached = typeIconCache[key] { return cached }
        let icon = NSWorkspace.shared.icon(for: .volume)
        typeIconCache[key] = icon
        return icon
    }

    /// 按扩展名与目录包属性解析系统 UTType；目录包显式约束 `.package`，避免默认 `public.data` 约束导致 `.photoslibrary`/`.rtfd`/`.prefpane` 退化为 `dyn.*` 空白文档图标
    static func resolvedUTType(forExtension ext: String, isBundleDir: Bool) -> UTType {
        guard !ext.isEmpty else {
            return isBundleDir ? .package : .data
        }
        if isBundleDir {
            let pkgType = UTType(filenameExtension: ext, conformingTo: .package)
            if let pkgType, !pkgType.isDynamic {
                return pkgType
            }
            let dataType = UTType(filenameExtension: ext)
            if let dataType, !dataType.isDynamic {
                return dataType
            }
            return pkgType ?? dataType ?? .package
        }
        return UTType(filenameExtension: ext) ?? .data
    }

    func nonBlockingTypeIcon(for path: String, isDir: Bool, fileExtension: String? = nil) -> NSImage {
        let badgeKind = Self.cloudBadgeKind(for: path)
        let isBundleDir = isDir && (Self.needsCustomBundleIcon(path: path) || Self.isPackageBundle(path: path))
        if isDir && !isBundleDir {
            let key = "__type_icon_dir__"
            let base: NSImage
            if let cached = typeIconCache[key] {
                base = cached
            } else {
                let icon = NSWorkspace.shared.icon(for: .folder)
                typeIconCache[key] = icon
                base = icon
            }
            return badgeKind.map { cloudBadgedIcon(base: base, baseKey: key, kind: $0) } ?? base
        }
        let ext = (fileExtension?.isEmpty == false ? fileExtension!.lowercased() : Self.fileExtensionLowercased(of: path))
        let key = isBundleDir ? "__type_icon_pkg_\(ext)" : "__type_icon_ext_\(ext)"
        let base: NSImage
        if let cached = typeIconCache[key] {
            base = cached
        } else {
            let utType = Self.resolvedUTType(forExtension: ext, isBundleDir: isBundleDir)
            let icon = NSWorkspace.shared.icon(for: utType)
            typeIconCache[key] = icon
            base = icon
        }
        return badgeKind.map { cloudBadgedIcon(base: base, baseKey: key, kind: $0) } ?? base
    }

    func iconForFile(at path: String, isDir: Bool = false, isOffline: Bool = false, fileExtension: String? = nil) -> NSImage {
        // 离线条目与 `/Volumes/*` 绝不触发磁盘 stat 或自定义应用包磁盘图标查询，
        // 统一走基于扩展名/UTType 的 O(1) 纯内存全彩系统图标缓存，兼顾零阻塞与原生视觉一致性。
        if isOffline || isPathOffline(path) {
            return nonBlockingTypeIcon(for: path, isDir: isDir, fileExtension: fileExtension)
        }
        if !Self.isUnderVolumesNamespace(path),
           Self.needsCustomBundleIcon(path: path),
           let cached = iconCache.object(forKey: path as NSString) {
            return cached
        }
        return nonBlockingTypeIcon(for: path, isDir: isDir, fileExtension: fileExtension)
    }

    /// 异步加载应用包（.app / .prefPane）的专属自定义图标并回填仍展示该路径的单元格
    func loadCustomBundleIconIfNeeded(for result: FfiSearchResult, isOffline: Bool, into cell: SearchNameTableCellView) {
        let path = result.path
        cell.representedPath = path
        guard !isOffline,
              !isPathOffline(path),
              !Self.isUnderVolumesNamespace(path),
              Self.needsCustomBundleIcon(path: path),
              iconCache.object(forKey: path as NSString) == nil else {
            return
        }
        let provider = workspaceIconProvider
        let badgeKind = Self.cloudBadgeKind(for: path)
        iconLoadQueue.async { [weak self, weak cell] in
            let loaded = provider(path)
            DispatchQueue.main.async {
                guard let self else { return }
                let finalIcon = badgeKind.map {
                    self.cloudBadgedIcon(base: loaded, baseKey: "__custom_bundle__\(path)", kind: $0)
                } ?? loaded
                self.iconCache.setObject(finalIcon, forKey: path as NSString)
                if let cell, cell.representedPath == path {
                    cell.imageView?.image = finalIcon
                }
            }
        }
    }

    // MARK: - NSServicesRequests

    override func validRequestor(forSendType sendType: NSPasteboard.PasteboardType?, returnType: NSPasteboard.PasteboardType?) -> Any? {
        guard returnType == nil else {
            return super.validRequestor(forSendType: sendType, returnType: returnType)
        }
        guard let sendType = sendType else {
            return super.validRequestor(forSendType: sendType, returnType: returnType)
        }

        guard ServicesPasteboard.allTypes.contains(sendType) else {
            return super.validRequestor(forSendType: sendType, returnType: returnType)
        }

        guard !contextualURLs.isEmpty else {
            return super.validRequestor(forSendType: sendType, returnType: returnType)
        }

        // File-object and directory services require all targets to be online; never query disk for offline entries.
        if ServicesPasteboard.fileObjectTypes.contains(sendType) || ServicesPasteboard.directoryTypes.contains(sendType) {
            guard areAllContextualTargetsOnline else {
                return super.validRequestor(forSendType: sendType, returnType: returnType)
            }
        }

        // 若服务请求特定于目录容器类型，精准校验目标载荷是否包含实际目录实体
        if ServicesPasteboard.directoryTypes.contains(sendType) {
            let containsDirectory: Bool
            if let payload = activeContextMenuPayload, !payload.isEmpty {
                containsDirectory = payload.contains { url in
                    guard !isPathOffline(url.path) else { return false }
                    if let matched = results.first(where: { $0.path == url.path }) {
                        return matched.isDir
                    }
                    if Self.isUnderVolumesNamespace(url.path) {
                        return url.hasDirectoryPath || url.pathExtension.isEmpty
                    }
                    var isDir: ObjCBool = false
                    if FileManager.default.fileExists(atPath: url.path, isDirectory: &isDir) {
                        return isDir.boolValue
                    }
                    return url.hasDirectoryPath || url.pathExtension.isEmpty
                }
            } else {
                containsDirectory = selectedResults.contains { $0.isDir && !isResultOffline($0) }
            }
            guard containsDirectory else {
                return super.validRequestor(forSendType: sendType, returnType: returnType)
            }
        }

        return self
    }
}
