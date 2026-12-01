import Cocoa
import UniformTypeIdentifiers

// MARK: - Breadcrumb Navigation & Delegation

/// 系统服务粘贴板类型清单：注册、请求应答与剪贴板写入共用同一份定义
enum ServicesPasteboard {
    static let filenamesType = NSPasteboard.PasteboardType("NSFilenamesPboardType")

    static let directoryTypes: Set<NSPasteboard.PasteboardType> = [
        NSPasteboard.PasteboardType("public.directory"),
        NSPasteboard.PasteboardType("public.folder"),
    ]

    static let generalTypes: Set<NSPasteboard.PasteboardType> = [
        .fileURL,
        filenamesType,
        .string,
        NSPasteboard.PasteboardType("public.plain-text"),
        NSPasteboard.PasteboardType("public.item"),
        NSPasteboard.PasteboardType("public.data"),
        NSPasteboard.PasteboardType("com.apple.resolvable"),
    ]

    static let allTypes = directoryTypes.union(generalTypes)

    /// 以文件对象形式写入剪贴板的类型子集
    static let fileObjectTypes = directoryTypes.union([.fileURL, filenamesType])
}

private var servicesMenuKey: UInt8 = 0

extension NSApplication {
    /// 确保 NSApp.servicesMenu 支持上下文菜单临时租约动态路由与成对恢复
    static let swizzleServicesMenuOnce: Void = {
        guard let originalGetter = class_getInstanceMethod(NSApplication.self, #selector(getter: NSApplication.servicesMenu)),
              let originalSetter = class_getInstanceMethod(NSApplication.self, #selector(setter: NSApplication.servicesMenu)),
              let swizzledGetter = class_getInstanceMethod(NSApplication.self, #selector(NSApplication.lokii_servicesMenu)),
              let swizzledSetter = class_getInstanceMethod(NSApplication.self, #selector(NSApplication.lokii_setServicesMenu(_:))) else {
            return
        }
        method_exchangeImplementations(originalGetter, swizzledGetter)
        method_exchangeImplementations(originalSetter, swizzledSetter)
    }()

    @objc func lokii_servicesMenu() -> NSMenu? {
        if let menu = objc_getAssociatedObject(self, &servicesMenuKey) as? NSMenu {
            return menu
        }
        return self.lokii_servicesMenu()
    }

    @objc func lokii_setServicesMenu(_ menu: NSMenu?) {
        objc_setAssociatedObject(self, &servicesMenuKey, menu, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        self.lokii_setServicesMenu(menu)
    }
}

/// 面包屑路径导航交互代理协议
protocol BreadcrumbPathControlDelegate: AnyObject {
    /// 请求指定路径节点对应的上下文菜单
    func breadcrumbPathControl(_ control: BreadcrumbPathControl, menuFor url: URL) -> NSMenu?
}

/// 上下文菜单生命周期代理：成对管理系统服务菜单路由，并按需恢复面包屑高亮
final class BreadcrumbMenuDelegate: NSObject, NSMenuDelegate {
    private weak var previousServicesMenu: NSMenu?
    weak var activeComponentCell: NSPathComponentCell?
    var onClose: (() -> Void)?
    var onMenuWillOpen: ((NSMenu) -> Void)?

    override init() {
        super.init()
        _ = NSApplication.swizzleServicesMenuOnce
    }

    func menuWillOpen(_ menu: NSMenu) {
        onMenuWillOpen?(menu)
        previousServicesMenu = NSApp.servicesMenu
        if let servicesItem = menu.items.first(where: {
            $0.submenu?.title == L("search.ctx.services") ||
            $0.representedObject as? String == "search.ctx.services"
        }), let submenu = servicesItem.submenu {
            NSApp.servicesMenu = submenu
        }
    }

    func menuDidClose(_ menu: NSMenu) {
        NSApp.servicesMenu = previousServicesMenu
        previousServicesMenu = nil
        activeComponentCell?.isHighlighted = false
        activeComponentCell = nil
        let handler = onClose
        onClose = nil
        handler?()
    }
}

/// “打开方式”二级子菜单代理：仅在用户真正展开子菜单时按需查询 LaunchServices，避免主右键菜单弹出卡顿
final class OpenWithMenuDelegate: NSObject, NSMenuDelegate {
    var onNeedsUpdate: ((NSMenu) -> Void)?

    func menuNeedsUpdate(_ menu: NSMenu) {
        onNeedsUpdate?(menu)
    }
}

/// 原生面包屑路径导航控件：支持组件单元格坐标精确几何命中与空白区域防穿透
final class BreadcrumbPathControl: NSPathControl {
    weak var actionDelegate: BreadcrumbPathControlDelegate?
    let menuDelegate = BreadcrumbMenuDelegate()
    private(set) var isOfflinePathMode = false
    private(set) var offlineComponentURLs: [URL] = []

    func setOfflineItems(_ items: [NSPathControlItem], urls: [URL]) {
        isOfflinePathMode = true
        offlineComponentURLs = urls
        url = nil
        pathItems = items
    }

    func clearOfflineState() {
        isOfflinePathMode = false
        offlineComponentURLs = []
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool {
        return true
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let location = convert(event.locationInWindow, from: nil)
        guard let pathCell = cell as? NSPathCell else { return nil }

        for (index, componentCell) in pathCell.pathComponentCells.enumerated() {
            let rect = pathCell.rect(of: componentCell, withFrame: bounds, in: self)
            let resolvedURL: URL? = isOfflinePathMode
                ? (index < offlineComponentURLs.count ? offlineComponentURLs[index] : nil)
                : componentCell.url
            if rect.contains(location), let url = resolvedURL {
                componentCell.isHighlighted = true
                menuDelegate.activeComponentCell = componentCell
                guard let menu = actionDelegate?.breadcrumbPathControl(self, menuFor: url) else {
                    componentCell.isHighlighted = false
                    menuDelegate.activeComponentCell = nil
                    return nil
                }
                menu.delegate = menuDelegate
                return menu
            }
        }

        // 边界守卫：点击控件内部右侧空白无组件区域时阻断默认菜单，防止事件逃逸穿透
        return nil
    }
}

