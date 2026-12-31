import AppKit
import Combine
import Quartz
import UniformTypeIdentifiers


/// 降低透明度无障碍模式下的不透明底衬视图，确保禁用半透明效果时文字对比度稳定可读
final class FloatingBarReduceTransparencyBackingView: NSView {
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        withEffectiveDrawingAppearance { _ in
            if NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency {
                layer.backgroundColor = NSColor.windowBackgroundColor.cgColor
            } else {
                layer.backgroundColor = NSColor.clear.cgColor
            }
        }
    }
}

/// 兼容旧版系统的半透明镜面高光与细线玻璃描边覆盖层，完全透传鼠标命中事件
final class FloatingBarSpecularRimView: NSView {
    var cornerRadius: CGFloat = FloatingSearchBarLayout.collapsedCornerRadius {
        didSet {
            if oldValue != cornerRadius {
                needsDisplay = true
            }
        }
    }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        super.updateLayer()
        guard let layer else { return }
        layer.cornerCurve = .continuous
        layer.cornerRadius = cornerRadius
        layer.borderWidth = 1.0
        withEffectiveDrawingAppearance { tone in
            layer.backgroundColor = NSColor.clear.cgColor
            layer.borderColor = AppearanceTokens.specularRimBorderColor(tone: tone).cgColor
        }
    }
}

/// 悬浮搜索条专属列表视图：支持无遮挡空格快速查看、首次点击即选中与无直角框右键菜单弹出
final class FloatingResultsTableView: NSTableView {
    var onQuickLookSpace: (() -> Void)?
    var rowContextMenu: NSMenu?

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 { // Escape
            window?.cancelOperation(nil)
            return
        }
        if event.keyCode == 49 { // Space
            onQuickLookSpace?()
            return
        }
        super.keyDown(with: event)
    }

    override func mouseDown(with event: NSEvent) {
        if event.modifierFlags.contains(.control) {
            rightMouseDown(with: event)
            return
        }
        super.mouseDown(with: event)
    }

    override func rightMouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        let row = self.row(at: point)
        guard row >= 0, row < numberOfRows, let menu = rowContextMenu else { return }
        if !selectedRowIndexes.contains(row) {
            selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        }
        // 直接调用 NSMenu.popUpContextMenu，避免 NSTableView 原生右键流程在胶囊选区外叠加直角蓝色高亮框
        NSMenu.popUpContextMenu(menu, with: event, for: self)
    }
}

/// 按当前字体行高精确垂直居中文本绘制与字段编辑器的搜索框单元格，消除无边框模式下偏顶绘制导致的静态/聚焦跳动。
final class VerticallyCenteredSearchFieldCell: NSSearchFieldCell {
    override func searchTextRect(forBounds rect: NSRect) -> NSRect {
        var textRect = super.searchTextRect(forBounds: rect)
        let contentHeight = min(cellSize(forBounds: rect).height, rect.height)
        let deltaY = floor((textRect.height - contentHeight) * 0.5)
        if deltaY > 0 {
            textRect.origin.y += deltaY
            textRect.size.height = contentHeight
        }
        return textRect
    }

    override func edit(
        withFrame rect: NSRect,
        in controlView: NSView,
        editor textObj: NSText,
        delegate: Any?,
        event: NSEvent?
    ) {
        super.edit(
            withFrame: searchTextRect(forBounds: rect),
            in: controlView,
            editor: textObj,
            delegate: delegate,
            event: event
        )
    }

    override func select(
        withFrame rect: NSRect,
        in controlView: NSView,
        editor textObj: NSText,
        delegate: Any?,
        start selStart: Int,
        length selLength: Int
    ) {
        super.select(
            withFrame: searchTextRect(forBounds: rect),
            in: controlView,
            editor: textObj,
            delegate: delegate,
            start: selStart,
            length: selLength
        )
    }
}

/// 自初始化起绑定 `VerticallyCenteredSearchFieldCell` 的无边框悬浮搜索输入框。
final class VerticallyCenteredSearchField: NSSearchField {
    override class var cellClass: AnyClass? {
        get { VerticallyCenteredSearchFieldCell.self }
        set {}
    }
}

