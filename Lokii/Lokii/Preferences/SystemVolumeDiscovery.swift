import DiskArbitration
import Foundation
import IOKit

/// 在后台零磁盘 I/O 枚举系统当前已挂载的外部卷与网络卷（含 DMG / 磁盘映像识别）。
enum SystemVolumeDiscovery {
    static func discoverMountedVolumes() -> [MountedVolumeEntry] {
        let keys: [URLResourceKey] = [
            .volumeNameKey,
            .volumeIsLocalKey,
            .volumeIsRootFileSystemKey,
        ]
        let urls = FileManager.default.mountedVolumeURLs(
            includingResourceValuesForKeys: keys,
            options: [.skipHiddenVolumes]
        ) ?? []

        let daSession = DASessionCreate(kCFAllocatorDefault)
        var entries: [MountedVolumeEntry] = []
        var seenKeys: Set<String> = []
        for url in urls {
            let normalized = SettingsPathStatusResolver.normalizePath(url.path)
            guard SettingsPathStatusResolver.isVolumeRootPath(normalized) else { continue }
            let lowerKey = normalized.lowercased()
            guard seenKeys.insert(lowerKey).inserted else { continue }
            let values = try? url.resourceValues(forKeys: Set(keys))
            if values?.volumeIsRootFileSystem == true {
                continue
            }
            let isLocal = values?.volumeIsLocal ?? true
            let kind = isLocal ? "local_external" : "network"
            let isDiskImage = isLocal ? probeIsDiskImage(volumeURL: url, session: daSession) : false
            let name = values?.volumeName ?? (normalized as NSString).lastPathComponent
            entries.append(MountedVolumeEntry(path: normalized, displayName: name, kind: kind, isDiskImage: isDiskImage))
        }
        return entries
    }

    static func probeIsDiskImage(volumeURL: URL, session: DASession?) -> Bool {
        guard let session,
              let disk = DADiskCreateFromVolumePath(kCFAllocatorDefault, session, volumeURL as CFURL) else {
            return false
        }

        var ancestorClasses: [String] = []
        var media = DADiskCopyIOMedia(disk)
        if media == 0, let wholeDisk = DADiskCopyWholeDisk(disk) {
            media = DADiskCopyIOMedia(wholeDisk)
        }
        if media != 0 {
            defer { IOObjectRelease(media) }
            var iterator: io_iterator_t = 0
            let options = IOOptionBits(kIORegistryIterateRecursively | kIORegistryIterateParents)
            if IORegistryEntryCreateIterator(media, kIOServicePlane, options, &iterator) == KERN_SUCCESS {
                defer { IOObjectRelease(iterator) }
                var entry = IOIteratorNext(iterator)
                while entry != 0 {
                    var className = [CChar](repeating: 0, count: 128)
                    if IOObjectGetClass(entry, &className) == KERN_SUCCESS {
                        ancestorClasses.append(String(cString: className))
                    }
                    IOObjectRelease(entry)
                    entry = IOIteratorNext(iterator)
                }
            }
        }

        let desc = DADiskCopyDescription(disk) as? [String: Any]
        let deviceModel = desc?[kDADiskDescriptionDeviceModelKey as String] as? String
        let deviceProtocol = desc?[kDADiskDescriptionDeviceProtocolKey as String] as? String

        return SettingsPathStatusResolver.isDiskImageVolume(
            ancestorIOKitClasses: ancestorClasses,
            deviceModel: deviceModel,
            deviceProtocol: deviceProtocol
        )
    }
}
