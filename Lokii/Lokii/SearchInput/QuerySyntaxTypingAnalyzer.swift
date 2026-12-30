import Foundation

/// 内联过滤语法指令类别。
enum QueryDirectiveKind: Equatable, Sendable {
    case type
    case inScope
    case size
    case mtime
    case ext
    case regex
}

/// 语法自动补全候选项（纯值类型，零额外常驻内存开销）。
struct SyntaxCompletionItem: Equatable, Hashable, Sendable {
    let id: String
    let insertText: String
    let displayToken: String
    let subtitle: String
    let symbolName: String
}

/// 针对当前光标所在词元的实时输入判定结果。
enum QueryTypingDecision: Equatable, Sendable {
    /// 普通检索输入：使用默认防抖窗口并收起补全浮层。
    case normal
    /// 正在键入未带冒号的指令前缀（如 `in`、`type`、`si`）：延长防抖避开连打误搜；
    /// 当词元恰好为完整指令名时，`exactColonToken` 支持按 Tab 直接补出冒号。
    case bareDirectivePrefix(exactColonToken: String?, tokenRangeUtf16: NSRange, debounceInterval: TimeInterval)
    /// 已输入冒号但参数未完成（如 `type:`、`type:co`、`in:`、`size:>`）：
    /// 挂起字面检索以保留当前结果列表，同时按需展示候选补全。
    case incompleteDirective(kind: QueryDirectiveKind, tokenRangeUtf16: NSRange, valuePrefix: String, prefixText: String)
    /// 指令参数已有效但仍存在进一步补全项（如 `in:De`、`size:>1`）：
    /// 正常执行检索并同步展示候选补全。
    case completableDirective(kind: QueryDirectiveKind, tokenRangeUtf16: NSRange, valuePrefix: String, prefixText: String)
}

/// 纯 Swift、零常驻堆内存开销的实时输入语法分析器。
/// 普通文件名查询仅做尾部词元的 O(1) ASCII 检查，不调用 Rust FFI、不扫描磁盘。
enum QuerySyntaxTypingAnalyzer {
    static let exactKeywordDebounce: TimeInterval = 0.35
    static let partialKeywordDebounce: TimeInterval = 0.26
    static let initialLetterDebounce: TimeInterval = 0.16

    private static let exactDirectiveKeywords: Set<String> = [
        "in", "type", "ext", "size", "mtime", "modified"
    ]

    private static let multiCharPrefixes: Set<String> = [
        "ty", "typ",
        "ex",
        "si", "siz",
        "mt", "mti", "mtim",
        "mod", "modi", "modif", "modifi", "modifie",
    ]

    private static let initialLetters: Set<String> = ["i", "t", "e", "s", "m"]

    private struct StaticValuePreset {
        let value: String
        let subtitleKey: String
        let symbolName: String
    }

    private static let typePresets: [StaticValuePreset] = FilterState.concreteFileTypes.compactMap { type in
        guard let token = type.queryToken else { return nil }
        return StaticValuePreset(value: token, subtitleKey: type.titleKey, symbolName: type.symbolName)
    }

    private static let sizePresets: [StaticValuePreset] = [
        StaticValuePreset(value: ">1m", subtitleKey: "syntax.completion.size.over1m", symbolName: "internaldrive"),
        StaticValuePreset(value: ">10m", subtitleKey: "syntax.completion.size.over10m", symbolName: "internaldrive"),
        StaticValuePreset(value: ">100m", subtitleKey: "syntax.completion.size.over100m", symbolName: "internaldrive"),
        StaticValuePreset(value: "<1m", subtitleKey: "syntax.completion.size.under1m", symbolName: "internaldrive"),
        StaticValuePreset(value: "<10m", subtitleKey: "syntax.completion.size.under10m", symbolName: "internaldrive"),
        StaticValuePreset(value: "1m..10m", subtitleKey: "syntax.completion.size.between1m10m", symbolName: "internaldrive"),
    ]

    private static let modifiedPresets: [StaticValuePreset] = [
        StaticValuePreset(value: "<7d", subtitleKey: "filter.modified.last7Days", symbolName: "clock"),
        StaticValuePreset(value: "<30d", subtitleKey: "filter.modified.last30Days", symbolName: "clock"),
        StaticValuePreset(value: ">90d", subtitleKey: "filter.modified.olderThan90Days", symbolName: "clock"),
        StaticValuePreset(value: ">180d", subtitleKey: "filter.modified.olderThan180Days", symbolName: "clock"),
        StaticValuePreset(value: ">1y", subtitleKey: "filter.modified.olderThan1Year", symbolName: "clock"),
        StaticValuePreset(value: "today", subtitleKey: "syntax.completion.mtime.today", symbolName: "clock"),
        StaticValuePreset(value: "yesterday", subtitleKey: "syntax.completion.mtime.yesterday", symbolName: "clock"),
    ]

