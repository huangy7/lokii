import Cocoa

// MARK: - 文件类型规范元数据

extension FfiFileType {
    /// 内联 `type:` 语法使用的规范短词元；`.all` 表示无类型约束。
    public var queryToken: String? {
        switch self {
        case .all: return nil
        case .code: return "code"
        case .document: return "doc"
        case .image: return "img"
        case .media: return "media"
        case .archive: return "archive"
        case .folder: return "folder"
        }
    }

    public var titleKey: String {
        switch self {
        case .all: return "filter.all"
        case .code: return "filter.type.code"
        case .document: return "filter.type.document"
        case .image: return "filter.type.image"
        case .media: return "filter.type.media"
        case .archive: return "filter.type.archive"
        case .folder: return "filter.type.folder"
        }
    }

    public var symbolName: String {
        switch self {
        case .all: return "doc"
        case .code: return "chevron.left.forwardslash.chevron.right"
        case .document: return "doc.text"
        case .image: return "photo"
        case .media: return "play.rectangle"
        case .archive: return "archivebox"
        case .folder: return "folder"
        }
    }
}

// MARK: - 过滤状态与检索语法协调数据结构

/// 过滤浮层中的修改时间预设档位，对应内联 `mtime:` 语法词元。
public enum ModifiedTimePreset: String, CaseIterable, Identifiable, Hashable, Sendable {
    case last7Days = "<7d"
    case last30Days = "<30d"
    case olderThan90Days = ">90d"
    case olderThan180Days = ">180d"
    case olderThan1Year = ">1y"

    init(ffi: FfiModifiedTimePreset) {
        switch ffi {
        case .last7Days: self = .last7Days
        case .last30Days: self = .last30Days
        case .olderThan90Days: self = .olderThan90Days
        case .olderThan180Days: self = .olderThan180Days
        case .olderThan1Year: self = .olderThan1Year
        }
    }

    public var id: String { rawValue }

    public var queryToken: String { "mtime:\(rawValue)" }

    public var titleKey: String {
        switch self {
        case .last7Days: return "filter.modified.last7Days"
        case .last30Days: return "filter.modified.last30Days"
        case .olderThan90Days: return "filter.modified.olderThan90Days"
        case .olderThan180Days: return "filter.modified.olderThan180Days"
        case .olderThan1Year: return "filter.modified.olderThan1Year"
        }
    }
}

/// 修改时间过滤状态：预设胶囊或用户手写的自定义时间语法词元。
public enum ModifiedTimeFilter: Equatable, Hashable, Sendable {
    case preset(ModifiedTimePreset)
    /// 完整保留搜索框中手写的自定义时间词元（如 `["mtime:2025-01-01..2025-12-31"]`），
    /// 避免在浮层切换文件类型或大小时丢失原有时间表达式。
    case custom([String])
}

/// 表示用户在过滤浮层或搜索栏中激活的多维条件约束
public struct FilterState: Equatable, Hashable, Sendable {
    /// 选定的文件类型集合
    public var selectedTypes: Set<FfiFileType>

    /// 文件大小字节下限（包含）
    public var minSizeBytes: UInt64?

    /// 文件大小字节上限（包含）
    public var maxSizeBytes: UInt64?

    /// 修改时间过滤条件
    public var modifiedTime: ModifiedTimeFilter?

    /// 具体文件类型枚举列表（排除 All）
    public static let concreteFileTypes: [FfiFileType] = [
        .code, .document, .image, .media, .archive, .folder
    ]
    public static let concreteFileTypeSet: Set<FfiFileType> = Set(concreteFileTypes)

    public init(
        selectedTypes: Set<FfiFileType> = [],
        minSizeBytes: UInt64? = nil,
        maxSizeBytes: UInt64? = nil,
        modifiedTime: ModifiedTimeFilter? = nil
    ) {
        self.selectedTypes = selectedTypes
        self.minSizeBytes = minSizeBytes
        self.maxSizeBytes = maxSizeBytes
        self.modifiedTime = modifiedTime
    }

