import AppKit
import Foundation

/// 待移入废纸篓或永久删除的文件或目录描述符；纯值语义且可跨并发队列安全传递
struct SafeTrashTarget: Sendable, Equatable {
    let path: String
    let name: String
    let isDir: Bool

    init(path: String, name: String, isDir: Bool = false) {
        self.path = path
        self.name = name
        self.isDir = isDir
    }
}

/// 单条移入废纸篓或永久删除的失败详情；保留完整目标描述符以支持失败后回退立即删除
struct SafeTrashFailure: Sendable {
    let target: SafeTrashTarget
    let error: Error

    var name: String { target.name }
    var path: String { target.path }
}

/// 批量移入废纸篓或永久删除的执行结果；同时记录实际移除与已不存在自愈的路径，以及逐项失败详情
struct SafeTrashOutcome: Sendable {
    let trashedPaths: Set<String>
    let failures: [SafeTrashFailure]

    init(trashedPaths: Set<String> = [], failures: [SafeTrashFailure] = []) {
        self.trashedPaths = trashedPaths
        self.failures = failures
    }
}

/// 跨模块复用的安全删除服务：在执行前进行 `lstat(2)` 只读云端占位预检与分级确认，
/// 支持移入废纸篓、网络卷不支持废纸篓时的立即删除回退，以及直接永久删除。
enum SafeTrashService {
    /// 触发常规批量确认弹窗的数量阈值，防止误触全选造成大批量破坏性移除
    static let bulkConfirmThreshold = 5

    /// 判定路径是否位于 `/Volumes/<entry>` 挂载卷命名空间内
    static func isUnderVolumesNamespace(_ path: String) -> Bool {
        let lower = path.lowercased()
        guard lower.hasPrefix("/volumes/") else { return false }
        let remainder = lower.dropFirst("/volumes/".count)
        return !remainder.isEmpty && !remainder.allSatisfy { $0 == "/" }
    }

    /// 判断错误链是否表明目标卷或文件系统不支持“移到废纸篓”操作
    static func isTrashUnsupportedError(_ error: Error) -> Bool {
        var current: NSError? = error as NSError
        var depth = 0
        while let nsError = current, depth < 8 {
            if nsError.domain == NSCocoaErrorDomain && nsError.code == NSFeatureUnsupportedError {
                return true
            }
            if nsError.domain == NSPOSIXErrorDomain,
               nsError.code == Int(ENOTSUP) || nsError.code == Int(EOPNOTSUPP) || nsError.code == Int(EXDEV) {
                return true
            }
            if nsError.domain == NSOSStatusErrorDomain,
               nsError.code == -4 || nsError.code == -1407 {
                return true
            }
            current = nsError.userInfo[NSUnderlyingErrorKey] as? NSError
            depth += 1
        }
        return false
    }

    /// 判定单条废纸篓失败记录是否适合提供“立即永久删除”回退选项
    static func canOfferPermanentDeleteFallback(for failure: SafeTrashFailure) -> Bool {
        isTrashUnsupportedError(failure.error) || isUnderVolumesNamespace(failure.path)
    }

    /// 格式化失败明细列表，超长时截断并附带剩余计数，避免海量失败撑破原生弹窗
    static func formatFailureDetails(_ failures: [SafeTrashFailure], maxDisplayed: Int = 8) -> String {
        let displayed = failures
            .prefix(maxDisplayed)
            .map { "\($0.name): \($0.error.localizedDescription)" }
        guard failures.count > maxDisplayed else {
            return displayed.joined(separator: "\n")
        }
        let remainderLine = String(format: L("search.trash.moreErrors"), failures.count - maxDisplayed)
        return (displayed + [remainderLine]).joined(separator: "\n")
    }

