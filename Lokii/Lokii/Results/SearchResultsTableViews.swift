import Cocoa
import Quartz

// MARK: - SearchTableView

/// 原生 AppKit 高信息密度虚拟列表，封装右键智能选区联动与前台即时响应机制。
final class SearchTableView: NSTableView {
    // 仅在真实数据行有效区域内绘制交替斑马纹，末尾空白区域填充统一纯色背景
    override func drawBackground(inClipRect clipRect: NSRect) {
        guard usesAlternatingRowBackgroundColors else {
            super.drawBackground(inClipRect: clipRect)
            return
        }

        let totalRows = numberOfRows
        guard totalRows > 0 else {
            backgroundColor.setFill()
            clipRect.fill()
            return
        }

        let lastRowRect = rect(ofRow: totalRows - 1)
        let contentBottom = lastRowRect.maxY

        let contentRect = clipRect.intersection(NSRect(
            x: bounds.minX,
            y: bounds.minY,
            width: bounds.width,
            height: contentBottom
        ))
        if !contentRect.isEmpty {
            super.drawBackground(inClipRect: contentRect)
        }

        if clipRect.minY < bounds.minY {
            let topOverhang = NSRect(
                x: clipRect.minX,
                y: clipRect.minY,
                width: clipRect.width,
                height: bounds.minY - clipRect.minY
            )
            backgroundColor.setFill()
            topOverhang.fill()
        }

        if clipRect.maxY > contentBottom {
            let bottomOverhang = NSRect(
                x: clipRect.minX,
                y: max(clipRect.minY, contentBottom),
                width: clipRect.width,
                height: clipRect.maxY - max(clipRect.minY, contentBottom)
            )
            backgroundColor.setFill()
            bottomOverhang.fill()
        }
    }

    /// 列表焦点位于首行（或无选区）时继续向上移动的接力回调
    var onMoveUpAtTop: (() -> Void)?
    /// 列表空格键快速查看回调
    var onQuickLook: (() -> Void)?
    /// 列表 Command+Delete 移入废纸篓回调
    var onMoveToTrash: (() -> Void)?
    /// 列表 Command+Option+Delete 立即删除回调
    var onDeleteImmediately: (() -> Void)?