    /// 判断文件类型维度是否具备实质性过滤约束
    /// 当为空、显式包含 .all、或覆盖全量具体类型时，均视为无类型约束
    public var hasTypeConstraint: Bool {
        if selectedTypes.isEmpty || selectedTypes.contains(.all) {
            return false
        }
        return !Self.concreteFileTypeSet.isSubset(of: selectedTypes)
    }

    /// 激活的过滤条件维度数量（供工具栏过滤胶囊按钮显示角标数值）
    public var activeCount: Int {
        var count = 0
        if hasTypeConstraint {
            count += 1
        }
        if minSizeBytes != nil || maxSizeBytes != nil {
            count += 1
        }
        if modifiedTime != nil {
            count += 1
        }
        return count
    }

    /// 是否处于没有任何条件约束的完全放行状态
    public var isUnconstrained: Bool {
        return activeCount == 0
    }

    /// 重置所有过滤条件为初始未受限状态
    public mutating func clearAll() {
        selectedTypes.removeAll()
        minSizeBytes = nil
        maxSizeBytes = nil
        modifiedTime = nil
    }
}

// MARK: - 过滤语法双向协调器

/// 负责 AppKit 搜索输入框文本语法与 SwiftUI 过滤气泡浮层状态之间的无损双向映射与重入同步。
/// 核心保障：
/// 1. 单向重入锁（Re-entrancy Lock）：切断 UI 状态与文本编辑器之间的死循环震荡；
/// 2. 输入法安全区（IME Composition Guard）：在中文或多字节组字未提交时暂缓覆写输入框；
/// 3. 光标与选择区恢复：变更过滤标记后尽可能维持用户当前正在编辑的光标偏移量。
public final class FilterQuerySyncCoordinator {
    /// 同步守卫锁，防止双向联动中的递归重入
    private var isSynchronizing = false

    /// 当输入法正在组字时，暂存用户在浮层中触发的待应用过滤状态
    public private(set) var pendingState: FilterState?

    public init() {}

    // MARK: - 静态语法序列化与反序列化

    /// 将纯关键字与过滤状态拼接为规范的内联查询字符串
    public static func serialize(keyword: String, state: FilterState) -> String {
        var tokens: [String] = []

        let trimmedKeyword = keyword.trimmingCharacters(in: .whitespaces)
        if !trimmedKeyword.isEmpty {
            tokens.append(trimmedKeyword)
        }

        // 1. 文件类型语法: type:code,doc
        if state.hasTypeConstraint {
            let sortedTypes = FilterState.concreteFileTypes.filter { state.selectedTypes.contains($0) }
            let categoryNames = sortedTypes.compactMap { category(forType: $0) }
            if !categoryNames.isEmpty {
                tokens.append("type:\(categoryNames.joined(separator: ","))")
            }
        }

        // 2. 文件大小语法: size:>10m, size:<500k, size:10m..50m
        if let minBytes = state.minSizeBytes, let maxBytes = state.maxSizeBytes {
            tokens.append("size:\(formatBytes(minBytes))..\(formatBytes(maxBytes))")
        } else if let minBytes = state.minSizeBytes {
            tokens.append("size:>\(formatBytes(minBytes))")
        } else if let maxBytes = state.maxSizeBytes {
            tokens.append("size:<\(formatBytes(maxBytes))")
        }

        // 3. 修改时间语法: mtime:<7d, mtime:>90d 或用户自定义表达
        if let modifiedTime = state.modifiedTime {
            switch modifiedTime {
            case .preset(let preset):
                tokens.append(preset.queryToken)
            case .custom(let customTokens):
                for tok in customTokens {
                    let clean = tok.trimmingCharacters(in: .whitespaces)
                    if !clean.isEmpty {
                        tokens.append(clean)
                    }
                }
            }
        }

        return tokens.joined(separator: " ")
    }

