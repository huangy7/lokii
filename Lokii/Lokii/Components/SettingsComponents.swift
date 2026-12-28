import SwiftUI

// MARK: - Sidebar Models & Icons
struct SidebarItem: Identifiable, Hashable {
    let id: String
    let title: String
    let icon: String
    var iconColor: Color = .accentColor
    var hasBadge: Bool = false
}

struct SidebarItemIcon: View {
    let item: SidebarItem

    var body: some View {
        Image(systemName: item.icon)
            .font(.system(size: 11, weight: .semibold))
            .foregroundStyle(.white)
            .frame(width: 20, height: 20)
            .background(item.iconColor)
            .clipShape(RoundedRectangle(cornerRadius: 5, style: .continuous))
    }
}

// MARK: - Native Sidebar List
struct SidebarList: View {
    let items: [SidebarItem]
    @Binding var selection: String?

    var body: some View {
        List(selection: $selection) {
            ForEach(items) { item in
                Label {
                    Text(item.title)
                        .lineLimit(1)
                } icon: {
                    SidebarItemIcon(item: item)
                }
                .badge(item.hasBadge ? 1 : 0)
                .tag(item.id)
            }
        }
        .listStyle(.sidebar)
        .navigationSplitViewColumnWidth(min: 140, ideal: 156, max: 176)
    }
}

// MARK: - Native Grouped Form Helpers

/// 原生分组表单 Section 标题视图，支持左侧标题、可选副标题说明与右侧操作控件
struct SettingsSectionHeader<Trailing: View>: View {
    let title: String
    let description: String?
    let trailing: Trailing