    override func keyDown(with event: NSEvent) {
        // Escape (keyCode 53)：当焦点处于结果列表时，触发统一 Escape 分层响应
        if event.keyCode == 53 {
            window?.cancelOperation(nil)
            return
        }

        if event.keyCode == 49 { // Space key
            if QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible {
                QLPreviewPanel.shared().orderOut(nil)
            } else if selectedRow >= 0 {
                onQuickLook?()
            }
            return
        }

        // 方向上键（keyCode 126）：当选区停在首行或无选区时，将焦点与光标接力回搜索输入框末尾。
        // 规避 ⇧/⌘ 组合键，确保多选与滚动至顶部行为不受影响。
        let navigationModifiers: NSEvent.ModifierFlags = [.command, .shift, .control]
        if event.keyCode == 126,
           event.modifierFlags.intersection(navigationModifiers).isEmpty,
           selectedRow <= 0 {
            onMoveUpAtTop?()
            return
        }

        // ⌘⌫ 移到废纸篓；⌘⌥⌫ 立即永久删除（不经过废纸篓）
        let deleteModifiers = event.modifierFlags.intersection([.command, .option, .control, .shift])
        if event.keyCode == 51, selectedRow >= 0 {
            if deleteModifiers == [.command, .option] {
                onDeleteImmediately?()
                return
            }
            if deleteModifiers == [.command] {
                onMoveToTrash?()
                return
            }
        }

        super.keyDown(with: event)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.keyCode == 51 && event.modifierFlags.contains(.command) {
            // 焦点位于文本编辑器（如搜索输入框）时，将 ⌘⌫ / ⌘⌥⌫ 交还给文本编辑器，防止误删预选首行
            if window?.firstResponder is NSTextView {
                return false
            }
            // 仅放行精确的 ⌘⌫ 与 ⌘⌥⌫，防止 ⌘⇧⌫ / ⌘⌃⌫ 等无关组合被 NSMenu 宽松匹配到废纸篓动作
            let deleteModifiers = event.modifierFlags.intersection([.command, .option, .control, .shift])
            guard deleteModifiers == [.command] || deleteModifiers == [.command, .option] else {
                return false
            }
        }
        if let menu = self.menu, menu.performKeyEquivalent(with: event) {
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
    override func menu(for event: NSEvent) -> NSMenu? {
        let point = convert(event.locationInWindow, from: nil)
        let row = self.row(at: point)

        // 边界守卫：点击虚拟列表末尾空白区域时阻断上下文菜单，规避悬空操作
        guard row >= 0 && row < numberOfRows else {
            return nil
        }

        // 选区智能维护：
        // 若右键命中的行未被包含在当前选区，则将选区收拢重置为该单行；
        // 若命中的行已在选中集合内（例如用户已多选多项），则完整保持多选集合不被破坏。
        if !selectedRowIndexes.contains(row) {
            selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        }

        return super.menu(for: event)
    }

    // 视窗在非激活状态下接收初次点按，保证点击即选中，消除二次点击开销
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool {
        return true
    }
}

// MARK: - Highlighted Table Cell Views

/// 用户家目录，进程生命周期内恒定。
private let homeDirectory = NSHomeDirectory()

/// 家目录缩写结果：展示串与被替换前缀的 UTF-8 字节数。
struct AbbreviatedHomePath {
    let display: String
    /// 被替换的家目录前缀字节数；命中区间起点落在此范围内即属于被缩写部分。
    let prefixBytes: Int

    /// 将原绝对路径上的 UTF-8 字节区间重映射到展示串上；若区间起点落在被缩写的前缀内则返回 nil。
    func displayRange(for range: FfiMatchRange) -> (start: Int, end: Int)? {
        let start = Int(range.start)
        let end = Int(range.end)
        guard end > start else { return nil }
        let maxBytes = display.utf8.count
        if prefixBytes == 0 {
            let clampedStart = min(start, maxBytes)
            let clampedEnd = min(end, maxBytes)
            return clampedEnd > clampedStart ? (clampedStart, clampedEnd) : nil
        }
        let shift = prefixBytes - 1
        if start >= prefixBytes {
            let mappedStart = min(start - shift, maxBytes)
            let mappedEnd = min(end - shift, maxBytes)
            return mappedEnd > mappedStart ? (mappedStart, mappedEnd) : nil
        }
        // Highlight "~" whenever the match overlaps the abbreviated home prefix and extend into the suffix if spanned.
        let mappedEnd = end <= prefixBytes ? min(1, maxBytes) : min(end - shift, maxBytes)
        return mappedEnd > 0 ? (0, mappedEnd) : nil
    }
}

/// 把路径开头的家目录前缀缩写为 '~'；无需缩写时原样返回。
func abbreviateHomePrefix(_ path: String) -> AbbreviatedHomePath {
    // 必须精确匹配家目录或其子路径，避免误伤同名前缀的其他目录
    guard path == homeDirectory || path.hasPrefix(homeDirectory + "/") else {
        return AbbreviatedHomePath(display: path, prefixBytes: 0)
    }

    let prefixIndex = path.index(path.startIndex, offsetBy: homeDirectory.count)
    // 直接量 path 切片内的实际字节数，规避 NFC/NFD 规范化差异带来的偏移
    let prefixBytes = path[..<prefixIndex].utf8.count
    return AbbreviatedHomePath(display: "~" + path[prefixIndex...], prefixBytes: prefixBytes)
}

/// 高亮单元格基类：统一字体、选中态配色与高亮渲染。
// MARK: - Search Result Title Formatter

/// 主结果表与快捷浮窗共享的双段标题解析与富文本渲染器，统一 UTF-8 偏移换算、
/// 双段拼接间隔与 Tooltip 文案，保证两端展示与高亮区间完全同源。
enum SearchResultTitleFormatter {
    static let secondarySeparator = "  "

    struct ResolvedTitle: Equatable {
        let primary: String
        let primaryRanges: [NSRange]
        let secondary: String?
        let secondaryRanges: [NSRange]

        var hasMatches: Bool {
            !primaryRanges.isEmpty || !secondaryRanges.isEmpty
        }

        static let empty = ResolvedTitle(
            primary: "",
            primaryRanges: [],
            secondary: nil,
            secondaryRanges: []
        )
    }

    struct RenderStyle {
        let primaryFont: NSFont
        let primaryBoldFont: NSFont
        let primaryColor: NSColor
        let secondaryFont: NSFont
        let secondaryBoldFont: NSFont
        let secondaryColor: NSColor
        let highlightColor: NSColor
        let paragraphStyle: NSParagraphStyle?
    }

    /// 后端下发的是 UTF-8 字节偏移，需夹取并映射到 UTF-16 `NSRange` 供 AppKit 富文本使用。
    static func nsRanges(
        in string: String,
        byteRanges: [(start: Int, end: Int)]
    ) -> [NSRange] {
        guard !byteRanges.isEmpty else { return [] }
        let utf8 = string.utf8
        return byteRanges.compactMap { range in
            guard range.start < range.end,
                  let start = utf8.index(utf8.startIndex, offsetBy: range.start, limitedBy: utf8.endIndex),
                  let end = utf8.index(utf8.startIndex, offsetBy: range.end, limitedBy: utf8.endIndex),
                  start < end else {
                return nil
            }
            return NSRange(start..<end, in: string)
        }
    }

    static func nsRanges(
        in string: String,
        ffiRanges: [FfiMatchRange]
    ) -> [NSRange] {
        nsRanges(in: string, byteRanges: ffiRanges.map { (Int($0.start), Int($0.end)) })
    }

    static func resolve(
        primary: String,
        primaryByteRanges: [(start: Int, end: Int)],
        secondary: String? = nil,
        secondaryByteRanges: [(start: Int, end: Int)] = []
    ) -> ResolvedTitle {
        let primaryRanges = nsRanges(in: primary, byteRanges: primaryByteRanges)
        if let secondary, !secondary.isEmpty {
            return ResolvedTitle(
                primary: primary,
                primaryRanges: primaryRanges,
                secondary: secondary,
                secondaryRanges: nsRanges(in: secondary, byteRanges: secondaryByteRanges)
            )
        }
        return ResolvedTitle(
            primary: primary,
            primaryRanges: primaryRanges,
            secondary: nil,
            secondaryRanges: []
        )
    }

    static func resolve(
        diskName: String,
        diskMatchPositions: [FfiMatchRange],
        displayName: String?,
        displayMatchPositions: [FfiMatchRange]
    ) -> ResolvedTitle {
        let diskByteRanges = diskMatchPositions.map { (Int($0.start), Int($0.end)) }
        if let displayName, !displayName.isEmpty {
            return resolve(
                primary: displayName,
                primaryByteRanges: displayMatchPositions.map { (Int($0.start), Int($0.end)) },
                secondary: diskName,
                secondaryByteRanges: diskByteRanges
            )
        }
        return resolve(primary: diskName, primaryByteRanges: diskByteRanges)
    }

    /// 无次级段且无高亮区间时返回 `nil`，由调用方走纯文本 `stringValue` 零分配快路径，
    /// 保留 `NSTextField` 原生 `lineBreakMode`。
    static func attributedString(
        for title: ResolvedTitle,
        style: RenderStyle
    ) -> NSAttributedString? {
        guard !title.primary.isEmpty else { return nil }
        if title.secondary == nil && title.primaryRanges.isEmpty {
            return nil
        }

        var primaryAttributes: [NSAttributedString.Key: Any] = [
            .font: style.primaryFont,
            .foregroundColor: style.primaryColor,
        ]
        if let paragraphStyle = style.paragraphStyle {
            primaryAttributes[.paragraphStyle] = paragraphStyle
        }

        let attributed = NSMutableAttributedString(
            string: title.primary,
            attributes: primaryAttributes
        )
        for range in title.primaryRanges {
            attributed.addAttributes([
                .font: style.primaryBoldFont,
                .foregroundColor: style.highlightColor,
            ], range: range)
        }

        if let secondary = title.secondary, !secondary.isEmpty {
            var secondaryAttributes: [NSAttributedString.Key: Any] = [
                .font: style.secondaryFont,
                .foregroundColor: style.secondaryColor,
            ]
            if let paragraphStyle = style.paragraphStyle {
                secondaryAttributes[.paragraphStyle] = paragraphStyle
            }
            let suffix = NSMutableAttributedString(
                string: "\(secondarySeparator)\(secondary)",
                attributes: secondaryAttributes
            )
            let separatorUtf16Len = (secondarySeparator as NSString).length
            for range in title.secondaryRanges {
                let shifted = NSRange(
                    location: range.location + separatorUtf16Len,
                    length: range.length
                )
                suffix.addAttributes([
                    .font: style.secondaryBoldFont,
                    .foregroundColor: style.highlightColor,
                ], range: shifted)
            }
            attributed.append(suffix)
        }

        return attributed
    }

    static func apply(
        to textField: NSTextField?,
        title: ResolvedTitle,
        style: RenderStyle
    ) {
        guard let textField else { return }
        guard !title.primary.isEmpty else {
            textField.stringValue = ""
            return
        }
        if let attributed = attributedString(for: title, style: style) {
            textField.attributedStringValue = attributed
        } else {
            textField.font = style.primaryFont
            textField.textColor = style.primaryColor
            textField.stringValue = title.primary
        }
    }

    static func toolTip(
        diskName: String,
        displayName: String?,
        path: String? = nil
    ) -> String {
        if let displayName, !displayName.isEmpty {
            let base = "\(displayName) (\(diskName))"
            if let path, !path.isEmpty {
                return "\(base) · \(path)"
            }
            return base
        }
        if let path, !path.isEmpty {
            return path
        }
        return diskName
    }
}

/// 展示串与 NSRange 在 `setDisplay` 阶段算好缓存，选中态变化只重新着色。
class SearchHighlightCellView: NSTableCellView {
    /// 未选中时的基准字色。
    var baseColor: NSColor { .labelColor }
    /// 选中态下基准字色的不透明度，突出命中字符。
    var selectedAlpha: CGFloat { 1 }
    /// 自定段落排版样式（如截断规则），默认为空由系统按文本框设定推导
    var paragraphStyle: NSParagraphStyle? { nil }

    /// 字体对象随全局排版密度动态绑定，并复用外部缓存池
    private(set) var regularFont: NSFont = NSFont.systemFont(ofSize: 13)
    private(set) var boldFont: NSFont = NSFont.systemFont(ofSize: 13, weight: .bold)

    func applyFonts(regular: NSFont, bold: NSFont) {
        if self.regularFont != regular || self.boldFont != bold {
            self.regularFont = regular
            self.boldFont = bold
            renderText()
        }
    }

    private var resolvedTitle: SearchResultTitleFormatter.ResolvedTitle = .empty

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet {
            guard oldValue != backgroundStyle else { return }
            renderText()
        }
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        renderText()
    }

    /// 直接写入已解析的展示标题模型并刷新渲染。
    func setDisplay(_ title: SearchResultTitleFormatter.ResolvedTitle) {
        resolvedTitle = title
        renderText()
    }

    /// 更新展示串与 UTF-8 字节高亮区间；区间在此一次性换算为 NSRange 并缓存。
    func setDisplay(_ string: String, ranges: [(start: Int, end: Int)]) {
        setDisplay(SearchResultTitleFormatter.resolve(primary: string, primaryByteRanges: ranges))
    }

    private func renderText() {
        let isSelected = backgroundStyle == .emphasized
        let tone = appearanceTone
        let defaultColor: NSColor = isSelected
            ? AppearanceTokens.selectedForegroundColor(alpha: selectedAlpha)
            : AppearanceTokens.unselectedMatchBaseColor(
                defaultColor: baseColor,
                hasMatches: resolvedTitle.hasMatches,
                tone: tone
            )
        let highlightColor = AppearanceTokens.matchHighlightColor(isSelected: isSelected, tone: tone)
        let secondaryColor: NSColor = isSelected
            ? AppearanceTokens.selectedForegroundColor(alpha: 0.62)
            : .secondaryLabelColor

        let style = SearchResultTitleFormatter.RenderStyle(
            primaryFont: regularFont,
            primaryBoldFont: boldFont,
            primaryColor: defaultColor,
            secondaryFont: regularFont,
            secondaryBoldFont: boldFont,
            secondaryColor: secondaryColor,
            highlightColor: highlightColor,
            paragraphStyle: paragraphStyle
        )
        SearchResultTitleFormatter.apply(to: textField, title: resolvedTitle, style: style)
    }
}

/// 纯文本列单元格：在强调选中态下显式切换为系统选中前景色，避免自定义语义色或透明色丢失反色对比度。
final class SearchTextTableCellView: NSTableCellView {
    private var normalColor: NSColor = .labelColor

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet {
            guard oldValue != backgroundStyle else { return }
            applyColor()
        }
    }

