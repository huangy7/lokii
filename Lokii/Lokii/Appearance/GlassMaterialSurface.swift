import AppKit

/// 玻璃材质宿主适配接缝：隔离 macOS 26 原生 `NSGlassEffectView` 与旧版 `NSVisualEffectView` 回退实现。
protocol GlassSurfaceAdapter: AnyObject {
    var surfaceView: NSView { get }
    var usesNativeGlass: Bool { get }
    func attachContentView(_ contentView: NSView)
    func setCornerRadius(_ radius: CGFloat)
    func updateAppearance(tone: AppearanceTone)
}

extension GlassSurfaceAdapter {
    func updateAppearance(tone: AppearanceTone) {}
}

@available(macOS 26.0, *)
final class NativeLiquidGlassAdapter: GlassSurfaceAdapter {
    let glassView: NSGlassEffectView

    var surfaceView: NSView { glassView }
    var usesNativeGlass: Bool { true }

    init(frame: NSRect, cornerRadius: CGFloat) {
        let view = NSGlassEffectView(frame: frame)
        view.autoresizingMask = [.width, .height]
        view.style = .regular
        view.cornerRadius = cornerRadius
        self.glassView = view
    }

    func attachContentView(_ contentView: NSView) {
        glassView.contentView = contentView
    }

    func setCornerRadius(_ radius: CGFloat) {
        glassView.cornerRadius = radius
    }

    func updateAppearance(tone: AppearanceTone) {
        glassView.tintColor = AppearanceTokens.nativeGlassTintColor(tone: tone)
    }
}

final class VisualEffectGlassAdapter: GlassSurfaceAdapter {
    let visualEffectView: NSVisualEffectView
    let specularRimView: FloatingBarSpecularRimView?

    var surfaceView: NSView { visualEffectView }
    var usesNativeGlass: Bool { false }

    init(
        frame: NSRect,
        cornerRadius: CGFloat,
        material: NSVisualEffectView.Material,
        addsFallbackSpecularRim: Bool
    ) {
        let view = NSVisualEffectView(frame: frame)
        view.autoresizingMask = [.width, .height]
        view.material = material
        view.blendingMode = .behindWindow
        view.state = .active
        view.wantsLayer = true
        view.layer?.backgroundColor = NSColor.clear.cgColor
        view.layer?.cornerCurve = .continuous
        view.layer?.cornerRadius = cornerRadius
        view.layer?.masksToBounds = true
        self.visualEffectView = view

        if addsFallbackSpecularRim {
            let rim = FloatingBarSpecularRimView()
            rim.cornerRadius = cornerRadius
            rim.translatesAutoresizingMaskIntoConstraints = false
            self.specularRimView = rim
        } else {
            self.specularRimView = nil
        }
    }

    func attachContentView(_ contentView: NSView) {
        contentView.translatesAutoresizingMaskIntoConstraints = false
        visualEffectView.addSubview(contentView)

        var constraints = [
            contentView.leadingAnchor.constraint(equalTo: visualEffectView.leadingAnchor),
            contentView.trailingAnchor.constraint(equalTo: visualEffectView.trailingAnchor),
            contentView.topAnchor.constraint(equalTo: visualEffectView.topAnchor),
            contentView.bottomAnchor.constraint(equalTo: visualEffectView.bottomAnchor),
        ]

        if let rimView = specularRimView {
            visualEffectView.addSubview(rimView)
            constraints.append(contentsOf: [
                rimView.leadingAnchor.constraint(equalTo: visualEffectView.leadingAnchor),
                rimView.trailingAnchor.constraint(equalTo: visualEffectView.trailingAnchor),
                rimView.topAnchor.constraint(equalTo: visualEffectView.topAnchor),
                rimView.bottomAnchor.constraint(equalTo: visualEffectView.bottomAnchor),
            ])
        }

        NSLayoutConstraint.activate(constraints)
    }

    func setCornerRadius(_ radius: CGFloat) {
        visualEffectView.layer?.cornerRadius = radius
        specularRimView?.cornerRadius = radius
    }
}

/// 统一承载连续圆角裁剪与双适配器玻璃材质的宿主视图。
final class GlassMaterialHostView: NSView {
    struct Configuration {
        let cornerRadius: CGFloat
        let fallbackMaterial: NSVisualEffectView.Material
        let addsFallbackSpecularRim: Bool
        let forceFallback: Bool

        init(
            cornerRadius: CGFloat,
            fallbackMaterial: NSVisualEffectView.Material = .hudWindow,
            addsFallbackSpecularRim: Bool = false,
            forceFallback: Bool = false
        ) {
            self.cornerRadius = cornerRadius
            self.fallbackMaterial = fallbackMaterial
            self.addsFallbackSpecularRim = addsFallbackSpecularRim
            self.forceFallback = forceFallback
        }
    }

    let adapter: GlassSurfaceAdapter

    var usesNativeGlass: Bool { adapter.usesNativeGlass }

    init(frame: NSRect, configuration: Configuration) {
        if !configuration.forceFallback, #available(macOS 26.0, *) {
            self.adapter = NativeLiquidGlassAdapter(
                frame: NSRect(origin: .zero, size: frame.size),
                cornerRadius: configuration.cornerRadius
            )
        } else {
            self.adapter = VisualEffectGlassAdapter(
                frame: NSRect(origin: .zero, size: frame.size),
                cornerRadius: configuration.cornerRadius,
                material: configuration.fallbackMaterial,
                addsFallbackSpecularRim: configuration.addsFallbackSpecularRim
            )
        }
        super.init(frame: frame)
        wantsLayer = true
        layer?.backgroundColor = NSColor.clear.cgColor
        layer?.cornerCurve = .continuous
        layer?.cornerRadius = configuration.cornerRadius
        layer?.masksToBounds = true
        addSubview(adapter.surfaceView)
        adapter.updateAppearance(tone: appearanceTone)
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        adapter.updateAppearance(tone: appearanceTone)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func installContentView(_ contentView: NSView) {
        adapter.attachContentView(contentView)
    }

    func updateCornerRadius(_ radius: CGFloat) {
        layer?.cornerRadius = radius
        adapter.setCornerRadius(radius)
    }
}
