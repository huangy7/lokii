import SwiftUI
import AppKit

// MARK: - 文件大小单位定义

/// 文件大小换算单位，遵循 macOS 访达十进制标准（1KB = 1000 Bytes, 1MB = 1,000,000 Bytes, 1GB = 1,000,000,000 Bytes）
public enum SizeUnit: String, CaseIterable, Identifiable, Sendable {
    case mb = "MB"
    case kb = "KB"
    case gb = "GB"
    case bytes = "Bytes"

    public var id: String { rawValue }

    public var multiplier: UInt64 {
        switch self {
        case .bytes: return 1
        case .kb: return 1_000
        case .mb: return 1_000_000
        case .gb: return 1_000_000_000
        }
    }
}

// MARK: - 文件类型展示项

public struct FileTypeItem: Identifiable, Sendable {
    public let type: FfiFileType
    public let symbolName: String
    public let key: String
    public let defaultName: String

    public var id: FfiFileType { type }
}

// MARK: - 本地编辑状态协同容器

final class FilterPopoverLocalState: ObservableObject {
    var isMinEnabled: Bool? = nil
    var minText: String? = nil
    var minUnit: SizeUnit? = nil

    var isMaxEnabled: Bool? = nil
    var maxSizeText: String? = nil
    var maxSizeUnit: SizeUnit? = nil

    var isUserEditingMin: Bool = false
    var isUserEditingMax: Bool = false
    var minDebounceTask: Task<Void, Never>? = nil
    var maxDebounceTask: Task<Void, Never>? = nil
    var isInternalUpdate: Bool = false
    var lastSyncedMinBytes: UInt64? = nil
    var lastSyncedMaxBytes: UInt64? = nil

    init(filterState: FilterState? = nil) {
        if let state = filterState {
            if let minBytes = state.minSizeBytes {
                let (t, u) = FilterPopoverView.decomposeBytes(minBytes)
                self.isMinEnabled = true
                self.minText = t
                self.minUnit = u
                self.lastSyncedMinBytes = minBytes
            }
            if let maxBytes = state.maxSizeBytes {
                let (t, u) = FilterPopoverView.decomposeBytes(maxBytes)
                self.isMaxEnabled = true
                self.maxSizeText = t
                self.maxSizeUnit = u
                self.lastSyncedMaxBytes = maxBytes
            }
        }
    }

    deinit {
        minDebounceTask?.cancel()
        maxDebounceTask?.cancel()
    }
}
