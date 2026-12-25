import SwiftUI
import AppKit

// MARK: - 声明式过滤气泡浮层视图

/// 原生 AppKit 搜索视窗的 SwiftUI 过滤气泡浮层。
/// 采用独立状态箱（FilterPopoverLocalState）以 @State 托管引用类型生命周期，
/// 其业务背景与设计考量如下：
/// 1. 编辑态隔离：在文本输入过程中提供 250ms 防抖，避免高频击键中间态向主搜索栏与倒排索引触发无意义重搜；
/// 2. 状态生命周期守卫：通过 @State 保证引用类型状态箱在 SwiftUI 视图树重绘中维持持久单例，防止防抖 Task 句柄丢失泄漏，并兼容无头自动化测试环境；
/// 3. 极速响应权衡：复选框与单位下拉菜单采用零延迟即时同步，而文本框中间态（如临时清空或多位输入）允许暂存，保障键入流畅度。
public struct FilterPopoverView: View {
    @Environment(\.colorScheme) var colorScheme
    @Binding public var state: FilterState
    public var onStateChanged: ((FilterState) -> Void)?
    public var onDismiss: (() -> Void)?

    @State var localBox: FilterPopoverLocalState

    var isDark: Bool {
        colorScheme == .dark
    }

    /// 气泡面板自适应高不透明度底色，阻断跨窗口边缘时的半透明透底割裂感
    var surfaceBackground: Color {
        isDark
            ? Color(red: 0.14, green: 0.145, blue: 0.165).opacity(0.96)
            : Color(red: 0.965, green: 0.968, blue: 0.978).opacity(0.96)
    }

    /// 内部卡片层级底色：浅色为明亮白，深色为微亮板岩色（避免深色下死黑块对比失衡）
    var cardBackground: Color {
        isDark
            ? Color.white.opacity(0.055)
            : Color.white
    }

    /// 内部卡片微细描边色
    var cardBorder: Color {
        isDark
            ? Color.white.opacity(0.09)
            : Color.black.opacity(0.07)
    }

    // 内部本地大小输入状态（结合状态箱保障独立宿主与视图树生命周期双向一致）
    @State var isMinEnabledState: Bool = false
    public var isMinEnabled: Bool {
        get { localBox.isMinEnabled ?? isMinEnabledState }
        nonmutating set {
            localBox.isMinEnabled = newValue
            isMinEnabledState = newValue
        }
    }

    @State var minTextState: String = "10"
    public var minText: String {
        get { localBox.minText ?? minTextState }
        nonmutating set {
            localBox.minText = newValue
            minTextState = newValue
        }
    }

    @State var minUnitState: SizeUnit = .mb
    public var minUnit: SizeUnit {
        get { localBox.minUnit ?? minUnitState }
        nonmutating set {
            localBox.minUnit = newValue
            minUnitState = newValue
        }
    }

    @State var isMaxEnabledState: Bool = false
    public var isMaxEnabled: Bool {
        get { localBox.isMaxEnabled ?? isMaxEnabledState }
        nonmutating set {
            localBox.isMaxEnabled = newValue
            isMaxEnabledState = newValue
        }
    }

    @State var maxSizeTextState: String = "500"
    public var maxSizeText: String {
        get { localBox.maxSizeText ?? maxSizeTextState }
        nonmutating set {
            localBox.maxSizeText = newValue
            maxSizeTextState = newValue
        }
    }

    @State var maxSizeUnitState: SizeUnit = .kb
    public var maxSizeUnit: SizeUnit {
        get { localBox.maxSizeUnit ?? maxSizeUnitState }
        nonmutating set {
            localBox.maxSizeUnit = newValue
            maxSizeUnitState = newValue
        }
    }

    public static let fileTypeItems: [FileTypeItem] = [
        FileTypeItem(type: .code, symbolName: "chevron.left.forwardslash.chevron.right", key: "filter.type.code", defaultName: "代码"),
        FileTypeItem(type: .document, symbolName: "doc.text", key: "filter.type.document", defaultName: "文档"),
        FileTypeItem(type: .image, symbolName: "photo", key: "filter.type.image", defaultName: "图片"),
        FileTypeItem(type: .media, symbolName: "play.rectangle", key: "filter.type.media", defaultName: "多媒体"),
        FileTypeItem(type: .archive, symbolName: "archivebox", key: "filter.type.archive", defaultName: "压缩包"),
        FileTypeItem(type: .folder, symbolName: "folder", key: "filter.type.folder", defaultName: "文件夹")
    ]