    init(
        _ title: String,
        description: String? = nil,
        @ViewBuilder trailing: () -> Trailing
    ) {
        self.title = title
        self.description = description
        self.trailing = trailing()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline) {
                Text(title)
                Spacer()
                trailing
            }
            if let description, !description.isEmpty {
                // Section header 在分组表单中默认继承粗体，副标题显式恢复常规字重与次级前景色
                Text(description)
                    .font(.system(size: 11))
                    .fontWeight(.regular)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

extension SettingsSectionHeader where Trailing == EmptyView {
    init(_ title: String, description: String? = nil) {
        self.init(title, description: description, trailing: { EmptyView() })
    }
}

/// 原生分组表单行标签，承载主标题、可选一行说明与可选的详细说明气泡。
/// 详细机制说明放进气泡，避免长段文字撑高表单行、挤压同组其他设置。
struct SettingsRowLabel: View {
    let title: String
    let description: String?
    let tip: String?

    init(_ title: String, description: String? = nil, tip: String? = nil) {
        self.title = title
        self.description = description
        self.tip = tip
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 4) {
                Text(title)
                if let tip, !tip.isEmpty {
                    SettingsInfoTip(text: tip)
                }
            }
            if let description, !description.isEmpty {
                Text(description)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

/// 点击展开的说明气泡：悬停提示（help）需要停留且无法选中复制，详细说明用点击弹出的气泡更可靠。
struct SettingsInfoTip: View {
    let text: String
    @State private var isPresented = false

    var body: some View {
        Button {
            isPresented.toggle()
        } label: {
            Image(systemName: "info.circle")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
        }
        .buttonStyle(.borderless)
        .accessibilityLabel(text)
        .popover(isPresented: $isPresented, arrowEdge: .bottom) {
            Text(text)
                .font(.system(size: 12))
                .fixedSize(horizontal: false, vertical: true)
                .frame(width: 280, alignment: .leading)
                .padding(12)
        }
    }
}

/// 原生分组表单开关行
///
/// 通过 LabeledContent 将 .controlSize(.small) 精确限定在右侧 Toggle 控件本身，
/// 避免连带缩小左侧标题与说明文字字号，同时确保在 NSHostingController 托管下与系统设置开关尺码一致。
struct SettingsToggleRow: View {
    let title: String
    let description: String?
    let tip: String?
    @Binding var isOn: Bool

    init(_ title: String, description: String? = nil, tip: String? = nil, isOn: Binding<Bool>) {
        self.title = title
        self.description = description
        self.tip = tip
        self._isOn = isOn
    }

    var body: some View {
        // 使用 HStack(.center) 避免 LabeledContent 在左侧多行说明下按首行基线对齐导致开关偏上
        HStack(alignment: .center, spacing: 14) {
            SettingsRowLabel(title, description: description, tip: tip)
            Spacer(minLength: 12)
            Toggle("", isOn: $isOn)
                .toggleStyle(.switch)
                .labelsHidden()
                .accessibilityLabel(title)
        }
    }
}

// MARK: - FlowLayout (Wrapping HStack)
struct FlowLayout: Layout {
    var spacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxWidth = proposal.width ?? .infinity
        var currentX: CGFloat = 0
        var currentY: CGFloat = 0
        var lineHeight: CGFloat = 0
        var usedWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX + size.width > maxWidth && currentX > 0 {
                usedWidth = max(usedWidth, currentX - spacing)
                currentX = 0
                currentY += lineHeight + spacing
                lineHeight = 0
            }
            lineHeight = max(lineHeight, size.height)
            currentX += size.width + spacing
        }
        if currentX > 0 {
            usedWidth = max(usedWidth, currentX - spacing)
        }

        // 当父容器未提供有限宽度建议时返回实际内容宽度，避免在分组表单测量阶段返回 .infinity
        let resolvedWidth = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? usedWidth
        return CGSize(width: resolvedWidth, height: currentY + lineHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var rows: [[(subview: LayoutSubview, size: CGSize)]] = []
        var currentRow: [(subview: LayoutSubview, size: CGSize)] = []
        var currentWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentWidth + size.width > bounds.width && !currentRow.isEmpty {
                rows.append(currentRow)
                currentRow = []
                currentWidth = 0
            }
            currentRow.append((subview, size))
            currentWidth += size.width + spacing
        }
        if !currentRow.isEmpty {
            rows.append(currentRow)
        }

        var currentY = bounds.minY
        for row in rows {
            let rowHeight = row.map(\.size.height).max() ?? 0
            var currentX = bounds.minX
            for item in row {
                let yOffset = (rowHeight - item.size.height) / 2
                item.subview.place(
                    at: CGPoint(x: currentX, y: currentY + yOffset),
                    proposal: ProposedViewSize(item.size)
                )
                currentX += item.size.width + spacing
            }
            currentY += rowHeight + spacing
        }
    }
}

// MARK: - Tag Chip View
struct PillTagView: View {
    let title: String
    var isHighlighted: Bool = false
    let onRemove: () -> Void

    @State private var isHovered = false

    var body: some View {
        HStack(spacing: 4) {
            Text(title)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(isHighlighted ? Color.accentColor : Color.primary)
                .lineLimit(1)
            
            Button(action: onRemove) {
                Image(systemName: "xmark")
                    .font(.system(size: 9, weight: .bold))
                    .foregroundStyle(isHovered ? Color.red : Color.secondary)
            }
            .buttonStyle(.plain)
            .help(L("prefs.action.remove"))
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(
            isHighlighted
                ? Color.accentColor.opacity(0.14)
                : Color.primary.opacity(isHovered ? 0.08 : 0.04)
        )
        .clipShape(Capsule())
        .overlay(
            Capsule()
                .strokeBorder(
                    isHighlighted
                        ? Color.accentColor.opacity(0.65)
                        : (isHovered ? Color.primary.opacity(0.18) : Color.primary.opacity(0.08)),
                    lineWidth: isHighlighted ? 1.25 : 1
                )
        )
        .onHover { hovering in
            isHovered = hovering
        }
    }
}

// MARK: - Add Tag Chip Button
struct AddPillButton: View {
    let title: String
    let action: () -> Void

    @State private var isHovered = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 3) {
                Image(systemName: "plus")
                    .font(.system(size: 9, weight: .semibold))
                Text(title)
                    .font(.system(size: 11, weight: .medium))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(isHovered ? Color.accentColor.opacity(0.12) : Color.accentColor.opacity(0.06))
            .foregroundStyle(Color.accentColor)
            .clipShape(Capsule())
            .overlay(
                Capsule()
                    .strokeBorder(Color.accentColor.opacity(0.35), style: StrokeStyle(lineWidth: 1, dash: [3, 3]))
            )
        }
        .buttonStyle(.plain)
        .onHover { hovering in
            isHovered = hovering
        }
    }
}
