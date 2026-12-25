import SwiftUI
import AppKit
import Combine
import ServiceManagement

extension PreferencesViewModel {
    // MARK: - Path Diagnosis & Rule Lookup

    var isDiagnosticInputPath: Bool {
        if case .path = Self.classifyDiagnosticInput(diagnosticInput) {
            return true
        }
        return false
    }

    static func classifyDiagnosticInput(_ raw: String) -> DiagnosticInputKind {
        let sanitized = sanitizeDiagnosticPath(raw: raw).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !sanitized.isEmpty else { return .empty }
        if sanitized.contains("/") || sanitized == "~" || sanitized.hasPrefix("~/") {
            return .path(sanitized)
        }
        return .keyword(sanitized)
    }

    func refreshDiagnosticIfNeeded() {
        guard !diagnosticInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            if diagnosticResult != .empty {
                diagnosticResult = .empty
            }
            return
        }
        refreshDiagnostic()
    }

    func refreshDiagnostic() {
        diagnosticGeneration &+= 1
        let generation = diagnosticGeneration
        let kind = Self.classifyDiagnosticInput(diagnosticInput)

        switch kind {
        case .empty:
            diagnosticResult = .empty
        case let .keyword(query):
            let lower = query.lowercased()
            let presetExPaths = Set(Self.defaultExcludePaths.map { $0.lowercased() })
            let presetExPatterns = Set(Self.defaultExcludePatterns)
            let cloudMatches = managedCloudDrives.filter {
                $0.displayName.lowercased().contains(lower) || $0.path.lowercased().contains(lower)
            }
            let excludePathMatches = excludePaths
                .filter { $0.lowercased().contains(lower) }
                .map { MatchedExcludeRule(value: $0, isPreset: presetExPaths.contains($0.lowercased())) }
            let excludePatternMatches = excludePatterns
                .filter { $0.lowercased().contains(lower) }
                .map { MatchedExcludeRule(value: $0, isPreset: presetExPatterns.contains($0)) }
            let excludeGlobMatches = excludeGlobs
                .filter { $0.lowercased().contains(lower) }
                .map { MatchedExcludeRule(value: $0, isPreset: false, isGlob: true) }
            let indexPathMatches = indexPaths.filter { $0.lowercased().contains(lower) }
            diagnosticResult = .keyword(KeywordRuleMatchResult(
                query: query,
                matchedCloudDrives: cloudMatches,
                matchedExcludePaths: excludePathMatches,
                matchedExcludePatterns: excludePatternMatches + excludeGlobMatches,
                matchedIndexPaths: indexPathMatches
            ))
        case let .path(path):
            let draftConfig = draftIndexConfig()
            let shouldCheckSaved = isIndexDirty
            let savedConfig = shouldCheckSaved ? savedIndexConfigSnapshot() : nil

            pathProbeQueue.async { [weak self] in
                guard let self else { return }
                guard let draftDiag = self.engine.diagnosePath(path, draftConfig: draftConfig) else {
                    return
                }
                let savedDiag = savedConfig.flatMap { self.engine.diagnosePath(path, draftConfig: $0) }
                DispatchQueue.main.async {
                    guard self.diagnosticGeneration == generation else { return }
                    self.diagnosticResult = .path(draft: draftDiag, saved: savedDiag)
                }
            }
        }
    }

    func savedIndexConfigSnapshot() -> LokiiConfig {
        LokiiConfig(
            general: .init(
                language: language,
                dockIconMode: dockIconMode,
                showMenuBarIcon: showMenuBarIcon,
                terminalBundleId: terminalBundleId,
                hideResultsWhenEmpty: hideResultsWhenEmpty,
                defaultSort: defaultSort
            ),
            index: savedIndex.applied(to: nonEditableIndexBase),
            window: .init(
                hideOnBlur: hideOnBlur,
                rememberPosition: rememberPosition
            )
        )
    }

    func addIndexPathIfMissing(_ rawPath: String) {
        let key = SettingsPathStatusResolver.normalizePath(rawPath).lowercased()
        guard !key.isEmpty else { return }
        if !indexPaths.contains(where: { SettingsPathStatusResolver.normalizePath($0).lowercased() == key }) {
            indexPaths.append(rawPath)
        }
    }

    func removeExcludePattern(_ pattern: String) {
        excludePatterns.removeAll { $0 == pattern }
    }

    func removeExcludeGlob(_ pattern: String) {
        excludeGlobs.removeAll { $0 == pattern }
    }

    func removeExcludePath(_ path: String) {
        let targetKey = SettingsPathStatusResolver.normalizePath(path).lowercased()
        excludePaths.removeAll { SettingsPathStatusResolver.normalizePath($0).lowercased() == targetKey }
    }

    func openPrivacyTab() {
        selectedTab = "privacy"
    }

    func highlightRuleTemporarily(_ rule: String) {
        highlightClearWorkItem?.cancel()
        highlightedRule = rule
        let item = DispatchWorkItem { [weak self] in
            guard let self, self.highlightedRule == rule else { return }
            self.highlightedRule = nil
        }
        highlightClearWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 3.0, execute: item)
    }

    /// 开关打开时内核追加的系统应用索引根，直接从 Rust 核心导出避免双份硬编码漂移。
    static let appIndexRoots: [String] = defaultAppIndexRoots()

    /// 开关已打开且存在自动应用根被排除路径精确同路径（大小写无关、忽略尾随 `/`）排除时返回 true，
    /// 与后端同深度排除优先规则保持一致（默认 `/System` 排除与名称规则不会挡住系统应用根）。
    var appIndexConflicted: Bool {
        Self.isAppIndexConflicted(indexApps: indexApps, excludePaths: excludePaths)
    }

    static func isAppIndexConflicted(indexApps: Bool, excludePaths: [String]) -> Bool {
        guard indexApps else { return false }
        return appIndexRoots.contains { root in
            SettingsPathStatusResolver.containsSamePath(excludePaths, root)
        }
    }

    /// 索引配置的出厂默认值，直接透传自 Rust `AppConfig::default()` 单一来源。
    static var defaultIndexPaths: [String] { LokiiConfig.IndexConfig.defaultIndexPaths }
    static var defaultNetworkLiveWatch: Bool { LokiiConfig.IndexConfig.defaultNetworkLiveWatch }
    static var defaultNetworkRescanEnabled: Bool { LokiiConfig.IndexConfig.defaultNetworkRescanEnabled }
    static var defaultNetworkRescanMinutes: Int { LokiiConfig.IndexConfig.defaultNetworkRescanMinutes }
    static var defaultExcludePatterns: [String] { LokiiConfig.IndexConfig.defaultExclude }
    static var defaultExcludePaths: [String] { LokiiConfig.IndexConfig.defaultExcludePaths }

    var customExcludePaths: [String] {
        excludePaths.filter { !Self.defaultExcludePaths.contains($0) }
    }

    var presetExcludePaths: [String] {
        excludePaths.filter { Self.defaultExcludePaths.contains($0) }
    }

    var customExcludePatterns: [String] {
        excludePatterns.filter { !Self.defaultExcludePatterns.contains($0) }
    }

    var presetExcludePatterns: [String] {
        excludePatterns.filter { Self.defaultExcludePatterns.contains($0) }
    }

    var isDefaultIndexState: Bool {
        indexDraft == .defaults
    }
}

