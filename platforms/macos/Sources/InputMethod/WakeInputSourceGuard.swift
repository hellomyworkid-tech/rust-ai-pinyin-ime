import AppKit
import Carbon
import Foundation

/// 管理息屏/休眠/锁屏唤醒期间的输入法状态守卫（纯逻辑状态机，便于单元测试）：
/// 1. 息屏/休眠/锁屏期间及唤醒后短暂保护窗口内抑制单击 Shift 误切英文（解决「敲 Shift 唤醒黑屏」或锁屏输密码尾音导致静默切英文的问题）；
/// 2. 记录息屏/锁屏前用户是否正在使用 AI 拼音；若系统锁屏/安全输入强制退回 ABC 且解锁唤醒后未自动切回，则在非安全输入状态下自动恢复 AI 拼音；
/// 3. 若用户在息屏前主动切去了 ABC 或其他输入法，或在恢复后主动切走，绝不抢回。
struct WakeInputSourceGuard {
    enum RestoreAction: Equatable {
        case none
        case deferRetry
        case selectAIPinyin
    }

    let targetModeID: String
    /// 唤醒或解锁后抑制单击 Shift 切英文的保护窗口（秒）
    let shiftToggleSuppressionWindow: TimeInterval
    /// 锁屏通知到达前，系统可能提前切换至 ABC 的容忍窗口（秒）
    let preLockSystemSwitchGraceWindow: TimeInterval
    /// 解锁/唤醒后容忍系统回退至 ASCII 键盘布局并等待定时复核恢复的稳定窗口（秒，略大于末次定时检查 4.5s）
    let wakeSettleWindow: TimeInterval

    private(set) var isDisplayAsleep: Bool = false
    private(set) var isScreenLocked: Bool = false
    /// 本轮锁屏/息屏后是否已收到明确的解锁/会话激活通知，用于区分真正锁屏与解锁后 CGSession 的短暂滞后读数
    private var hasReceivedUnlockSinceLock: Bool = false
    private(set) var lastWakeOrUnlockAt: Date?
    private(set) var wasAIPinyinSelected: Bool = false
    private(set) var aiPinyinDeselectedAt: Date?
    private(set) var shouldRestoreAIPinyinOnWake: Bool = false
    private var didConfirmRestorePostWake: Bool = false
    private var didAttemptRestorePostWake: Bool = false

    init(
        targetModeID: String = InputSourceManager.defaultModeID,
        shiftToggleSuppressionWindow: TimeInterval = 1.0,
        preLockSystemSwitchGraceWindow: TimeInterval = 2.5,
        wakeSettleWindow: TimeInterval = 5.0
    ) {
        self.targetModeID = targetModeID
        self.shiftToggleSuppressionWindow = shiftToggleSuppressionWindow
        self.preLockSystemSwitchGraceWindow = preLockSystemSwitchGraceWindow
        self.wakeSettleWindow = wakeSettleWindow
    }

    /// 锁屏/安全输入期间系统强制回退的目标仅为系统键盘布局（如 `com.apple.keylayout.ABC` / `US`），
    /// 不会自动切往其他中文/日文/第三方输入法；据此区分系统回退与用户主动改选其他输入法。
    static func isSystemKeyboardLayout(_ sourceID: String?) -> Bool {
        guard let sourceID else { return false }
        return sourceID.hasPrefix("com.apple.keylayout.")
    }

    mutating func noteInitialInputSource(_ sourceID: String?) {
        wasAIPinyinSelected = (sourceID == targetModeID)
        aiPinyinDeselectedAt = nil
    }