    /// 通过 `lstat(2)` 只读标志位检测云端未下载占位文件（`SF_DATALESS = 0x4000_0000`），避免触发系统按需下载
    static func isCloudDatalessFile(atPath path: String) -> Bool {
        var st = stat()
        guard lstat(path, &st) == 0 else { return false }
        let isDirectory = (st.st_mode & S_IFMT) == S_IFDIR
        guard !isDirectory else { return false }
        let sfDataless: UInt32 = 0x4000_0000
        return (st.st_flags & sfDataless) != 0
    }

    /// 统计待删除目标中云端未下载占位文件的数量；目录条目不计入占位统计
    static func countDatalessFiles(
        _ targets: [SafeTrashTarget],
        isDataless: (String) -> Bool = isCloudDatalessFile(atPath:)
    ) -> Int {
        targets.reduce(into: 0) { count, target in
            if !target.isDir, isDataless(target.path) {
                count += 1
            }
        }
    }

    /// 系统标准移入废纸篓实现
    static func defaultTrashItem(at url: URL) throws -> URL {
        var resultingURL: NSURL?
        try FileManager.default.trashItem(at: url, resultingItemURL: &resultingURL)
        return (resultingURL as URL?) ?? url
    }

    /// 系统标准直接永久删除实现（不经废纸篓）
    static func defaultRemoveItem(at url: URL) throws {
        try FileManager.default.removeItem(at: url)
    }

    /// 顺序执行单批文件移除操作；若源路径已不存在（`NSFileNoSuchFileError`），视为已在外部清理并计入 `trashedPaths`
    private static func runItemBatch(
        _ targets: [SafeTrashTarget],
        operation: (URL) throws -> Void
    ) -> SafeTrashOutcome {
        var succeededPaths = Set<String>()
        var failures: [SafeTrashFailure] = []

        for target in targets {
            let url = URL(fileURLWithPath: target.path)
            do {
                try operation(url)
                succeededPaths.insert(target.path)
            } catch {
                let nsError = error as NSError
                if nsError.domain == NSCocoaErrorDomain && nsError.code == NSFileNoSuchFileError {
                    // 目标文件在物理路径已不存在时，源路径消除的诉求已满足，顺势纳入已移除集合以避免误报弹窗
                    succeededPaths.insert(target.path)
                } else {
                    failures.append(SafeTrashFailure(target: target, error: error))
                }
            }
        }

        return SafeTrashOutcome(trashedPaths: succeededPaths, failures: failures)
    }

    /// 在当前队列顺序执行批量移入废纸篓
    static func performMoveToTrash(
        _ targets: [SafeTrashTarget],
        trashHandler: (URL) throws -> URL = defaultTrashItem
    ) -> SafeTrashOutcome {
        runItemBatch(targets) { url in
            _ = try trashHandler(url)
        }
    }

    /// 在当前队列顺序执行批量永久删除（不经过废纸篓）
    static func performPermanentDelete(
        _ targets: [SafeTrashTarget],
        removeHandler: (URL) throws -> Void = defaultRemoveItem
    ) -> SafeTrashOutcome {
        runItemBatch(targets, operation: removeHandler)
    }

    @MainActor
    private static func runInBackground(
        work: @escaping @Sendable () -> SafeTrashOutcome,
        completion: @escaping @MainActor (SafeTrashOutcome) -> Void
    ) {
        // 将阻塞式文件系统移除操作调度至后台队列，规避外接盘/网络卷或大批量删除导致的界面掉帧
        Task { @MainActor in
            let outcome = await Task.detached(priority: .userInitiated) {
                work()
            }.value
            completion(outcome)
        }
    }

