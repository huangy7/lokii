import SwiftUI
import AppKit
import UniformTypeIdentifiers


// MARK: - Path Diagnostic & Rule Lookup Section
struct IndexPathDiagnosticSection: View {
    @ObservedObject var viewModel: PreferencesViewModel
    let onLocateExcludeRule: (String, IndexInputSheetMode) -> Void
    let onChooseTarget: () -> Void

    @State private var isDropTargeted = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: isDropTargeted ? "arrow.down.doc.fill" : "magnifyingglass")
                    .foregroundStyle(isDropTargeted ? Color.accentColor : Color.secondary)
                    .font(.system(size: 12, weight: .medium))

                TextField(
                    "",
                    text: $viewModel.diagnosticInput,
                    prompt: Text(L("prefs.diagnostic.placeholder"))
                )
                .textFieldStyle(.roundedBorder)
                .labelsHidden()
                .font(.system(size: 12))
                .onSubmit {
                    viewModel.refreshDiagnostic()
                }

                if !viewModel.diagnosticInput.isEmpty {
                    Button {
                        viewModel.diagnosticInput = ""
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.secondary)
                            .font(.system(size: 12))
                    }
                    .buttonStyle(.borderless)
                    .help(L("prefs.diagnostic.clear"))
                }

                Button(action: onChooseTarget) {
                    Label(L("prefs.diagnostic.chooseButton"), systemImage: "folder")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .help(L("prefs.diagnostic.chooseHelp"))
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
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .center, spacing: 6) {
                    Image(systemName: iconName)
                        .foregroundStyle(statusColor)
                        .font(.system(size: 12))

                    Text(diagnosisTitle(draft: draft, saved: saved))
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.primary)

                    if let rule = draft.matchedRule, !rule.isEmpty, draft.status != .indexed {
                        Text(rule)
                            .font(.system(size: 11))
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(Color(nsColor: .quaternaryLabelColor))
                            .clipShape(RoundedRectangle(cornerRadius: CGFloat(SonomaStyle.Radius.control), style: .continuous))

                        if draft.isPresetRule {
                            Text(L("prefs.diagnostic.presetBadge"))
                                .font(.system(size: 11))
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
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }

                if draft.alsoRequiresFda {
                    Text(L("prefs.diagnostic.alsoRequiresFda"))
                        .font(.system(size: 11))
                        .foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                }

                if draft.existsOnDisk == false {
                    Text(L("prefs.diagnostic.notFoundOnDisk"))
                        .font(.system(size: 11))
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
                                viewModel.includeHidden = true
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
                            .font(.system(size: 11))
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
                            .font(.system(size: 11, weight: .medium))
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
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                        FlowLayout(spacing: 6) {
                            ForEach(match.matchedExcludePaths) { item in
                                Button {
                                    onLocateExcludeRule(item.value, .excludePath)
                                } label: {
                                    HStack(spacing: 4) {
                                        Text(item.value)
                                            .font(.system(size: 11))
                                        Text(L(item.isPreset ? "prefs.diagnostic.presetShort" : "prefs.diagnostic.customShort"))
                                            .font(.system(size: 11))
                                            .foregroundStyle(.secondary)
                                    }
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(Color(nsColor: .quaternaryLabelColor))
                                    .clipShape(RoundedRectangle(cornerRadius: CGFloat(SonomaStyle.Radius.control), style: .continuous))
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
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                        FlowLayout(spacing: 6) {
                            ForEach(match.matchedExcludePatterns) { item in
                                Button {
                                    onLocateExcludeRule(item.value, item.isGlob ? .excludeGlob : .excludePattern)
                                } label: {
                                    HStack(spacing: 4) {
                                        Text(item.value)
                                            .font(.system(size: 11))
                                        Text(L(item.isGlob ? "prefs.excludeGlobs.title" :
                                            item.isPreset ? "prefs.diagnostic.presetShort" : "prefs.diagnostic.customShort"))
                                            .font(.system(size: 11))
                                            .foregroundStyle(.secondary)
                                    }
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(Color(nsColor: .quaternaryLabelColor))
                                    .clipShape(RoundedRectangle(cornerRadius: CGFloat(SonomaStyle.Radius.control), style: .continuous))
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
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                        FlowLayout(spacing: 6) {
                            ForEach(match.matchedIndexPaths, id: \.self) { path in
                                Text(path)
                                    .font(.system(size: 11))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(Color.accentColor.opacity(0.10))
                                    .clipShape(RoundedRectangle(cornerRadius: CGFloat(SonomaStyle.Radius.control), style: .continuous))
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
        case .excludedByPathPrefix where SettingsPathStatusResolver.containsSamePath(viewModel.excludePaths, rule):
            return .excludePath
        case .excludedByName where viewModel.excludePatterns.contains(rule):
            return .excludePattern
        case .excludedByGlob where viewModel.excludeGlobs.contains(rule):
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

