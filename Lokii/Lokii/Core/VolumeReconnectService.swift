import AppKit
import Combine
import Foundation
import NetFS

/// 离线条目重连成功后的后续动作
enum OfflineReconnectAction: Equatable {
    case open
    case reveal
}

/// 离线卷重连能力描述（纯内存快照，不触碰磁盘）
struct OfflineVolumeDescriptor: Equatable {
    let displayName: String
    let configuredPath: String
    let kind: String
    let mountUrl: String?

    var canAutoReconnect: Bool {
        kind == "network" && VolumeReconnectService.parseMountURL(mountUrl) != nil
    }
}

/// 单次重连请求结果
enum VolumeReconnectResult: Equatable {
    case mounted(mountPoint: String, resolvedPath: String)
    case failed(String)
    case cancelled
}

/// 底层挂载执行器单次尝试结果
enum NetFSMountOutcome: Equatable {
    case success(mountPoint: String)
    case authRequired(Int32)
    case cancelled
    case timedOut
    case failed(Int32, String)
}

/// 离线网络卷一键自动重连服务：
/// 优先使用 `kNAUIOptionNoUI` 复用系统钥匙串静默挂载；遇到鉴权错误时自动回退至 `kNAUIOptionAllowUI` 弹出系统凭据窗。
/// 同一 `mountUrl` 的并发点击自动合并为单次挂载请求，并带超时取消保护。
final class VolumeReconnectService: ObservableObject {
    typealias MountExecutor = (
        _ url: URL,
        _ allowUI: Bool,
        _ fallbackMountPoint: String,
        _ timeoutSeconds: TimeInterval,
        _ completion: @escaping (NetFSMountOutcome) -> Void
    ) -> Void

    typealias ReconnectConfirmHandler = (
        _ descriptor: OfflineVolumeDescriptor,
        _ itemName: String,
        _ action: OfflineReconnectAction,
        _ parentWindow: NSWindow?,
        _ completion: @escaping (Bool) -> Void
    ) -> Void

    static let shared = VolumeReconnectService()

    /// 弹出原生确认框询问用户是否重连离线网络卷并执行后续动作；若用户取消则不触发任何底层挂载。
    @MainActor
    static func presentReconnectConfirmation(
        descriptor: OfflineVolumeDescriptor,
        itemName: String,
        action: OfflineReconnectAction,
        parentWindow: NSWindow?,
        completion: @escaping (Bool) -> Void
    ) {
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.alertStyle = .informational
        alert.messageText = String(format: L("search.offline.reconnect.confirmTitle"), descriptor.displayName)
        let targetAddress = descriptor.mountUrl?.trimmingCharacters(in: .whitespacesAndNewlines)
        let locationText = (targetAddress?.isEmpty == false) ? targetAddress! : descriptor.configuredPath
        let messageKey = action == .reveal
            ? "search.offline.reconnect.confirmRevealMessage"
            : "search.offline.reconnect.confirmOpenMessage"
        alert.informativeText = String(format: L(messageKey), locationText, itemName)
        alert.addButton(withTitle: L("search.offline.reconnect.confirmButton"))
        alert.addButton(withTitle: L("search.offline.reconnect.cancelButton"))

        if let parentWindow {
            guard parentWindow.isVisible, parentWindow.attachedSheet == nil else {
                completion(false)
                return
            }
            alert.beginSheetModal(for: parentWindow) { response in
                completion(response == .alertFirstButtonReturn)
            }
        } else {
            let response = alert.runModal()
            completion(response == .alertFirstButtonReturn)
        }
    }

    /// 当前正在执行重连的卷路径集合（经 `SettingsPathStatusResolver.normalizePath` 小写归一化），
    /// 作为主视窗、悬浮条与设置页共享的单一真相源；仅在主线程更新。
    @Published private(set) var activeVolumePaths: Set<String> = []

