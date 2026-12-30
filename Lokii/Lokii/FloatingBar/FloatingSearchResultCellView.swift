import AppKit
import UniformTypeIdentifiers

/// 悬浮搜索条高饱和胶囊行选区视图：使用系统强调色圆角胶囊呈现选中项，并与玻璃容器边缘保持 10pt 内缩
final class FloatingGlassRowView: NSTableRowView {
    override var interiorBackgroundStyle: NSView.BackgroundStyle {
        isSelected && isEmphasized ? .emphasized : .normal
    }

    override var isSelected: Bool {
        didSet {
            guard oldValue != isSelected else { return }
            propagateSelectionState()
        }
    }

    override var isEmphasized: Bool {
        didSet {
            guard oldValue != isEmphasized else { return }
            propagateSelectionState()
            needsDisplay = true
        }
    }

    override func didAddSubview(_ subview: NSView) {
        super.didAddSubview(subview)
        if let cell = subview as? FloatingSearchResultCellView {
            cell.setRowSelection(selected: isSelected, emphasized: isSelected && isEmphasized)
        }
    }

    override func drawSelection(in dirtyRect: NSRect) {
        propagateSelectionState()
        guard isSelected else { return }
        let selectionRect = bounds.insetBy(dx: 8, dy: 1)
        guard selectionRect.width > 0, selectionRect.height > 0 else { return }

        let path = NSBezierPath(
            roundedRect: selectionRect,
            xRadius: SonomaStyle.Radius.button,
            yRadius: SonomaStyle.Radius.button
        )
        let fillColor: NSColor = isEmphasized
            ? .selectedContentBackgroundColor
            : .unemphasizedSelectedContentBackgroundColor
        fillColor.setFill()
        path.fill()
    }

    private func propagateSelectionState() {
        for subview in subviews {
            if let cell = subview as? FloatingSearchResultCellView {
                cell.setRowSelection(selected: isSelected, emphasized: isSelected && isEmphasized)
            }
        }
    }
}

/// 悬浮搜索条单列双行结果单元格：首行展示 32pt 图标与高亮文件名，次行展示类型、体积、修改时间与目录名，非主盘或离线条目在右侧显示轻量卷标胶囊
final class FloatingSearchResultCellView: NSTableCellView {
    static let reuseIdentifier = NSUserInterfaceItemIdentifier("FloatingSearchResultCell")

    let iconView = NSImageView()
    let nameLabel = NSTextField(labelWithString: "")
    let pathLabel = NSTextField(labelWithString: "")
    let volumeBadgeView = NSView()
    let volumeBadgeIconView = NSImageView()
    let volumeBadgeLabel = NSTextField(labelWithString: "")

    var representedPath: String?
    private(set) var isRowSelected = false
    private(set) var isRowEmphasized = false

    private var resolvedTitle: SearchResultTitleFormatter.ResolvedTitle = .empty
    private var resolvedPathTitle: SearchResultTitleFormatter.ResolvedTitle = .empty
    private var isOfflineItem = false
    private var textContainerTrailingToCell: NSLayoutConstraint?
    private var textContainerTrailingToBadge: NSLayoutConstraint?

    private static let nameFont = NSFont.systemFont(ofSize: 14.5, weight: .regular)
    private static let nameBoldFont = NSFont.systemFont(ofSize: 14.5, weight: .semibold)
    private static let secondaryNameFont = NSFont.systemFont(ofSize: 12.5, weight: .regular)
    private static let secondaryNameBoldFont = NSFont.systemFont(ofSize: 12.5, weight: .semibold)
    private static let pathFont = NSFont.systemFont(ofSize: 12, weight: .regular)
    private static let pathBoldFont = NSFont.systemFont(ofSize: 12, weight: .semibold)
    private static let badgeFont = NSFont.systemFont(ofSize: 11, weight: .medium)

