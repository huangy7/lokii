import Darwin
import Foundation

/// 通过系统隐私框架 `TCCAccessRequest` 直接发起单目录授权确认框，
/// 避免仅依赖目录读取探测时受 `com.apple.macl` 历史访问标记影响而跳过系统授权持久化。
enum TCCFolderAccessRequester {
    private typealias TCCAccessPreflightFn = @convention(c) (
        CFString,
        CFDictionary?
    ) -> Int32

    private typealias TCCAccessRequestFn = @convention(c) (
        CFString,
        CFDictionary?,
        @escaping @convention(block) (DarwinBoolean) -> Void
    ) -> Void

    private struct ResolvedAPI {
        let preflight: TCCAccessPreflightFn?
        let request: TCCAccessRequestFn?
        let desktopKey: CFString
        let documentsKey: CFString
        let downloadsKey: CFString

        func key(for kind: FfiProtectedFolderKind) -> CFString {
            switch kind {
            case .desktop: return desktopKey
            case .documents: return documentsKey
            case .downloads: return downloadsKey
            }
        }
    }

    private static let api: ResolvedAPI = {
        let fallbackDesktop = "kTCCServiceSystemPolicyDesktopFolder" as CFString
        let fallbackDocuments = "kTCCServiceSystemPolicyDocumentsFolder" as CFString
        let fallbackDownloads = "kTCCServiceSystemPolicyDownloadsFolder" as CFString
        guard let handle = dlopen("/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC", RTLD_LAZY | RTLD_LOCAL) else {
            return ResolvedAPI(
                preflight: nil,
                request: nil,
                desktopKey: fallbackDesktop,
                documentsKey: fallbackDocuments,
                downloadsKey: fallbackDownloads
            )
        }
        let preflightFn: TCCAccessPreflightFn? = dlsym(handle, "TCCAccessPreflight").map {
            unsafeBitCast($0, to: TCCAccessPreflightFn.self)
        }
        let reqFn: TCCAccessRequestFn? = dlsym(handle, "TCCAccessRequest").map {
            unsafeBitCast($0, to: TCCAccessRequestFn.self)
        }
        func resolveKey(_ symbol: String, fallback: CFString) -> CFString {
            guard let ptr = dlsym(handle, symbol) else { return fallback }
            let cfPtr = ptr.assumingMemoryBound(to: CFString?.self).pointee
            return cfPtr ?? fallback
        }
        return ResolvedAPI(
            preflight: preflightFn,
            request: reqFn,
            desktopKey: resolveKey("kTCCServiceSystemPolicyDesktopFolder", fallback: fallbackDesktop),
            documentsKey: resolveKey("kTCCServiceSystemPolicyDocumentsFolder", fallback: fallbackDocuments),
            downloadsKey: resolveKey("kTCCServiceSystemPolicyDownloadsFolder", fallback: fallbackDownloads)
        )
    }()

    /// 在无缓存子进程中执行单次无弹窗预检：0=已授权，1=已拒绝，2=未决定或不可用。
    static func preflightRaw(_ kind: FfiProtectedFolderKind) -> Int32 {
        guard let preflight = api.preflight else { return 2 }
        let code = preflight(api.key(for: kind), nil)
        return (code == 0 || code == 1) ? code : 2
    }

    /// 供 `--check-disk-access` 子进程入口调用：仅向 stdout 输出三项预检码并立即退出，避免连接 WindowServer 或触发单实例锁。
    static func runPreflightProbeAndExit() -> Never {
        let desktop = preflightRaw(.desktop)
        let documents = preflightRaw(.documents)
        let downloads = preflightRaw(.downloads)
        let line = "\(desktop),\(documents),\(downloads)\n"
        line.withCString { ptr in
            _ = fputs(ptr, stdout)
        }
        fflush(stdout)
        Darwin._exit(0)
    }

    /// 阻塞等待系统授权回调返回；调用方必须在后台线程执行。
    static func requestDirect(_ kind: FfiProtectedFolderKind, timeout: TimeInterval = 120) -> Bool? {
        guard let request = api.request else { return nil }
        let key = api.key(for: kind)
        let semaphore = DispatchSemaphore(value: 0)
        let lock = NSLock()
        var grantedResult: Bool?
        request(key, nil) { granted in
            lock.lock()
            grantedResult = granted.boolValue
            lock.unlock()
            semaphore.signal()
        }
        guard semaphore.wait(timeout: .now() + timeout) == .success else {
            return nil
        }
        lock.lock()
        defer { lock.unlock() }
        return grantedResult
    }
}
