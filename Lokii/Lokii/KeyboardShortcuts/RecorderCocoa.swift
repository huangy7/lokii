#if os(macOS)
import AppKit
import Carbon.HIToolbox

/// 快捷键录制控件的持久化与校验策略接缝，由全局热键与搜索窗口局部热键两个真实适配器实现。
protocol ShortcutRecorderBinding: AnyObject {
	var currentShortcut: KeyboardShortcuts.Shortcut? { get }
	var allowsDoubleTapModifier: Bool { get set }
	var requiresPrimaryModifier: Bool { get }
	var postsRecorderActiveStatus: Bool { get }
	var changeNotificationName: Notification.Name { get }
	func matchesChangeNotification(_ notification: Notification) -> Bool
	func clearShortcut()
	@MainActor func commitShortcut(_ shortcut: KeyboardShortcuts.Shortcut, in hostWindow: NSWindow?)
}

private final class GlobalShortcutRecorderBinding: ShortcutRecorderBinding {
	var shortcutName: KeyboardShortcuts.Name
	var allowsDoubleTapModifier: Bool
	let onChange: ((_ shortcut: KeyboardShortcuts.Shortcut?) -> Void)?

	init(
		name: KeyboardShortcuts.Name,
		allowsDoubleTapModifier: Bool,
		onChange: ((_ shortcut: KeyboardShortcuts.Shortcut?) -> Void)?
	) {
		self.shortcutName = name
		self.allowsDoubleTapModifier = allowsDoubleTapModifier
		self.onChange = onChange
	}

	var currentShortcut: KeyboardShortcuts.Shortcut? {
		KeyboardShortcuts.getShortcut(for: shortcutName)
	}

	var requiresPrimaryModifier: Bool { false }
	var postsRecorderActiveStatus: Bool { true }
	var changeNotificationName: Notification.Name { .shortcutByNameDidChange }

	func matchesChangeNotification(_ notification: Notification) -> Bool {
		guard let nameInNotification = notification.userInfo?["name"] as? KeyboardShortcuts.Name else {
			return false
		}
		return nameInNotification == shortcutName
	}

	func clearShortcut() {
		KeyboardShortcuts.setShortcut(nil, for: shortcutName)
		onChange?(nil)
	}

	@MainActor
	func commitShortcut(_ shortcut: KeyboardShortcuts.Shortcut, in hostWindow: NSWindow?) {
		if let menuItem = shortcut.takenByMainMenu {
			DispatchQueue.main.async {
				guard let hostWindow else { return }
				let alert = NSAlert()
				alert.messageText = String.localizedStringWithFormat("keyboard_shortcut_used_by_menu_item".localized, menuItem.title)
				alert.alertStyle = .warning
				alert.beginSheetModal(for: hostWindow, completionHandler: nil)
			}
			return
		}

		if shortcut.isDisallowed {
			DispatchQueue.main.async {
				guard let hostWindow else { return }
				let alert = NSAlert()
				alert.messageText = "keyboard_shortcut_disallowed".localized
				alert.alertStyle = .warning
				alert.beginSheetModal(for: hostWindow, completionHandler: nil)
			}
			return
		}

		KeyboardShortcuts.setShortcut(shortcut, for: shortcutName)
		onChange?(shortcut)
	}
}

extension KeyboardShortcuts {
	/**
	macOS 原生单体胶囊式快捷键录制控件。
	通过 `ShortcutRecorderBinding` 统一承载全局热键与搜索窗口局部热键录制，
	支持全域点击安全失焦退出与按键实时监听，彻底屏蔽系统输入法上下文。
	*/
	public final class RecorderCocoa: NSControl {
		private let controlHeight = 24.0
		private let binding: ShortcutRecorderBinding
		private let globalBinding: GlobalShortcutRecorderBinding?
		private var canBecomeKey = false
		private var isHovered = false
		private var shortcutsNameChangeObserver: NSObjectProtocol?
		private var windowDidResignKeyObserver: NSObjectProtocol?
		private var windowDidBecomeKeyObserver: NSObjectProtocol?
		private var mouseEventMonitor: Any?
		private var trackingArea: NSTrackingArea?

		private var labelTrailingToClearConstraint: NSLayoutConstraint?
		private var labelTrailingToSelfConstraint: NSLayoutConstraint?

