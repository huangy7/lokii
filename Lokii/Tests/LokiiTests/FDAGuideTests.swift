import Cocoa
import SwiftUI
import XCTest
@testable import LokiiAppLib

final class FDAGuideTests: XCTestCase {
    override func setUp() {
        super.setUp()
        _ = NSApplication.shared
        FDAGuideWindowController.closeIfOpen()
    }

    override func tearDown() {
        FDAGuideWindowController.closeIfOpen()
        super.tearDown()
    }

    func testWindowConfigurationDisablesBackgroundDragAndStaysFloating() throws {
        let controller = FDAGuideWindowController()
        FDAGuideWindowController.current = controller
        let window = try XCTUnwrap(controller.window)

        XCTAssertFalse(window.isMovableByWindowBackground, "必须禁用背景拖窗以防止 macOS 13–15 抢先劫持图标拖拽")
        XCTAssertTrue(window.isMovable, "顶部透明标题栏仍应允许拖动窗口")
        XCTAssertEqual(window.level, .floating)
        XCTAssertTrue(window.styleMask.contains([.titled, .closable, .fullSizeContentView]))
        XCTAssertTrue(window.titlebarAppearsTransparent)

        controller.close()
        XCTAssertNil(FDAGuideWindowController.current)
    }

    func testDraggableIconViewAppKitEventFlagsAndSessionReset() throws {
        let appURL = URL(fileURLWithPath: "/Applications/Lokii.app")
        let view = DraggableIconNSView(appURL: appURL, size: 54)
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 200),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.contentView?.addSubview(view)

        let downEvent = try XCTUnwrap(NSEvent.mouseEvent(
            with: .leftMouseDown,
            location: NSPoint(x: 20, y: 20),
            modifierFlags: [],
            timestamp: 0,
            windowNumber: window.windowNumber,
            context: nil,
            eventNumber: 1,
            clickCount: 1,
            pressure: 1.0
        ))
        let upEvent = try XCTUnwrap(NSEvent.mouseEvent(
            with: .leftMouseUp,
            location: NSPoint(x: 20, y: 20),
            modifierFlags: [],
            timestamp: 0.05,
            windowNumber: window.windowNumber,
            context: nil,
            eventNumber: 2,
            clickCount: 1,
            pressure: 0.0
        ))

        XCTAssertFalse(view.mouseDownCanMoveWindow)
        XCTAssertTrue(view.acceptsFirstMouse(for: nil))
        XCTAssertTrue(view.acceptsFirstMouse(for: downEvent))
        XCTAssertTrue(view.shouldDelayWindowOrdering(for: downEvent))

        XCTAssertFalse(view.hasActiveDragTracking)
        view.mouseDown(with: downEvent)
        XCTAssertTrue(view.hasActiveDragTracking)
        view.mouseUp(with: upEvent)
        XCTAssertFalse(view.hasActiveDragTracking)

        view.mouseDown(with: downEvent)
        XCTAssertTrue(view.hasActiveDragTracking)
        view.resetDragTracking()
        XCTAssertFalse(view.hasActiveDragTracking)