    private let mountExecutor: MountExecutor
    private let timeoutSeconds: TimeInterval
    private let lock = NSLock()
    private var inFlightWaiters: [String: [(targetPath: String, configuredPath: String, completion: (VolumeReconnectResult) -> Void)]] = [:]
    private var activeKeysToVolumePaths: [String: Set<String>] = [:]

    func isReconnecting(configuredPath: String) -> Bool {
        let normalized = SettingsPathStatusResolver.normalizePath(configuredPath).lowercased()
        lock.lock()
        let active = activeKeysToVolumePaths.values.contains { $0.contains(normalized) }
        lock.unlock()
        return active
    }

    init(
        timeoutSeconds: TimeInterval = 10,
        mountExecutor: MountExecutor? = nil
    ) {
        self.timeoutSeconds = timeoutSeconds
        self.mountExecutor = mountExecutor ?? Self.defaultNetFSMountExecutor
    }

    /// 兼容 macOS 13 的挂载 URL 解析：优先直接解析，失败时对空格与非 ASCII 字符做安全百分号编码后重试。
    static func parseMountURL(_ raw: String?) -> URL? {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty else {
            return nil
        }
        if let direct = URL(string: trimmed),
           direct.scheme != nil,
           !(direct.host?.isEmpty ?? true) {
            return direct
        }
        var allowed = CharacterSet.urlQueryAllowed
        allowed.insert(charactersIn: "#[]@!$&'()*+,;=:/%")
        guard let encoded = trimmed.addingPercentEncoding(withAllowedCharacters: allowed),
              let fallback = URL(string: encoded),
              fallback.scheme != nil,
              !(fallback.host?.isEmpty ?? true) else {
            return nil
        }
        return fallback
    }

    /// 从配置路径提取 `/Volumes/<share>` 挂载根前缀，避免子目录配置在重映射时丢失子路径。
    static func volumeMountRootPrefix(from configuredVolumePath: String) -> String {
        let trimmed = configuredVolumePath.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard !trimmed.isEmpty else { return "" }
        let parts = trimmed.split(separator: "/", omittingEmptySubsequences: true)
        if parts.count >= 2 && parts[0].caseInsensitiveCompare("Volumes") == .orderedSame {
            return "/\(parts[0])/\(parts[1])"
        }
        return "/\(trimmed)"
    }

    /// 挂载成功后把原缓存路径重映射到真实挂载点（兼容 `-1` / `-2` 等系统挂载漂移后缀与 NAS 子目录配置）。
    static func resolveTargetPath(
        originalPath: String,
        configuredVolumePath: String,
        mountedPoint: String
    ) -> String {
        let mountRootPrefix = volumeMountRootPrefix(from: configuredVolumePath)
        let cleanMount = mountedPoint == "/"
            ? "/"
            : mountedPoint.replacingOccurrences(of: "/+$", with: "", options: .regularExpression)

        guard !mountRootPrefix.isEmpty,
              let range = originalPath.range(of: mountRootPrefix, options: [.anchored, .caseInsensitive]) else {
            return originalPath
        }

        if range.upperBound == originalPath.endIndex {
            return cleanMount
        }
        if originalPath[range.upperBound] == "/" {
            let suffix = String(originalPath[range.upperBound...])
            return cleanMount == "/" ? suffix : cleanMount + suffix
        }
        return originalPath
    }

