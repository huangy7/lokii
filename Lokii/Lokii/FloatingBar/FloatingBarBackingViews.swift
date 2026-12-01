import AppKit
import Combine
import Quartz
import UniformTypeIdentifiers


/// 降低透明度无障碍模式下的不透明底衬视图，确保禁用半透明效果时文字对比度稳定可读
final class FloatingBarReduceTransparencyBackingView: NSView {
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
        layer.masksToBounds = true
        if NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency {
            layer.backgroundColor = NSColor.windowBackgroundColor.cgColor
        } else {
            layer.backgroundColor = NSColor.clear.cgColor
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
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        layer.cornerCurve = .continuous
        layer.cornerRadius = cornerRadius
        layer.borderWidth = 1.0
        layer.backgroundColor = NSColor.clear.cgColor
        layer.borderColor = (isDark
            ? NSColor.white.withAlphaComponent(0.20)
            : NSColor.white.withAlphaComponent(0.55)).cgColor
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

