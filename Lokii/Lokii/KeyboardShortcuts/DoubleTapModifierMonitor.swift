#if os(macOS)
import AppKit
import CoreGraphics

/// macOS 输入监控（Input Monitoring）权限辅助封装。
public enum InputMonitoringPermission {
	public static var isGranted: Bool {
		CGPreflightListenEventAccess()
	}

	@discardableResult
	public static func requestAccess() -> Bool {
		CGRequestListenEventAccess()
	}

	public static func openSystemSettings() {
		guard let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent") else {
			return
		}
		NSWorkspace.shared.open(url)
	}
}

/// 按需启停的只读 `CGEventTap` 监听器，仅在至少注册了一个双击修饰键热键且允许响应时才创建事件监听。
enum DoubleTapModifierMonitor {
	private struct Handler {
		let shortcut: KeyboardShortcuts.Shortcut
		let onKeyDown: (KeyboardShortcuts.Shortcut) -> Void
		let onKeyUp: (KeyboardShortcuts.Shortcut) -> Void
	}

	private static var registrations = [KeyboardShortcuts.DoubleTapModifier: Handler]()
	private static var isEnabled = true
	private static var isMenuOpen = false
	private static var detector = KeyboardShortcuts.DoubleTapModifierDetector()
	private static var eventTap: CFMachPort?
	private static var runLoopSource: CFRunLoopSource?

	private static let eventMask: CGEventMask =
		(1 << CGEventType.flagsChanged.rawValue) |
		(1 << CGEventType.keyDown.rawValue) |
		(1 << CGEventType.leftMouseDown.rawValue) |
		(1 << CGEventType.rightMouseDown.rawValue) |
		(1 << CGEventType.otherMouseDown.rawValue) |
		(1 << CGEventType.scrollWheel.rawValue)

	static func register(
		_ shortcut: KeyboardShortcuts.Shortcut,
		onKeyDown: @escaping (KeyboardShortcuts.Shortcut) -> Void,
		onKeyUp: @escaping (KeyboardShortcuts.Shortcut) -> Void
	) {
		guard let modifier = shortcut.doubleTapModifier else { return }
		registrations[modifier] = Handler(shortcut: shortcut, onKeyDown: onKeyDown, onKeyUp: onKeyUp)
		updateTapLifecycle()
	}

	static func unregister(_ shortcut: KeyboardShortcuts.Shortcut) {
		guard let modifier = shortcut.doubleTapModifier else { return }
		registrations.removeValue(forKey: modifier)
		updateTapLifecycle()
	}

	static func unregisterAll() {
		registrations.removeAll()
		updateTapLifecycle()
	}

	static func updateState(isEnabled: Bool, isMenuOpen: Bool) {
		self.isEnabled = isEnabled
		self.isMenuOpen = isMenuOpen
		updateTapLifecycle()
	}

	/// 当用户在系统设置授予输入监控权限后返回应用时，按需重试建立事件监听。
	static func refreshTapIfNeeded() {
		guard !registrations.isEmpty, isEnabled, !isMenuOpen, eventTap == nil else { return }
		updateTapLifecycle()
	}

	private static func updateTapLifecycle() {
		let shouldListen = !registrations.isEmpty && isEnabled && !isMenuOpen
		if shouldListen {
			startTapIfNeeded()
		} else {
			stopTap()
		}
	}

	private static func startTapIfNeeded() {
		guard eventTap == nil else { return }
		guard InputMonitoringPermission.isGranted else { return }

		detector.reset()
		let callback: CGEventTapCallBack = { _, type, event, _ in
			DoubleTapModifierMonitor.handleTapEvent(type: type, event: event)
			return Unmanaged.passUnretained(event)
		}

		guard let tap = CGEvent.tapCreate(
			tap: .cgSessionEventTap,
			place: .headInsertEventTap,
			options: .listenOnly,
			eventsOfInterest: eventMask,
			callback: callback,
			userInfo: nil
		) else {
			return
		}

		guard let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0) else {
			CFMachPortInvalidate(tap)
			return
		}

		CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
		CGEvent.tapEnable(tap: tap, enable: true)
		eventTap = tap
		runLoopSource = source
	}

	private static func stopTap() {
		detector.reset()
		if let tap = eventTap {
			CGEvent.tapEnable(tap: tap, enable: false)
		}
		if let source = runLoopSource {
			CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes)
			runLoopSource = nil
		}
		if let tap = eventTap {
			CFMachPortInvalidate(tap)
			eventTap = nil
		}
	}

	private static func handleTapEvent(type: CGEventType, event: CGEvent) {
		if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
			detector.reset()
			if let tap = eventTap {
				CGEvent.tapEnable(tap: tap, enable: true)
			}
			return
		}

		guard type == .flagsChanged else {
			// 普通按键或鼠标点击会打断双击修饰键序列，避免 `⌘C` 后紧接 `⌘V` 误触。
			_ = detector.process(.interrupted)
			return
		}

		let keyCode = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
		let rawFlags = event.flags.rawValue
		let modifierFlags = NSEvent.ModifierFlags(rawValue: UInt(event.flags.rawValue))
		let timestamp = TimeInterval(event.timestamp) / 1_000_000_000.0

		if let triggered = detector.process(.flagsChanged(
			keyCode: keyCode,
			rawFlags: rawFlags,
			modifierFlags: modifierFlags,
			timestamp: timestamp
		)),
		   let handler = registrations[triggered] {
			DispatchQueue.main.async {
				handler.onKeyDown(handler.shortcut)
				handler.onKeyUp(handler.shortcut)
			}
		}
	}
}
#endif
