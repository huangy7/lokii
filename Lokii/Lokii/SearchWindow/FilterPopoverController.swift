import AppKit
import SwiftUI

// MARK: - 过滤浮层视图宿主状态模型

/// 桥接 SwiftUI 声明式状态与 AppKit 控制器生命周期的独立状态容器
private final class FilterPopoverViewModel: ObservableObject {
    @Published var state: FilterState = FilterState()
}

/// SwiftUI 包装视图，统一双向绑定并分发条件变更与完成关闭事件
private struct FilterPopoverContainerView: View {
    @ObservedObject var viewModel: FilterPopoverViewModel
    var onStateChanged: ((FilterState) -> Void)?
    var onDismiss: (() -> Void)?

    var body: some View {
        FilterPopoverView(
            state: $viewModel.state,
            onStateChanged: onStateChanged,
            onDismiss: onDismiss
        )
    }
}

// MARK: - 过滤气泡浮层控制器

/// 负责 AppKit NSPopover 容器生命周期管理与焦点归还，过滤语法双向同步统一交由 `SearchInputController`。
public final class FilterPopoverController: NSObject, NSPopoverDelegate, SearchFilterPresentation {
    private let popover = NSPopover()
    private var isPopoverConfigured = false
    private let viewModel = FilterPopoverViewModel()
    private weak var searchField: NSSearchField?

    /// 浮层内部过滤条件被用户编辑时触发，交由 `SearchInputController` 执行 IME 安全的单次语法回写。
    public var onFilterStateEdited: ((FilterState) -> Void)?

    /// 浮层是否处于展示状态
    public var isShown: Bool {
        popover.isShown
    }

    var isPresented: Bool {
        popover.isShown
    }

    var currentFilterState: FilterState {
        viewModel.state
    }

    var isEditingInternalTextField: Bool {
        popover.contentViewController?.view.window?.firstResponder is NSTextView
    }

    var dismissesBeforeRecentDropdown: Bool { true }
    var dismissesOnWindowHide: Bool { true }

    /// 浮层动画开关（默认开启，支持无障碍减少动态效果或自动化测试）
    public var animates: Bool {
        get { popover.animates }
        set { popover.animates = newValue }
    }

    /// 当前激活的过滤状态快照
    public var currentState: FilterState {
        viewModel.state
    }

    public init(animates: Bool = true) {
        super.init()
        popover.behavior = .transient
        popover.animates = animates
        popover.delegate = self
    }

    // MARK: - 浮层装配与事件委托

    /// 延迟创建 SwiftUI 宿主视图与测量拟合尺寸，避免冷启动构造主窗口时同步触发 SwiftUI 布局树初始化。
    private func ensurePopoverConfigured() {
        guard !isPopoverConfigured else { return }
        isPopoverConfigured = true

        let containerView = FilterPopoverContainerView(
            viewModel: viewModel,
            onStateChanged: { [weak self] newState in
                guard let self else { return }
                self.viewModel.state = newState
                DispatchQueue.main.async { [weak self] in
                    self?.updatePopoverContentSize()
                }
                self.onFilterStateEdited?(newState)
            },
            onDismiss: { [weak self] in
                self?.close()
            }
        )

        let hostingController = NSHostingController(rootView: containerView)
        if #available(macOS 13.0, *) {
            hostingController.sizingOptions = [.preferredContentSize]
        }
        popover.contentViewController = hostingController
    }

    /// 预测量 SwiftUI 宿主视图的真实拟合尺寸并同步至 NSPopover.contentSize。
    /// 原因：AppKit NSPopover 在首次弹出计算屏幕坐标时依赖预设的 contentSize 确定窗口底边原点（origin.y = anchorBottomY - windowHeight）；
    /// 若未提前写入真实尺寸，NSHostingController 挂载后高度膨胀会导致浮层保持底边不变而向上顶穿工具栏。
    private func updatePopoverContentSize() {
        guard let hostingView = popover.contentViewController?.view else { return }
        hostingView.layoutSubtreeIfNeeded()
        let fitting = hostingView.fittingSize
        if fitting.width > 0 && fitting.height > 0 {
            popover.contentSize = fitting
        }
    }

    // MARK: - 公共联动接口

    /// 绑定关闭浮层后用于恢复焦点的目标搜索框。
    public func attachFocusRestoreTarget(_ searchField: NSSearchField) {
        self.searchField = searchField
    }

    /// 更新浮层展示的过滤状态，不触发回写回调。
    public func updateDisplayedFilterState(_ state: FilterState) {
        if viewModel.state != state {
            viewModel.state = state
        }
    }

    /// 弹出气泡浮层；若传入初始状态则先回填视图模型再测量拟合尺寸。
    public func show(relativeTo view: NSView, initialState: FilterState? = nil) {
        guard view.window != nil else { return }
        ensurePopoverConfigured()
        if let initialState {
            updateDisplayedFilterState(initialState)
        }
        updatePopoverContentSize()
        view.window?.contentView?.layoutSubtreeIfNeeded()
        view.superview?.layoutSubtreeIfNeeded()
        let anchorRect = view.bounds.isEmpty ? NSRect(x: 0, y: 0, width: 38, height: 22) : view.bounds
        popover.show(relativeTo: anchorRect, of: view, preferredEdge: .maxY)
    }

    /// 关闭气泡浮层并归还第一响应者焦点至主搜索框
    public func close() {
        popover.performClose(nil)
        if popover.isShown {
            popover.close()
        }
        restoreSearchFieldFocus()
    }

    /// NSPopoverDelegate 代理回调：浮层彻底收起后交接焦点，确保键盘交互链路连续
    public func popoverDidClose(_ notification: Notification) {
        restoreSearchFieldFocus()
    }

    /// 恢复搜索输入框的第一响应者焦点并将光标置于末尾，保障全键盘交互不丢光标
    private func restoreSearchFieldFocus() {
        guard let field = searchField else { return }
        field.window?.makeFirstResponder(field)
        if let editor = field.currentEditor() as? NSTextView {
            PillLayoutManager.ensureInstalled(on: editor)
            let length = (field.stringValue as NSString).length
            let selection = NSRange(location: length, length: 0)
            editor.selectedRange = selection
            editor.scrollRangeToVisible(selection)
        }
    }

    /// 切换气泡浮层的显隐状态
    public func toggle(relativeTo view: NSView, initialState: FilterState? = nil) {
        if popover.isShown {
            close()
        } else {
            show(relativeTo: view, initialState: initialState)
        }
    }

    func toggleFilterPresentation(relativeTo anchorView: NSView, initialState: FilterState) {
        toggle(relativeTo: anchorView, initialState: initialState)
    }

    func closeFilterPresentation() {
        close()
    }
}