    func applyContent(string: String, font: NSFont, color: NSColor, alignment: NSTextAlignment) {
        normalColor = color
        textField?.stringValue = string
        textField?.font = font
        textField?.alignment = alignment
        applyColor()
    }

    private func applyColor() {
        textField?.textColor = (backgroundStyle == .emphasized)
            ? AppearanceTokens.selectedForegroundColor()
            : normalColor
    }
}

// MARK: - Search Name Table Cell View

final class SearchNameTableCellView: SearchHighlightCellView {
    /// 选中态下普通字符用微透明白保持层级，命中字符用纯白加粗突出。
    override var selectedAlpha: CGFloat { 0.82 }

    private static let tailTruncateStyle: NSParagraphStyle = {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        return style
    }()

    override var paragraphStyle: NSParagraphStyle? {
        Self.tailTruncateStyle
    }

    /// 当前单元格绑定的文件路径，供异步应用包图标加载完成后校验是否已被复用
    var representedPath: String?

    private(set) var iconWidthConstraint: NSLayoutConstraint?
    private(set) var iconHeightConstraint: NSLayoutConstraint?

    func setIconConstraints(width: NSLayoutConstraint, height: NSLayoutConstraint) {
        self.iconWidthConstraint = width
        self.iconHeightConstraint = height
    }

