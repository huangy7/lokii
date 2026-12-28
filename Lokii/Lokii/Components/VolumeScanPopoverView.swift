import SwiftUI

/// 底栏扫描进度气泡的数据源；气泡打开期间随卷状态推送实时刷新计数。
final class VolumeScanPopoverModel: ObservableObject {
    @Published var volumes: [FfiVolumeStatus] = []
    var onCancel: ((FfiVolumeStatus) -> Void)?
}

/// 点按底栏扫描进度弹出的逐卷列表，每块卷可单独取消。
struct VolumeScanPopoverView: View {
    @ObservedObject var model: VolumeScanPopoverModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(L("volume.scanProgress.popoverTitle"))
                .font(.headline)
            ForEach(model.volumes, id: \.volumeId) { status in
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.small)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(VolumeBannerResolver.displayName(for: status))
                            .font(.system(size: 13))
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Text(status.scannedCount > 0
                            ? String(format: L("prefs.volume.status.syncingWithCount"), formatFileCount(status.scannedCount))
                            : L("prefs.volume.status.scanning"))
                            .font(.system(size: 11).monospacedDigit())
                            .foregroundStyle(.secondary)
                    }
                    Spacer(minLength: 12)
                    Button(L("prefs.volume.cancelScan")) {
                        model.onCancel?(status)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.regular)
                }
            }
        }
        .padding(14)
        .frame(width: 280, alignment: .leading)
    }
}
