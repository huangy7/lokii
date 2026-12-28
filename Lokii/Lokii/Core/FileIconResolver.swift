import Cocoa
import UniformTypeIdentifiers

/// 共享的文件类型图标与自定义应用包图标解析器，供主结果列表与浮窗共用同一份缓存，
/// 保证云盘角标、目录包 UTType 解析与离线/外置卷零阻塞守卫完全一致。
final class FileIconResolver {
    enum CloudBadgeKind: String {
        case icloud
        case cloudStorage
    }

    static let shared = FileIconResolver()

    private let iconCache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 256
        return cache
    }()
    private let typeIconCache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 512
        return cache
    }()
    private let iconLoadQueue: DispatchQueue

    init(qos: DispatchQoS = .userInitiated) {
        self.iconLoadQueue = DispatchQueue(label: "com.lokii.shared.iconLoad", qos: qos)
    }

    static func fileExtensionLowercased(of path: String) -> String {
        let lastSlash = path.lastIndex(of: "/")
        let nameStart = lastSlash.map { path.index(after: $0) } ?? path.startIndex
        guard nameStart < path.endIndex,
              let dot = path[nameStart...].lastIndex(of: "."),
              dot > nameStart else {
            return ""
        }
        let extStart = path.index(after: dot)
        guard extStart < path.endIndex else { return "" }
        return path[extStart...].lowercased()
    }

    /// 仅应用程序包与系统偏好面板具有独立自定义图标，普通文件与常规目录统一复用扩展名/类型纯内存图标。
    static func needsCustomBundleIcon(path: String) -> Bool {
        let ext = fileExtensionLowercased(of: path)
        return ext == "app" || ext == "prefpane"
    }

    /// 在访达中表现为单个文件的文档与媒体目录包，直接按包扩展名取原生应用图标。
    static func isPackageBundle(path: String) -> Bool {
        let ext = fileExtensionLowercased(of: path)
        switch ext {
        case "key", "numbers", "pages", "rtfd", "photoslibrary", "fcpbundle", "logicx", "band", "garageband":
            return true
        default:
            return false
        }
    }

    /// 识别位于 iCloud 或 File Provider 云盘目录下的路径，用于叠加自适应云朵角标。
    static func cloudBadgeKind(for path: String) -> CloudBadgeKind? {
        let lower = path.lowercased()
        if lower.contains("/library/mobile documents/") || lower.hasSuffix("/library/mobile documents") {
            return .icloud
        }
        if lower.contains("/library/cloudstorage/") || lower.hasSuffix("/library/cloudstorage") {
            return .cloudStorage
        }
        return nil
    }

    /// 按扩展名与目录包属性解析系统 UTType；目录包显式约束 `.package`，避免退化为 `dyn.*` 空白文档图标。
    static func resolvedUTType(forExtension ext: String, isBundleDir: Bool) -> UTType {
        guard !ext.isEmpty else {
            return isBundleDir ? .package : .data
        }
        if isBundleDir {
            let pkgType = UTType(filenameExtension: ext, conformingTo: .package)
            if let pkgType, !pkgType.isDynamic {
                return pkgType
            }
            let dataType = UTType(filenameExtension: ext)
            if let dataType, !dataType.isDynamic {
                return dataType
            }
            return pkgType ?? dataType ?? .package
        }
        return UTType(filenameExtension: ext) ?? .data
    }

    private func composeCloudBadgedIcon(base: NSImage, kind: CloudBadgeKind) -> NSImage {
        let size = NSSize(width: 18, height: 18)
        let symbolName = kind == .icloud ? "icloud.fill" : "cloud.fill"
        return NSImage(size: size, flipped: false) { rect in
            base.draw(in: rect)
            let pillRect = NSRect(x: 7.5, y: 0.0, width: 10.5, height: 8.0)
            let isDark = NSAppearance.currentDrawing().bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            let pillBg = isDark ? NSColor(calibratedWhite: 0.16, alpha: 0.94) : NSColor.white.withAlphaComponent(0.94)
            let pillBorder = isDark ? NSColor.white.withAlphaComponent(0.14) : NSColor.black.withAlphaComponent(0.08)
            let pillPath = NSBezierPath(roundedRect: pillRect, xRadius: 3.5, yRadius: 3.5)
            pillBg.setFill()
            pillPath.fill()
            pillBorder.setStroke()
            pillPath.lineWidth = 0.75
            pillPath.stroke()
            if let symbol = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil) {
                let cfg = NSImage.SymbolConfiguration(paletteColors: [.systemBlue])
                let styled = symbol.withSymbolConfiguration(cfg) ?? symbol
                styled.draw(in: pillRect.insetBy(dx: 1.0, dy: 0.8))
            }
            return true
        }
    }

    func cloudBadgedIcon(base: NSImage, baseKey: String, kind: CloudBadgeKind) -> NSImage {
        let badgedKey = "\(baseKey)__cloud_\(kind.rawValue)" as NSString
        if let cached = typeIconCache.object(forKey: badgedKey) { return cached }
        let composed = composeCloudBadgedIcon(base: base, kind: kind)
        typeIconCache.setObject(composed, forKey: badgedKey)
        return composed
    }

    func nonBlockingVolumeIcon() -> NSImage {
        let key = "__type_icon_volume__" as NSString
        if let cached = typeIconCache.object(forKey: key) { return cached }
        let icon = NSWorkspace.shared.icon(for: .volume)
        typeIconCache.setObject(icon, forKey: key)
        return icon
    }

    func nonBlockingTypeIcon(for path: String, isDir: Bool, fileExtension: String? = nil) -> NSImage {
        let badgeKind = Self.cloudBadgeKind(for: path)
        let isBundleDir = isDir && (Self.needsCustomBundleIcon(path: path) || Self.isPackageBundle(path: path))
        if isDir && !isBundleDir {
            let key = "__type_icon_dir__"
            let cacheKey = key as NSString
            let base: NSImage
            if let cached = typeIconCache.object(forKey: cacheKey) {
                base = cached
            } else {
                let icon = NSWorkspace.shared.icon(for: .folder)
                typeIconCache.setObject(icon, forKey: cacheKey)
                base = icon
            }
            return badgeKind.map { cloudBadgedIcon(base: base, baseKey: key, kind: $0) } ?? base
        }
        let ext = (fileExtension?.isEmpty == false ? fileExtension!.lowercased() : Self.fileExtensionLowercased(of: path))
        let key = isBundleDir ? "__type_icon_pkg_\(ext)" : "__type_icon_ext_\(ext)"
        let cacheKey = key as NSString
        let base: NSImage
        if let cached = typeIconCache.object(forKey: cacheKey) {
            base = cached
        } else {
            let utType = Self.resolvedUTType(forExtension: ext, isBundleDir: isBundleDir)
            let icon = NSWorkspace.shared.icon(for: utType)
            typeIconCache.setObject(icon, forKey: cacheKey)
            base = icon
        }
        return badgeKind.map { cloudBadgedIcon(base: base, baseKey: key, kind: $0) } ?? base
    }

    func iconForFile(
        at path: String,
        isDir: Bool = false,
        isOffline: Bool = false,
        isPathOffline: Bool = false,
        fileExtension: String? = nil
    ) -> NSImage {
        if isOffline || isPathOffline {
            return nonBlockingTypeIcon(for: path, isDir: isDir, fileExtension: fileExtension)
        }
        if !SettingsPathStatusResolver.isUnderVolumesNamespace(path),
           Self.needsCustomBundleIcon(path: path),
           let cached = iconCache.object(forKey: path as NSString) {
            return cached
        }
        return nonBlockingTypeIcon(for: path, isDir: isDir, fileExtension: fileExtension)
    }

    func cachedCustomBundleIcon(for path: String) -> NSImage? {
        iconCache.object(forKey: path as NSString)
    }

    /// 异步加载应用包专属自定义图标，并在主线程回传已缓存且叠加云盘角标的最终图标。
    func loadCustomBundleIconIfNeeded(
        for path: String,
        isOffline: Bool,
        isPathOffline: Bool,
        provider: @escaping (String) -> NSImage = { NSWorkspace.shared.icon(forFile: $0) },
        onLoaded: @escaping (NSImage) -> Void
    ) {
        guard !isOffline,
              !isPathOffline,
              !SettingsPathStatusResolver.isUnderVolumesNamespace(path),
              Self.needsCustomBundleIcon(path: path),
              iconCache.object(forKey: path as NSString) == nil else {
            return
        }
        let badgeKind = Self.cloudBadgeKind(for: path)
        iconLoadQueue.async { [weak self] in
            let loaded = provider(path)
            DispatchQueue.main.async {
                guard let self else { return }
                // 自定义应用包仅进入带容量上限的 iconCache，避免完整路径撑爆无界的 typeIconCache。
                let finalIcon = badgeKind.map {
                    self.composeCloudBadgedIcon(base: loaded, kind: $0)
                } ?? loaded
                self.iconCache.setObject(finalIcon, forKey: path as NSString)
                onLoaded(finalIcon)
            }
        }
    }
}
