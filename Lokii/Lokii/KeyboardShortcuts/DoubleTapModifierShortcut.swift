#if os(macOS)
import AppKit
import Carbon.HIToolbox

extension KeyboardShortcuts {
	/// 单侧修饰键双击触发配置，支持区分左右 `⌘`、`⌥`、`⌃`。
	public struct DoubleTapModifier: Hashable, Codable, Sendable {
		public enum Key: String, Hashable, Codable, Sendable, CaseIterable {
			case command
			case option
			case control
		}

		public enum Side: String, Hashable, Codable, Sendable, CaseIterable {
			case left
			case right
		}

		public let key: Key
		public let side: Side

		public init(key: Key, side: Side) {
			self.key = key
			self.side = side
		}

		/// 包含左右 Control / Shift / Command / Option 的设备级掩码（来自 IOKit `IOLLEvent.h`），
		/// 用于准确判断是否有其它修饰键或同键另一侧同时按下。
		public static let allDeviceModifierMask: UInt64 =
			0x0000_0001 | // NX_DEVICELCTLKEYMASK
			0x0000_2000 | // NX_DEVICERCTLKEYMASK
			0x0000_0002 | // NX_DEVICELSHIFTKEYMASK
			0x0000_0004 | // NX_DEVICERSHIFTKEYMASK
			0x0000_0008 | // NX_DEVICELCMDKEYMASK
			0x0000_0010 | // NX_DEVICERCMDKEYMASK
			0x0000_0020 | // NX_DEVICELALTKEYMASK
			0x0000_0040   // NX_DEVICERALTKEYMASK

		public var keyCode: UInt16 {
			switch (key, side) {
			case (.command, .left): return UInt16(kVK_Command)
			case (.command, .right): return UInt16(kVK_RightCommand)
			case (.option, .left): return UInt16(kVK_Option)
			case (.option, .right): return UInt16(kVK_RightOption)
			case (.control, .left): return UInt16(kVK_Control)
			case (.control, .right): return UInt16(kVK_RightControl)
			}
		}

		/// 对应的设备级单侧硬件掩码位。
		public var deviceFlagMask: UInt64 {
			switch (key, side) {
			case (.command, .left): return 0x0000_0008
			case (.command, .right): return 0x0000_0010
			case (.option, .left): return 0x0000_0020
			case (.option, .right): return 0x0000_0040
			case (.control, .left): return 0x0000_0001
			case (.control, .right): return 0x0000_2000
			}
		}

		public var modifierFlag: NSEvent.ModifierFlags {
			switch key {
			case .command: return .command
			case .option: return .option
			case .control: return .control
			}
		}

		public var symbol: String {
			switch key {
			case .command: return "⌘"
			case .option: return "⌥"
			case .control: return "⌃"
			}
		}

		public static func from(keyCode: UInt16) -> DoubleTapModifier? {
			switch Int(keyCode) {
			case kVK_Command: return DoubleTapModifier(key: .command, side: .left)
			case kVK_RightCommand: return DoubleTapModifier(key: .command, side: .right)
			case kVK_Option: return DoubleTapModifier(key: .option, side: .left)
			case kVK_RightOption: return DoubleTapModifier(key: .option, side: .right)
			case kVK_Control: return DoubleTapModifier(key: .control, side: .left)
			case kVK_RightControl: return DoubleTapModifier(key: .control, side: .right)
			default: return nil
			}
		}

		@MainActor
		public var presentableDescription: String {
			let keyName = side == .left ? "shortcut.doubleTap.left" : "shortcut.doubleTap.right"
			return String(format: keyName.localized, symbol)
		}
	}

	/// 纯值状态机：识别单侧 `⌘`、`⌥`、`⌃` 的双击动作，避免与组合键或鼠标点击误触。
	public struct DoubleTapModifierDetector: Sendable {
		public enum Input: Sendable {
			case flagsChanged(
				keyCode: UInt16,
				rawFlags: UInt64,
				modifierFlags: NSEvent.ModifierFlags,
				timestamp: TimeInterval
			)
			case interrupted
		}

		private enum State: Sendable {
			case idle
			case firstDown(target: DoubleTapModifier, downAt: TimeInterval)
			case waitingSecond(target: DoubleTapModifier, releasedAt: TimeInterval)
			case secondDown(target: DoubleTapModifier, downAt: TimeInterval)
		}

		public let maxTapHoldDuration: TimeInterval
		public let maxDoubleTapGap: TimeInterval
		private var state: State = .idle

		public init(maxTapHoldDuration: TimeInterval = 0.35, maxDoubleTapGap: TimeInterval = 0.35) {
			self.maxTapHoldDuration = maxTapHoldDuration
			self.maxDoubleTapGap = maxDoubleTapGap
		}

		/// 当已完成第一次干净短按并等待第二次按下时返回目标修饰键，供录制控件展示提示。
		public var pendingFirstTapTarget: DoubleTapModifier? {
			if case let .waitingSecond(target, _) = state {
				return target
			}
			return nil
		}

		public mutating func reset() {
			state = .idle
		}

		public mutating func process(_ input: Input) -> DoubleTapModifier? {
			switch input {
			case .interrupted:
				state = .idle
				return nil

			case let .flagsChanged(keyCode, rawFlags, modifierFlags, timestamp):
				let cleanFlags = modifierFlags.intersection([.command, .option, .control, .shift])
				guard let modifier = DoubleTapModifier.from(keyCode: keyCode) else {
					if !cleanFlags.isEmpty {
						state = .idle
					}
					return nil
				}

				let hasDeviceBits = (rawFlags & DoubleTapModifier.allDeviceModifierMask) != 0
				let isThisKeyDown: Bool
				let hasOtherModifierDown: Bool
				if hasDeviceBits {
					isThisKeyDown = (rawFlags & modifier.deviceFlagMask) != 0
					let otherDeviceMask = DoubleTapModifier.allDeviceModifierMask & ~modifier.deviceFlagMask
					hasOtherModifierDown = (rawFlags & otherDeviceMask) != 0 || cleanFlags.contains(.shift)
				} else {
					isThisKeyDown = cleanFlags.contains(modifier.modifierFlag)
					hasOtherModifierDown = !cleanFlags.subtracting(modifier.modifierFlag).isEmpty
				}

				if hasOtherModifierDown {
					state = .idle
					return nil
				}

				if isThisKeyDown {
					switch state {
					case .idle:
						state = .firstDown(target: modifier, downAt: timestamp)
					case let .waitingSecond(target, releasedAt):
						if target == modifier && (timestamp - releasedAt) <= maxDoubleTapGap {
							state = .secondDown(target: modifier, downAt: timestamp)
						} else {
							state = .firstDown(target: modifier, downAt: timestamp)
						}
					case let .firstDown(target, _), let .secondDown(target, _):
						if target != modifier {
							state = .idle
						}
					}
					return nil
				}

				// 修饰键抬起
				switch state {
				case let .firstDown(target, downAt):
					if target == modifier && (timestamp - downAt) <= maxTapHoldDuration {
						state = .waitingSecond(target: modifier, releasedAt: timestamp)
					} else {
						state = .idle
					}
					return nil
				case let .secondDown(target, downAt):
					// 先复位状态再判定触发，避免连续三击触发两次。
					state = .idle
					if target == modifier && (timestamp - downAt) <= maxTapHoldDuration {
						return modifier
					}
					return nil
				case .idle, .waitingSecond:
					state = .idle
					return nil
				}
			}
		}
	}
}
#endif
