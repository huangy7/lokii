import AppKit
import Carbon.HIToolbox
import XCTest
@testable import LokiiAppLib

final class DoubleTapModifierTests: XCTestCase {
    private func tap(
        _ detector: inout KeyboardShortcuts.DoubleTapModifierDetector,
        key: KeyboardShortcuts.DoubleTapModifier,
        downAt: TimeInterval,
        upAt: TimeInterval,
        useDeviceBits: Bool = true
    ) -> KeyboardShortcuts.DoubleTapModifier? {
        let downRaw = useDeviceBits ? key.deviceFlagMask : 0
        let first = detector.process(.flagsChanged(
            keyCode: key.keyCode,
            rawFlags: downRaw,
            modifierFlags: key.modifierFlag,
            timestamp: downAt
        ))
        XCTAssertNil(first)
        return detector.process(.flagsChanged(
            keyCode: key.keyCode,
            rawFlags: 0,
            modifierFlags: [],
            timestamp: upAt
        ))
    }

    func testLeftAndRightDistinctionForAllSupportedModifiers() {
        let all: [KeyboardShortcuts.DoubleTapModifier] = [
            .init(key: .command, side: .left),
            .init(key: .command, side: .right),
            .init(key: .option, side: .left),
            .init(key: .option, side: .right),
            .init(key: .control, side: .left),
            .init(key: .control, side: .right),
        ]

        for modifier in all {
            var detector = KeyboardShortcuts.DoubleTapModifierDetector()
            XCTAssertNil(tap(&detector, key: modifier, downAt: 1.0, upAt: 1.08))
            XCTAssertEqual(detector.pendingFirstTapTarget, modifier)
            let triggered = tap(&detector, key: modifier, downAt: 1.20, upAt: 1.28)
            XCTAssertEqual(triggered, modifier)
            XCTAssertNil(detector.pendingFirstTapTarget)
        }
    }

    func testCrossSideTapDoesNotTrigger() {
        var detector = KeyboardShortcuts.DoubleTapModifierDetector()
        let leftCmd = KeyboardShortcuts.DoubleTapModifier(key: .command, side: .left)
        let rightCmd = KeyboardShortcuts.DoubleTapModifier(key: .command, side: .right)

        XCTAssertNil(tap(&detector, key: leftCmd, downAt: 1.0, upAt: 1.06))
        XCTAssertNil(tap(&detector, key: rightCmd, downAt: 1.15, upAt: 1.22))
        XCTAssertEqual(detector.pendingFirstTapTarget, rightCmd)
        XCTAssertEqual(tap(&detector, key: rightCmd, downAt: 1.32, upAt: 1.38), rightCmd)
    }

    func testInterruptionAndMixedModifiersCancelSequence() {
        var detector = KeyboardShortcuts.DoubleTapModifierDetector()
        let leftCmd = KeyboardShortcuts.DoubleTapModifier(key: .command, side: .left)

        XCTAssertNil(tap(&detector, key: leftCmd, downAt: 1.0, upAt: 1.05))
        XCTAssertNil(detector.process(.interrupted))
        XCTAssertNil(detector.pendingFirstTapTarget)
        XCTAssertNil(tap(&detector, key: leftCmd, downAt: 1.15, upAt: 1.20))

        // 按住 Cmd 同时按下 Shift 会取消当前双击序列
        detector.reset()
        XCTAssertNil(detector.process(.flagsChanged(
            keyCode: leftCmd.keyCode,
            rawFlags: leftCmd.deviceFlagMask,
            modifierFlags: [.command],
            timestamp: 2.0
        )))
        XCTAssertNil(detector.process(.flagsChanged(
            keyCode: UInt16(kVK_Shift),
            rawFlags: leftCmd.deviceFlagMask | 0x02,
            modifierFlags: [.command, .shift],
            timestamp: 2.05
        )))
        XCTAssertNil(tap(&detector, key: leftCmd, downAt: 2.15, upAt: 2.20))

        // 左右同键同时按下（如左 Cmd + 右 Cmd）也不触发
        detector.reset()
        let rightCmd = KeyboardShortcuts.DoubleTapModifier(key: .command, side: .right)
        XCTAssertNil(detector.process(.flagsChanged(
            keyCode: leftCmd.keyCode,
            rawFlags: leftCmd.deviceFlagMask | rightCmd.deviceFlagMask,
            modifierFlags: [.command],
            timestamp: 3.0
        )))
        XCTAssertNil(detector.process(.flagsChanged(
            keyCode: leftCmd.keyCode,
            rawFlags: 0,
            modifierFlags: [],
            timestamp: 3.05
        )))
        XCTAssertNil(detector.pendingFirstTapTarget)
    }