    /// 发起离线网络卷重连；回调统一派发至主线程。
    func reconnect(
        descriptor: OfflineVolumeDescriptor,
        targetPath: String,
        completion: @escaping (VolumeReconnectResult) -> Void
    ) {
        guard let rawURL = descriptor.mountUrl?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawURL.isEmpty,
              let url = Self.parseMountURL(rawURL) else {
            let message = String(
                format: L("search.offline.reconnect.missingUrl"),
                descriptor.displayName
            )
            DispatchQueue.main.async {
                completion(.failed(message))
            }
            return
        }

        let key = rawURL.lowercased()
        let normalizedPath = SettingsPathStatusResolver.normalizePath(descriptor.configuredPath).lowercased()
        var shouldStart = false
        lock.lock()
        if inFlightWaiters[key] != nil {
            inFlightWaiters[key]?.append((targetPath, descriptor.configuredPath, completion))
            activeKeysToVolumePaths[key, default: []].insert(normalizedPath)
        } else {
            inFlightWaiters[key] = [(targetPath, descriptor.configuredPath, completion)]
            activeKeysToVolumePaths[key] = [normalizedPath]
            shouldStart = true
        }
        lock.unlock()

        syncActiveVolumePathsOnMain()
        guard shouldStart else { return }
        startAttempt(
            key: key,
            url: url,
            descriptor: descriptor,
            allowUI: false
        )
    }

    private func startAttempt(
        key: String,
        url: URL,
        descriptor: OfflineVolumeDescriptor,
        allowUI: Bool
    ) {
        // 静默重连保持快速超时避免卡住界面；回退至系统原生认证弹窗时放宽至 120s 留足输密码时间
        let effectiveTimeout = allowUI ? max(timeoutSeconds, 120) : timeoutSeconds
        mountExecutor(
            url,
            allowUI,
            descriptor.configuredPath,
            effectiveTimeout
        ) { [weak self] outcome in
            guard let self else { return }
            switch outcome {
            case .success(let mountPoint):
                self.finishAll(key: key) { waiter in
                    let resolved = Self.resolveTargetPath(
                        originalPath: waiter.targetPath,
                        configuredVolumePath: waiter.configuredPath,
                        mountedPoint: mountPoint
                    )
                    return .mounted(mountPoint: mountPoint, resolvedPath: resolved)
                }
            case .authRequired(let code):
                if !allowUI {
                    self.startAttempt(
                        key: key,
                        url: url,
                        descriptor: descriptor,
                        allowUI: true
                    )
                } else {
                    let message = String(
                        format: L("search.offline.reconnect.failed"),
                        descriptor.displayName,
                        Self.describeErrno(code)
                    )
                    self.finishAll(key: key) { _ in .failed(message) }
                }
            case .cancelled:
                self.finishAll(key: key) { _ in .cancelled }
            case .timedOut:
                let message = String(
                    format: L("search.offline.reconnect.timeout"),
                    descriptor.displayName
                )
                self.finishAll(key: key) { _ in .failed(message) }
            case .failed(_, let reason):
                let message = String(
                    format: L("search.offline.reconnect.failed"),
                    descriptor.displayName,
                    reason
                )
                self.finishAll(key: key) { _ in .failed(message) }
            }
        }
    }

    private func currentActiveVolumePaths() -> Set<String> {
        lock.lock()
        var combined: Set<String> = []
        for paths in activeKeysToVolumePaths.values {
            combined.formUnion(paths)
        }
        lock.unlock()
        return combined
    }

