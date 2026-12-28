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

    private(set) var isDisplayAsleep: Bool = false
    private(set) var isScreenLocked: Bool = false
    private(set) var lastWakeOrUnlockAt: Date?
    private(set) var wasAIPinyinSelected: Bool = false
    private(set) var aiPinyinDeselectedAt: Date?
    private(set) var shouldRestoreAIPinyinOnWake: Bool = false
    private var didConfirmRestorePostWake: Bool = false

    init(
        targetModeID: String = InputSourceManager.defaultModeID,
        shiftToggleSuppressionWindow: TimeInterval = 1.0,
        preLockSystemSwitchGraceWindow: TimeInterval = 2.5
    ) {
        self.targetModeID = targetModeID
        self.shiftToggleSuppressionWindow = shiftToggleSuppressionWindow
        self.preLockSystemSwitchGraceWindow = preLockSystemSwitchGraceWindow
    }

    mutating func noteInitialInputSource(_ sourceID: String?) {
        wasAIPinyinSelected = (sourceID == targetModeID)
        aiPinyinDeselectedAt = nil
    }

    mutating func noteAIPinyinActivated(now: Date = Date()) {
        wasAIPinyinSelected = true
        aiPinyinDeselectedAt = nil
        if !isDisplayAsleep && !isScreenLocked && shouldRestoreAIPinyinOnWake {
            didConfirmRestorePostWake = true
            shouldRestoreAIPinyinOnWake = false
        }
        _ = now
    }

    /// 收到 `kTISNotifySelectedKeyboardInputSourceChanged` 时同步输入源轨迹。
    mutating func noteInputSourceChanged(currentSourceID: String?, now: Date = Date()) {
        let isOurs = (currentSourceID == targetModeID)
        if isOurs {
            wasAIPinyinSelected = true
            aiPinyinDeselectedAt = nil
            if !isDisplayAsleep && !isScreenLocked && shouldRestoreAIPinyinOnWake {
                didConfirmRestorePostWake = true
                shouldRestoreAIPinyinOnWake = false
            }
            return
        }

        // 息屏或锁屏期间系统强制切去 ABC 属于系统行为，不覆盖用户息屏前的选择记录
        if isDisplayAsleep || isScreenLocked {
            return
        }

        if shouldRestoreAIPinyinOnWake {
            let withinWakeSettle: Bool = {
                guard let wakeAt = lastWakeOrUnlockAt else { return false }
                let delta = now.timeIntervalSince(wakeAt)
                return delta >= 0 && delta <= 5.0
            }()
            if didConfirmRestorePostWake || !withinWakeSettle {
                // 唤醒后已确认恢复过 AI 拼音，或已超出唤醒稳定窗口，说明是用户主动切走，立即放弃后续重试
                shouldRestoreAIPinyinOnWake = false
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
        didConfirmRestorePostWake = false
        captureRestoreIntentIfApplicable(currentSourceID: currentSourceID, now: now)
    }

    mutating func noteScreenLockedOrSessionResigned(currentSourceID: String?, now: Date = Date()) {
        isScreenLocked = true
        didConfirmRestorePostWake = false
        captureRestoreIntentIfApplicable(currentSourceID: currentSourceID, now: now)
    }

    /// 显示器或系统唤醒；返回 `true` 表示当前未锁屏且应安排恢复检查。
    mutating func noteDisplayOrSystemWake(now: Date = Date()) -> Bool {
        isDisplayAsleep = false
        lastWakeOrUnlockAt = now
        return shouldRestoreAIPinyinOnWake && !isScreenLocked
    }

    /// 屏幕解锁或会话重新激活；返回 `true` 表示应安排恢复检查。
    mutating func noteScreenUnlockedOrSessionActive(now: Date = Date()) -> Bool {
        isScreenLocked = false
        isDisplayAsleep = false
        lastWakeOrUnlockAt = now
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
        now: Date = Date()
    ) -> RestoreAction {
        guard shouldRestoreAIPinyinOnWake else {
            return .none
        }
        if isDisplayAsleep || isScreenLocked || isSecureInputEnabled {
            return .deferRetry
        }
        if currentSourceID == targetModeID {
            didConfirmRestorePostWake = true
            shouldRestoreAIPinyinOnWake = false
            wasAIPinyinSelected = true
            aiPinyinDeselectedAt = nil
            return .none
        }
        _ = now
        return .selectAIPinyin
    }

    mutating func noteRestoreSucceeded() {
        didConfirmRestorePostWake = true
        shouldRestoreAIPinyinOnWake = false
        wasAIPinyinSelected = true
        aiPinyinDeselectedAt = nil
    }

    /// 唤醒重试序列全部结束后收敛状态，避免长时间停留的旧标记干扰后续手动切换。
    mutating func finishRestoreCycle() {
        shouldRestoreAIPinyinOnWake = false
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
        _ = TISRegisterInputSource(bundleURL as CFURL)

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