    /// 收到 IMK `activateServer` 回调时同步状态。
    /// 注意：macOS 解锁瞬间（`screenIsUnlocked` 后数毫秒内，`screenLockUIDidFinishClosing` 结束前）以及系统保持 ABC 期间，
    /// TSM 常会发出仅持续 0.2~2ms 的幽灵 `activateServer` → `deactivateServer` 探针，而实际系统 TIS 仍停留在 ABC。
    /// 因此：
    /// 1. 仅当实测 `currentSourceID == targetModeID` 时才更新 `wasAIPinyinSelected`，避免幽灵激活污染休眠前记录；
    /// 2. 绝不在此处提前清零 `shouldRestoreAIPinyinOnWake` 或取消唤醒恢复定时校验，统一交由真实 TIS 状态与定时复核确认。
    mutating func noteAIPinyinActivated(currentSourceID: String?, now: Date = Date()) {
        if currentSourceID == targetModeID {
            wasAIPinyinSelected = true
            aiPinyinDeselectedAt = nil
        }
        _ = now
    }

    /// 收到 `kTISNotifySelectedKeyboardInputSourceChanged` 时同步输入源轨迹。
    mutating func noteInputSourceChanged(
        currentSourceID: String?,
        isSessionScreenLocked: Bool = false,
        now: Date = Date()
    ) {
        if isSessionScreenLocked && !hasReceivedUnlockSinceLock {
            isScreenLocked = true
        }
        let effectivelyLocked = isScreenLocked || isSessionScreenLocked
        let isOurs = (currentSourceID == targetModeID)
        if isOurs {
            wasAIPinyinSelected = true
            aiPinyinDeselectedAt = nil
            if !isDisplayAsleep && !effectivelyLocked && shouldRestoreAIPinyinOnWake {
                didConfirmRestorePostWake = true
                didAttemptRestorePostWake = false
                shouldRestoreAIPinyinOnWake = false
            }
            return
        }

        // 息屏或锁屏期间系统强制切去 ABC 属于系统行为，不覆盖用户息屏前的选择记录
        if isDisplayAsleep || effectivelyLocked {
            return
        }

        if shouldRestoreAIPinyinOnWake {
            // 若在未锁屏状态下明确切到了非系统键盘布局（如其他中文/日文/第三方输入法），说明是用户主动选择，立即放弃恢复
            let switchedToOtherIME = currentSourceID != nil && !Self.isSystemKeyboardLayout(currentSourceID)
            let withinWakeSettle: Bool = {
                guard let wakeAt = lastWakeOrUnlockAt else { return false }
                let delta = now.timeIntervalSince(wakeAt)
                return delta >= 0 && delta <= wakeSettleWindow
            }()
            if switchedToOtherIME || didConfirmRestorePostWake || !withinWakeSettle {
                // 切往其他输入法、唤醒后已确认恢复过 AI 拼音，或已超出唤醒稳定窗口：立即放弃后续重试
                shouldRestoreAIPinyinOnWake = false
                didAttemptRestorePostWake = false
                wasAIPinyinSelected = false
                aiPinyinDeselectedAt = now
            }
            return
        }

        if wasAIPinyinSelected {
            aiPinyinDeselectedAt = now
        }
        wasAIPinyinSelected = false
    }

    mutating func noteDisplayOrSystemSleep(currentSourceID: String?, now: Date = Date()) {
        isDisplayAsleep = true
        hasReceivedUnlockSinceLock = false
        didConfirmRestorePostWake = false
        didAttemptRestorePostWake = false
        captureRestoreIntentIfApplicable(currentSourceID: currentSourceID, now: now)
    }

    mutating func noteScreenLockedOrSessionResigned(currentSourceID: String?, now: Date = Date()) {
        isScreenLocked = true
        hasReceivedUnlockSinceLock = false
        didConfirmRestorePostWake = false
        didAttemptRestorePostWake = false
        captureRestoreIntentIfApplicable(currentSourceID: currentSourceID, now: now)
    }