    private func syncActiveVolumePathsOnMain() {
        if Thread.isMainThread {
            let snapshot = currentActiveVolumePaths()
            if activeVolumePaths != snapshot {
                activeVolumePaths = snapshot
            }
        } else {
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                let snapshot = self.currentActiveVolumePaths()
                if self.activeVolumePaths != snapshot {
                    self.activeVolumePaths = snapshot
                }
            }
        }
    }

    private func finishAll(
        key: String,
        makeResult: @escaping ((targetPath: String, configuredPath: String, completion: (VolumeReconnectResult) -> Void)) -> VolumeReconnectResult
    ) {
        lock.lock()
        let waiters = inFlightWaiters.removeValue(forKey: key) ?? []
        activeKeysToVolumePaths.removeValue(forKey: key)
        lock.unlock()

        DispatchQueue.main.async { [weak self] in
            if let self {
                let snapshot = self.currentActiveVolumePaths()
                if self.activeVolumePaths != snapshot {
                    self.activeVolumePaths = snapshot
                }
            }
            for waiter in waiters {
                waiter.completion(makeResult(waiter))
            }
        }
    }

    private static func describeErrno(_ code: Int32) -> String {
        if code == 0 {
            return L("search.offline.actionBlocked")
        }
        return String(cString: strerror(code))
    }

    private static let defaultNetFSMountExecutor: MountExecutor = { url, allowUI, fallbackMountPoint, timeoutSeconds, completion in
        let queue = DispatchQueue(label: "com.lokii.volumeReconnect", qos: .userInitiated)
        let openOptions = NSMutableDictionary()
        openOptions[kNAUIOptionKey as String] = allowUI ? kNAUIOptionAllowUI : kNAUIOptionNoUI
        openOptions[kNetFSAllowLoopbackKey as String] = true
        // 无用户名的 HTTP/HTTPS WebDAV 共享在 NoUI 下需显式声明访客模式，避免 NetAuth 返回 -6600；
        // SMB/AFP 保持默认以优先复用系统钥匙串中的凭据。
        let usedGuest = !allowUI
            && url.user == nil
            && (url.scheme?.lowercased() == "http" || url.scheme?.lowercased() == "https")
        if usedGuest {
            openOptions[kNetFSUseGuestKey as String] = true
        }
        let mountOptions = NSMutableDictionary()
        mountOptions[kNetFSAllowSubMountsKey as String] = true

        let stateLock = NSLock()
        var settled = false
        var requestID: AsyncRequestID?

        let settle: (NetFSMountOutcome) -> Void = { outcome in
            stateLock.lock()
            guard !settled else {
                stateLock.unlock()
                return
            }
            settled = true
            requestID = nil
            stateLock.unlock()
            completion(outcome)
        }

        let timeoutWork = DispatchWorkItem {
            stateLock.lock()
            let pendingID = !settled ? requestID : nil
            stateLock.unlock()
            if let pendingID {
                _ = NetFSMountURLCancel(pendingID)
            }
            settle(.timedOut)
        }

        let isAuthError: (Int32) -> Bool = { code in
            code == EAUTH
                || code == EACCES
                || code == EPERM
                || code == -6600 /* kNetAuthErrorInternal */
                // macOS WebDAV 在访客 NoUI 模式下遇到 HTTP 401 会映射为 ENODEV (19)
                || (usedGuest && code == ENODEV)
        }

        var rawRequestID: AsyncRequestID?
        let startStatus = NetFSMountURLAsync(
            url as CFURL,
            nil,
            nil,
            nil,
            openOptions as CFMutableDictionary,
            mountOptions as CFMutableDictionary,
            &rawRequestID,
            queue
        ) { status, _, mountpoints in
            timeoutWork.cancel()
            if status == 0 {
                let firstMount = (mountpoints as? [String])?.first(where: { !$0.isEmpty }) ?? fallbackMountPoint
                settle(.success(mountPoint: firstMount))
                return
            }
            if status == ECANCELED || status == -128 /* userCanceledErr */ {
                settle(.cancelled)
                return
            }
            if isAuthError(status) {
                settle(.authRequired(status))
                return
            }
            settle(.failed(status, describeErrno(status)))
        }

        if startStatus != 0 {
            if startStatus == ECANCELED || startStatus == -128 {
                settle(.cancelled)
            } else if isAuthError(startStatus) {
                settle(.authRequired(startStatus))
            } else {
                settle(.failed(startStatus, describeErrno(startStatus)))
            }
            return
        }

        stateLock.lock()
        let shouldScheduleTimeout = !settled
        if shouldScheduleTimeout {
            requestID = rawRequestID
        }
        stateLock.unlock()

        if shouldScheduleTimeout {
            queue.asyncAfter(deadline: .now() + timeoutSeconds, execute: timeoutWork)
        }
    }
}
