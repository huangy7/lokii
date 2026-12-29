import SwiftUI
import AppKit
import UniformTypeIdentifiers


// MARK: - Path Diagnostic & Rule Lookup Section
struct IndexPathDiagnosticSection: View {
    @ObservedObject var viewModel: PreferencesViewModel
    let onLocateExcludeRule: (String, IndexInputSheetMode) -> Void
    let onChooseTarget: () -> Void

    @State private var isDropTargeted = false
    @State private var isChooseHovered = false
    @State private var isClearHovered = false
    @FocusState private var isInputFocused: Bool

    private var isRingActive: Bool {
        isDropTargeted || isInputFocused
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 7) {
                Image(systemName: isDropTargeted ? "arrow.down.doc.fill" : "magnifyingglass")
                    .foregroundStyle(isRingActive ? Color.accentColor : Color.secondary)
                    .font(.system(size: 12, weight: .medium))

                // 显式置空标题并隐藏标签，防止分组表单把首参占位文渲染成左侧多行标签而挤压输入框
                TextField(
                    "",
                    text: $viewModel.diagnosticInput,
                    prompt: Text(L("prefs.diagnostic.placeholder"))
                )
                .textFieldStyle(.plain)
                .labelsHidden()
                .multilineTextAlignment(.leading)
                .font(viewModel.isDiagnosticInputPath ? .system(size: 12, design: .monospaced) : .system(size: 12))
                .focused($isInputFocused)
                .frame(maxWidth: .infinity, alignment: .leading)
                .onSubmit {
                    viewModel.refreshDiagnostic()
                }

                if !viewModel.diagnosticInput.isEmpty {
                    Button {
                        viewModel.diagnosticInput = ""
                        isInputFocused = true
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(isClearHovered ? Color.primary.opacity(0.65) : Color.secondary.opacity(0.65))
                            .font(.system(size: 12))
                    }
                    .buttonStyle(.plain)
                    .help(L("prefs.diagnostic.clear"))
                    .onHover { hovering in
                        isClearHovered = hovering
                    }
                }

                Rectangle()
                    .fill(Color(nsColor: .separatorColor).opacity(0.6))
                    .frame(width: 1, height: 14)

                Button(action: onChooseTarget) {
                    HStack(spacing: 4) {
                        Image(systemName: "folder")
                            .font(.system(size: 11))
                        Text(L("prefs.diagnostic.chooseButton"))
                            .font(.system(size: 11.5, weight: .medium))
                    }
                    .foregroundStyle(isChooseHovered ? Color.primary : Color.secondary)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 3.5)
                    .background(
                        RoundedRectangle(cornerRadius: 5, style: .continuous)
                            .fill(isChooseHovered ? Color.primary.opacity(0.07) : Color.clear)
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(L("prefs.diagnostic.chooseHelp"))
                .onHover { hovering in
                    isChooseHovered = hovering
                }
            }
            .padding(.leading, 10)
            .padding(.trailing, 5)
            .frame(height: 32)
            .background(
                ZStack {
                    Color(nsColor: .textBackgroundColor)
                    if isDropTargeted {
                        Color.accentColor.opacity(0.06)
                    }
                }
            )
            .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(
                        isRingActive ? Color.accentColor.opacity(0.85) : Color(nsColor: .separatorColor),
                        lineWidth: 1
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8.5, style: .continuous)
                    .stroke(Color.accentColor.opacity(isRingActive ? 0.28 : 0), lineWidth: 2.5)
                    .padding(-1.5)
            )
            .contentShape(Rectangle())
            .onTapGesture {
                isInputFocused = true
            }