    /// 显示器或系统唤醒；返回 `true` 表示当前未锁屏且应安排恢复检查。
    mutating func noteDisplayOrSystemWake(
        isSessionScreenLocked: Bool = false,
        now: Date = Date()
    ) -> Bool {
        isDisplayAsleep = false
        if isSessionScreenLocked {
            isScreenLocked = true
            hasReceivedUnlockSinceLock = false
        }
        lastWakeOrUnlockAt = now
        didAttemptRestorePostWake = false
        return shouldRestoreAIPinyinOnWake && !isScreenLocked
    }

    /// 屏幕解锁或会话重新激活；返回 `true` 表示应安排恢复检查。
    mutating func noteScreenUnlockedOrSessionActive(now: Date = Date()) -> Bool {
        isScreenLocked = false
        isDisplayAsleep = false
        hasReceivedUnlockSinceLock = true
        lastWakeOrUnlockAt = now
        didAttemptRestorePostWake = false
        return shouldRestoreAIPinyinOnWake
    }

    /// 当前是否处于息屏/锁屏或唤醒保护窗口内（此时屏蔽单击 Shift 切换英文，防止敲 Shift 唤醒黑屏导致静默切英文）。
    func shouldSuppressShiftTap(now: Date = Date()) -> Bool {
        if isDisplayAsleep || isScreenLocked {
            return true
        }
        if let wakeAt = lastWakeOrUnlockAt {
            let elapsed = now.timeIntervalSince(wakeAt)
            if elapsed >= 0 && elapsed < shiftToggleSuppressionWindow {
                return true
            }
        }
        return false
    }

    /// 唤醒后定时检查是否需要将系统输入源从 ABC 恢复回 AI 拼音。
    mutating func evaluateRestoreDecision(
        currentSourceID: String?,
        isSecureInputEnabled: Bool,
        isSessionScreenLocked: Bool = false,
        now: Date = Date()
    ) -> RestoreAction {
        guard shouldRestoreAIPinyinOnWake else {
            return .none
        }
        if isSessionScreenLocked {
            // 若已收到明确的解锁通知，单次 CGSession 读数滞后只延后本轮检查，绝不永久锁死 isScreenLocked；
            // 仅在尚未收到解锁通知时同步更新内部锁屏态（供休眠直接落入锁屏场景保留意图）。
            if !hasReceivedUnlockSinceLock {
                isScreenLocked = true
            }
            return .deferRetry
        }
        if hasReceivedUnlockSinceLock && isScreenLocked {
            isScreenLocked = false
        }
        if isDisplayAsleep || isScreenLocked || isSecureInputEnabled {
            return .deferRetry
        }
        if currentSourceID == targetModeID {
            didConfirmRestorePostWake = true
            didAttemptRestorePostWake = false
            shouldRestoreAIPinyinOnWake = false
            wasAIPinyinSelected = true
            aiPinyinDeselectedAt = nil
            return .none
        }
        // 已解锁且非安全输入状态下，若当前已切往非系统 ASCII 布局（如其他中文/日文/第三方输入法），立即尊重用户选择
        if currentSourceID != nil && !Self.isSystemKeyboardLayout(currentSourceID) {
            shouldRestoreAIPinyinOnWake = false
            didAttemptRestorePostWake = false
            wasAIPinyinSelected = false
            aiPinyinDeselectedAt = now
            return .none
        }
        didAttemptRestorePostWake = true
        return .selectAIPinyin
    }

    mutating func noteRestoreSucceeded() {
        didConfirmRestorePostWake = true
        didAttemptRestorePostWake = false
        shouldRestoreAIPinyinOnWake = false
        wasAIPinyinSelected = true
        aiPinyinDeselectedAt = nil
    }

    /// 唤醒重试序列全部结束后收敛状态：若当前仍处于锁屏/息屏状态，保留待恢复意图以便解锁后再恢复；
    /// 否则清空旧标记，避免长时间停留干扰后续手动切换。
    mutating func finishRestoreCycle(isSessionScreenLocked: Bool = false) {
        if isSessionScreenLocked {
            isScreenLocked = true
            hasReceivedUnlockSinceLock = false
        } else if hasReceivedUnlockSinceLock {
            isScreenLocked = false
        }
        if isDisplayAsleep || isScreenLocked {
            didAttemptRestorePostWake = false
            return
        }
        shouldRestoreAIPinyinOnWake = false
        didAttemptRestorePostWake = false
    }