    /// 从复合查询字符串中提取剥离内联语法后的纯检索关键字，并还原结构化 FilterState（词法与值语义统一由 Rust 核心裁决）
    /// 从已完成的 `FfiQueryAnalysis` 直接构建 `FilterState`，避免单次击键重复跨 FFI 词法分析。
    public static func filterState(from analysis: FfiQueryAnalysis) -> FilterState {
        var state = FilterState()
        state.selectedTypes = Set(analysis.selectedTypes)
        state.minSizeBytes = analysis.minSizeBytes
        state.maxSizeBytes = analysis.maxSizeBytes
        if let preset = analysis.modifiedPreset {
            state.modifiedTime = .preset(ModifiedTimePreset(ffi: preset))
        } else if !analysis.customModifiedTokens.isEmpty {
            state.modifiedTime = .custom(analysis.customModifiedTokens)
        }
        return state
    }

    public static func deserialize(query: String) -> (keyword: String, state: FilterState) {
        let trimmed = query.trimmingCharacters(in: .whitespaces)
        if trimmed.isEmpty {
            return ("", FilterState())
        }
        let analysis = analyzeQuery(query: trimmed, mode: .auto)
        return (analysis.keyword, filterState(from: analysis))
    }

    // MARK: - 辅助分类与数值解析器

    /// 根据分类简写或别名解析 FfiFileType；别名表由核心唯一维护，保证胶囊状态与实际检索一致
    public static func fileType(fromCategory category: String) -> FfiFileType? {
        parseFilterCategory(category: category)
    }

    /// 将 FfiFileType 映射为规范内联分类缩写
    public static func category(forType type: FfiFileType) -> String? {
        type.queryToken
    }

    /// 解析十进制容量单位并换算为标准字节数；单位表由核心唯一维护
    public static func parseSizeBytes(_ raw: String) -> UInt64? {
        parseFilterSizeBytes(raw: raw)
    }