    public init(
        state: Binding<FilterState>,
        onStateChanged: ((FilterState) -> Void)? = nil,
        onDismiss: (() -> Void)? = nil
    ) {
        self._state = state
        self.onStateChanged = onStateChanged
        self.onDismiss = onDismiss
        self._localBox = State(initialValue: FilterPopoverLocalState(filterState: state.wrappedValue))

        if let minBytes = state.wrappedValue.minSizeBytes {
            let (t, u) = Self.decomposeBytes(minBytes)
            _isMinEnabledState = State(initialValue: true)
            _minTextState = State(initialValue: t)
            _minUnitState = State(initialValue: u)
        }
        if let maxBytes = state.wrappedValue.maxSizeBytes {
            let (t, u) = Self.decomposeBytes(maxBytes)
            _isMaxEnabledState = State(initialValue: true)
            _maxSizeTextState = State(initialValue: t)
            _maxSizeUnitState = State(initialValue: u)
        }
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            topBarSection
            Divider().opacity(isDark ? 0.4 : 0.6)
            fileTypesSection
            Divider().opacity(isDark ? 0.4 : 0.6)
            fileSizeSection
            Divider().opacity(isDark ? 0.4 : 0.6)
            modifiedTimeSection
            bottomBarSection
        }
        .padding(16)
        .frame(width: 320)
        .background(surfaceBackground)
        .onAppear {
            syncLocalStateFromExternal()
        }
        .onStateChange(of: state) {
            if localBox.isInternalUpdate {
                localBox.isInternalUpdate = false
                return
            }
            syncLocalStateFromExternal()
        }
        .onDisappear {
            flushDebouncedChanges()
        }
    }

    // MARK: - 顶栏：标题与清除全部

    var topBarSection: some View {
        HStack(alignment: .center) {
            Text(L("filter.title"))
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(Color.primary)

            Spacer()

            Button(L("filter.clearAll")) {
                clearAll()
            }
            .buttonStyle(.plain)
            .font(.system(size: 11.5, weight: .medium))
            .foregroundStyle(state.isUnconstrained ? Color.secondary.opacity(0.4) : Color.accentColor)
            .disabled(state.isUnconstrained)
        }
    }

    // MARK: - 文件类型分类网格

    var fileTypesSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .center) {
                Text(L("filter.type.title"))
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)

                Spacer()

                Button(action: {
                    toggleAllTypes()
                }) {
                    HStack(spacing: 4) {
                        if isAllSelected {
                            Image(systemName: "checkmark")
                                .font(.system(size: 9, weight: .bold))
                        }
                        Text(L("filter.all"))
                            .font(.system(size: 11, weight: .medium))
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .foregroundStyle(isAllSelected ? Color.accentColor : Color.secondary)
                    .background(
                        Capsule()
                            .fill(isAllSelected
                                  ? Color.accentColor.opacity(isDark ? 0.22 : 0.12)
                                  : (isDark ? Color.white.opacity(0.06) : Color.black.opacity(0.04)))
                    )
                }
                .buttonStyle(.plain)
            }

            LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)], spacing: 8) {
                ForEach(Self.fileTypeItems) { item in
                    let isSelected = state.selectedTypes.contains(item.type)
                    Button(action: {
                        toggleFileType(item.type)
                    }) {
                        HStack(spacing: 8) {
                            Image(systemName: item.symbolName)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                                .frame(width: 16, alignment: .center)

                            Text(L(item.key))
                                .font(.system(size: 12, weight: isSelected ? .medium : .regular))
                                .foregroundStyle(isSelected ? (isDark ? Color.white : Color.accentColor) : Color.primary.opacity(0.9))
                                .lineLimit(1)

                            Spacer(minLength: 4)

                            checkboxIndicator(isChecked: isSelected)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7.5)
                        .background(
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .fill(isSelected
                                      ? Color.accentColor.opacity(isDark ? 0.20 : 0.10)
                                      : cardBackground)
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .strokeBorder(
                                    isSelected
                                        ? Color.accentColor.opacity(isDark ? 0.55 : 0.40)
                                        : cardBorder,
                                    lineWidth: 1
                                )
                        )
                        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    // MARK: - 文件大小阈值区间

    var fileSizeSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(L("filter.size.title"))
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.secondary)

            VStack(spacing: 8) {
                // 大于下限
                HStack(spacing: 8) {
                    Button(action: {
                        handleMinToggle(!isMinEnabled)
                    }) {
                        HStack(spacing: 7) {
                            checkboxIndicator(isChecked: isMinEnabled)
                            Text(L("filter.size.over"))
                                .font(.system(size: 12, weight: isMinEnabled ? .medium : .regular))
                                .foregroundStyle(isMinEnabled ? Color.primary : Color.secondary)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    Spacer()

                    sizeValueInput(
                        text: Binding(
                            get: { minText },
                            set: { handleMinTextChange($0) }
                        ),
                        isEnabled: isMinEnabled,
                        accessibilityKey: "filter.size.over"
                    )

                    sizeUnitSelector(
                        unit: minUnit,
                        isEnabled: isMinEnabled,
                        accessibilityKey: "filter.size.over",
                        onSelect: { handleMinUnitChange($0) }
                    )
                }

                // 小于上限
                HStack(spacing: 8) {
                    Button(action: {
                        handleMaxToggle(!isMaxEnabled)
                    }) {
                        HStack(spacing: 7) {
                            checkboxIndicator(isChecked: isMaxEnabled)
                            Text(L("filter.size.under"))
                                .font(.system(size: 12, weight: isMaxEnabled ? .medium : .regular))
                                .foregroundStyle(isMaxEnabled ? Color.primary : Color.secondary)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    Spacer()

                    sizeValueInput(
                        text: Binding(
                            get: { maxSizeText },
                            set: { handleMaxTextChange($0) }
                        ),
                        isEnabled: isMaxEnabled,
                        accessibilityKey: "filter.size.under"
                    )

                    sizeUnitSelector(
                        unit: maxSizeUnit,
                        isEnabled: isMaxEnabled,
                        accessibilityKey: "filter.size.under",
                        onSelect: { handleMaxUnitChange($0) }
                    )
                }
            }
            .padding(10)
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(cardBackground)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(cardBorder, lineWidth: 1)
            )

            // 区间倒置视觉弱提示
            if isSizeRangeInverted {
                HStack(spacing: 4) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(Color.orange)
                    Text(L("filter.size.invalidRange"))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    Spacer()
                }
                .padding(.top, 2)
            }

            // 纯文件夹且启用大小时的元数据大小弱提示
            if isFolderOnlyWithSizeConstraint {
                HStack(spacing: 4) {
                    Image(systemName: "info.circle")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    Text(L("filter.size.folderMetadataNote"))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    Spacer()
                }
                .padding(.top, 2)
            }
        }
    }

    // MARK: - 修改时间预设筛选

    static let recentModifiedPresets: [ModifiedTimePreset] = [
        .last7Days,
        .last30Days,
    ]

    static let olderModifiedPresets: [ModifiedTimePreset] = [
        .olderThan90Days,
        .olderThan180Days,
        .olderThan1Year,
    ]

    var modifiedTimeSection: some View {
        let isAnySelected = state.modifiedTime == nil
        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .center) {
                Text(L("filter.modified.title"))
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)

                Spacer()

                Button(action: {
                    selectModifiedTimePreset(nil)
                }) {
                    HStack(spacing: 4) {
                        if isAnySelected {
                            Image(systemName: "checkmark")
                                .font(.system(size: 9, weight: .bold))
                        }
                        Text(L("filter.modified.any"))
                            .font(.system(size: 11, weight: .medium))
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .foregroundStyle(isAnySelected ? Color.accentColor : Color.secondary)
                    .background(
                        Capsule()
                            .fill(isAnySelected
                                  ? Color.accentColor.opacity(isDark ? 0.22 : 0.12)
                                  : (isDark ? Color.white.opacity(0.06) : Color.black.opacity(0.04)))
                    )
                }
                .buttonStyle(.plain)
            }

            VStack(spacing: 6) {
                HStack(spacing: 6) {
                    ForEach(Self.recentModifiedPresets) { preset in
                        modifiedTimePresetButton(preset)
                    }
                }
                HStack(spacing: 6) {
                    ForEach(Self.olderModifiedPresets) { preset in
                        modifiedTimePresetButton(preset)
                    }
                }
            }

            if case .custom(let tokens) = state.modifiedTime {
                let summary = tokens.joined(separator: " ")
                HStack(spacing: 6) {
                    Image(systemName: "clock")
                        .font(.system(size: 11))
                        .foregroundStyle(Color.accentColor)
                    Text(String(format: L("filter.modified.custom"), summary))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer(minLength: 4)
                    Button(action: {
                        selectModifiedTimePreset(nil)
                    }) {
                        Image(systemName: "xmark.circle.fill")
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .background(
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(cardBackground)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .strokeBorder(cardBorder, lineWidth: 1)
                )
            }
        }
    }

    @ViewBuilder
    func modifiedTimePresetButton(_ preset: ModifiedTimePreset) -> some View {
        let isSelected = state.modifiedTime == .preset(preset)
        Button(action: {
            selectModifiedTimePreset(preset)
        }) {
            Text(L(preset.titleKey))
                .font(.system(size: 11.5, weight: isSelected ? .medium : .regular))
                .foregroundStyle(isSelected ? (isDark ? Color.white : Color.accentColor) : Color.primary.opacity(0.9))
                .lineLimit(1)
                .frame(maxWidth: .infinity)
                .padding(.horizontal, 6)
                .padding(.vertical, 6)
                .background(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(isSelected
                              ? Color.accentColor.opacity(isDark ? 0.20 : 0.10)
                              : cardBackground)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .strokeBorder(
                            isSelected
                                ? Color.accentColor.opacity(isDark ? 0.55 : 0.40)
                                : cardBorder,
                            lineWidth: 1
                        )
                )
                .contentShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
        }
        .buttonStyle(.plain)
    }

    // MARK: - 底栏：完成关闭

    var bottomBarSection: some View {
        HStack {
            Spacer()
            Button(L("filter.done")) {
                flushDebouncedChanges()
                onDismiss?()
            }
            .keyboardShortcut(.defaultAction)
            .buttonStyle(.borderedProminent)
            .controlSize(.small)
        }
        .padding(.top, 2)
    }

    // MARK: - 子组件构建辅助

    @ViewBuilder
    func checkboxIndicator(isChecked: Bool) -> some View {
        ZStack {
            RoundedRectangle(cornerRadius: 4, style: .continuous)
                .fill(isChecked ? Color.accentColor : (isDark ? Color.white.opacity(0.04) : Color.clear))
            RoundedRectangle(cornerRadius: 4, style: .continuous)
                .strokeBorder(
                    isChecked
                        ? Color.accentColor
                        : (isDark ? Color.white.opacity(0.20) : Color.black.opacity(0.18)),
                    lineWidth: 1.2
                )
            if isChecked {
                Image(systemName: "checkmark")
                    .font(.system(size: 8.5, weight: .bold))
                    .foregroundStyle(Color.white)
            }
        }
        .frame(width: 14, height: 14)
    }

    @ViewBuilder
    func sizeValueInput(text: Binding<String>, isEnabled: Bool, accessibilityKey: String) -> some View {
        TextField("", text: text)
            .textFieldStyle(.plain)
            .font(.system(size: 11.5, weight: .medium, design: .monospaced))
            .foregroundStyle(isEnabled ? Color.primary : Color.secondary.opacity(0.5))
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .frame(width: 68)
            .background(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(isDark
                          ? Color.white.opacity(isEnabled ? 0.08 : 0.03)
                          : (isEnabled ? Color(red: 0.96, green: 0.965, blue: 0.975) : Color.black.opacity(0.025)))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .strokeBorder(
                        isDark
                            ? Color.white.opacity(isEnabled ? 0.16 : 0.06)
                            : Color.black.opacity(isEnabled ? 0.12 : 0.05),
                        lineWidth: 1
                    )
            )
            .disabled(!isEnabled)
            .accessibilityLabel(Text(accessibilityKey))
            .onSubmit {
                flushDebouncedChanges()
            }
    }

    @ViewBuilder
    func sizeUnitSelector(
        unit: SizeUnit,
        isEnabled: Bool,
        accessibilityKey: String,
        onSelect: @escaping (SizeUnit) -> Void
    ) -> some View {
        Menu {
            ForEach(SizeUnit.allCases) { candidate in
                Button(candidate.rawValue) {
                    onSelect(candidate)
                }
            }
        } label: {
            HStack(spacing: 4) {
                Text(unit.rawValue)
                    .font(.system(size: 11.5, weight: .medium))
                Spacer(minLength: 2)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.system(size: 8.5, weight: .semibold))
                    .foregroundStyle(.secondary)
            }
            .foregroundStyle(isEnabled ? Color.primary : Color.secondary.opacity(0.5))
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .frame(width: 72)
            .background(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(isDark
                          ? Color.white.opacity(isEnabled ? 0.08 : 0.03)
                          : (isEnabled ? Color(red: 0.96, green: 0.965, blue: 0.975) : Color.black.opacity(0.025)))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .strokeBorder(
                        isDark
                            ? Color.white.opacity(isEnabled ? 0.16 : 0.06)
                            : Color.black.opacity(isEnabled ? 0.12 : 0.05),
                        lineWidth: 1
                    )
            )
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .disabled(!isEnabled)
        .accessibilityLabel(Text(accessibilityKey))
    }

}

// MARK: - 跨版本兼容扩展

private extension View {
    @ViewBuilder
    func onStateChange<V: Equatable>(of value: V, action: @escaping () -> Void) -> some View {
        if #available(macOS 14.0, *) {
            self.onChange(of: value) {
                action()
            }
        } else {
            self.onChange(of: value) { _ in
                action()
            }
        }
    }
}
