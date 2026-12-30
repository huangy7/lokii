import SwiftUI
import AppKit

/// 快捷键偏好设置页：统一管理全局唤起快捷键（支持双击左右修饰键）与搜索窗口内筛选快捷键。
struct PreferencesShortcutsPane: View {
    @ObservedObject var viewModel: PreferencesViewModel
    @ObservedObject private var store = SearchShortcutStore.shared

    var body: some View {
        Form {
            Section(L("prefs.shortcuts.section.global")) {
                HStack(alignment: .center, spacing: 14) {
                    SettingsRowLabel(
                        L("prefs.globalShortcut"),
                        description: L("prefs.globalShortcut.description")
                    )
                    Spacer(minLength: 12)
                    KeyboardShortcuts.Recorder(for: .toggleWindow, allowsDoubleTapModifier: true) { _ in
                        viewModel.refreshInputMonitoringStatus()
                    }
                }
                .padding(.vertical, 2)

                if viewModel.inputMonitoringStatus == .requiredMissing {
                    HStack(alignment: .top, spacing: 10) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 13))
                            .foregroundStyle(.orange)
                            .padding(.top, 2)

                        VStack(alignment: .leading, spacing: 4) {
                            Text(L("prefs.shortcuts.inputMonitoring.title"))
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.primary)
                            Text(L("prefs.shortcuts.inputMonitoring.description"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }

                        Spacer(minLength: 8)

                        Button(L("prefs.shortcuts.inputMonitoring.action")) {
                            viewModel.requestInputMonitoringAccess()
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    }
                    .padding(.vertical, 4)
                }
            }

            Section {
                HStack(alignment: .center, spacing: 14) {
                    HStack(spacing: 8) {
                        Image(systemName: SearchShortcutAction.toggleFilterPanel.symbolName)
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .frame(width: 18)
                        SettingsRowLabel(
                            L(SearchShortcutAction.toggleFilterPanel.titleKey),
                            description: L("prefs.shortcuts.toggleFilterPanel.description")
                        )
                    }
                    Spacer(minLength: 12)
                    LocalShortcutRecorder(action: .toggleFilterPanel, store: store)
                }
                .padding(.vertical, 2)

                ForEach(SearchShortcutAction.fileTypeActions) { action in
                    HStack(alignment: .center, spacing: 14) {
                        HStack(spacing: 8) {
                            Image(systemName: action.symbolName)
                                .font(.system(size: 12.5, weight: .medium))
                                .foregroundStyle(.secondary)
                                .frame(width: 18)
                            Text(L(action.titleKey))
                                .font(.system(size: 13))
                        }
                        Spacer(minLength: 12)
                        LocalShortcutRecorder(action: action, store: store)
                    }
                    .padding(.vertical, 2)
                }

                HStack {
                    Spacer()
                    Button(L("prefs.shortcuts.resetDefaults")) {
                        store.resetToDefaults()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(store.isAtDefaults)
                }
                .padding(.vertical, 2)
            } header: {
                Text(L("prefs.shortcuts.section.searchFilter"))
            } footer: {
                Text(L("prefs.shortcuts.fileTypes.footer"))
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .formStyle(.grouped)
        .onAppear {
            viewModel.refreshInputMonitoringStatus()
        }
        .task(id: viewModel.inputMonitoringStatus == .requiredMissing) {
            guard viewModel.inputMonitoringStatus == .requiredMissing else { return }
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                guard !Task.isCancelled else { break }
                viewModel.refreshInputMonitoringStatus()
            }
        }
    }
}