    /// 解析大小表达式负载（先规整区间/比较符两侧可选空白，再委托 Rust 核心单次解析并校验无残留多词）
    public static func parseSizeToken(_ payload: String) -> (min: UInt64?, max: UInt64?)? {
        let trimmed = payload.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains("...") else { return nil }

        let compact: String
        if let dotRange = trimmed.range(of: "..") {
            let left = String(trimmed[..<dotRange.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines)
            let right = String(trimmed[dotRange.upperBound...]).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !(left.isEmpty && right.isEmpty),
                  !left.contains(where: \.isWhitespace),
                  !right.contains(where: \.isWhitespace),
                  !right.contains(".."),
                  !right.hasPrefix(".") else {
                return nil
            }
            compact = "\(left)..\(right)"
        } else if let op = [">=", "<=", ">", "<", "="].first(where: { trimmed.hasPrefix($0) }) {
            let rest = String(trimmed.dropFirst(op.count)).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !rest.isEmpty, !rest.contains(where: \.isWhitespace) else { return nil }
            compact = "\(op)\(rest)"
        } else {
            guard !trimmed.contains(where: \.isWhitespace) else { return nil }
            compact = trimmed
        }

        let analysis = analyzeQuery(query: "size:\(compact)", mode: .auto)
        guard analysis.keyword.isEmpty,
              analysis.highlightSpans.count == 1,
              analysis.minSizeBytes != nil || analysis.maxSizeBytes != nil else {
            return nil
        }
        return (min: analysis.minSizeBytes, max: analysis.maxSizeBytes)
    }

    /// 将字节数格式化为最适配的十进制字符串（如 10m, 500k, 1g 等）
    public static func formatBytes(_ bytes: UInt64) -> String {
        let tb: UInt64 = 1_000_000_000_000
        let gb: UInt64 = 1_000_000_000
        let mb: UInt64 = 1_000_000
        let kb: UInt64 = 1_000

        let posixLocale = Locale(identifier: "en_US_POSIX")
        if bytes >= tb && bytes % tb == 0 {
            return "\(bytes / tb)t"
        } else if bytes >= tb && bytes % (tb / 10) == 0 {
            let val = Double(bytes) / Double(tb)
            return String(format: "%.1ft", locale: posixLocale, val)
        } else if bytes >= gb && bytes % gb == 0 {
            return "\(bytes / gb)g"
        } else if bytes >= gb && bytes % (gb / 10) == 0 {
            let val = Double(bytes) / Double(gb)
            return String(format: "%.1fg", locale: posixLocale, val)
        } else if bytes >= mb && bytes % mb == 0 {
            return "\(bytes / mb)m"
        } else if bytes >= mb && bytes % (mb / 10) == 0 {
            let val = Double(bytes) / Double(mb)
            return String(format: "%.1fm", locale: posixLocale, val)
        } else if bytes >= kb && bytes % kb == 0 {
            return "\(bytes / kb)k"
        } else if bytes >= kb && bytes % (kb / 10) == 0 {
            let val = Double(bytes) / Double(kb)
            return String(format: "%.1fk", locale: posixLocale, val)
        } else {
            return "\(bytes)b"
        }
    }

    // MARK: - 修改时间语法校验与预设映射

    /// 修改时间表达式（相对时长、日历日期、区间与比较符）的合法性由核心解析器裁决
    public static func isValidModifiedTimePayload(_ payload: String) -> Bool {
        isValidModifiedFilter(payload: payload)
    }

    public static func modifiedTimePreset(forPayload payload: String) -> ModifiedTimePreset? {
        let trimmed = payload.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains(where: \.isWhitespace) else { return nil }
        let analysis = analyzeQuery(query: "mtime:\(trimmed)", mode: .auto)
        guard analysis.keyword.isEmpty, analysis.highlightSpans.count == 1 else { return nil }
        return analysis.modifiedPreset.map(ModifiedTimePreset.init(ffi:))
    }

    // MARK: - 语法高亮与限定词胶囊格式化

    /// 判断给定的检索表达式中是否包含有效限定词语法（type: / size: / ext: / mtime: / modified:）
    public static func containsFilterSyntax(_ query: String) -> Bool {
        !analyzeQuery(query: query, mode: .auto).highlightSpans.isEmpty
    }

    /// 将检索字符串格式化为具备语法高亮与属性胶囊标记的带属性字符串。
    public static func formatQuerySyntax(
        _ query: String,
        baseFont: NSFont = .systemFont(ofSize: 14)
    ) -> NSAttributedString {
        formatQuerySyntax(
            query,
            spans: analyzeQuery(query: query, mode: .auto).highlightSpans,
            baseFont: baseFont
        )
    }

    /// 复用单次 `analyzeQuery` 返回的 UTF-16 高亮区间施加 AppKit 胶囊样式。
    static func formatQuerySyntax(
        _ query: String,
        spans: [FfiFilterHighlightSpan],
        baseFont: NSFont = .systemFont(ofSize: 14)
    ) -> NSAttributedString {
        let result = NSMutableAttributedString(string: query)
        let fullRange = NSRange(location: 0, length: (query as NSString).length)
        guard fullRange.length > 0 else { return result }

        result.setAttributes([
            .font: baseFont,
            .foregroundColor: NSColor.labelColor
        ], range: fullRange)

        guard !spans.isEmpty else { return result }

        let pillBackground = AppearanceTokens.querySyntaxPillBackground

        for span in spans {
            let keyStart = Int(span.keyStartUtf16)
            let keyLen = Int(span.keyLenUtf16)
            let valStart = Int(span.valueStartUtf16)
            let valLen = Int(span.valueLenUtf16)
            guard keyStart >= 0, keyStart + keyLen + 1 <= fullRange.length else { continue }
            let colonRange = NSRange(location: keyStart + keyLen, length: 1)
            let prefixRange = NSRange(location: keyStart, length: keyLen + 1)

            result.addAttribute(.foregroundColor, value: NSColor.secondaryLabelColor, range: prefixRange)
            result.addAttribute(.font, value: baseFont, range: prefixRange)

            if valLen > 0, valStart + valLen <= fullRange.length {
                let valRange = NSRange(location: valStart, length: valLen)
                result.addAttribute(.kern, value: 2.0, range: colonRange)
                result.addAttribute(.foregroundColor, value: NSColor.controlAccentColor, range: valRange)
                result.addAttribute(.backgroundColor, value: pillBackground, range: valRange)
                result.addAttribute(.font, value: NSFont.systemFont(ofSize: baseFont.pointSize, weight: .medium), range: valRange)
            }
        }

        return result
    }

    // MARK: - 状态与输入框双向联动

    /// UI 侧变动驱动搜索框文本更新与即时检索触发（复用已知关键字与可注入分析器，避免单次编辑多次往返核心）。
    func updateQueryFromUI(
        state: FilterState,
        searchField: NSSearchField,
        precomputedKeyword: String?,
        mode: FfiSearchMode,
        queryAnalyzer: (String, FfiSearchMode) -> FfiQueryAnalysis,
        performSearch: (String, FfiQueryAnalysis) -> Void
    ) {
        guard !isSynchronizing else { return }
        isSynchronizing = true
        defer { isSynchronizing = false }

        // 检查当前输入框活跃的字段编辑器
        let fieldEditor = searchField.currentEditor() as? NSTextView
        if fieldEditor?.hasMarkedText() == true {
            // 输入法正在进行多字节（如中文拼音）组字，暂存待应用的过滤状态，避免破坏未提交的拼音流
            pendingState = state
            return
        }
        pendingState = nil

        let currentQuery = fieldEditor?.string ?? searchField.stringValue
        let keyword: String
        if let precomputedKeyword {
            keyword = precomputedKeyword
        } else {
            let trimmed = currentQuery.trimmingCharacters(in: .whitespaces)
            keyword = trimmed.isEmpty ? "" : queryAnalyzer(trimmed, mode).keyword
        }
        let serialized = Self.serialize(keyword: keyword, state: state)
        let newQuery = (!serialized.isEmpty && !state.isUnconstrained) ? "\(serialized) " : serialized
        let newAnalysis = queryAnalyzer(newQuery, mode)

        let baseFont = searchField.font ?? .systemFont(ofSize: 14)
        let formatted = Self.formatQuerySyntax(newQuery, spans: newAnalysis.highlightSpans, baseFont: baseFont)
        searchField.attributedStringValue = formatted

        // 若当前处于编辑状态，同步更新字段编辑器中的文字属性并将光标推进至文本末尾（便于直接继续键入检索词）
        if let fieldEditor = fieldEditor, let storage = fieldEditor.textStorage {
            PillLayoutManager.ensureInstalled(on: fieldEditor)
            storage.beginEditing()
            storage.setAttributedString(formatted)
            storage.endEditing()
            let textLength = (newQuery as NSString).length
            let selection = NSRange(location: textLength, length: 0)
            fieldEditor.selectedRange = selection
            fieldEditor.scrollRangeToVisible(selection)
            // 重置输入态默认属性，防止后续中文/多字节输入法组字继承胶囊蓝色背景与字距
            fieldEditor.typingAttributes = [
                .font: baseFont,
                .foregroundColor: NSColor.labelColor,
            ]
        }

        performSearch(newQuery, newAnalysis)
    }

    /// UI 侧变动驱动搜索框文本更新与即时检索触发
    /// 具备重入锁拦截与输入法组字守卫，并在过滤条件激活时自动追加尾随空格且将光标推进至末尾
    public func updateQueryFromUI(
        state: FilterState,
        searchField: NSSearchField,
        performSearch: (String) -> Void
    ) {
        updateQueryFromUI(
            state: state,
            searchField: searchField,
            precomputedKeyword: nil,
            mode: .auto,
            queryAnalyzer: { analyzeQuery(query: $0, mode: $1) },
            performSearch: { query, _ in performSearch(query) }
        )
    }

    /// 检查并应用之前因输入法组字而暂存的未提交过滤状态（单次分析重载）。
    @discardableResult
    func flushPendingStateIfNeeded(
        searchField: NSSearchField,
        precomputedKeyword: String?,
        mode: FfiSearchMode,
        queryAnalyzer: (String, FfiSearchMode) -> FfiQueryAnalysis,
        performSearch: (String, FfiQueryAnalysis) -> Void
    ) -> Bool {
        guard let state = pendingState else { return false }
        let fieldEditor = searchField.currentEditor() as? NSTextView
        if fieldEditor?.hasMarkedText() == true {
            return false
        }
        pendingState = nil
        updateQueryFromUI(
            state: state,
            searchField: searchField,
            precomputedKeyword: precomputedKeyword,
            mode: mode,
            queryAnalyzer: queryAnalyzer,
            performSearch: performSearch
        )
        return true
    }

    /// 检查并应用之前因输入法组字而暂存的未提交过滤状态
    @discardableResult
    public func flushPendingStateIfNeeded(
        searchField: NSSearchField,
        performSearch: (String) -> Void
    ) -> Bool {
        flushPendingStateIfNeeded(
            searchField: searchField,
            precomputedKeyword: nil,
            mode: .auto,
            queryAnalyzer: { analyzeQuery(query: $0, mode: $1) },
            performSearch: { query, _ in performSearch(query) }
        )
    }

    /// 搜索框键盘键入变动时，在重入锁保护下将已解析好的 `FilterState` 回填至过滤 UI。
    func syncUIFromPrecomputedState(
        _ state: FilterState,
        updateState: (FilterState) -> Void
    ) {
        guard !isSynchronizing else { return }
        isSynchronizing = true
        defer { isSynchronizing = false }
        updateState(state)
    }

    /// 搜索框键盘键入变动逆向驱动浮层 UI 状态回填
    public func updateUIFromQuery(
        query: String,
        updateState: (FilterState) -> Void
    ) {
        guard !isSynchronizing else { return }
        isSynchronizing = true
        defer { isSynchronizing = false }

        let (_, state) = Self.deserialize(query: query)
        updateState(state)
    }
}

// MARK: - 语法胶囊圆角背景排版管理器

/// 自定义排版管理器，将搜索框内限定词属性值的背景色块绘制为平滑圆角胶囊，同时保留原生文本选区矩形行为
public final class PillLayoutManager: NSLayoutManager {
    public static func ensureInstalled(on textView: NSTextView) {
        guard let container = textView.textContainer,
              !(textView.layoutManager is PillLayoutManager) else {
            return
        }
        let clipView = textView.superview as? NSClipView
        let savedOrigin = clipView?.bounds.origin
        let savedRange = textView.selectedRange
        container.replaceLayoutManager(PillLayoutManager())
        if let savedOrigin = savedOrigin {
            clipView?.scroll(to: savedOrigin)
        }
        textView.selectedRange = savedRange
    }

    public override func fillBackgroundRectArray(
        _ rectArray: UnsafePointer<NSRect>,
        count rectCount: Int,
        forCharacterRange charRange: NSRange,
        color: NSColor
    ) {
        // 系统文本选区高亮保持默认矩形绘制，仅对语法限定词胶囊背景做圆角化处理
        if color == NSColor.selectedTextBackgroundColor {
            super.fillBackgroundRectArray(rectArray, count: rectCount, forCharacterRange: charRange, color: color)
            return
        }
        color.setFill()
        for i in 0..<rectCount {
            let rect = rectArray[i].insetBy(dx: -2.0, dy: 0.5)
            let path = NSBezierPath(roundedRect: rect, xRadius: 4.0, yRadius: 4.0)
            path.fill()
        }
    }
}
