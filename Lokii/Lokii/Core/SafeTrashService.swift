import AppKit
import Foundation

/// 待移入废纸篓的文件或目录描述符；纯值语义且可跨并发队列安全传递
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

/// 批量移入废纸篓执行结果；同时记录实际移除与已不存在自愈的路径，以及逐项失败详情
struct SafeTrashOutcome: Sendable {
    let trashedPaths: Set<String>
    let failures: [(String, Error)]

    init(trashedPaths: Set<String> = [], failures: [(String, Error)] = []) {
        self.trashedPaths = trashedPaths
        self.failures = failures
    }
}

/// 跨模块复用的安全废纸篓服务：在执行前进行 `lstat(2)` 只读云端占位预检与分级确认，
/// 并在后台执行批量移入与缺失文件自愈。
enum SafeTrashService {
    /// 触发常规批量确认弹窗的数量阈值，防止误触全选造成大批量破坏性移除
    static let bulkConfirmThreshold = 5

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

    /// 在当前队列顺序执行批量移入废纸篓。
    /// 若目标文件已不存在（`NSFileNoSuchFileError`），视为已在外部清理并计入 `trashedPaths`；
    /// 其余错误仅记录到 `failures` 而不中断整批处理。
    static func performMoveToTrash(
        _ targets: [SafeTrashTarget],
        trashHandler: (URL) throws -> URL = defaultTrashItem
    ) -> SafeTrashOutcome {
        var trashedPaths = Set<String>()
        var errors: [(String, Error)] = []

        for target in targets {
            let url = URL(fileURLWithPath: target.path)
            do {
                _ = try trashHandler(url)
                trashedPaths.insert(target.path)
            } catch {
                let nsError = error as NSError
                if nsError.domain == NSCocoaErrorDomain && nsError.code == NSFileNoSuchFileError {
                    // 目标文件在物理路径已不存在时，源路径消除的诉求已满足，顺势纳入已移除集合以避免误报弹窗
                    trashedPaths.insert(target.path)
                } else {
                    errors.append((target.name, error))
                }
            }
        }

        return SafeTrashOutcome(trashedPaths: trashedPaths, failures: errors)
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
                // 将阻塞式文件系统移入操作调度至后台队列，规避外接磁盘或大批量删除导致的界面掉帧
                Task { @MainActor in
                    let outcome = await Task.detached(priority: .userInitiated) {
                        performMoveToTrash(targets, trashHandler: trashHandler)
                    }.value
                    completion(outcome)
                }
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

    /// 在宿主窗口上以 Sheet 形式汇总展示未能移入废纸篓的条目及系统错误原因
    @MainActor
    static func showTrashErrors(_ errors: [(String, Error)], in window: NSWindow?) {
        guard !errors.isEmpty, let window else { return }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = L("search.trash.failedTitle")
        let detail = errors.map { "\($0.0): \($0.1.localizedDescription)" }.joined(separator: "\n")
        alert.informativeText = String(format: L("search.trash.failedMessage"), errors.count, detail)
        alert.addButton(withTitle: L("ok"))
        alert.beginSheetModal(for: window, completionHandler: nil)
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
