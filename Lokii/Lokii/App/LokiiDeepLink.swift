import Foundation

/// 外部 URL Scheme（`lokii://`）解析后的结构化检索意图。
///
/// 因 URL 可由任意外部启动器、脚本或网页触发，该结构仅用于填充检索输入态与高亮内存结果行，
/// 不携带任何自动打开、执行、删除文件或挂载网络卷的副作用。
struct ExternalSearchRequest: Equatable {
    let query: String?
    let selectPath: String?
    let windowMode: WindowPresentationMode?
    let searchMode: FfiSearchMode?
    let caseSensitivity: FfiCaseSensitivity?
    let matchPath: Bool?
    let sort: FfiSearchSort?

    init(
        query: String? = nil,
        selectPath: String? = nil,
        windowMode: WindowPresentationMode? = nil,
        searchMode: FfiSearchMode? = nil,
        caseSensitivity: FfiCaseSensitivity? = nil,
        matchPath: Bool? = nil,
        sort: FfiSearchSort? = nil
    ) {
        self.query = query
        self.selectPath = selectPath
        self.windowMode = windowMode
        self.searchMode = searchMode
        self.caseSensitivity = caseSensitivity
        self.matchPath = matchPath
        self.sort = sort
    }
}

/// `lokii://` 协议路由枚举。
enum LokiiDeepLink: Equatable {
    case search(ExternalSearchRequest)

    static let maxQueryScalars = 1024
    static let maxSelectPathScalars = 4096

    /// 解析 `lokii://search?...` 链接；不认识的协议或路由安全返回 `nil`。
    static func parse(_ url: URL) -> LokiiDeepLink? {
        guard url.scheme?.lowercased() == "lokii" else { return nil }
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
            return nil
        }
        guard components.host?.lowercased() == "search" else { return nil }
        guard components.path.isEmpty || components.path == "/" else { return nil }

        var rawQuery: String?
        var selectPath: String?
        var windowMode: WindowPresentationMode?
        var searchMode: FfiSearchMode?
        var caseSensitivity: FfiCaseSensitivity?
        var matchPath: Bool?
        var sort: FfiSearchSort?

        for item in components.queryItems ?? [] {
            guard let value = item.value else { continue }
            switch item.name.lowercased() {
            case "q":
                let sanitized = sanitize(value, maxScalars: maxQueryScalars)
                rawQuery = sanitized.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    ? nil
                    : sanitized
            case "select":
                let sanitized = sanitize(value, maxScalars: maxSelectPathScalars)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                selectPath = sanitized.isEmpty ? nil : normalizePath(sanitized)
            case "window":
                windowMode = parseWindowMode(value)
            case "mode":
                searchMode = parseSearchMode(value)
            case "case":
                caseSensitivity = parseCaseSensitivity(value)
            case "match_path":
                matchPath = parseBool(value)
            case "sort":
                sort = parseSort(value)
            default:
                continue
            }
        }

        let effectiveQuery: String?
        if let rawQuery {
            effectiveQuery = rawQuery
        } else if let selectPath {
            effectiveQuery = derivedQuery(fromPath: selectPath)
        } else {
            effectiveQuery = nil
        }

        return .search(
            ExternalSearchRequest(
                query: effectiveQuery,
                selectPath: selectPath,
                windowMode: windowMode,
                searchMode: searchMode,
                caseSensitivity: caseSensitivity,
                matchPath: matchPath,
                sort: sort
            )
        )
    }

    /// 剥离 NUL 与 ASCII 控制字符并截断长度，防止外部链接把换行或异常长串注入输入框。
    static func sanitize(_ raw: String, maxScalars: Int) -> String {
        guard maxScalars > 0 else { return "" }
        var scalars = String.UnicodeScalarView()
        scalars.reserveCapacity(min(raw.unicodeScalars.count, maxScalars))
        for scalar in raw.unicodeScalars {
            if scalar.value < 0x20 || scalar.value == 0x7F {
                continue
            }
            scalars.append(scalar)
            if scalars.count >= maxScalars {
                break
            }
        }
        return String(scalars)
    }

    /// 展开 `~` 并去掉多余末尾斜杠（根路径 `/` 除外），保证路径比较不受格式差异影响。
    /// 避免对非 `~` 路径调用 `NSString.expandingTildeInPath`，防止其在 `PATH_MAX`（1024）处截断长路径。
    static func normalizePath(_ raw: String) -> String {
        let expanded: String
        if raw == "~" {
            expanded = NSHomeDirectory()
        } else if raw.hasPrefix("~/") {
            expanded = NSHomeDirectory() + String(raw.dropFirst())
        } else if raw.hasPrefix("~") {
            expanded = (raw as NSString).expandingTildeInPath
        } else {
            expanded = raw
        }
        guard expanded.count > 1 else { return expanded }
        var trimmed = expanded
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        return trimmed
    }

    /// 在结果列表中定位目标路径的行号：先精确字节匹配，再退回到 NFC + 大小写无关匹配以兼容 APFS 与 NFD 文件名。
    static func matchingRowIndex(forPath targetPath: String, in results: [FfiSearchResult]) -> Int? {
        let sanitized = sanitize(targetPath, maxScalars: maxSelectPathScalars)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !sanitized.isEmpty else { return nil }
        let normalizedTarget = normalizePath(sanitized)

        if let exactIndex = results.firstIndex(where: { normalizePath($0.path) == normalizedTarget }) {
            return exactIndex
        }

        let canonicalTarget = normalizedTarget.precomposedStringWithCanonicalMapping
        return results.firstIndex { result in
            let candidate = normalizePath(result.path).precomposedStringWithCanonicalMapping
            return candidate.caseInsensitiveCompare(canonicalTarget) == .orderedSame
        }
    }

    private static func derivedQuery(fromPath normalizedPath: String) -> String {
        if normalizedPath == "/" {
            return "/"
        }
        let name = (normalizedPath as NSString).lastPathComponent
        let sanitized = sanitize(name, maxScalars: maxQueryScalars)
        return sanitized.isEmpty ? sanitize(normalizedPath, maxScalars: maxQueryScalars) : sanitized
    }

    private static func parseWindowMode(_ raw: String) -> WindowPresentationMode? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "standard":
            return .standardWindow
        case "floating", "floating_bar":
            return .floatingBar
        default:
            return nil
        }
    }

    private static func parseSearchMode(_ raw: String) -> FfiSearchMode? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "auto":
            return .auto
        case "substring":
            return .substring
        case "wildcard":
            return .wildcard
        case "regex":
            return .regex
        case "fuzzy":
            return .fuzzy
        default:
            return nil
        }
    }

    private static func parseCaseSensitivity(_ raw: String) -> FfiCaseSensitivity? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "auto":
            return .auto
        case "sensitive":
            return .sensitive
        case "insensitive":
            return .insensitive
        default:
            return nil
        }
    }

    private static func parseBool(_ raw: String) -> Bool? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "1", "true", "yes":
            return true
        case "0", "false", "no":
            return false
        default:
            return nil
        }
    }

    private static func parseSort(_ raw: String) -> FfiSearchSort? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "relevance":
            return .relevance
        case "size_desc":
            return .sizeDesc
        case "size_asc":
            return .sizeAsc
        case "modified_desc":
            return .modifiedDesc
        case "modified_asc":
            return .modifiedAsc
        case "created_desc":
            return .createdDesc
        case "created_asc":
            return .createdAsc
        default:
            return nil
        }
    }
}
