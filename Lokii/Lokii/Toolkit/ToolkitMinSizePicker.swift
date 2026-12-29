import SwiftUI

/// 自定义最小体积输入框可选单位（二进制换算）。
enum ToolkitSizeUnit: String, CaseIterable, Identifiable {
    case kb
    case mb
    case gb

    var id: String { rawValue }

    var multiplier: UInt64 {
        switch self {
        case .kb:
            return 1_024
        case .mb:
            return 1_048_576
        case .gb:
            return 1_073_741_824
        }
    }

    var displayName: String {
        switch self {
        case .kb:
            return "KB"
        case .mb:
            return "MB"
        case .gb:
            return "GB"
        }
    }
}

/// 精简的三档常用最小文件体积阈值预设，并可配合自定义体积输入。
enum ToolkitMinSizePreset: UInt64, CaseIterable, Identifiable {
    case all = 0
    case hundredMB = 104_857_600
    case oneGB = 1_073_741_824

    var id: UInt64 { rawValue }
}

/// 最小文件体积阈值选择器：提供三档常用预设（全部 / ≥ 100 MB / ≥ 1 GB）及行内自定义 KB / MB / GB 输入。
struct ToolkitMinSizePicker: View {
    @Binding var minSizeBytes: UInt64
    let isDisabled: Bool
    var prefixLabel: String? = nil
    var useInlineStyle: Bool = false

    @State private var isPopoverPresented = false
    @State private var isHovered = false
    @State private var customSizeText = ""
    @State private var customUnit: ToolkitSizeUnit = .gb
    @State private var showInvalidHint = false
    @State private var localizationRevision = 0
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        let _ = localizationRevision

        Group {
            if useInlineStyle {
                Button {
                    isPopoverPresented.toggle()
                } label: {
                    HStack(spacing: 4) {
                        if let prefixLabel, !prefixLabel.isEmpty {
                            Text(prefixLabel)
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                                .fixedSize()
                        }

                        Text(LargeFilesViewModel.formattedThresholdLabel(bytes: minSizeBytes))
                            .font(.system(size: 12, weight: .medium).monospacedDigit())
                            .foregroundStyle(.primary)
                            .lineLimit(1)

                        Image(systemName: "chevron.down")
                            .font(.system(size: 9, weight: .semibold))
                            .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                    .background(
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .fill(isHovered ? AppearanceTokens.SwiftUISurface(colorScheme: colorScheme).controlHoverFill : .clear)
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .onHover { isHovered = $0 }
            } else {
                Button {
                    isPopoverPresented.toggle()
                } label: {
                    HStack(spacing: 5) {
                        Text(LargeFilesViewModel.formattedThresholdLabel(bytes: minSizeBytes))
                            .font(.system(size: 12).monospacedDigit())
                            .lineLimit(1)
                        Image(systemName: "chevron.down")
                            .font(.system(size: 9, weight: .semibold))
                            .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 3)
                }
                .buttonStyle(.bordered)
            }
        }
        .disabled(isDisabled)
        .popover(isPresented: $isPopoverPresented, arrowEdge: .bottom) {
            popoverContent
        }
        .onReceive(NotificationCenter.default.publisher(for: L10n.languageChangedNotification)) { _ in
            localizationRevision &+= 1
        }
    }

    private var popoverContent: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(spacing: 2) {
                ForEach(ToolkitMinSizePreset.allCases) { preset in
                    let isSelected = minSizeBytes == preset.rawValue
                    Button {
                        minSizeBytes = preset.rawValue
                        customSizeText = ""
                        showInvalidHint = false
                        isPopoverPresented = false
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "checkmark")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(Color.accentColor)
                                .opacity(isSelected ? 1 : 0)
                                .frame(width: 12)

                            Text(presetTitle(preset))
                                .font(.system(size: 12.5, weight: isSelected ? .semibold : .regular).monospacedDigit())
                                .foregroundStyle(.primary)

                            Spacer()
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .background(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .fill(isSelected ? Color.accentColor.opacity(0.10) : Color.clear)
                        )
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }

            Divider()

            VStack(alignment: .leading, spacing: 6) {
                Text(L("toolkit.minSize.customTitle"))
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)

                HStack(spacing: 6) {
                    TextField(L("toolkit.minSize.customPlaceholder"), text: $customSizeText)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 12).monospacedDigit())
                        .frame(width: 78)
                        .onSubmit {
                            applyCustomThreshold()
                        }

                    Picker("", selection: $customUnit) {
                        ForEach(ToolkitSizeUnit.allCases) { unit in
                            Text(unit.displayName).tag(unit)
                        }
                    }
                    .pickerStyle(.menu)
                    .labelsHidden()
                    .frame(width: 62)

                    Button(L("toolkit.minSize.apply")) {
                        applyCustomThreshold()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                }

                if showInvalidHint {
                    Text(L("toolkit.minSize.invalidHint"))
                        .font(.system(size: 11))
                        .foregroundStyle(.red)
                }
            }
        }
        .padding(12)
        .frame(width: 244, alignment: .leading)
    }

    private func applyCustomThreshold() {
        guard let bytes = LargeFilesViewModel.parseCustomSizeBytes(text: customSizeText, unit: customUnit) else {
            showInvalidHint = true
            return
        }
        showInvalidHint = false
        minSizeBytes = bytes
        isPopoverPresented = false
    }

    private func presetTitle(_ preset: ToolkitMinSizePreset) -> String {
        switch preset {
        case .all:
            return L("toolkit.minSize.all")
        case .hundredMB:
            return L("toolkit.minSize.hundredMB")
        case .oneGB:
            return L("toolkit.minSize.oneGB")
        }
    }
}