    func testHoldAndGapThresholdsAndTripleTap() {
        var detector = KeyboardShortcuts.DoubleTapModifierDetector(maxTapHoldDuration: 0.35, maxDoubleTapGap: 0.35)
        let leftOpt = KeyboardShortcuts.DoubleTapModifier(key: .option, side: .left)

        // 首次按住超过 350ms 不视为短按
        XCTAssertNil(tap(&detector, key: leftOpt, downAt: 1.0, upAt: 1.40))
        XCTAssertNil(detector.pendingFirstTapTarget)

        // 两次短按间隔超过 350ms，第二次重新计为首次短按
        XCTAssertNil(tap(&detector, key: leftOpt, downAt: 2.0, upAt: 2.05))
        XCTAssertNil(tap(&detector, key: leftOpt, downAt: 2.50, upAt: 2.55))
        XCTAssertEqual(detector.pendingFirstTapTarget, leftOpt)

        // 连续三击仅触发一次
        detector.reset()
        XCTAssertNil(tap(&detector, key: leftOpt, downAt: 3.0, upAt: 3.05))
        XCTAssertEqual(tap(&detector, key: leftOpt, downAt: 3.15, upAt: 3.20), leftOpt)
        XCTAssertNil(tap(&detector, key: leftOpt, downAt: 3.30, upAt: 3.35))
        XCTAssertEqual(detector.pendingFirstTapTarget, leftOpt)
    }

    @MainActor
    func testShortcutBackwardCompatibleCodableAndComboGuards() throws {
        // 旧版组合键 JSON 无损解码与编码保持原字段结构
        let legacyJSON = #"{"carbonKeyCode":49,"carbonModifiers":768}"#
        let legacyDecoded = try JSONDecoder().decode(KeyboardShortcuts.Shortcut.self, from: Data(legacyJSON.utf8))
        XCTAssertFalse(legacyDecoded.isDoubleTapModifier)
        XCTAssertEqual(legacyDecoded.key, .space)
        XCTAssertEqual(legacyDecoded.modifiers, [.command, .shift])

        let legacyReencoded = try String(data: JSONEncoder().encode(legacyDecoded), encoding: .utf8)
        XCTAssertFalse(try XCTUnwrap(legacyReencoded).contains("doubleTapModifier"))

        // 双击修饰键 JSON 往返且绝不误映射为 Key.a (keyCode 0)
        let doubleTap = KeyboardShortcuts.DoubleTapModifier(key: .command, side: .right)
        let dtShortcut = KeyboardShortcuts.Shortcut(doubleTap: doubleTap)
        XCTAssertTrue(dtShortcut.isDoubleTapModifier)
        XCTAssertNil(dtShortcut.key)
        XCTAssertEqual(dtShortcut.modifiers, [])
        XCTAssertFalse(dtShortcut.isDisallowed)
        XCTAssertFalse(dtShortcut.isTakenBySystem)
        XCTAssertNil(dtShortcut.takenByMainMenu)
        XCTAssertNil(dtShortcut.nsMenuItemKeyEquivalent)
        XCTAssertNil(dtShortcut.toSwiftUI)

        let encoded = try JSONEncoder().encode(dtShortcut)
        let decoded = try JSONDecoder().decode(KeyboardShortcuts.Shortcut.self, from: encoded)
        XCTAssertEqual(decoded, dtShortcut)
        XCTAssertEqual(decoded.doubleTapModifier, doubleTap)
        XCTAssertNil(decoded.key)

        // 穷尽 Trigger 枚举与统一格式化接口
        if case let .keyCombo(code, _) = legacyDecoded.trigger {
            XCTAssertEqual(code, kVK_Space)
        } else {
            XCTFail("期望 legacyDecoded.trigger 为 .keyCombo")
        }
        if case let .doubleTap(mod) = dtShortcut.trigger {
            XCTAssertEqual(mod, doubleTap)
        } else {
            XCTFail("期望 dtShortcut.trigger 为 .doubleTap")
        }
        let optF = KeyboardShortcuts.Shortcut(.f, modifiers: [.option])
        XCTAssertEqual(optF.compactDisplayString, "⌥F")
        XCTAssertEqual(optF.spacedDisplayString, "⌥ F")
        XCTAssertEqual(dtShortcut.compactDisplayString, dtShortcut.presentableDescription)
        XCTAssertEqual(dtShortcut.spacedDisplayString, dtShortcut.presentableDescription)
    }
}
