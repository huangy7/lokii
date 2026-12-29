import DiskArbitration
import Foundation
import IOKit

/// 后台从内核挂载表探测到的当前在线外部卷或网络卷摘要。
struct MountedVolumeEntry: Equatable {
    let path: String
    let displayName: String
    let kind: String
    let isDiskImage: Bool

    var volumeKind: VolumeKind {
        VolumeKind(rawKind: kind)
    }

    var resolvedDisplayName: String {
        let trimmed = displayName.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty {
            return trimmed
        }
        return VolumePath.displayName(forPath: path)
    }

    init(path: String, displayName: String, kind: String, isDiskImage: Bool = false) {
        self.path = path
        self.displayName = displayName
        self.kind = kind
        self.isDiskImage = isDiskImage
    }
}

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
            let normalized = VolumePath.normalize(url.path)
            guard VolumePath.isVolumeRootPath(normalized) else { continue }
            let lowerKey = normalized.lowercased()
            guard seenKeys.insert(lowerKey).inserted else { continue }
            let values = try? url.resourceValues(forKeys: Set(keys))
            if values?.volumeIsRootFileSystem == true {
                continue
            }
            let isLocal = values?.volumeIsLocal ?? true
            let kind = isLocal ? VolumeKind.localExternal.rawValue : VolumeKind.network.rawValue
            let isDiskImage = isLocal ? probeIsDiskImage(volumeURL: url, session: daSession) : false
            let name = values?.volumeName ?? VolumePath.displayName(forPath: normalized)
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

        return isDiskImageVolume(
            ancestorIOKitClasses: ancestorClasses,
            deviceModel: deviceModel,
            deviceProtocol: deviceProtocol
        )
    }

    /// 根据内核 IOKit 驱动祖先链与 DiskArbitration 设备元数据，精确判定挂载卷是否为磁盘映像（DMG / ISO / SparseImage）。
    ///
    /// 判定优先级：
    /// 1. 祖先链命中磁盘映像内核驱动（DiskImages2 的 AppleDiskImageDevice/AppleDiskImagesController
    ///    或传统 IOHDIXHDDrive/IOHDIXController）直接判为 true；
    /// 2. 祖先链命中真实物理总线（USB / Thunderbolt / NVMe / SATA / SCSI / SD / FireWire）直接判为 false，
    ///    杜绝外接 APFS 硬盘盒固件误报 Virtual Interface 时被误杀；
    /// 3. 仅在 IOKit 祖先链为空时保守回退至 DiskArbitration 显式声明的 `Disk Image` 型号或协议。
    static func isDiskImageVolume(
        ancestorIOKitClasses: [String],
        deviceModel: String?,
        deviceProtocol: String?
    ) -> Bool {
        let diskImageClassMarkers = [
            "AppleDiskImageDevice",
            "AppleDiskImagesController",
            "IOHDIXHDDrive",
            "IOHDIXController",
        ]
        if ancestorIOKitClasses.contains(where: { cls in
            diskImageClassMarkers.contains { cls == $0 || cls.hasPrefix($0) }
        }) {
            return true
        }

        let physicalBusClassMarkers = [
            "IOUSB",
            "AppleUSB",
            "IOThunderbolt",
            "AppleThunderbolt",
            "IONVMe",
            "IOEmbeddedNVMe",
            "IOAHCI",
            "IOSCSI",
            "AppleSDXC",
            "IOSDHost",
            "IOFireWire",
        ]
        if ancestorIOKitClasses.contains(where: { cls in
            physicalBusClassMarkers.contains { cls.hasPrefix($0) }
        }) {
            return false
        }

        let model = deviceModel?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        let proto = deviceProtocol?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        return model == "disk image" || proto == "disk image"
    }
}
