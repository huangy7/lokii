import SwiftUI
import AppKit
import UniformTypeIdentifiers


// MARK: - Native SwiftUI Input Sheet
enum IndexInputSheetMode: String, Identifiable {
    case indexPath
    case excludePath
    case excludePattern
    case excludeGlob

    var id: String { rawValue }

    var title: String {
        switch self {
        case .indexPath: return L("prefs.index.indexPaths.inputTitle")
        case .excludePath: return L("prefs.index.excludePaths.inputTitle")
        case .excludePattern: return L("prefs.excludePatterns.editor.addTitle")
        case .excludeGlob: return L("prefs.excludeGlobs.editor.addTitle")
        }
    }

    var message: String {
        switch self {
        case .indexPath: return L("prefs.index.indexPaths.inputMessage")
        case .excludePath: return L("prefs.index.excludePaths.inputMessage")
        case .excludePattern: return L("prefs.excludePatterns.editor.message")
        case .excludeGlob: return L("prefs.excludeGlobs.editor.message")
        }
    }

    var placeholder: String {
        switch self {
        case .indexPath: return L("prefs.index.indexPaths.inputPlaceholder")
        case .excludePath: return L("prefs.index.excludePaths.inputPlaceholder")
        case .excludePattern: return L("prefs.excludePatterns.editor.placeholder")
        case .excludeGlob: return L("prefs.excludeGlobs.editor.placeholder")
        }
    }

    var validatesDirectoryExistence: Bool {
        self == .indexPath || self == .excludePath
    }
}

struct PreferencesTextInputSheet: View {
    let mode: IndexInputSheetMode
    let isPathOffline: (String) -> Bool
    let isConflicting: (String) -> Bool
    let onCommit: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var text = ""
    @State private var unconfirmedMissingPath: String?
    @State private var unconfirmedConflictPath: String?
    @State private var isProbingPath = false
    @State private var invalidGlob = false
    @State private var probeTask: Task<Void, Never>?
    @FocusState private var isFieldFocused: Bool