		public private(set) var isRecording = false
		public var allowsDoubleTapModifier: Bool {
			get { binding.allowsDoubleTapModifier }
			set { binding.allowsDoubleTapModifier = newValue }
		}
		private var currentModifiers: NSEvent.ModifierFlags = []
		private var doubleTapDetector = DoubleTapModifierDetector()
		private var pendingTapHintTarget: DoubleTapModifier?
		private var pendingTapRevertWorkItem: DispatchWorkItem?
		private var temporaryNotice: String?

		/**
		强类型快捷键名称标识（仅全局热键适配器有效）。
		*/
		public var shortcutName: Name {
			get { globalBinding?.shortcutName ?? Name("") }
			set {
				guard let globalBinding, globalBinding.shortcutName != newValue else { return }
				globalBinding.shortcutName = newValue
				updateUI()
			}
		}

		/// 屏蔽系统输入法与 TSM 文本上下文，彻底杜绝打出拼音与字符
		override public var inputContext: NSTextInputContext? { nil }

		override public var acceptsFirstResponder: Bool { canBecomeKey }
		override public var canBecomeKeyView: Bool { canBecomeKey }
		override public var focusRingType: NSFocusRingType {
			get { .none }
			set { /* 强制禁用粗糙默认外环，统一采用单体内建强调色微光边框 */ }
		}

		private var hasShortcut: Bool {
			binding.currentShortcut != nil
		}

		private let displayLabel: NSTextField = {
			let label = NSTextField(labelWithString: "")
			label.translatesAutoresizingMaskIntoConstraints = false
			label.alignment = .center
			label.lineBreakMode = .byClipping
			label.isSelectable = false
			label.isEditable = false
			label.isBezeled = false
			label.drawsBackground = false
			label.setContentHuggingPriority(.required, for: .horizontal)
			label.setContentCompressionResistancePriority(.required, for: .horizontal)
			return label
		}()

		private lazy var clearButton: NSButton = {
			let button = NSButton()
			button.translatesAutoresizingMaskIntoConstraints = false
			button.isBordered = false
			button.bezelStyle = .regularSquare
			button.setButtonType(.momentaryChange)
			let config = NSImage.SymbolConfiguration(pointSize: 12, weight: .regular)
			button.image = NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: "shortcut.clear".localized)?
				.withSymbolConfiguration(config)
			button.contentTintColor = .tertiaryLabelColor
			button.toolTip = "shortcut.clear".localized
			button.target = self
			button.action = #selector(clearButtonClicked)
			return button
		}()

		public required init(
			for name: Name,
			allowsDoubleTapModifier: Bool = false,
			onChange: ((_ shortcut: Shortcut?) -> Void)? = nil
		) {
			let adapter = GlobalShortcutRecorderBinding(
				name: name,
				allowsDoubleTapModifier: allowsDoubleTapModifier,
				onChange: onChange
			)
			self.binding = adapter
			self.globalBinding = adapter
			super.init(frame: NSRect(x: 0, y: 0, width: 80, height: controlHeight))

			setupUI()
			setupEvents()
			updateUI()
		}

		internal init(binding: ShortcutRecorderBinding) {
			self.binding = binding
			self.globalBinding = nil
			super.init(frame: NSRect(x: 0, y: 0, width: 80, height: controlHeight))

			setupUI()
			setupEvents()
			updateUI()
		}

		@available(*, unavailable)
		public required init?(coder: NSCoder) {
			fatalError("init(coder:) has not been implemented")
		}

		deinit {
			removeEventMonitor()
			if let observer = shortcutsNameChangeObserver {
				NotificationCenter.default.removeObserver(observer)
			}
			if let observer = windowDidResignKeyObserver {
				NotificationCenter.default.removeObserver(observer)
			}
			if let observer = windowDidBecomeKeyObserver {
				NotificationCenter.default.removeObserver(observer)
			}
		}

		internal func reloadBindingDisplay() {
			updateUI()
		}