        let source = try TestFixture.readRepoFile("Lokii/Lokii/Components/FDAGuideView.swift")
        XCTAssertTrue(
            source.contains("func draggingSession(_ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation)"),
            "必须实现 draggingSession(_:endedAt:operation:) 以在拖拽结束后复位内部追踪状态"
        )
        XCTAssertTrue(source.contains("NSApp.preventWindowOrdering()"))
    }

    func testDraggableIconLayoutBelowTitlebarAndCoversBadge() throws {
        let controller = FDAGuideWindowController()
        let window = try XCTUnwrap(controller.window)
        let contentView = try XCTUnwrap(window.contentView)
        window.layoutIfNeeded()
        contentView.layoutSubtreeIfNeeded()

        let hostingView = try XCTUnwrap(contentView as? NSHostingView<FDAGuideView>)
        XCTAssertTrue(hostingView.sizingOptions.isEmpty, "必须禁用 sizingOptions，避免安全区撑高窗口导致底部出现多余空白")

        let contentRectSize = window.contentRect(forFrameRect: window.frame).size
        XCTAssertEqual(contentRectSize.width, FDAGuideWindowController.contentSize.width, accuracy: 0.5)
        XCTAssertEqual(contentRectSize.height, FDAGuideWindowController.contentSize.height, accuracy: 0.5)
        XCTAssertEqual(contentView.frame.size.width, FDAGuideWindowController.contentSize.width, accuracy: 0.5)
        XCTAssertEqual(contentView.frame.size.height, FDAGuideWindowController.contentSize.height, accuracy: 0.5)

        let dragView = try XCTUnwrap(findDraggableIconView(in: contentView), "窗口视图树中未找到 DraggableIconNSView")
        XCTAssertGreaterThanOrEqual(dragView.bounds.width, 54)
        XCTAssertGreaterThan(dragView.bounds.height, 54, "拖拽热区应同时覆盖 54x54 图标与下方胶囊徽章")

        let dragRectInWindow = dragView.convert(dragView.bounds, to: nil)
        XCTAssertLessThanOrEqual(
            dragRectInWindow.maxY,
            window.contentLayoutRect.maxY,
            "拖拽热区必须严格位于系统标题栏区域下方（dragRect=\(dragRectInWindow), layoutRect=\(window.contentLayoutRect)）"
        )
        XCTAssertGreaterThanOrEqual(dragRectInWindow.minY, 0)

        let iconCenter = NSPoint(x: dragRectInWindow.midX, y: dragRectInWindow.maxY - 27)
        let badgeCenter = NSPoint(x: dragRectInWindow.midX, y: dragRectInWindow.minY + 6)
        let titlebarPoint = NSPoint(x: dragRectInWindow.midX, y: window.contentLayoutRect.maxY + 10)

        XCTAssertTrue(contentView.hitTest(iconCenter) === dragView, "图标中心命中目标应为 DraggableIconNSView")
        XCTAssertTrue(contentView.hitTest(badgeCenter) === dragView, "胶囊徽章命中目标应为 DraggableIconNSView")
        XCTAssertFalse(contentView.hitTest(titlebarPoint) === dragView, "标题栏区域不得被 DraggableIconNSView 遮挡")

        let bottomView = try XCTUnwrap(
            findLowestControlView(in: contentView),
            "窗口视图树中未找到底部操作控件: \(describeHierarchy(in: contentView))"
        )
        let bottomControlRect = bottomView.convert(bottomView.bounds, to: nil)
        XCTAssertGreaterThanOrEqual(bottomControlRect.minY, 8, "底部操作栏不应贴边裁切（rect=\(bottomControlRect)）")
        XCTAssertLessThanOrEqual(bottomControlRect.minY, 28, "底部操作栏应贴近窗口底边，不得出现标题栏高度的多余留白（rect=\(bottomControlRect)）")
    }

    func testPasteboardWriterProvidesFileURLAndFilenames() {
        let appURL = URL(fileURLWithPath: "/Applications/Lokii.app")
        let writer = AppBundlePasteboardWriter(url: appURL)
        let pb = NSPasteboard.withUniqueName()
        let types = writer.writableTypes(for: pb)

        XCTAssertTrue(types.contains(.fileURL))
        XCTAssertTrue(types.contains(NSPasteboard.PasteboardType("NSFilenamesPboardType")))
        XCTAssertEqual(writer.pasteboardPropertyList(forType: .fileURL) as? String, appURL.absoluteString)
        XCTAssertEqual(
            writer.pasteboardPropertyList(forType: NSPasteboard.PasteboardType("NSFilenamesPboardType")) as? [String],
            [appURL.path]
        )
    }

    private func findDraggableIconView(in view: NSView) -> DraggableIconNSView? {
        if let match = view as? DraggableIconNSView {
            return match
        }
        for subview in view.subviews {
            if let found = findDraggableIconView(in: subview) {
                return found
            }
        }
        return nil
    }

    /// SwiftUI 在新版 macOS 上会直接绘制原生控件并仅暴露焦点环视图或 NSButton，
    /// 取最靠底部的交互控件用于校验底部留白，避免强依赖内部私有视图类名。
    private func findLowestControlView(in view: NSView) -> NSView? {
        var candidates: [NSView] = []
        collectControlCandidates(in: view, into: &candidates)
        return candidates.min { lhs, rhs in
            lhs.convert(lhs.bounds, to: nil).minY < rhs.convert(rhs.bounds, to: nil).minY
        }
    }

    private func collectControlCandidates(in view: NSView, into out: inout [NSView]) {
        if view is NSButton || String(describing: type(of: view)).contains("FocusRingView") {
            out.append(view)
        }
        for subview in view.subviews {
            collectControlCandidates(in: subview, into: &out)
        }
    }

    private func describeHierarchy(in view: NSView, depth: Int = 0) -> String {
        let indent = String(repeating: " ", count: depth * 2)
        let title = (view as? NSButton)?.title ?? ""
        let axLabel = view.accessibilityLabel() ?? ""
        let rect = view.convert(view.bounds, to: nil)
        var line = "\(indent)\(type(of: view)) rect=\(rect) title=\(title) ax=\(axLabel)"
        for sub in view.subviews {
            line += "\n" + describeHierarchy(in: sub, depth: depth + 1)
        }
        return line
    }
}
