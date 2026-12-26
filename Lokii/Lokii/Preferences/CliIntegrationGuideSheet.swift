import AppKit
import SwiftUI

/// 偏好设置「终端与集成」内嵌的命令行与 `lokii://` URL Scheme 速查内容，
/// 作为静态单一数据源供界面渲染与单测示例校验共享，避免文案示例与解析协议漂移。
enum CliIntegrationGuideContent {
    struct ExampleItem: Identifiable, Equatable {
        let id: String
        let descriptionKey: String
        let command: String
    }

    struct SectionItem: Identifiable, Equatable {
        let id: String
        let titleKey: String
        let noteKey: String?
        let examples: [ExampleItem]
    }

    static let sections: [SectionItem] = [
        SectionItem(
            id: "search",
            titleKey: "prefs.cli.guide.section.search",
            noteKey: nil,
            examples: [
                ExampleItem(
                    id: "search.basic",
                    descriptionKey: "prefs.cli.guide.example.searchBasic",
                    command: #"lokii search "invoice" --limit 20"#
                ),
                ExampleItem(
                    id: "search.json",
                    descriptionKey: "prefs.cli.guide.example.searchJson",
                    command: #"lokii search "report" --json"#
                ),
                ExampleItem(
                    id: "search.alfred",
                    descriptionKey: "prefs.cli.guide.example.searchAlfred",
                    command: #"lokii search "config" --alfred"#
                ),
                ExampleItem(
                    id: "search.matchPath",
                    descriptionKey: "prefs.cli.guide.example.searchMatchPath",
                    command: #"lokii search -p "src/main.rs""#
                ),
            ]
        ),
        SectionItem(
            id: "open",
            titleKey: "prefs.cli.guide.section.open",
            noteKey: nil,
            examples: [
                ExampleItem(
                    id: "open.query",
                    descriptionKey: "prefs.cli.guide.example.openQuery",
                    command: #"lokii open "report" --window standard"#
                ),
                ExampleItem(
                    id: "open.select",
                    descriptionKey: "prefs.cli.guide.example.openSelect",
                    command: #"lokii open --select "/Applications/Safari.app" --window floating"#
                ),
            ]
        ),
        SectionItem(
            id: "urlScheme",
            titleKey: "prefs.cli.guide.section.urlScheme",
            noteKey: "prefs.cli.guide.urlScheme.note",
            examples: [
                ExampleItem(
                    id: "url.standard",
                    descriptionKey: "prefs.cli.guide.example.urlStandard",
                    command: #"open "lokii://search?q=report&window=standard""#
                ),
                ExampleItem(
                    id: "url.select",
                    descriptionKey: "prefs.cli.guide.example.urlSelect",
                    command: #"open "lokii://search?select=%2FApplications%2FSafari.app&window=floating""#
                ),
            ]
        ),
    ]

    static let sampleDeepLinkURLs: [String] = [
        "lokii://search?q=report&window=standard",
        "lokii://search?select=%2FApplications%2FSafari.app&window=floating",
    ]

    static var allLocalizationKeys: [String] {
        var keys = [
            "prefs.cli.guide.button",
            "prefs.cli.guide.title",
            "prefs.cli.guide.subtitle",
            "prefs.cli.guide.urlScheme.paramsTitle",
            "prefs.cli.guide.urlScheme.params",
            "prefs.cli.guide.copyCommand",
            "prefs.cli.guide.footerHint",
            "prefs.cli.copied",
            "filter.done",
        ]
        for section in sections {
            keys.append(section.titleKey)
            if let noteKey = section.noteKey {
                keys.append(noteKey)
            }
            for example in section.examples {
                keys.append(example.descriptionKey)
            }
        }
        return keys
    }
}

/// 命令行工具与 `lokii://` URL Scheme 速查弹窗，从通用设置「命令行工具」行直接打开。
struct CliIntegrationGuideSheet: View {
    @Binding var isPresented: Bool
    @State private var copiedCommandId: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Label(L("prefs.cli.guide.title"), systemImage: "terminal.fill")
                    .font(.system(size: 13, weight: .semibold))
                Spacer()
                Button(action: { isPresented = false }) {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(.secondary)
                        .font(.system(size: 14))
                }
                .buttonStyle(.plain)
            }

            Text(L("prefs.cli.guide.subtitle"))
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(CliIntegrationGuideContent.sections) { section in
                        sectionCard(section)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 2)
            }
            .frame(maxHeight: 430)

            HStack {
                Text(L("prefs.cli.guide.footerHint"))
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                Spacer()
                Button(L("filter.done")) {
                    isPresented = false
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(18)
        .frame(width: 540)
    }

    @ViewBuilder
    private func sectionCard(_ section: CliIntegrationGuideContent.SectionItem) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 3) {
                Text(L(section.titleKey))
                    .font(.system(size: 12, weight: .semibold))
                if let noteKey = section.noteKey {
                    Text(L(noteKey))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            ForEach(section.examples) { example in
                exampleRow(example)
            }

            if section.id == "urlScheme" {
                VStack(alignment: .leading, spacing: 4) {
                    Text(L("prefs.cli.guide.urlScheme.paramsTitle"))
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.secondary)
                    Text(L("prefs.cli.guide.urlScheme.params"))
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(.top, 2)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.primary.opacity(0.035))
        .overlay(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .stroke(Color.primary.opacity(0.07), lineWidth: 1)
        )
        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    @ViewBuilder
    private func exampleRow(_ example: CliIntegrationGuideContent.ExampleItem) -> some View {
        let isCopied = copiedCommandId == example.id
        VStack(alignment: .leading, spacing: 4) {
            Text(L(example.descriptionKey))
                .font(.system(size: 11))
                .foregroundStyle(.secondary)

            HStack(spacing: 8) {
                Text(example.command)
                    .font(.system(size: 11, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .lineLimit(1)
                    .truncationMode(.middle)

                Button {
                    copyCommand(example)
                } label: {
                    Image(systemName: isCopied ? "checkmark" : "doc.on.doc")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(isCopied ? Color.green : Color.secondary)
                        .frame(width: 18, height: 18)
                }
                .buttonStyle(.plain)
                .help(L(isCopied ? "prefs.cli.copied" : "prefs.cli.guide.copyCommand"))
            }
            .padding(.horizontal, 9)
            .padding(.vertical, 6)
            .background(Color(nsColor: .textBackgroundColor).opacity(0.6))
            .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
    }

    private func copyCommand(_ example: CliIntegrationGuideContent.ExampleItem) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(example.command, forType: .string)
        withAnimation {
            copiedCommandId = example.id
        }
        let targetId = example.id
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
            if copiedCommandId == targetId {
                withAnimation {
                    copiedCommandId = nil
                }
            }
        }
    }
}