            switch viewModel.diagnosticResult {
            case .empty:
                EmptyView()
            case let .path(draft, saved):
                Divider()
                    .padding(.top, 1)
                pathDiagnosisRow(draft: draft, saved: saved)
            case let .keyword(match):
                Divider()
                    .padding(.top, 1)
                keywordMatchSection(match)
            }
        }
        .padding(.vertical, 2)
        .onDrop(of: [UTType.fileURL], isTargeted: $isDropTargeted) { providers in
            handleDrop(providers: providers)
        }
    }

    private func handleDrop(providers: [NSItemProvider]) -> Bool {
        guard let provider = providers.first(where: { $0.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) }) else {
            return false
        }
        provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
            let resolvedURL: URL? = {
                if let url = item as? URL { return url }
                if let nsurl = item as? NSURL { return nsurl as URL }
                if let data = item as? Data {
                    return URL(dataRepresentation: data, relativeTo: nil)
                        ?? String(data: data, encoding: .utf8)
                            .flatMap { URL(string: $0.trimmingCharacters(in: .whitespacesAndNewlines)) }
                }
                return nil
            }()
            guard let resolvedURL else { return }
            let normalized = PreferencesPathNormalizer.normalize(resolvedURL.path)
            DispatchQueue.main.async {
                viewModel.diagnosticInput = normalized
            }
        }
        return true
    }

    @ViewBuilder
    private func pathDiagnosisRow(draft: FfiPathDiagnosis, saved: FfiPathDiagnosis?) -> some View {
        let isPendingSaveIndexed = draft.status == .indexed && saved != nil && saved?.status != .indexed
        let isPositive = draft.status == .indexed
        let statusColor: Color = isPositive ? (isPendingSaveIndexed ? .orange : .green) : .orange
        let iconName = isPositive
            ? (isPendingSaveIndexed ? "clock.badge.checkmark" : "checkmark.circle.fill")
            : "exclamationmark.triangle.fill"

        HStack(alignment: .top, spacing: 10) {
            RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                .fill(statusColor.opacity(0.85))
                .frame(width: 2.5)
                .padding(.vertical, 1)

            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .center, spacing: 6) {
                    Image(systemName: iconName)
                        .foregroundStyle(statusColor)
                        .font(.system(size: 12))

                    Text(diagnosisTitle(draft: draft, saved: saved))
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(.primary)

                    if let rule = draft.matchedRule, !rule.isEmpty, draft.status != .indexed {
                        Text(rule)
                            .font(.system(size: 10.5, design: .monospaced))
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(Color.primary.opacity(0.06))
                            .clipShape(RoundedRectangle(cornerRadius: 4, style: .continuous))

                        if draft.isPresetRule {
                            Text(L("prefs.diagnostic.presetBadge"))
                                .font(.system(size: 10))
                                .foregroundStyle(.tertiary)
                                .fixedSize()
                        }
                    }

                    Spacer(minLength: 4)

                    if let rule = draft.matchedRule,
                       let mode = locateMode(for: draft.status, rule: rule) {
                        Button(L("prefs.diagnostic.locateRule")) {
                            onLocateExcludeRule(rule, mode)
                        }
                        .buttonStyle(.borderless)
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(Color.accentColor)
                        .fixedSize()
                    }
                }

                Text(diagnosisSubtitle(draft: draft, saved: saved))
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)

                if draft.status == .indexed, let symlinkTarget = draft.symlinkTarget, !symlinkTarget.isEmpty {
                    Text(String(format: L("prefs.diagnostic.symlinkTargetNote"), symlinkTarget))
                        .font(.system(size: 10.5))
                        .foregroundStyle(.secondary)
                }

                if draft.alsoRequiresFda {
                    Text(L("prefs.diagnostic.alsoRequiresFda"))
                        .font(.system(size: 10.5))
                        .foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                }

                if draft.existsOnDisk == false {
                    Text(L("prefs.diagnostic.notFoundOnDisk"))
                        .font(.system(size: 10.5))
                        .foregroundStyle(.orange)
                }

                if hasActionButtons(for: draft) {
                    FlowLayout(spacing: 8) {
                        if let suggested = draft.suggestedIndexPath {
                            Button {
                                viewModel.addIndexPathIfMissing(suggested)
                            } label: {
                                Text(primaryFixTitle(status: draft.status, suggestedPath: suggested))
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                            .help(suggested)
                        }

                        if (draft.status == .excludedByName || draft.status == .excludedByGlob),
                           let rule = draft.matchedRule {
                            Button(String(format: L("prefs.diagnostic.fix.removeRule"), rule)) {
                                if draft.status == .excludedByGlob {
                                    viewModel.removeExcludeGlob(rule)
                                } else {
                                    viewModel.removeExcludePattern(rule)
                                }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }

                        if draft.status == .excludedByPathPrefix,
                           draft.suggestedIndexPath == nil,
                           let rule = draft.matchedRule {
                            Button(String(format: L("prefs.diagnostic.fix.removeExcludePath"), rule)) {
                                viewModel.removeExcludePath(rule)
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }

                        if draft.status == .excludedByHidden {
                            Button(L("prefs.diagnostic.fix.enableHidden")) {
                                viewModel.indexDraft.includeHidden = true
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }

                        if draft.status == .protectedByFda || draft.alsoRequiresFda {
                            Button(L("prefs.diagnostic.fix.openPrivacy")) {
                                viewModel.openPrivacyTab()
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                    }

                    if draft.status == .excludedByPathPrefix,
                       draft.suggestedIndexPath != nil,
                       let rule = draft.matchedRule {
                        Text(String(format: L("prefs.diagnostic.fix.pierceNote"), rule))
                            .font(.system(size: 10.5))
                            .foregroundStyle(.tertiary)
                    }
                }
            }
        }
        .padding(.vertical, 2)
    }

    @ViewBuilder
    private func keywordMatchSection(_ match: KeywordRuleMatchResult) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if match.isEmpty {
                Text(L("prefs.diagnostic.keyword.noMatches"))
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            } else {
                if !match.matchedCloudDrives.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(L("prefs.diagnostic.keyword.cloudDrives"))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                        ForEach(match.matchedCloudDrives) { drive in
                            ManagedCloudDriveRow(item: drive) { enabled in
                                viewModel.setCloudDriveIndexed(drive, enabled: enabled)
                            }
                        }
                    }
                }

                if !match.matchedExcludePaths.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(L("prefs.diagnostic.keyword.excludePaths"))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                        FlowLayout(spacing: 6) {
                            ForEach(match.matchedExcludePaths) { item in
                                Button {
                                    onLocateExcludeRule(item.value, .excludePath)
                                } label: {
                                    HStack(spacing: 4) {
                                        Text(item.value)
                                            .font(.system(size: 11, design: .monospaced))
                                        Text(L(item.isPreset ? "prefs.diagnostic.presetShort" : "prefs.diagnostic.customShort"))
                                            .font(.system(size: 9.5))
                                            .foregroundStyle(.secondary)
                                    }
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(Color.primary.opacity(0.06))
                                    .clipShape(Capsule())
                                }
                                .buttonStyle(.plain)
                                .help(L("prefs.diagnostic.locateRule"))
                            }
                        }
                    }
                }

                if !match.matchedExcludePatterns.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(L("prefs.diagnostic.keyword.excludePatterns"))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                        FlowLayout(spacing: 6) {
                            ForEach(match.matchedExcludePatterns) { item in
                                Button {
                                    onLocateExcludeRule(item.value, item.isGlob ? .excludeGlob : .excludePattern)
                                } label: {
                                    HStack(spacing: 4) {
                                        Text(item.value)
                                            .font(.system(size: 11, design: .monospaced))
                                        Text(L(item.isGlob ? "prefs.excludeGlobs.title" :
                                            item.isPreset ? "prefs.diagnostic.presetShort" : "prefs.diagnostic.customShort"))
                                            .font(.system(size: 9.5))
                                            .foregroundStyle(.secondary)
                                    }
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(Color.primary.opacity(0.06))
                                    .clipShape(Capsule())
                                }
                                .buttonStyle(.plain)
                                .help(L("prefs.diagnostic.locateRule"))
                            }
                        }
                    }
                }

                if !match.matchedIndexPaths.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(L("prefs.diagnostic.keyword.indexPaths"))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                        FlowLayout(spacing: 6) {
                            ForEach(match.matchedIndexPaths, id: \.self) { path in
                                Text(path)
                                    .font(.system(size: 11, design: .monospaced))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(Color.accentColor.opacity(0.10))
                                    .clipShape(Capsule())
                            }
                        }
                    }
                }
            }
        }
        .padding(.vertical, 2)
    }

    private func hasActionButtons(for draft: FfiPathDiagnosis) -> Bool {
        draft.suggestedIndexPath != nil
            || ((draft.status == .excludedByName || draft.status == .excludedByGlob) && draft.matchedRule != nil)
            || (draft.status == .excludedByPathPrefix && draft.suggestedIndexPath == nil && draft.matchedRule != nil)
            || draft.status == .excludedByHidden
            || draft.status == .protectedByFda
            || draft.alsoRequiresFda
    }

    private func locateMode(for status: FfiPathDiagnosisStatus, rule: String) -> IndexInputSheetMode? {
        switch status {
        case .excludedByPathPrefix where SettingsPathStatusResolver.containsSamePath(viewModel.indexDraft.excludePaths, rule):
            return .excludePath
        case .excludedByName where viewModel.indexDraft.excludePatterns.contains(rule):
            return .excludePattern
        case .excludedByGlob where viewModel.indexDraft.excludeGlobs.contains(rule):
            return .excludeGlob
        default:
            return nil
        }
    }

    private func primaryFixTitle(status: FfiPathDiagnosisStatus, suggestedPath: String) -> String {
        switch status {
        case .excludedByPathPrefix:
            return String(format: L("prefs.diagnostic.fix.piercePath"), suggestedPath)
        case .symlinkNotFollowed:
            return String(format: L("prefs.diagnostic.fix.addSymlinkTarget"), suggestedPath)
        default:
            return String(format: L("prefs.diagnostic.fix.addIndexPath"), suggestedPath)
        }
    }

    private func diagnosisTitle(draft: FfiPathDiagnosis, saved: FfiPathDiagnosis?) -> String {
        switch draft.status {
        case .indexed:
            if let saved, saved.status != .indexed {
                return L("prefs.diagnostic.status.pendingSaveTitle")
            }
            return L("prefs.diagnostic.status.indexedTitle")
        case .outsideIndexRoots:
            return L("prefs.diagnostic.status.outsideTitle")
        case .excludedByPathPrefix:
            return L("prefs.diagnostic.status.excludedPathTitle")
        case .excludedByName, .excludedByGlob:
            return L("prefs.diagnostic.status.excludedNameTitle")
        case .excludedByHidden:
            return L("prefs.diagnostic.status.excludedHiddenTitle")
        case .excludedBySensitive:
            return L("prefs.diagnostic.status.excludedSensitiveTitle")
        case .excludedByShallowApp:
            return L("prefs.diagnostic.status.excludedAppTitle")
        case .excludedByPackageBundle:
            return L("prefs.diagnostic.status.excludedPackageTitle")
        case .protectedByFda:
            return L("prefs.diagnostic.status.protectedFdaTitle")
        case .symlinkNotFollowed:
            return L("prefs.diagnostic.status.symlinkTitle")
        }
    }

    private func diagnosisSubtitle(draft: FfiPathDiagnosis, saved: FfiPathDiagnosis?) -> String {
        switch draft.status {
        case .indexed:
            let root = draft.matchedRoot ?? "~"
            if let saved, saved.status != .indexed {
                return String(format: L("prefs.diagnostic.status.pendingSaveSubtitle"), root)
            }
            if let pierced = draft.piercedExcludePath, !pierced.isEmpty {
                return String(format: L("prefs.diagnostic.status.indexedPiercedSubtitle"), root, pierced)
            }
            return String(format: L("prefs.diagnostic.status.indexedSubtitle"), root)
        case .outsideIndexRoots:
            return L("prefs.diagnostic.status.outsideSubtitle")
        case .excludedByPathPrefix:
            return String(format: L("prefs.diagnostic.status.excludedPathSubtitle"), draft.matchedRule ?? "")
        case .excludedByName, .excludedByGlob:
            return String(format: L("prefs.diagnostic.status.excludedNameSubtitle"), draft.matchedRule ?? "")
        case .excludedByHidden:
            return String(format: L("prefs.diagnostic.status.excludedHiddenSubtitle"), draft.matchedRule ?? "")
        case .excludedBySensitive:
            return String(format: L("prefs.diagnostic.status.excludedSensitiveSubtitle"), draft.matchedRule ?? "")
        case .excludedByShallowApp:
            return String(format: L("prefs.diagnostic.status.excludedAppSubtitle"), draft.matchedRule ?? "")
        case .excludedByPackageBundle:
            return String(format: L("prefs.diagnostic.status.excludedPackageSubtitle"), draft.matchedRule ?? "")
        case .protectedByFda:
            let rule = draft.matchedRule ?? ""
            if Self.isIndividuallyGrantableFolder(rule) {
                return String(format: L("prefs.diagnostic.status.protectedFolderSubtitle"), rule)
            }
            return String(format: L("prefs.diagnostic.status.protectedFdaSubtitle"), rule)
        case .symlinkNotFollowed:
            return String(format: L("prefs.diagnostic.status.symlinkSubtitle"), draft.matchedRule ?? "", draft.symlinkTarget ?? "")
        }
    }

    static func isIndividuallyGrantableFolder(_ rule: String, homeDirectory: String = NSHomeDirectory()) -> Bool {
        let normHome = CloudDriveDiscovery.expandPath("~", homeDirectory: homeDirectory)
        var expanded = CloudDriveDiscovery.expandPath(rule, homeDirectory: normHome)
        let dataPrefix = "/System/Volumes/Data"
        if expanded.lowercased().hasPrefix(dataPrefix.lowercased() + "/") {
            expanded = String(expanded.dropFirst(dataPrefix.count))
        }
        let targetLower = expanded.lowercased()
        let allowed = [
            (normHome + "/Desktop").lowercased(),
            (normHome + "/Documents").lowercased(),
            (normHome + "/Downloads").lowercased(),
        ]
        return allowed.contains(targetLower)
    }
}

