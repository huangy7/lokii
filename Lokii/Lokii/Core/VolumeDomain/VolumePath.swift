import Foundation

/// 路径归一化、`/Volumes/` 命名空间识别、包含判定与卷槽位匹配的唯一核心真相源。
enum VolumePath {
    /// 展开前导 `~` 并裁去尾部冗余斜杠（保留根目录 `/`）。
    static func normalize(_ path: String) -> String {
        let expanded = path.hasPrefix("~") ? (path as NSString).expandingTildeInPath : path
        guard expanded.count > 1 else { return expanded }
        var end = expanded.endIndex
        while end > expanded.startIndex {
            let prev = expanded.index(before: end)
            if expanded[prev] == "/" && prev > expanded.startIndex {
                end = prev
            } else {
                break
            }
        }
        return end == expanded.endIndex ? expanded : String(expanded[..<end])
    }

    /// 去除首尾空白后执行归一化；空白输入返回空串。
    static func normalizeTrimmed(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        return normalize(trimmed)
    }

    /// 归一化且小写折叠的比较键。
    static func canonicalKey(_ path: String) -> String {
        normalize(path).lowercased()
    }

    /// 归一化后大小写无关地判定两条路径是否指向同一位置。
    static func isSamePath(_ lhs: String, _ rhs: String) -> Bool {
        normalize(lhs).caseInsensitiveCompare(normalize(rhs)) == .orderedSame
    }

    /// 归一化后大小写无关地判断 `paths` 中是否有与 `path` 相同的路径（祖先/子孙不算）。
    static func containsSamePath(_ paths: [String], _ path: String) -> Bool {
        let key = canonicalKey(path)
        return paths.contains { canonicalKey($0) == key }
    }

    /// 判定 `target` 是否等于 `root` 或严格位于其目录边界之下（大小写无关、Unicode 安全且零临时拼接）。
    static func isPath(_ target: String, insideOrEqual root: String) -> Bool {
        if root == "/" {
            return target.hasPrefix("/")
        }
        if target.caseInsensitiveCompare(root) == .orderedSame {
            return true
        }
        guard let range = target.range(of: root, options: [.anchored, .caseInsensitive]) else {
            return false
        }
        return range.upperBound < target.endIndex && target[range.upperBound] == "/"
    }

    /// 判定路径是否位于 `/Volumes/<entry>` 挂载卷命名空间内。
    static func isUnderVolumesNamespace(_ path: String) -> Bool {
        let normalized = normalize(path)
        let prefix = "/volumes/"
        guard let range = normalized.range(of: prefix, options: [.anchored, .caseInsensitive]) else {
            return false
        }
        let remainder = normalized[range.upperBound...]
        return !remainder.isEmpty && !remainder.allSatisfy { $0 == "/" }
    }

    /// 判定路径是否为 `/Volumes/<卷名>` 形式的整卷根挂载点（不含更深层子目录）。
    static func isVolumeRootPath(_ path: String) -> Bool {
        let normalized = normalize(path)
        let components = (normalized as NSString).pathComponents
        return components.count == 3
            && components[0] == "/"
            && components[1].caseInsensitiveCompare("Volumes") == .orderedSame
            && !components[2].isEmpty
    }

    /// 从路径提取 `/Volumes/<share>` 挂载根前缀（保留原大小写），避免子目录配置在重映射时丢失子路径。
    static func volumeMountRootPrefix(from path: String) -> String {
        let trimmed = path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard !trimmed.isEmpty else { return "" }
        let parts = trimmed.split(separator: "/", omittingEmptySubsequences: true)
        if parts.count >= 2 && parts[0].caseInsensitiveCompare("Volumes") == .orderedSame {
            return "/\(parts[0])/\(parts[1])"
        }
        return "/\(trimmed)"
    }

    /// 仅当路径处于 `/Volumes/<卷名>` 命名空间下时返回 `/Volumes/<卷名>` 挂载根，否则返回 `nil`。
    static func volumeMountRoot(for path: String) -> String? {
        let components = (path as NSString).pathComponents.filter { $0 != "/" }
        guard components.count >= 2,
              components[0].caseInsensitiveCompare("Volumes") == .orderedSame,
              !components[1].isEmpty else {
            return nil
        }
        return "/Volumes/" + components[1]
    }