    /// 执行「云端占位预检 -> 风险分级确认 -> 后台批量移入废纸篓」完整管线。
    /// `NSWindow` 引用始终保留在 `@MainActor` 上下文中使用，不会跨 `@Sendable` 后台任务捕获。
    @MainActor
    static func executeTrashBatch(
        targets: [SafeTrashTarget],
        in window: NSWindow?,
        alwaysConfirmMessage: String? = nil,
        datalessCounter: @escaping @Sendable ([SafeTrashTarget]) -> Int = { countDatalessFiles($0) },
        trashHandler: @escaping @Sendable (URL) throws -> URL = { try defaultTrashItem(at: $0) },
        confirmStandard: (@MainActor (Int, String?, @escaping @MainActor (Bool) -> Void) -> Void)? = nil,
        confirmDataless: (@MainActor (Int, Int, @escaping @MainActor (Bool) -> Void) -> Void)? = nil,
        onPreflightCompleted: (@MainActor () -> Void)? = nil,
        completion: @escaping @MainActor (SafeTrashOutcome) -> Void
    ) {
        guard !targets.isEmpty else {
            onPreflightCompleted?()
            completion(SafeTrashOutcome())
            return
        }

        Task { @MainActor in
            let datalessCount = await Task.detached(priority: .userInitiated) {
                datalessCounter(targets)
            }.value
            onPreflightCompleted?()

            let proceed: @MainActor (Bool) -> Void = { confirmed in
                guard confirmed else {
                    completion(SafeTrashOutcome())
                    return
                }
                runInBackground(
                    work: { performMoveToTrash(targets, trashHandler: trashHandler) },
                    completion: completion
                )
            }

            if datalessCount > 0 {
                if let customDataless = confirmDataless {
                    customDataless(targets.count, datalessCount, proceed)
                } else {
                    presentDatalessConfirmation(
                        totalCount: targets.count,
                        datalessCount: datalessCount,
                        in: window,
                        completion: proceed
                    )
                }
            } else if targets.count > bulkConfirmThreshold || alwaysConfirmMessage != nil {
                if let customStandard = confirmStandard {
                    customStandard(targets.count, alwaysConfirmMessage, proceed)
                } else {
                    presentStandardConfirmation(
                        count: targets.count,
                        informativeText: alwaysConfirmMessage,
                        in: window,
                        completion: proceed
                    )
                }
            } else {
                proceed(true)
            }
        }
    }

    /// 执行「云端占位预检 -> 强制二次确认 -> 后台批量直接永久删除」完整管线。
    @MainActor
    static func executePermanentDeleteBatch(
        targets: [SafeTrashTarget],
        in window: NSWindow?,
        datalessCounter: @escaping @Sendable ([SafeTrashTarget]) -> Int = { countDatalessFiles($0) },
        removeHandler: @escaping @Sendable (URL) throws -> Void = { try defaultRemoveItem(at: $0) },
        confirmPermanentDelete: (@MainActor ([SafeTrashTarget], Int, @escaping @MainActor (Bool) -> Void) -> Void)? = nil,
        onPreflightCompleted: (@MainActor () -> Void)? = nil,
        completion: @escaping @MainActor (SafeTrashOutcome) -> Void
    ) {
        guard !targets.isEmpty else {
            onPreflightCompleted?()
            completion(SafeTrashOutcome())
            return
        }

        Task { @MainActor in
            let datalessCount = await Task.detached(priority: .userInitiated) {
                datalessCounter(targets)
            }.value
            onPreflightCompleted?()

            let proceed: @MainActor (Bool) -> Void = { confirmed in
                guard confirmed else {
                    completion(SafeTrashOutcome())
                    return
                }
                runInBackground(
                    work: { performPermanentDelete(targets, removeHandler: removeHandler) },
                    completion: completion
                )
            }

            if let customConfirm = confirmPermanentDelete {
                customConfirm(targets, datalessCount, proceed)
            } else {
                presentPermanentDeleteConfirmation(
                    targets: targets,
                    datalessCount: datalessCount,
                    in: window,
                    completion: proceed
                )
            }
        }
    }