    private mutating func captureRestoreIntentIfApplicable(currentSourceID: String?, now: Date) {
        let activeNow = (currentSourceID == targetModeID)
        let justSwitchedBySystem: Bool = {
            guard let at = aiPinyinDeselectedAt else { return false }
            let delta = now.timeIntervalSince(at)
            return delta >= 0 && delta <= preLockSystemSwitchGraceWindow
        }()
        if activeNow || wasAIPinyinSelected || justSwitchedBySystem {
            shouldRestoreAIPinyinOnWake = true
            wasAIPinyinSelected = true
        }
    }
}

/// Carbon Text Input Source (TIS) 公共封装：供 `--select` 命令行与运行时唤醒恢复共用。
enum InputSourceManager {
    static var defaultBundleID: String {
        Bundle.main.bundleIdentifier ?? "com.zengji.inputmethod.AIPinyin"
    }

    static var defaultModeID: String {
        "\(defaultBundleID).Pinyin"
    }

    static func inputSourceID(_ source: TISInputSource) -> String? {
        guard let raw = TISGetInputSourceProperty(source, kTISPropertyInputSourceID) else {
            return nil
        }
        return Unmanaged<CFString>.fromOpaque(raw).takeUnretainedValue() as String
    }

    static func inputSourceBool(_ source: TISInputSource, _ key: CFString) -> Bool {
        guard let raw = TISGetInputSourceProperty(source, key) else {
            return false
        }
        return Unmanaged<CFBoolean>.fromOpaque(raw).takeUnretainedValue() == kCFBooleanTrue
    }

    static func isSessionScreenLocked() -> Bool {
        guard let dict = CGSessionCopyCurrentDictionary() as? [String: Any],
              let locked = dict["CGSSessionScreenIsLocked"] as? NSNumber else {
            return false
        }
        return locked.boolValue
    }

    static func currentInputSourceID() -> String? {
        guard let current = TISCopyCurrentKeyboardInputSource()?.takeRetainedValue() else {
            return nil
        }
        return inputSourceID(current)
    }

    /// 非阻塞单次尝试启用并选中 AI 拼音输入源，返回调用后是否已选中。
    @discardableResult
    static func enableAndSelectAIPinyinOnce(
        bundleID: String = defaultBundleID,
        modeID: String? = nil,
        bundleURL: URL = Bundle.main.bundleURL
    ) -> Bool {
        let resolvedModeID = modeID ?? "\(bundleID).Pinyin"

        func findSources() -> (parent: TISInputSource?, mode: TISInputSource?) {
            let rawList = TISCreateInputSourceList(nil, true)?.takeRetainedValue() as? [TISInputSource] ?? []
            var parentSource: TISInputSource?
            var modeSource: TISInputSource?
            for src in rawList {
                guard let id = inputSourceID(src) else { continue }
                if id == bundleID {
                    parentSource = src
                } else if id == resolvedModeID {
                    modeSource = src
                }
            }
            return (parentSource, modeSource)
        }

        var (parentSource, modeSource) = findSources()
        if modeSource == nil {
            _ = TISRegisterInputSource(bundleURL as CFURL)
            (parentSource, modeSource) = findSources()
        }

        if let parent = parentSource, !inputSourceBool(parent, kTISPropertyInputSourceIsEnabled) {
            _ = TISEnableInputSource(parent)
        }
        if let mode = modeSource {
            if !inputSourceBool(mode, kTISPropertyInputSourceIsEnabled) {
                _ = TISEnableInputSource(mode)
            }
            _ = TISSelectInputSource(mode)
        }

        return currentInputSourceID() == resolvedModeID
    }
}
