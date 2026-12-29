import AppKit

/// 精确识别「单击左/右 Shift」的状态机：
/// - 只有当 Shift 单独按下、期间未触发任何其他按键或修饰键、且在 0.45 秒内松开时才返回 true；
/// - `Shift + A` 输入大写字母、`Shift + 方向键` 选区或长按 Shift 均绝不误触发中英切换。
struct ShiftTapDetector {
    private static let shiftKeyCodes: Set<UInt16> = [56, 60]
    private static let forbiddenModifiers: NSEvent.ModifierFlags = [.command, .control, .option]

    private var shiftDownTimestamp: TimeInterval?
    private var cancelled = false
    let maxTapDuration: TimeInterval

    init(maxTapDuration: TimeInterval = 0.45) {
        self.maxTapDuration = maxTapDuration
    }

    mutating func noteKeyDown() {
        if shiftDownTimestamp != nil {
            cancelled = true
        }
    }

    mutating func reset() {
        shiftDownTimestamp = nil
        cancelled = false
    }

    /// 处理 flagsChanged 事件，返回本次松开 Shift 是否构成一次有效的「单击切换中英」。
    mutating func handleFlagsChanged(
        modifierFlags: NSEvent.ModifierFlags,
        keyCode: UInt16,
        timestamp: TimeInterval
    ) -> Bool {
        let flags = modifierFlags.intersection(.deviceIndependentFlagsMask)
        let hasForbidden = !flags.intersection(Self.forbiddenModifiers).isEmpty
        let shiftDown = flags.contains(.shift)

        if hasForbidden {
            cancelled = true
            if !shiftDown {
                shiftDownTimestamp = nil
            }
            return false
        }

        guard Self.shiftKeyCodes.contains(keyCode) else {
            if shiftDownTimestamp != nil {
                cancelled = true
            }
            return false
        }

        if shiftDown {
            if shiftDownTimestamp == nil {
                shiftDownTimestamp = timestamp
                cancelled = false
            } else {
                // 左右 Shift 同时按下时不视为单击
                cancelled = true
            }
            return false
        } else {
            defer {
                shiftDownTimestamp = nil
                cancelled = false
            }
            guard !cancelled, let downAt = shiftDownTimestamp else {
                return false
            }
            let elapsed = timestamp - downAt
            return elapsed >= 0 && elapsed <= maxTapDuration
        }
    }
}