    private static let extPresets: [StaticValuePreset] = [
        StaticValuePreset(value: "pdf", subtitleKey: "syntax.completion.ext.pdf", symbolName: "doc.text"),
        StaticValuePreset(value: "md", subtitleKey: "syntax.completion.ext.md", symbolName: "doc.text"),
        StaticValuePreset(value: "png", subtitleKey: "syntax.completion.ext.png", symbolName: "photo"),
        StaticValuePreset(value: "jpg", subtitleKey: "syntax.completion.ext.jpg", symbolName: "photo"),
        StaticValuePreset(value: "swift", subtitleKey: "syntax.completion.ext.swift", symbolName: "chevron.left.forwardslash.chevron.right"),
        StaticValuePreset(value: "rs", subtitleKey: "syntax.completion.ext.rs", symbolName: "chevron.left.forwardslash.chevron.right"),
        StaticValuePreset(value: "json", subtitleKey: "syntax.completion.ext.json", symbolName: "curlybraces"),
        StaticValuePreset(value: "zip", subtitleKey: "syntax.completion.ext.zip", symbolName: "archivebox"),
        StaticValuePreset(value: "mp4", subtitleKey: "syntax.completion.ext.mp4", symbolName: "play.rectangle"),
    ]

    private static func hasCompleteHighlightSpan(
        at tokenRange: NSRange,
        in spans: [FfiFilterHighlightSpan]
    ) -> Bool {
        spans.contains { span in
            Int(span.keyStartUtf16) == tokenRange.location
                && Int(span.valueLenUtf16) > 0
                && Int(span.valueStartUtf16 + span.valueLenUtf16) == tokenRange.location + tokenRange.length
        }
    }

    static func analyze(snapshot: QueryAnalysisSnapshot, caretUtf16Offset: Int) -> QueryTypingDecision {
        analyze(
            query: snapshot.query,
            caretUtf16Offset: caretUtf16Offset,
            highlightSpans: snapshot.analysis.highlightSpans
        )
    }

