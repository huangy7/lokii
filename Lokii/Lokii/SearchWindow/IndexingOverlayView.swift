import AppKit
import SwiftUI

// MARK: - Indexing Overlay State
final class IndexingOverlayState: ObservableObject {
    @Published var hasFDA: Bool
    @Published var promptDismissed: Bool
    @Published var scannedCount: UInt64 = 0
    @Published var headingText: String
    @Published var statusText: String

    init(hasFDA: Bool, promptDismissed: Bool, heading: String) {
        self.hasFDA = hasFDA
        self.promptDismissed = promptDismissed
        self.headingText = heading
        self.statusText = L("search.scanningFiles")
    }

    func markFDAGranted() {
        guard !hasFDA else { return }
        withAnimation(.spring(response: 0.45, dampingFraction: 0.8)) {
            hasFDA = true
        }
        FDAGuideWindowController.clearPromptDismissed()
    }

    func syncDismissedState() {
        let dismissed = FDAGuideWindowController.isPromptDismissed
        if self.promptDismissed != dismissed {
            withAnimation(.spring(response: 0.45, dampingFraction: 0.8)) {
                self.promptDismissed = dismissed
            }
        }
    }
}

// MARK: - Slim Shimmer Progress Bar
struct SlimShimmerProgressBar: View {
    @State private var phase: CGFloat = 0

    var body: some View {
        GeometryReader { geo in
            ZStack(alignment: .leading) {
                RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                    .fill(Color.secondary.opacity(0.12))

                RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                    .fill(
                        LinearGradient(
                            colors: [
                                Color.accentColor.opacity(0.2),
                                Color.accentColor,
                                Color(nsColor: .systemTeal),
                                Color.accentColor.opacity(0.2)
                            ],
                            startPoint: .leading,
                            endPoint: .trailing
                        )
                    )
                    .frame(width: max(geo.size.width * 0.45, 60))
                    .offset(x: phase * (geo.size.width - max(geo.size.width * 0.45, 60)))
            }
        }
        .frame(height: 2.5)
        .clipShape(RoundedRectangle(cornerRadius: 1.5, style: .continuous))
        .onAppear {
            withAnimation(
                .easeInOut(duration: 1.8)
                .repeatForever(autoreverses: true)
            ) {
                phase = 1.0
            }
        }
    }
}

// MARK: - Bottom Trailing FDA Pill
struct BottomTrailingFDAPill: View {
    @ObservedObject var state: IndexingOverlayState
    var onOpenGuide: () -> Void = { FDAGuideWindowController.show() }
    @State private var isHovered = false

    var body: some View {
        if !state.hasFDA && !state.promptDismissed {
            Button {
                onOpenGuide()
            } label: {
                HStack(spacing: 6) {
                    Circle()
                        .fill(Color.orange)
                        .frame(width: 5, height: 5)
                        .shadow(color: Color.orange.opacity(0.6), radius: 2)

                    Text(L("fda.restrictedHint"))
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundColor(isHovered ? .primary : .secondary)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .background(
                    Capsule()
                        .fill(Color(nsColor: .controlBackgroundColor).opacity(isHovered ? 1.0 : 0.94))
                )
                .overlay(
                    Capsule()
                        .strokeBorder(Color(nsColor: .separatorColor).opacity(isHovered ? 0.6 : 0.35), lineWidth: 0.75)
                )
                .shadow(color: Color.black.opacity(isHovered ? 0.08 : 0.04), radius: 6, x: 0, y: 2)
            }
            .buttonStyle(.plain)
            .onHover { hovering in
                setPointingHandHover(hovering)
            }
            .onDisappear {
                setPointingHandHover(false)
            }
            .transition(.opacity.combined(with: .scale(scale: 0.95)))
        }
    }

    private func setPointingHandHover(_ hovering: Bool) {
        if hovering && !isHovered {
            isHovered = true
            NSCursor.pointingHand.push()
        } else if !hovering && isHovered {
            isHovered = false
            NSCursor.pop()
        }
    }
}

// MARK: - Fullscreen Indexing Overlay View
struct IndexingFullScreenOverlayView: View {
    @ObservedObject var state: IndexingOverlayState
    var onOpenFDAGuide: () -> Void = { FDAGuideWindowController.show() }

    var body: some View {
        ZStack {
            // 纯正明亮的白色主体背景（浅色模式纯净视窗白，深色模式自适应系统深色）
            Color(nsColor: .controlBackgroundColor)
                .ignoresSafeArea()

            // 居中原生视觉主体
            VStack(spacing: 22) {
                // 苹果原生大号菊花转轮
                ProgressView()
                    .progressViewStyle(.circular)
                    .controlSize(.large)
                    .scaleEffect(1.2)

                // 标题与数据指示区（排版严密，彻底根除文本重复）
                VStack(spacing: 6) {
                    Text(state.headingText)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundColor(.primary)

                    if state.scannedCount > 0 {
                        Text(formatFileCount(state.scannedCount))
                            .font(.system(size: 38, weight: .bold, design: .monospaced))
                            .foregroundColor(.primary)

                        Text(L("search.scannedFilesLabel"))
                            .font(.system(size: 12))
                            .foregroundColor(.secondary)
                    } else {
                        Text(state.statusText)
                            .font(.system(size: 12))
                            .foregroundColor(.secondary)
                    }
                }

                // 2.5pt 原生微流光细条
                SlimShimmerProgressBar()
                    .frame(width: 200)
                    .padding(.top, 2)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)

            // 右下角克制悬浮白底药丸胶囊
            VStack {
                Spacer()
                HStack {
                    Spacer()
                    BottomTrailingFDAPill(state: state, onOpenGuide: onOpenFDAGuide)
                        .padding(.trailing, 20)
                        .padding(.bottom, 16)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