    /// AppKit 在 `beginSheetModal` 布局期间会清空 `hasDestructiveAction` 按钮的 `keyEquivalent`，
    /// 需要在开启 Sheet 后显式绑定回车确认与 Esc 取消快捷键。
    @MainActor
    private static func bindReturnAndEscapeKeys(on alert: NSAlert) {
        alert.buttons.first?.keyEquivalent = "\r"
        if alert.buttons.count > 1 {
            alert.buttons[1].keyEquivalent = "\u{1b}"
        }
    }

    /// 构建直接永久删除确认表单（单选与多选分别提供精准文案，含云端占位警示）
    @MainActor
    static func makePermanentDeleteAlert(targets: [SafeTrashTarget], datalessCount: Int) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .warning
        if targets.count == 1, let first = targets.first {
            alert.messageText = String(format: L("search.delete.confirmSingleTitle"), first.name)
            alert.informativeText = L("search.delete.confirmSingleMessage")
        } else {
            alert.messageText = String(format: L("search.delete.confirmMultiTitle"), targets.count)
            alert.informativeText = L("search.delete.confirmMultiMessage")
        }
        if datalessCount > 0 {
            alert.informativeText += "\n\n" + String(format: L("search.delete.datalessWarning"), datalessCount)
        }
        let confirmButton = alert.addButton(withTitle: L("search.delete.confirmButton"))
        confirmButton.hasDestructiveAction = true
        alert.addButton(withTitle: L("search.trash.cancelButton"))
        return alert
    }

    /// 展示直接永久删除确认表单；无宿主窗口时保守取消，避免绕过确认静默删盘
    @MainActor
    static func presentPermanentDeleteConfirmation(
        targets: [SafeTrashTarget],
        datalessCount: Int,
        in window: NSWindow?,
        completion: @escaping @MainActor (Bool) -> Void
    ) {
        guard !targets.isEmpty, let window else {
            completion(false)
            return
        }
        let alert = makePermanentDeleteAlert(targets: targets, datalessCount: datalessCount)
        alert.beginSheetModal(for: window) { response in
            completion(response == .alertFirstButtonReturn)
        }
        bindReturnAndEscapeKeys(on: alert)
    }

    /// 构建移入废纸篓失败后引导立即永久删除的原生表单
    @MainActor
    static func makeTrashFailureFallbackAlert(
        failures: [SafeTrashFailure],
        fallbackTargets: [SafeTrashTarget]
    ) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = L("search.trash.failedTitle")
        if failures.count == 1, fallbackTargets.count == 1, let failure = failures.first {
            alert.informativeText = String(
                format: L("search.trash.fallbackDeleteSingleMessage"),
                failure.name,
                failure.error.localizedDescription
            )
        } else {
            alert.informativeText = String(
                format: L("search.trash.fallbackDeleteMessage"),
                failures.count,
                formatFailureDetails(failures),
                fallbackTargets.count
            )
        }
        let confirmButton = alert.addButton(withTitle: L("search.delete.confirmButton"))
        confirmButton.hasDestructiveAction = true
        alert.addButton(withTitle: L("search.trash.cancelButton"))
        return alert
    }

    /// 处理移入废纸篓失败项：若存在网络卷或不支持废纸篓的失败目标，弹窗提供“立即删除”回退且支持回车确认；否则仅展示错误提示
    @MainActor
    static func handleTrashFailures(
        _ failures: [SafeTrashFailure],
        in window: NSWindow?,
        removeHandler: @escaping @Sendable (URL) throws -> Void = { try defaultRemoveItem(at: $0) },
        confirmFallback: (@MainActor ([SafeTrashFailure], [SafeTrashTarget], @escaping @MainActor (Bool) -> Void) -> Void)? = nil,
        onPermanentDeleteStarted: (@MainActor () -> Void)? = nil,
        onPermanentDeleteCompleted: (@MainActor (SafeTrashOutcome) -> Void)? = nil
    ) {
        guard !failures.isEmpty else { return }

        let fallbackTargets = failures
            .filter { canOfferPermanentDeleteFallback(for: $0) }
            .map(\.target)

        guard !fallbackTargets.isEmpty else {
            showTrashErrors(failures, in: window)
            return
        }

        let proceed: @MainActor (Bool) -> Void = { confirmed in
            guard confirmed else { return }
            onPermanentDeleteStarted?()
            runInBackground(
                work: { performPermanentDelete(fallbackTargets, removeHandler: removeHandler) },
                completion: { outcome in
                    onPermanentDeleteCompleted?(outcome)
                }
            )
        }

        if let customConfirm = confirmFallback {
            customConfirm(failures, fallbackTargets, proceed)
            return
        }

        guard let window else { return }
        let alert = makeTrashFailureFallbackAlert(failures: failures, fallbackTargets: fallbackTargets)
        alert.beginSheetModal(for: window) { response in
            proceed(response == .alertFirstButtonReturn)
        }
        bindReturnAndEscapeKeys(on: alert)
    }

    /// 展示常规批量删除确认表单；无宿主窗口时直接放行
    @MainActor
    static func presentStandardConfirmation(
        count: Int,
        informativeText: String? = nil,
        in window: NSWindow?,
        completion: @escaping @MainActor (Bool) -> Void
    ) {
        guard let window else {
            completion(true)
            return
        }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = String(format: L("search.trash.confirmTitle"), count)
        alert.informativeText = informativeText ?? L("search.trash.confirmMessage")
        alert.addButton(withTitle: L("search.trash.confirmButton"))
        alert.addButton(withTitle: L("search.trash.cancelButton"))
        alert.beginSheetModal(for: window) { response in
            completion(response == .alertFirstButtonReturn)
        }
    }

    /// 展示仅云端占位文件删除警示表单，提醒用户移入废纸篓不会释放本地磁盘空间且会同步删除云端副本；无宿主窗口时直接放行
    @MainActor
    static func presentDatalessConfirmation(
        totalCount: Int,
        datalessCount: Int,
        in window: NSWindow?,
        completion: @escaping @MainActor (Bool) -> Void
    ) {
        guard let window else {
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

    @MainActor
    private static func presentErrorSheet(title: String, message: String, in window: NSWindow?) {
        guard let window else { return }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = title
        alert.informativeText = message
        alert.addButton(withTitle: L("ok"))
        alert.beginSheetModal(for: window, completionHandler: nil)
    }

    /// 在宿主窗口上以 Sheet 形式汇总展示未能移入废纸篓的条目及系统错误原因
    @MainActor
    static func showTrashErrors(_ errors: [SafeTrashFailure], in window: NSWindow?) {
        guard !errors.isEmpty else { return }
        let detail = formatFailureDetails(errors)
        presentErrorSheet(
            title: L("search.trash.failedTitle"),
            message: String(format: L("search.trash.failedMessage"), errors.count, detail),
            in: window
        )
    }

    /// 在宿主窗口上以 Sheet 形式汇总展示未能永久删除的条目及系统错误原因
    @MainActor
    static func showPermanentDeleteErrors(_ errors: [SafeTrashFailure], in window: NSWindow?) {
        guard !errors.isEmpty else { return }
        let detail = formatFailureDetails(errors)
        presentErrorSheet(
            title: L("search.delete.failedTitle"),
            message: String(format: L("search.delete.failedMessage"), errors.count, detail),
            in: window
        )
    }

    @MainActor
    private static let trashSound: NSSound? = {
        let soundPath = "/System/Library/Components/CoreAudio.component/Contents/SharedSupport/SystemSounds/dock/drag to trash.aif"
        guard FileManager.default.fileExists(atPath: soundPath) else { return nil }
        return NSSound(contentsOfFile: soundPath, byReference: true)
    }()

    /// 播放系统废纸篓音效
    @MainActor
    static func playTrashSound() {
        trashSound?.stop()
        trashSound?.play()
    }
}