    private static let kindDescriptionCache: NSCache<NSString, NSString> = {
        let cache = NSCache<NSString, NSString>()
        cache.countLimit = 512
        return cache
    }()
    private static let dateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateStyle = .medium
        formatter.timeStyle = .short
        return formatter
    }()

    private static let tailTruncateStyle: NSParagraphStyle = {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        return style
    }()

    static func clearLocalizationCaches() {
        kindDescriptionCache.removeAllObjects()
    }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setupViews()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setupViews()
    }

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

    func setRowSelection(selected: Bool, emphasized: Bool) {
        isRowSelected = selected
        isRowEmphasized = selected && emphasized
        renderText()
    }

    func setRowSelected(_ selected: Bool) {
        setRowSelection(selected: selected, emphasized: true)
    }

    func configure(
        result: FfiSearchResult,
        icon: NSImage?,
        isOffline: Bool,
        volumeKind: String? = nil
    ) {
        representedPath = result.path
        isOfflineItem = isOffline

        iconView.image = icon

        resolvedTitle = SearchResultTitleFormatter.resolve(
            diskName: result.name,
            diskMatchPositions: result.matchPositions,
            displayName: result.displayName,
            displayMatchPositions: result.displayMatchPositions
        )

        let (metadataLine, mappedParentRanges) = buildMetadataLine(for: result)
        resolvedPathTitle = SearchResultTitleFormatter.resolve(
            primary: metadataLine,
            primaryByteRanges: mappedParentRanges
        )

        let volumeName = Self.resolvedVolumeName(for: result)
        let shouldShowBadge = (volumeName != nil) || isOffline
        volumeBadgeView.isHidden = !shouldShowBadge
        if shouldShowBadge {
            textContainerTrailingToCell?.isActive = false
            textContainerTrailingToBadge?.isActive = true
        } else {
            textContainerTrailingToBadge?.isActive = false
            textContainerTrailingToCell?.isActive = true
        }

        if shouldShowBadge {
            if isOffline, let volumeName {
                volumeBadgeLabel.stringValue = "\(L("search.result.offline")) · \(volumeName)"
            } else if isOffline {
                volumeBadgeLabel.stringValue = L("search.result.offline")
            } else if let volumeName {
                volumeBadgeLabel.stringValue = volumeName
            }
            let symbolName = volumeKind == "network"
                ? "externaldrive.connected.to.line.below"
                : "externaldrive"
            let config = NSImage.SymbolConfiguration(pointSize: 10.5, weight: .medium)
            volumeBadgeIconView.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
                .withSymbolConfiguration(config)
        } else {
            volumeBadgeLabel.stringValue = ""
            volumeBadgeIconView.image = nil
        }

        iconView.alphaValue = isOffline ? 0.55 : 1.0
        volumeBadgeView.alphaValue = 1.0

        toolTip = SearchResultTitleFormatter.toolTip(
            diskName: result.name,
            displayName: result.displayName,
            path: result.path
        )
        renderText()
    }

    static func resolvedVolumeName(for result: FfiSearchResult) -> String? {
        if let explicit = result.volumeName?.trimmingCharacters(in: .whitespacesAndNewlines),
           !explicit.isEmpty {
            return explicit
        }
        return volumeNameFromVolumesPath(result.path)
    }

    /// 纯内存组装次行紧凑元数据：`类型 · 体积 · 修改时间 · 目录名/高亮路径`
    private func buildMetadataLine(for result: FfiSearchResult) -> (String, [(start: Int, end: Int)]) {
        var prefixParts: [String] = []

        if let kind = localizedKindDescription(for: result), !kind.isEmpty {
            prefixParts.append(kind)
        }
        if !result.isDir {
            prefixParts.append(SearchResultsViewController.formatCompactFileSize(result.size))
        }
        if result.modified > 0 {
            prefixParts.append(Self.dateFormatter.string(from: Date(timeIntervalSince1970: TimeInterval(result.modified))))
        }

        let prefixText = prefixParts.joined(separator: " · ")
        let parent = (result.path as NSString).deletingLastPathComponent
        var line = prefixText
        var shiftedParentRanges: [(start: Int, end: Int)] = []

        if !parent.isEmpty {
            let separator = line.isEmpty ? "" : " · "
            let locationOffsetBytes = line.utf8.count + separator.utf8.count
            if !result.parentMatchPositions.isEmpty {
                let abbreviated = abbreviateHomePrefix(parent)
                line += separator + abbreviated.display
                shiftedParentRanges = result.parentMatchPositions.compactMap { range in
                    guard let mapped = abbreviated.displayRange(for: range) else { return nil }
                    return (mapped.start + locationOffsetBytes, mapped.end + locationOffsetBytes)
                }
            } else {
                let folderName: String
                if parent == NSHomeDirectory() {
                    folderName = "~"
                } else if parent == "/" {
                    folderName = "/"
                } else {
                    folderName = (parent as NSString).lastPathComponent
                }
                if !folderName.isEmpty {
                    line += separator + folderName
                }
            }
        }

        return (line, shiftedParentRanges)
    }

    private static func volumeNameFromVolumesPath(_ path: String) -> String? {
        guard path.hasPrefix("/Volumes/") else { return nil }
        let rest = path.dropFirst("/Volumes/".count)
        guard !rest.isEmpty else { return nil }
        let name = rest.split(separator: "/", maxSplits: 1, omittingEmptySubsequences: true).first
        return name.map(String.init)
    }

    private func localizedKindDescription(for result: FfiSearchResult) -> String? {
        let isBundleDir = result.isDir
            && (SearchResultsViewController.needsCustomBundleIcon(path: result.path)
                || SearchResultsViewController.isPackageBundle(path: result.path))
        if result.isDir && !isBundleDir {
            let key = "__dir__" as NSString
            if let cached = Self.kindDescriptionCache.object(forKey: key) { return cached as String }
            let desc = UTType.folder.localizedDescription ?? ""
            Self.kindDescriptionCache.setObject(desc as NSString, forKey: key)
            return desc
        }

        let ext = !result.extension.isEmpty
            ? result.extension.lowercased()
            : (result.path as NSString).pathExtension.lowercased()
        let key = (isBundleDir ? "__pkg_\(ext)" : "__ext_\(ext)") as NSString
        if let cached = Self.kindDescriptionCache.object(forKey: key) { return cached as String }
        let utType = SearchResultsViewController.resolvedUTType(forExtension: ext, isBundleDir: isBundleDir)
        let desc = utType.localizedDescription ?? ""
        Self.kindDescriptionCache.setObject(desc as NSString, forKey: key)
        return desc
    }

    private func setupViews() {
        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.imageScaling = .scaleProportionallyUpOrDown
        addSubview(iconView)
        self.imageView = iconView

        configureLabel(nameLabel, font: Self.nameFont, lineBreakMode: .byTruncatingTail)
        configureLabel(pathLabel, font: Self.pathFont, lineBreakMode: .byTruncatingTail)
        nameLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        pathLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        let textContainer = NSView()
        textContainer.translatesAutoresizingMaskIntoConstraints = false
        textContainer.addSubview(nameLabel)
        textContainer.addSubview(pathLabel)
        addSubview(textContainer)
        self.textField = nameLabel

        volumeBadgeView.translatesAutoresizingMaskIntoConstraints = false
        volumeBadgeView.wantsLayer = true
        volumeBadgeView.layer?.cornerRadius = SonomaStyle.Radius.button
        volumeBadgeView.layer?.cornerCurve = .continuous
        volumeBadgeView.isHidden = true
        volumeBadgeView.setContentHuggingPriority(.required, for: .horizontal)
        volumeBadgeView.setContentCompressionResistancePriority(.defaultHigh, for: .horizontal)

        volumeBadgeIconView.translatesAutoresizingMaskIntoConstraints = false
        volumeBadgeIconView.imageScaling = .scaleProportionallyDown
        volumeBadgeIconView.setContentHuggingPriority(.required, for: .horizontal)
        volumeBadgeIconView.setContentCompressionResistancePriority(.required, for: .horizontal)

        configureLabel(volumeBadgeLabel, font: Self.badgeFont, lineBreakMode: .byTruncatingTail)
        volumeBadgeLabel.setContentHuggingPriority(.required, for: .horizontal)
        volumeBadgeLabel.setContentCompressionResistancePriority(.defaultHigh, for: .horizontal)

        volumeBadgeView.addSubview(volumeBadgeIconView)
        volumeBadgeView.addSubview(volumeBadgeLabel)
        addSubview(volumeBadgeView)

        let trailingToCell = textContainer.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -20)
        let trailingToBadge = textContainer.trailingAnchor.constraint(equalTo: volumeBadgeView.leadingAnchor, constant: -10)
        trailingToBadge.isActive = false
        textContainerTrailingToCell = trailingToCell
        textContainerTrailingToBadge = trailingToBadge

        NSLayoutConstraint.activate([
            iconView.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 20),
            iconView.centerYAnchor.constraint(equalTo: centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 32),
            iconView.heightAnchor.constraint(equalToConstant: 32),

            textContainer.leadingAnchor.constraint(equalTo: iconView.trailingAnchor, constant: 12),
            trailingToCell,
            textContainer.centerYAnchor.constraint(equalTo: centerYAnchor),

            nameLabel.topAnchor.constraint(equalTo: textContainer.topAnchor),
            nameLabel.leadingAnchor.constraint(equalTo: textContainer.leadingAnchor),
            nameLabel.trailingAnchor.constraint(equalTo: textContainer.trailingAnchor),

            pathLabel.topAnchor.constraint(equalTo: nameLabel.bottomAnchor, constant: 2),
            pathLabel.leadingAnchor.constraint(equalTo: textContainer.leadingAnchor),
            pathLabel.trailingAnchor.constraint(equalTo: textContainer.trailingAnchor),
            pathLabel.bottomAnchor.constraint(equalTo: textContainer.bottomAnchor),

            volumeBadgeView.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -18),
            volumeBadgeView.centerYAnchor.constraint(equalTo: centerYAnchor),
            volumeBadgeView.heightAnchor.constraint(equalToConstant: 22),
            volumeBadgeView.widthAnchor.constraint(lessThanOrEqualToConstant: 165),

            volumeBadgeIconView.leadingAnchor.constraint(equalTo: volumeBadgeView.leadingAnchor, constant: 7),
            volumeBadgeIconView.centerYAnchor.constraint(equalTo: volumeBadgeView.centerYAnchor),
            volumeBadgeIconView.widthAnchor.constraint(equalToConstant: 12),
            volumeBadgeIconView.heightAnchor.constraint(equalToConstant: 12),

            volumeBadgeLabel.leadingAnchor.constraint(equalTo: volumeBadgeIconView.trailingAnchor, constant: 4),
            volumeBadgeLabel.trailingAnchor.constraint(equalTo: volumeBadgeView.trailingAnchor, constant: -7),
            volumeBadgeLabel.centerYAnchor.constraint(equalTo: volumeBadgeView.centerYAnchor),
        ])
    }

    private func configureLabel(_ label: NSTextField, font: NSFont, lineBreakMode: NSLineBreakMode) {
        label.translatesAutoresizingMaskIntoConstraints = false
        label.font = font
        label.lineBreakMode = lineBreakMode
        label.maximumNumberOfLines = 1
        label.cell?.wraps = false
        label.cell?.isScrollable = false
        label.isEditable = false
        label.isBezeled = false
        label.drawsBackground = false
    }

    private func renderText() {
        let emphasized = isRowSelected && (isRowEmphasized || backgroundStyle == .emphasized)

        let nameBaseColor: NSColor
        let pathBaseColor: NSColor
        if emphasized {
            nameBaseColor = SonomaStyle.selectionTextColor(emphasized: true)
            pathBaseColor = SonomaStyle.secondarySelectionTextColor(emphasized: true)
        } else if isRowSelected {
            nameBaseColor = SonomaStyle.selectionTextColor(emphasized: false)
            pathBaseColor = SonomaStyle.secondarySelectionTextColor(emphasized: false)
        } else if isOfflineItem {
            nameBaseColor = .secondaryLabelColor
            pathBaseColor = .secondaryLabelColor
        } else {
            nameBaseColor = .labelColor
            pathBaseColor = .secondaryLabelColor
        }
        let badgeBackgroundColor: NSColor = emphasized
            ? NSColor.alternateSelectedControlTextColor.withAlphaComponent(0.18)
            : SonomaStyle.hoverFill
        let badgeForegroundColor: NSColor = emphasized
            ? SonomaStyle.secondarySelectionTextColor(emphasized: true)
            : .secondaryLabelColor

        effectiveAppearance.performAsCurrentDrawingAppearance {
            volumeBadgeView.layer?.backgroundColor = badgeBackgroundColor.cgColor
        }
        volumeBadgeIconView.contentTintColor = badgeForegroundColor
        volumeBadgeLabel.textColor = badgeForegroundColor

        let titleStyle = SearchResultTitleFormatter.RenderStyle(
            primaryFont: Self.nameFont,
            primaryBoldFont: Self.nameBoldFont,
            primaryColor: nameBaseColor,
            secondaryFont: Self.secondaryNameFont,
            secondaryBoldFont: Self.secondaryNameBoldFont,
            secondaryColor: pathBaseColor,
            paragraphStyle: Self.tailTruncateStyle
        )
        SearchResultTitleFormatter.apply(to: nameLabel, title: resolvedTitle, style: titleStyle)

        let pathStyle = SearchResultTitleFormatter.RenderStyle(
            primaryFont: Self.pathFont,
            primaryBoldFont: Self.pathBoldFont,
            primaryColor: pathBaseColor,
            secondaryFont: Self.pathFont,
            secondaryBoldFont: Self.pathBoldFont,
            secondaryColor: pathBaseColor,
            paragraphStyle: Self.tailTruncateStyle
        )
        SearchResultTitleFormatter.apply(to: pathLabel, title: resolvedPathTitle, style: pathStyle)
    }
}