    /// 提取面向用户展示的目录/卷短名；根目录返回 `/`，空输入返回空串。
    static func displayName(forPath path: String) -> String {
        let normalized = normalizeTrimmed(path)
        guard !normalized.isEmpty else { return "" }
        if normalized == "/" {
            return "/"
        }
        let component = (normalized as NSString).lastPathComponent
        return component.isEmpty ? normalized : component
    }

    /// 若 `path` 严格位于某条排除路径前缀之下（不含同路径冲突），返回最深被穿透的排除路径原串。
    static func piercedExcludePath(for path: String, excludePaths: [String]) -> String? {
        if containsSamePath(excludePaths, path) {
            return nil
        }
        let normalizedTarget = normalize(path)
        var bestMatch: (length: Int, raw: String)?
        for rawEx in excludePaths {
            let normalizedEx = normalize(rawEx)
            guard !normalizedEx.isEmpty,
                  normalizedTarget.caseInsensitiveCompare(normalizedEx) != .orderedSame,
                  isPath(normalizedTarget, insideOrEqual: normalizedEx) else {
                continue
            }
            if bestMatch == nil || normalizedEx.count > bestMatch!.length {
                bestMatch = (normalizedEx.count, rawEx)
            }
        }
        return bestMatch?.raw
    }

    static func matchVolumeStatus(
        forPath path: String,
        in volumeStatuses: [FfiVolumeStatus]
    ) -> FfiVolumeStatus? {
        guard !volumeStatuses.isEmpty else { return nil }
        return matchVolumeStatus(
            normalizedTarget: normalize(path),
            volumeStatuses: volumeStatuses
        )
    }

    static func matchVolumeStatus(
        normalizedTarget: String,
        volumeStatuses: [FfiVolumeStatus]
    ) -> FfiVolumeStatus? {
        var bestMatch: (length: Int, status: FfiVolumeStatus)?
        for status in volumeStatuses {
            var roots = [normalize(status.configuredPath)]
            if let activePath = status.activePath, !activePath.isEmpty {
                roots.append(normalize(activePath))
            }
            for root in roots where !root.isEmpty {
                if isPath(normalizedTarget, insideOrEqual: root) {
                    if bestMatch == nil || root.count > bestMatch!.length {
                        bestMatch = (root.count, status)
                    }
                }
            }
        }
        return bestMatch?.status
    }

    /// 预归一化卷状态匹配器：在高频批处理循环外一次性完成卷路径规范化与小写化，消除逐条结果重复展开开销。
    struct VolumeStatusMatcher {
        private struct Entry {
            let rootLower: String
            let rootWithSlashLower: String
            let length: Int
            let status: FfiVolumeStatus
        }

        private let entries: [Entry]

        init(volumeStatuses: [FfiVolumeStatus]) {
            var built: [Entry] = []
            built.reserveCapacity(volumeStatuses.count * 2)
            for status in volumeStatuses {
                var roots = [VolumePath.normalize(status.configuredPath)]
                if let activePath = status.activePath, !activePath.isEmpty {
                    roots.append(VolumePath.normalize(activePath))
                }
                for root in roots where !root.isEmpty {
                    let lower = root.lowercased()
                    let withSlash = lower == "/" ? "/" : lower + "/"
                    built.append(Entry(
                        rootLower: lower,
                        rootWithSlashLower: withSlash,
                        length: root.count,
                        status: status
                    ))
                }
            }
            self.entries = built
        }

        var isEmpty: Bool { entries.isEmpty }

        func match(path: String) -> FfiVolumeStatus? {
            guard !entries.isEmpty else { return nil }
            let targetLower = VolumePath.canonicalKey(path)
            var bestMatch: (length: Int, status: FfiVolumeStatus)?
            for entry in entries {
                let matched: Bool
                if entry.rootLower == "/" {
                    matched = targetLower.hasPrefix("/")
                } else {
                    matched = targetLower == entry.rootLower || targetLower.hasPrefix(entry.rootWithSlashLower)
                }
                if matched, bestMatch == nil || entry.length > bestMatch!.length {
                    bestMatch = (entry.length, entry.status)
                }
            }
            return bestMatch?.status
        }
    }
}