    func updateIconSize(_ size: CGFloat) {
        iconWidthConstraint?.constant = size
        iconHeightConstraint?.constant = size
    }

    func configure(
        name: String,
        matchPositions: [FfiMatchRange],
        displayName: String? = nil,
        displayMatchPositions: [FfiMatchRange] = [],
        isOffline: Bool = false
    ) {
        let title = SearchResultTitleFormatter.resolve(
            diskName: name,
            diskMatchPositions: matchPositions,
            displayName: displayName,
            displayMatchPositions: displayMatchPositions
        )
        setDisplay(title)
        let tip = SearchResultTitleFormatter.toolTip(
            diskName: name,
            displayName: displayName
        )
        toolTip = tip
        textField?.toolTip = tip
        let alpha: CGFloat = isOffline ? 0.55 : 1.0
        imageView?.alphaValue = alpha
        textField?.alphaValue = alpha
    }
}

// MARK: - Search Path Table Cell View

/// 路径列单元格：父目录高亮 + 家目录缩写重映射。
final class SearchPathTableCellView: SearchHighlightCellView {
    override var baseColor: NSColor { .secondaryLabelColor }
    override var selectedAlpha: CGFloat { 0.75 }

    private static let middleTruncateStyle: NSParagraphStyle = {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingMiddle
        return style
    }()

