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
    @Binding public var state: FilterState
    public var onStateChanged: ((FilterState) -> Void)?
    public var onDismiss: (() -> Void)?

    @State var localBox: FilterPopoverLocalState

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
        VStack(alignment: .leading, spacing: 12) {
            topBarSection
            Divider()
            fileTypesSection
            Divider()
            fileSizeSection
            Divider()
            modifiedTimeSection
            Divider()
            bottomBarSection
        }
        .padding(16)
        .frame(width: 320)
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
                .font(.headline)
                .foregroundStyle(Color.primary)

            Spacer()

            Button(L("filter.clearAll")) {
                clearAll()
            }
            .buttonStyle(.plain)
            .font(.system(size: 11))
            .foregroundStyle(Color.accentColor)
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

                Toggle(isOn: Binding(
                    get: { isAllSelected },
                    set: { _ in toggleAllTypes() }
                )) {
                    Text(L("filter.all"))
                        .font(.system(size: 12))
                }
                .toggleStyle(.checkbox)
            }

            LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)], spacing: 8) {
                ForEach(Self.fileTypeItems) { item in
                    let isSelected = state.selectedTypes.contains(item.type)
                    Toggle(isOn: Binding(
                        get: { isSelected },
                        set: { _ in toggleFileType(item.type) }
                    )) {
                        HStack(spacing: 6) {
                            Image(systemName: item.symbolName)
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                                .frame(width: 16, alignment: .center)
                            Text(L(item.key))
                                .font(.system(size: 13))
                                .foregroundStyle(Color.primary)
                                .lineLimit(1)
                        }
                    }
                    .toggleStyle(.checkbox)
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

            HStack(spacing: 8) {
                Toggle(isOn: Binding(
                    get: { isMinEnabled },
                    set: { handleMinToggle($0) }
                )) {
                    Text(L("filter.size.over"))
                        .font(.system(size: 13))
                }
                .toggleStyle(.checkbox)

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

            HStack(spacing: 8) {
                Toggle(isOn: Binding(
                    get: { isMaxEnabled },
                    set: { handleMaxToggle($0) }
                )) {
                    Text(L("filter.size.under"))
                        .font(.system(size: 13))
                }
                .toggleStyle(.checkbox)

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

    private var modifiedTimeSelectionTag: String {
        switch state.modifiedTime {
        case .none:
            return "any"
        case .some(.preset(let preset)):
            return preset.rawValue
        case .some(.custom):
            return "custom"
        }
    }

    private var modifiedTimeSelectionBinding: Binding<String> {
        Binding(
            get: { modifiedTimeSelectionTag },
            set: { tag in
                if tag == "any" {
                    selectModifiedTimePreset(nil)
                    return
                }
                if let preset = ModifiedTimePreset(rawValue: tag) {
                    selectModifiedTimePreset(preset)
                }
            }
        )
    }

    var modifiedTimeSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(L("filter.modified.title"))
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.secondary)

            Picker("", selection: modifiedTimeSelectionBinding) {
                Text(L("filter.modified.any")).tag("any")
                Divider()
                ForEach(Self.recentModifiedPresets + Self.olderModifiedPresets) { preset in
                    Text(L(preset.titleKey)).tag(preset.rawValue)
                }
            }
            .pickerStyle(.menu)
            .labelsHidden()
            .controlSize(.small)
            .frame(width: 140, height: 22, alignment: .leading)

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
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.borderless)
                }
            }
        }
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
        }
        .padding(.top, 2)
    }

    // MARK: - 子组件构建辅助

    @ViewBuilder
    func sizeValueInput(text: Binding<String>, isEnabled: Bool, accessibilityKey: String) -> some View {
        TextField("", text: text)
            .textFieldStyle(.roundedBorder)
            .font(.system(size: 12).monospacedDigit())
            .controlSize(.small)
            .frame(width: 64, height: 22)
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
        Picker("", selection: Binding(
            get: { unit },
            set: { onSelect($0) }
        )) {
            ForEach(SizeUnit.allCases) { candidate in
                Text(candidate.rawValue).tag(candidate)
            }
        }
        .pickerStyle(.menu)
        .labelsHidden()
        .controlSize(.small)
        .frame(width: 72, height: 22)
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