		private func setupUI() {
			wantsLayer = true
			layer?.cornerRadius = 5
			layer?.masksToBounds = true

			setContentHuggingPriority(.required, for: .horizontal)
			setContentCompressionResistancePriority(.required, for: .horizontal)

			addSubview(displayLabel)
			addSubview(clearButton)

			labelTrailingToClearConstraint = clearButton.leadingAnchor.constraint(equalTo: displayLabel.trailingAnchor, constant: 4)
			labelTrailingToSelfConstraint = trailingAnchor.constraint(equalTo: displayLabel.trailingAnchor, constant: 8)

			NSLayoutConstraint.activate([
				displayLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
				displayLabel.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
				heightAnchor.constraint(equalToConstant: controlHeight),
				widthAnchor.constraint(greaterThanOrEqualToConstant: 76),
				clearButton.centerYAnchor.constraint(equalTo: centerYAnchor),
				clearButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
				clearButton.widthAnchor.constraint(equalToConstant: 13),
				clearButton.heightAnchor.constraint(equalToConstant: 13),
			])
		}

		override public var intrinsicContentSize: NSSize {
			let labelSize = displayLabel.intrinsicContentSize
			let clearWidth: CGFloat = (hasShortcut && !isRecording) ? 19 : 0
			// 宽度至少容纳录制提示语，进出录制与按住修饰键时控件不伸缩，右对齐布局下左边缘不跳动
			let promptWidth = ("press_shortcut".localized as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 11, weight: .medium)]).width
			let width = ceil(max(76, labelSize.width + 16 + clearWidth, promptWidth + 16))
			return NSSize(width: width, height: controlHeight)
		}

		private func setupEvents() {
			shortcutsNameChangeObserver = NotificationCenter.default.addObserver(
				forName: binding.changeNotificationName,
				object: nil,
				queue: .main
			) { [weak self] notification in
				guard let self, self.binding.matchesChangeNotification(notification) else {
					return
				}
				self.updateUI()
			}
		}

		private func updateUI() {
			guard let layer else { return }

			let shouldShowClear = hasShortcut && !isRecording
			if shouldShowClear {
				labelTrailingToSelfConstraint?.isActive = false
				labelTrailingToClearConstraint?.isActive = true
				clearButton.isHidden = false
			} else {
				labelTrailingToClearConstraint?.isActive = false
				labelTrailingToSelfConstraint?.isActive = true
				clearButton.isHidden = true
			}

			// 0.5pt 边框在 1x 屏上只落在右/下两条边，按屏幕缩放取一个物理像素保证四边完整
			let hairline = 1 / (window?.backingScaleFactor ?? 1)

			withEffectiveDrawingAppearance { tone in
				let surface = AppearanceTokens.shortcutRecorderSurface(
					isRecording: isRecording,
					isHovered: isHovered,
					tone: tone
				)
				layer.borderColor = surface.border.cgColor
				layer.borderWidth = isRecording ? 1 : hairline
				layer.backgroundColor = surface.fill.cgColor
			}

			if let notice = temporaryNotice {
				displayLabel.stringValue = notice
				displayLabel.font = .systemFont(ofSize: 10, weight: .medium)
				displayLabel.textColor = .systemOrange
			} else if isRecording {
				displayLabel.font = .systemFont(ofSize: 11, weight: .medium)
				if let pendingTarget = pendingTapHintTarget {
					displayLabel.textColor = .labelColor
					displayLabel.stringValue = String(format: "shortcut.doubleTap.tapAgain".localized, pendingTarget.symbol)
				} else if currentModifiers.isEmpty {
					displayLabel.textColor = .secondaryLabelColor
					displayLabel.stringValue = "press_shortcut".localized
				} else {
					displayLabel.textColor = .labelColor
					displayLabel.stringValue = Shortcut.modifierSymbols(from: currentModifiers).joined(separator: " ") + " …"
				}
			} else if let shortcut = binding.currentShortcut {
				displayLabel.font = .systemFont(ofSize: 11, weight: .medium)
				displayLabel.textColor = .labelColor
				displayLabel.stringValue = shortcut.spacedDisplayString
			} else {
				displayLabel.font = .systemFont(ofSize: 11, weight: .regular)
				displayLabel.textColor = .secondaryLabelColor
				displayLabel.stringValue = "record_shortcut".localized
			}

			invalidateIntrinsicContentSize()
		}

		override public func viewDidChangeBackingProperties() {
			super.viewDidChangeBackingProperties()
			updateUI()
		}

		override public func updateLayer() {
			super.updateLayer()
			updateUI()
		}

		// MARK: - 录制生命周期与外部点击失焦监听（Local Event Monitor）

		private func startRecording() {
			guard !isRecording else { return }
			isRecording = true
			currentModifiers = []
			resetDoubleTapState()
			temporaryNotice = nil
			removeEventMonitor()

			mouseEventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] event in
				guard let self, self.isRecording else { return event }

				guard let window = self.window, event.window == window else {
					self.endRecording(cancelled: true)
					self.window?.makeFirstResponder(nil)
					return event
				}

				let locationInView = self.convert(event.locationInWindow, from: nil)

				if self.bounds.contains(locationInView) {
					self.endRecording(cancelled: true)
					self.window?.makeFirstResponder(nil)
					return nil
				}

				self.endRecording(cancelled: true)
				self.window?.makeFirstResponder(nil)
				return event
			}

			// 注销全局热键，防止系统先截走当前快捷键导致录制控件收不到按键
			KeyboardShortcuts.isEnabled = false
			if binding.postsRecorderActiveStatus {
				NotificationCenter.default.post(
					name: .recorderActiveStatusDidChange,
					object: nil,
					userInfo: ["isActive": true]
				)
			}
			updateUI()
		}

		private func endRecording(cancelled: Bool) {
			guard isRecording else { return }
			isRecording = false
			currentModifiers = []
			resetDoubleTapState()
			temporaryNotice = nil
			removeEventMonitor()
			KeyboardShortcuts.isEnabled = true
			if binding.postsRecorderActiveStatus {
				NotificationCenter.default.post(
					name: .recorderActiveStatusDidChange,
					object: nil,
					userInfo: ["isActive": false]
				)
			}
			updateUI()
		}

		private func removeEventMonitor() {
			guard let monitor = mouseEventMonitor else { return }
			mouseEventMonitor = nil
			DispatchQueue.main.async {
				NSEvent.removeMonitor(monitor)
			}
		}

		override public func becomeFirstResponder() -> Bool {
			let result = super.becomeFirstResponder()
			if result {
				startRecording()
			}
			return result
		}

		override public func resignFirstResponder() -> Bool {
			endRecording(cancelled: true)
			return super.resignFirstResponder()
		}

		// MARK: - 原生键盘事件处理

		private func resetDoubleTapState() {
			doubleTapDetector.reset()
			pendingTapHintTarget = nil
			pendingTapRevertWorkItem?.cancel()
			pendingTapRevertWorkItem = nil
		}

		override public func flagsChanged(with event: NSEvent) {
			guard isRecording else {
				super.flagsChanged(with: event)
				return
			}

			let modifiers = event.modifierFlags.intersection([.command, .option, .control, .shift])
			currentModifiers = modifiers

			if allowsDoubleTapModifier {
				let rawFlags = UInt64(event.modifierFlags.rawValue)
				let triggered = doubleTapDetector.process(.flagsChanged(
					keyCode: event.keyCode,
					rawFlags: rawFlags,
					modifierFlags: event.modifierFlags,
					timestamp: event.timestamp
				))
				if let doubleTap = triggered {
					let hostWindow = window
					resetDoubleTapState()
					binding.commitShortcut(Shortcut(doubleTap: doubleTap), in: hostWindow)
					endRecording(cancelled: false)
					window?.makeFirstResponder(nil)
					return
				}

				pendingTapRevertWorkItem?.cancel()
				pendingTapRevertWorkItem = nil
				if let pending = doubleTapDetector.pendingFirstTapTarget {
					pendingTapHintTarget = pending
					let revertItem = DispatchWorkItem { [weak self] in
						guard let self, self.isRecording else { return }
						self.doubleTapDetector.reset()
						self.pendingTapHintTarget = nil
						self.pendingTapRevertWorkItem = nil
						self.updateUI()
					}
					pendingTapRevertWorkItem = revertItem
					DispatchQueue.main.asyncAfter(deadline: .now() + 0.36, execute: revertItem)
				} else {
					pendingTapHintTarget = nil
				}
			}

			updateUI()
		}

		override public func performKeyEquivalent(with event: NSEvent) -> Bool {
			guard isRecording else {
				return super.performKeyEquivalent(with: event)
			}
			return processKeyEvent(event)
		}

		override public func keyDown(with event: NSEvent) {
			guard isRecording else {
				super.keyDown(with: event)
				return
			}
			_ = processKeyEvent(event)
		}

		@discardableResult
		private func processKeyEvent(_ event: NSEvent) -> Bool {
			resetDoubleTapState()
			if event.keyCode == kVK_Escape {
				endRecording(cancelled: true)
				window?.makeFirstResponder(nil)
				return true
			}

			let activeModifiers = event.modifierFlags.intersection([.command, .option, .control, .shift])

			if (event.keyCode == kVK_Delete || event.keyCode == kVK_ForwardDelete), activeModifiers.isEmpty {
				binding.clearShortcut()
				endRecording(cancelled: false)
				window?.makeFirstResponder(nil)
				return true
			}

			if event.keyCode == kVK_Tab, activeModifiers.isEmpty {
				endRecording(cancelled: true)
				window?.selectNextKeyView(nil)
				return true
			}

			let requiredModifiers = binding.requiresPrimaryModifier
				? activeModifiers.intersection([.command, .option, .control])
				: activeModifiers
			guard !requiredModifiers.isEmpty || event.specialKey?.isFunctionKey == true else {
				showModifierRequiredNotice()
				return true
			}

			guard let shortcut = Shortcut(event: event) else {
				showModifierRequiredNotice()
				return true
			}

			let hostWindow = window
			endRecording(cancelled: false)
			window?.makeFirstResponder(nil)
			binding.commitShortcut(shortcut, in: hostWindow)
			updateUI()
			return true
		}

		private func showModifierRequiredNotice() {
			temporaryNotice = "shortcut.modifierRequired".localized
			updateUI()
			shakeAnimation()
			DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [weak self] in
				guard let self, self.isRecording else { return }
				self.temporaryNotice = nil
				self.updateUI()
			}
		}

		private func shakeAnimation() {
			let animation = CAKeyframeAnimation(keyPath: "transform.translation.x")
			animation.timingFunction = CAMediaTimingFunction(name: .linear)
			animation.duration = 0.25
			animation.values = [-3, 3, -2, 2, -1, 1, 0]
			layer?.add(animation, forKey: "shake")
		}

		@objc private func clearButtonClicked() {
			binding.clearShortcut()
			endRecording(cancelled: false)
			updateUI()
		}

		override public func mouseDown(with event: NSEvent) {
			guard isEnabled else { return }
			let location = convert(event.locationInWindow, from: nil)
			if clearButton.frame.contains(location) && hasShortcut && !isRecording {
				clearButtonClicked()
				return
			}
			if !isRecording {
				window?.makeFirstResponder(self)
			}
		}

		override public func viewDidMoveToWindow() {
			guard let window else {
				windowDidResignKeyObserver = nil
				windowDidBecomeKeyObserver = nil
				endRecording(cancelled: true)
				removeEventMonitor()
				return
			}

			windowDidResignKeyObserver = NotificationCenter.default.addObserver(
				forName: NSWindow.didResignKeyNotification,
				object: window,
				queue: nil
			) { [weak self] _ in
				self?.window?.makeFirstResponder(nil)
			}

			windowDidBecomeKeyObserver = NotificationCenter.default.addObserver(
				forName: NSWindow.didBecomeKeyNotification,
				object: window,
				queue: nil
			) { [weak self] _ in
				self?.preventBecomingKey()
			}

			preventBecomingKey()
		}

		private func preventBecomingKey() {
			canBecomeKey = false
			DispatchQueue.main.async { [weak self] in
				self?.canBecomeKey = true
			}
		}

		override public func updateTrackingAreas() {
			super.updateTrackingAreas()
			if let trackingArea {
				removeTrackingArea(trackingArea)
			}
			let area = NSTrackingArea(
				rect: bounds,
				options: [.mouseEnteredAndExited, .activeAlways],
				owner: self,
				userInfo: nil
			)
			addTrackingArea(area)
			self.trackingArea = area
		}

		override public func mouseEntered(with event: NSEvent) {
			guard !isRecording else { return }
			isHovered = true
			clearButton.contentTintColor = .secondaryLabelColor
			updateUI()
		}

		override public func mouseExited(with event: NSEvent) {
			guard !isRecording else { return }
			isHovered = false
			clearButton.contentTintColor = .tertiaryLabelColor
			updateUI()
		}

		override public func resetCursorRects() {
			super.resetCursorRects()
			addCursorRect(bounds, cursor: .pointingHand)
		}
	}
}

extension Notification.Name {
	static let recorderActiveStatusDidChange = Self("KeyboardShortcuts_recorderActiveStatusDidChange")
}
#endif