    /// 复用单次 `analyzeQuery` 产出的 `highlightSpans` 判定光标所在词元状态，
    /// 零额外 FFI 往返且不再在 Swift 侧维护第二份类型别名表。
    static func analyze(
        query: String,
        caretUtf16Offset: Int,
        highlightSpans: [FfiFilterHighlightSpan] = []
    ) -> QueryTypingDecision {
        let nsQuery = query as NSString
        let totalLen = nsQuery.length
        guard totalLen > 0 else { return .normal }

        let clampedCaret = max(0, min(caretUtf16Offset, totalLen))
        // 仅当光标位于当前词元尾部（后方为空白或串尾）时介入语法判定
        if clampedCaret < totalLen {
            let nextChar = nsQuery.character(at: clampedCaret)
            if let scalar = UnicodeScalar(nextChar), !CharacterSet.whitespacesAndNewlines.contains(scalar) {
                return .normal
            }
        }

        // 回退找到当前词元的起始 UTF-16 偏移
        var tokenStart = clampedCaret
        while tokenStart > 0 {
            let ch = nsQuery.character(at: tokenStart - 1)
            if let scalar = UnicodeScalar(ch), CharacterSet.whitespacesAndNewlines.contains(scalar) {
                break
            }
            tokenStart -= 1
        }
        guard tokenStart < clampedCaret else { return .normal }

        // 若词元起点处于未闭合的双引号字符串内，按普通字面文本处理
        if isInsideOpenQuotes(nsQuery, beforeUtf16Offset: tokenStart) {
            return .normal
        }

        let tokenRange = NSRange(location: tokenStart, length: clampedCaret - tokenStart)
        let token = nsQuery.substring(with: tokenRange)
        guard !token.isEmpty, !token.hasPrefix("\""), !token.hasPrefix("!") else {
            return .normal
        }

        if let colonIndex = token.firstIndex(of: ":") {
            let key = String(token[..<colonIndex])
            let value = String(token[token.index(after: colonIndex)...])
            let prefixText = "\(key):"
            let lowerKey = key.lowercased()

            switch lowerKey {
            case "type":
                if value.isEmpty || value.hasSuffix(",") || !hasCompleteHighlightSpan(at: tokenRange, in: highlightSpans) {
                    return .incompleteDirective(kind: .type, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                return .normal

            case "in":
                if value.isEmpty {
                    return .incompleteDirective(kind: .inScope, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                return .completableDirective(kind: .inScope, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)

            case "size":
                if value.isEmpty || value.hasSuffix("..") || !hasCompleteHighlightSpan(at: tokenRange, in: highlightSpans) {
                    return .incompleteDirective(kind: .size, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                let lowerVal = value.lowercased()
                let hasStrictPresetMatch = sizePresets.contains { preset in
                    preset.value.hasPrefix(lowerVal) && preset.value != lowerVal
                }
                if hasStrictPresetMatch {
                    return .completableDirective(kind: .size, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                return .normal

            case "mtime", "modified":
                if value.isEmpty || !hasCompleteHighlightSpan(at: tokenRange, in: highlightSpans) {
                    return .incompleteDirective(kind: .mtime, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                return .normal

            case "ext":
                if value.isEmpty || value.hasSuffix(",") {
                    return .incompleteDirective(kind: .ext, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                let lastSegment = value.split(separator: ",", omittingEmptySubsequences: false).last.map(String.init)?.lowercased() ?? ""
                let hasStrictPresetMatch = !lastSegment.isEmpty && extPresets.contains { preset in
                    preset.value.hasPrefix(lastSegment) && preset.value != lastSegment
                }
                if hasStrictPresetMatch {
                    return .completableDirective(kind: .ext, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                return .normal

            case "regex":
                if value.isEmpty {
                    return .incompleteDirective(kind: .regex, tokenRangeUtf16: tokenRange, valuePrefix: value, prefixText: prefixText)
                }
                return .normal

            default:
                return .normal
            }
        }

        // 未带冒号的裸前缀：仅对纯 ASCII 小写词元延长防抖，避免影响 Smart Case 大写敏感文件名搜索
        let isAsciiLowercase = token.unicodeScalars.allSatisfy { scalar in
            scalar.isASCII && scalar.value >= 97 && scalar.value <= 122
        }
        guard isAsciiLowercase else { return .normal }

        if exactDirectiveKeywords.contains(token) {
            return .bareDirectivePrefix(
                exactColonToken: "\(token):",
                tokenRangeUtf16: tokenRange,
                debounceInterval: exactKeywordDebounce
            )
        }
        if multiCharPrefixes.contains(token) {
            return .bareDirectivePrefix(
                exactColonToken: nil,
                tokenRangeUtf16: tokenRange,
                debounceInterval: partialKeywordDebounce
            )
        }
        if initialLetters.contains(token) {
            return .bareDirectivePrefix(
                exactColonToken: nil,
                tokenRangeUtf16: tokenRange,
                debounceInterval: initialLetterDebounce
            )
        }
        return .normal
    }

    static func completionItems(
        for kind: QueryDirectiveKind,
        valuePrefix: String,
        prefixText: String,
        directoryCandidates: [SyntaxCompletionItem]
    ) -> [SyntaxCompletionItem] {
        switch kind {
        case .type:
            let segments = valuePrefix.split(separator: ",", omittingEmptySubsequences: false).map(String.init)
            let existingParts = segments.dropLast().filter { !$0.isEmpty }
            let existingSet = Set(existingParts.map { $0.lowercased() })
            let currentPartial = segments.last?.lowercased() ?? ""
            let committedPrefix = existingParts.isEmpty ? "" : (existingParts.joined(separator: ",") + ",")

            return typePresets.compactMap { preset in
                guard !existingSet.contains(preset.value),
                      currentPartial.isEmpty || preset.value.hasPrefix(currentPartial) else {
                    return nil
                }
                let displayToken = "\(prefixText)\(committedPrefix)\(preset.value)"
                return SyntaxCompletionItem(
                    id: "type:\(displayToken)",
                    insertText: "\(displayToken) ",
                    displayToken: displayToken,
                    subtitle: L(preset.subtitleKey),
                    symbolName: preset.symbolName
                )
            }

        case .size:
            let lower = valuePrefix.lowercased()
            return sizePresets.compactMap { preset in
                guard lower.isEmpty || preset.value.hasPrefix(lower) else { return nil }
                let displayToken = "\(prefixText)\(preset.value)"
                return SyntaxCompletionItem(
                    id: "size:\(displayToken)",
                    insertText: "\(displayToken) ",
                    displayToken: displayToken,
                    subtitle: L(preset.subtitleKey),
                    symbolName: preset.symbolName
                )
            }

        case .mtime:
            let lower = valuePrefix.lowercased()
            return modifiedPresets.compactMap { preset in
                guard lower.isEmpty || preset.value.hasPrefix(lower) else { return nil }
                let displayToken = "\(prefixText)\(preset.value)"
                return SyntaxCompletionItem(
                    id: "mtime:\(displayToken)",
                    insertText: "\(displayToken) ",
                    displayToken: displayToken,
                    subtitle: L(preset.subtitleKey),
                    symbolName: preset.symbolName
                )
            }

        case .ext:
            let segments = valuePrefix.split(separator: ",", omittingEmptySubsequences: false).map(String.init)
            let existingParts = segments.dropLast().filter { !$0.isEmpty }
            let existingSet = Set(existingParts.map { $0.lowercased() })
            let currentPartial = segments.last?.lowercased() ?? ""
            let committedPrefix = existingParts.isEmpty ? "" : (existingParts.joined(separator: ",") + ",")

            return extPresets.compactMap { preset in
                guard !existingSet.contains(preset.value),
                      currentPartial.isEmpty || preset.value.hasPrefix(currentPartial) else {
                    return nil
                }
                let displayToken = "\(prefixText)\(committedPrefix)\(preset.value)"
                return SyntaxCompletionItem(
                    id: "ext:\(displayToken)",
                    insertText: "\(displayToken) ",
                    displayToken: displayToken,
                    subtitle: L(preset.subtitleKey),
                    symbolName: preset.symbolName
                )
            }

        case .inScope:
            let needle = valuePrefix.trimmingCharacters(in: .whitespaces).lowercased()
            let currentToken = "\(prefixText)\(valuePrefix)"
            let filtered: [SyntaxCompletionItem]
            if needle.isEmpty {
                filtered = directoryCandidates
            } else {
                filtered = directoryCandidates.filter { item in
                    guard item.displayToken.caseInsensitiveCompare(currentToken) != .orderedSame else {
                        return false
                    }
                    let cleanDisplay = item.displayToken.lowercased()
                    let cleanSubtitle = item.subtitle.lowercased()
                    let rawPath = item.id.lowercased()
                    let lastComponent = (item.id as NSString).lastPathComponent.lowercased()
                    return cleanDisplay.contains(needle)
                        || cleanSubtitle.contains(needle)
                        || lastComponent.contains(needle)
                        || rawPath.contains(needle)
                }
            }
            return Array(filtered.prefix(6))

        case .regex:
            return []
        }
    }

    /// 仅从内存中已有的轻量列表构造 `in:` 目录候选（不扫描磁盘、不建额外索引）。
    static func buildDirectoryCandidates(
        localIndexPaths: [String],
        volumeStatuses: [FfiVolumeStatus],
        homeDirectory: String = NSHomeDirectory()
    ) -> [SyntaxCompletionItem] {
        var seen = Set<String>()
        var items: [SyntaxCompletionItem] = []

        func appendCandidate(path: String, subtitle: String, symbolName: String) {
            let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { return }
            let expanded = trimmed == "~"
                ? homeDirectory
                : (trimmed.hasPrefix("~/") ? homeDirectory + String(trimmed.dropFirst(1)) : trimmed)
            let normalized = VolumePath.normalize(expanded)
            let dedupKey = normalized.lowercased()
            guard !normalized.isEmpty, seen.insert(dedupKey).inserted else { return }
            let token = formatInScopeToken(path: normalized)
            items.append(SyntaxCompletionItem(
                id: normalized,
                insertText: "\(token) ",
                displayToken: token,
                subtitle: subtitle,
                symbolName: symbolName
            ))
        }

        appendCandidate(path: "\(homeDirectory)/Desktop", subtitle: L("prefs.privacy.folder.desktop"), symbolName: "menubar.dock.rectangle")
        appendCandidate(path: "\(homeDirectory)/Documents", subtitle: L("prefs.privacy.folder.documents"), symbolName: "doc.text")
        appendCandidate(path: "\(homeDirectory)/Downloads", subtitle: L("prefs.privacy.folder.downloads"), symbolName: "arrow.down.circle")

        for root in localIndexPaths {
            let clean = VolumePath.normalize(root)
            let displayName = (clean as NSString).lastPathComponent
            appendCandidate(
                path: clean,
                subtitle: displayName.isEmpty ? clean : displayName,
                symbolName: "folder"
            )
            if items.count >= 15 { return items }
        }

        for status in volumeStatuses where !status.isOfflineOrMissing {
            let mountPath = status.effectiveRootPath
            guard !mountPath.isEmpty else { continue }
            appendCandidate(
                path: mountPath,
                subtitle: status.resolvedDisplayName,
                symbolName: status.symbolName
            )
            if items.count >= 15 { return items }
        }

        return items
    }

    private static func isInsideOpenQuotes(_ nsQuery: NSString, beforeUtf16Offset offset: Int) -> Bool {
        var inQuotes = false
        var backslashCount = 0
        for i in 0..<offset {
            let ch = nsQuery.character(at: i)
            if ch == 92 { // '\\'
                backslashCount += 1
            } else if ch == 34 && backslashCount.isMultiple(of: 2) { // '"'
                inQuotes.toggle()
                backslashCount = 0
            } else {
                backslashCount = 0
            }
        }
        return inQuotes
    }
}