    override var paragraphStyle: NSParagraphStyle? {
        Self.middleTruncateStyle
    }

    func configure(fullPath: String, parentMatchPositions: [FfiMatchRange], isOffline: Bool = false) {
        let parent = (fullPath as NSString).deletingLastPathComponent
        guard !parent.isEmpty else {
            let fallback = isOffline ? L("search.result.offline") : ""
            setDisplay(fallback, ranges: [])
            textField?.alphaValue = isOffline ? 0.55 : 1.0
            toolTip = fallback.isEmpty ? nil : fullPath
            textField?.toolTip = fallback.isEmpty ? nil : fullPath
            return
        }

        let abbreviated = abbreviateHomePrefix(parent)
        let display = isOffline
            ? "\(abbreviated.display) · \(L("search.result.offline"))"
            : abbreviated.display
        setDisplay(display,
                   ranges: parentMatchPositions.compactMap { abbreviated.displayRange(for: $0) })
        textField?.alphaValue = isOffline ? 0.55 : 1.0
        toolTip = fullPath
        textField?.toolTip = fullPath
    }
}

// MARK: - Column Identifiers

extension NSUserInterfaceItemIdentifier {
    static let columnName = NSUserInterfaceItemIdentifier("Name")
    static let columnPath = NSUserInterfaceItemIdentifier("Path")
    static let columnSize = NSUserInterfaceItemIdentifier("Size")
    static let columnModified = NSUserInterfaceItemIdentifier("DateModified")
    static let columnCreated = NSUserInterfaceItemIdentifier("DateCreated")
    static let columnExtension = NSUserInterfaceItemIdentifier("Extension")
}