    private var trimmedValue: String {
        if mode.validatesDirectoryExistence {
            return PreferencesPathNormalizer.normalize(text)
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var warningMessage: String? {
        if let missingPath = unconfirmedMissingPath {
            return String(format: L("prefs.index.pathConfirm.message"), missingPath)
        }
        guard unconfirmedConflictPath != nil else { return nil }
        switch mode {
        case .indexPath: return L("prefs.index.pathConfirm.conflictExcluded")
        case .excludePath: return L("prefs.index.pathConfirm.conflictIndexed")
        case .excludePattern, .excludeGlob: return nil
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                Text(mode.title)
                    .font(.headline)
                Text(mode.message)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            TextField(mode.placeholder, text: $text)
                .textFieldStyle(.roundedBorder)
                .focused($isFieldFocused)
                .disabled(isProbingPath)
                .onSubmit {
                    handleSubmit()
                }
                .onChange(of: text) { _ in
                    probeTask?.cancel()
                    probeTask = nil
                    isProbingPath = false
                    unconfirmedMissingPath = nil
                    unconfirmedConflictPath = nil
                    invalidGlob = false
                }

            if invalidGlob {
                Text(L("prefs.excludeGlobs.editor.invalid"))
                    .font(.system(size: 11))
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if let warningMessage {
                HStack(alignment: .top, spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                        .font(.system(size: 12))
                        .padding(.top, 1)
                    Text(warningMessage)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color(nsColor: .controlBackgroundColor))
                .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
            }

            HStack {
                Spacer()
                Button(L("prefs.excludePatterns.editor.cancel")) {
                    probeTask?.cancel()
                    probeTask = nil
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)

                Button(warningMessage != nil
                       ? L("prefs.index.pathConfirm.addAnyway")
                       : L("prefs.excludePatterns.editor.confirm")) {
                    handleSubmit()
                }
                .keyboardShortcut(.defaultAction)
                .buttonStyle(.borderedProminent)
                .disabled(trimmedValue.isEmpty || isProbingPath)
            }
        }
        .padding(20)
        .frame(width: 380)
        .onAppear {
            isFieldFocused = true
        }
        .onDisappear {
            probeTask?.cancel()
            probeTask = nil
        }
    }

    private func handleSubmit() {
        let value = trimmedValue
        guard !value.isEmpty, !isProbingPath else { return }
        if mode == .excludeGlob && !isValidExcludeGlob(pattern: value) {
            invalidGlob = true
            return
        }

        if mode.validatesDirectoryExistence && unconfirmedMissingPath != value {
            let expanded = SettingsPathStatusResolver.normalizePath(value)
            if isPathOffline(expanded) {
                unconfirmedMissingPath = value
                return
            }

            // 后台线程探测目录存在性，并在取消或关闭面板时立即中止任务，避免迟到回调误提交
            isProbingPath = true
            probeTask?.cancel()
            probeTask = Task { @MainActor in
                let exists = await Task.detached(priority: .userInitiated) {
                    PreferencesPathNormalizer.directoryExists(at: value)
                }.value
                guard !Task.isCancelled else { return }
                isProbingPath = false
                probeTask = nil
                if exists {
                    commit(value)
                } else {
                    unconfirmedMissingPath = value
                }
            }
            return
        }

        commit(value)
    }

    /// 与另一列表存在完全相同的路径时先拦截确认，避免写入后静默不生效。
    private func commit(_ value: String) {
        if unconfirmedConflictPath != value && isConflicting(value) {
            unconfirmedConflictPath = value
            return
        }
        onCommit(value)
        dismiss()
    }
}

// MARK: - Custom Network Rescan Interval Sheet
enum NetworkRescanIntervalUnit: String, CaseIterable, Identifiable {
    case minutes
    case hours
    case days

    var id: String { rawValue }

    /// 最长限制为 365 天（525,600 分钟），避免误输超大数字导致事实上的永不触发。
    static let maxTotalMinutes = 365 * 1440

    var minutesMultiplier: Int {
        switch self {
        case .minutes: return 1
        case .hours: return 60
        case .days: return 1440
        }
    }

    var maxValue: Int {
        Self.maxTotalMinutes / minutesMultiplier
    }

    var label: String {
        switch self {
        case .minutes: return L("prefs.networkRescan.customSheet.unit.minutes")
        case .hours: return L("prefs.networkRescan.customSheet.unit.hours")
        case .days: return L("prefs.networkRescan.customSheet.unit.days")
        }
    }

    static func decompose(minutes: Int) -> (amount: Int, unit: NetworkRescanIntervalUnit) {
        let clamped = max(1, minutes)
        if clamped >= 1440 && clamped % 1440 == 0 {
            return (clamped / 1440, .days)
        }
        if clamped >= 60 && clamped % 60 == 0 {
            return (clamped / 60, .hours)
        }
        return (clamped, .minutes)
    }

    static func parseTotalMinutes(text: String, unit: NetworkRescanIntervalUnit) -> Int? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let value = Int(trimmed), value >= 1, value <= unit.maxValue else {
            return nil
        }
        return value * unit.minutesMultiplier
    }
}

struct CustomNetworkRescanSheet: View {
    let initialMinutes: Int
    let onCommit: (Int) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var amountText: String
    @State private var unit: NetworkRescanIntervalUnit
    @FocusState private var isFieldFocused: Bool

    init(initialMinutes: Int, onCommit: @escaping (Int) -> Void) {
        self.initialMinutes = initialMinutes
        self.onCommit = onCommit
        let decomposed = NetworkRescanIntervalUnit.decompose(minutes: initialMinutes)
        _amountText = State(initialValue: String(decomposed.amount))
        _unit = State(initialValue: decomposed.unit)
    }

    private var parsedTotalMinutes: Int? {
        NetworkRescanIntervalUnit.parseTotalMinutes(text: amountText, unit: unit)
    }

    private var showValidationHint: Bool {
        !amountText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && parsedTotalMinutes == nil
    }

    private func stepAmount(by delta: Int) {
        let trimmed = amountText.trimmingCharacters(in: .whitespacesAndNewlines)
        let next: Int
        if let current = Int(trimmed) {
            if current < 1 {
                next = 1
            } else if current > unit.maxValue {
                next = unit.maxValue
            } else {
                next = min(max(current + delta, 1), unit.maxValue)
            }
        } else {
            next = 1
        }
        amountText = String(next)
    }

    private func handleSubmit() {
        guard let totalMinutes = parsedTotalMinutes else { return }
        onCommit(totalMinutes)
        dismiss()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                Text(L("prefs.networkRescan.customSheet.title"))
                    .font(.headline)
                Text(L("prefs.networkRescan.customSheet.message"))
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            HStack(spacing: 8) {
                TextField("", text: $amountText)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(size: 13).monospacedDigit())
                    .focused($isFieldFocused)
                    .onSubmit {
                        handleSubmit()
                    }

                Stepper("", onIncrement: {
                    stepAmount(by: 1)
                }, onDecrement: {
                    stepAmount(by: -1)
                })
                .labelsHidden()
                .fixedSize()

                Picker("", selection: $unit) {
                    ForEach(NetworkRescanIntervalUnit.allCases) { item in
                        Text(item.label).tag(item)
                    }
                }
                .pickerStyle(.menu)
                .labelsHidden()
                .frame(width: 96)
            }

            if showValidationHint {
                Text(String(format: L("prefs.networkRescan.customSheet.invalidRange"), unit.maxValue))
                    .font(.system(size: 11))
                    .foregroundStyle(.orange)
            }

            HStack {
                Spacer()
                Button(L("prefs.excludePatterns.editor.cancel")) {
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)

                Button(L("prefs.networkRescan.customSheet.apply")) {
                    handleSubmit()
                }
                .keyboardShortcut(.defaultAction)
                .buttonStyle(.borderedProminent)
                .disabled(parsedTotalMinutes == nil)
            }
        }
        .padding(20)
        .frame(width: 340)
        .onAppear {
            isFieldFocused = true
        }
    }
}

