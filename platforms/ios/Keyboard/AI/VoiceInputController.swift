import Foundation
import os
import UIKit

/// 键盘扩展侧的语音输入状态机，解耦 `AuxVoiceSession` 实现细节以便单元测试。
@MainActor
final class VoiceInputController: NSObject, AuxVoiceSessionDelegate {
    enum VoiceFailure: Equatable {
        case noFullAccess
        case unsupported
        case modelNotInstalled
        case senseVoiceModelNotInstalled
        case microphoneDenied
        case lowMemory
        /// 让出本地模型以后还是不够 SenseVoice 用：这台手机给键盘的内存太少，再试也没用
        case senseVoiceLowMemory
        case noAudioCaptured
        case audioProcessingFailed
        case noSpeechDetected
        case nativeRecognitionFailed
        case noValidText
        case other(String)

        var message: String {
            switch self {
            case .noFullAccess:
                return "请到「设置 › 通用 › 键盘 › 键盘 › AI 拼音」打开「允许完全访问」后使用语音输入"
            case .unsupported:
                return "这台设备不支持离线普通话识别"
            case .modelNotInstalled:
                return "系统离线语音模型还没下载，请打开 AI 拼音 App 下载（只需一次）"
            case .senseVoiceModelNotInstalled:
                return "本地语音模型还没下载，请打开 AI 拼音 App 下载，或切换为系统离线语音"
            case .microphoneDenied:
                return "麦克风权限未开启，请在 AI 拼音 App 或系统设置中允许"
            case .lowMemory:
                return "内存不足，请稍后再试"
            case .senseVoiceLowMemory:
                return "内存不够运行本地语音模型，请打开 App 切换为系统离线语音"
            case .noAudioCaptured:
                return "未收到麦克风音频，请重试"
            case .audioProcessingFailed:
                return "音频处理失败，请重试"
            case .noSpeechDetected:
                return "没有听清，请靠近麦克风重试"
            case .nativeRecognitionFailed:
                return "本地语音识别失败，请重试"
            case .noValidText:
                return "未识别到有效语音，请重试"
            case .other(let msg):
                return "语音识别出错：\(msg)"
            }
        }

        var showsOpenAppLink: Bool {
            switch self {
            case .modelNotInstalled, .senseVoiceModelNotInstalled, .senseVoiceLowMemory, .microphoneDenied:
                return true
            default:
                return false
            }
        }

        var canRetry: Bool {
            switch self {
            case .noAudioCaptured, .audioProcessingFailed, .noSpeechDetected,
                 .nativeRecognitionFailed, .noValidText, .lowMemory, .other:
                return true
            case .noFullAccess, .unsupported, .modelNotInstalled,
                 .senseVoiceModelNotInstalled, .senseVoiceLowMemory, .microphoneDenied:
                return false
            }
        }

        var iconSymbol: String {
            switch self {
            case .noSpeechDetected, .noValidText:
                return "waveform.slash"
            case .audioProcessingFailed, .nativeRecognitionFailed:
                return "exclamationmark.triangle.fill"
            default:
                return "mic.slash.fill"
            }
        }
    }

    enum Phase: Equatable {
        case idle
        case preparing
        case listening
        case paused
        case finalizing
        case polishing
        /// 录音已经停了，文字还在，等用户继续、完成或取消。有值表示录音没能进行下去
        case interrupted(VoiceFailure?)
        case failed(VoiceFailure)

        /// 从开始收音到文字上屏（或取消、失败、被打断）之前。被打断后不知道要等多久，先放掉整理用的模型
        var isDictating: Bool {
            switch self {
            case .preparing, .listening, .paused, .finalizing, .polishing: true
            case .idle, .interrupted, .failed: false
            }
        }

        /// 录音停着，点一下就接着录
        var waitsToContinue: Bool {
            switch self {
            case .paused, .interrupted: true
            default: false
            }
        }
    }

    private static let logger = Logger(subsystem: "com.zengji.aipinyin", category: "voice")
    /// Apple 的识别在系统进程里，键盘自己开语音面板只多用几 MB
    private static let minRequiredBytes = 24 * 1024 * 1024
    /// 本地 SenseVoice-Small 启动所需最低剩余内存（68 MiB）：
    /// iPhone 16 Pro Max（iOS 27.2.1）真机连说 10 次实测（含 `malloc_zone_pressure_relief`）：
    /// 20 秒整句冷启动峰值增量 +49.7 MiB，释放后常驻回落并稳定在 +20~23.8 MiB（零增长），
    /// 第 2~10 次 20 秒峰值增量仅 +27.6~28.9 MiB；设为 68 MiB 既为冷启动留足 Jetsam 余量，又避免连续多次语音后误报内存不足。
    private static let senseVoiceMinRequiredBytes = 68 * 1024 * 1024
    /// 剩余内存有这么多，SenseVoice 就能和整理用的 Qwen2.5 一起用，不必先让模型让出来：
    /// 同一台手机（iOS 27.3.1）上连说 3 分钟、边说边整理，比开始前多用约 50 MiB，整段重解 20 秒录音时最多 66 MiB，这样至少还剩 44 MiB
    private static let senseVoiceWithModelBytes = 110 * 1024 * 1024
    /// 识别结果有时一口气来好几次，攒这么久处理一次
    private static let polishAheadInterval: Duration = .milliseconds(300)
    private static let defaultLocaleIdentifier = "zh_CN"
    private static let defaultMaxDuration: TimeInterval = 180
    private static let minPolishLength = 6

    private let makeSession: @MainActor (AuxVoiceSessionDelegate) -> AuxVoiceSession?
    private let availableMemory: () -> Int
    private let evictHeavyModels: () -> Void
    /// 用 Apple 的识别时，内存够不够留着本地模型边说边整理
    private let canKeepModel: () -> Bool
    private let vocabulary: () -> [String]
    private let correct: (String) -> String
    private let polisher: VoicePolishing?
    private let polishEnabled: () -> Bool
    private let asrMode: () -> IMESettings.VoiceASRMode
    private let senseVoiceModelPath: () -> String?
    /// 被打断后最多等识别收尾这么久，过了就留下已经显示的文字
    private let keepResultLimit: Duration
    private var session: AuxVoiceSession?
    private var polishGeneration: UInt64 = 0
    private var polishTask: Task<Void, Never>?
    private var polishAheadTask: Task<Void, Never>?
    private var latestTranscript = (settled: "", pending: "")
    /// 点「说完」的时刻。识别自己结束的（说到时间上限）为 nil
    private var finishRequestedAt: ContinuousClock.Instant?
    private var availabilityRefreshTask: Task<Void, Never>?
    private var elapsedTimer: Timer?
    private var listeningSegmentStart: Date?
    private var accumulatedListeningTime: TimeInterval = 0
    private var pendingPartialNotice: String?
    /// 开始这次录音之前就有的文字（被打断后接着说）
    private var keptText = ""
    /// 说话时被打断：识别收尾以后留着文字，不上屏
    private var keepsResult = false
    private var keepResultTask: Task<Void, Never>?

    private(set) var phase: Phase = .idle {
        didSet {
            // 说完了就不再边说边整理
            if !acceptsSessionCallbacks {
                polishAheadTask?.cancel()
                polishAheadTask = nil
            }
            // 不管怎么结束（上屏、取消、失败、被打断），都放掉模型占的内存
            if oldValue.isDictating, !phase.isDictating { polisher?.endDictation() }
        }
    }
    private(set) var transcript = ""
    private(set) var activeASRMode: IMESettings.VoiceASRMode = .apple
    private(set) var elapsedSeconds: Int = 0

    var isActive: Bool { phase != .idle }
    var captureView: UIView? { session?.captureView }

    var onChange: (() -> Void)?
    var onLevel: ((Float) -> Void)?
    /// 识别结果上屏的唯一出口，所有路径都经 `commit(_:original:)` 发出。
    /// `original` 是整理前的原文，只在整理确实改了字时才有，供键盘显示「还原原文」。
    var onCommit: ((_ text: String, _ original: String?) -> Void)?
    var onNotice: ((String) -> Void)?

    init(
        makeSession: @escaping @MainActor (AuxVoiceSessionDelegate) -> AuxVoiceSession?,
        availableMemory: @escaping () -> Int,
        evictHeavyModels: @escaping () -> Void,
        canKeepModel: @escaping () -> Bool = { true },
        vocabulary: @escaping () -> [String] = { [] },
        correct: @escaping (String) -> String = { $0 },
        polisher: VoicePolishing? = nil,
        polishEnabled: @escaping () -> Bool = { false },
        asrMode: @escaping () -> IMESettings.VoiceASRMode = { .apple },
        senseVoiceModelPath: @escaping () -> String? = {
            let model = VoiceASRModelCatalog.defaultModel
            return model.isDownloaded ? model.localURL?.path : nil
        },
        keepResultLimit: Duration = .seconds(3)
    ) {
        self.makeSession = makeSession
        self.availableMemory = availableMemory
        self.evictHeavyModels = evictHeavyModels
        self.canKeepModel = canKeepModel
        self.vocabulary = vocabulary
        self.correct = correct
        self.polisher = polisher
        self.polishEnabled = polishEnabled
        self.asrMode = asrMode
        self.senseVoiceModelPath = senseVoiceModelPath
        self.keepResultLimit = keepResultLimit
        super.init()
    }

    func begin(hasFullAccess: Bool) {
        resetElapsedClock()
        transcript = ""
        keptText = ""
        guard hasFullAccess else {
            fail(.noFullAccess)
            return
        }
        startRecording()
    }

    /// 开始录音。已有的文字（被打断后接着说）留着，新说的接在后面
    private func startRecording() {
        keptText = transcript
        let mode = asrMode()
        activeASRMode = mode

        let resolvedModelPath: String?
        switch mode {
        case .apple:
            resolvedModelPath = nil
            // 0 表示没有上限（模拟器）
            let shortOfMemory = { [availableMemory] in (1..<Self.minRequiredBytes).contains(availableMemory()) }
            if !canKeepModel() || shortOfMemory() {
                evictHeavyModels()
                if shortOfMemory() {
                    fail(.lowMemory)
                    return
                }
            }
        case .senseVoice:
            guard let path = senseVoiceModelPath(), !path.isEmpty else {
                fail(.senseVoiceModelNotInstalled)
                return
            }
            resolvedModelPath = path
            // 边说边整理要用本地模型，内存够两个一起用就留着，不够就先让它让出来
            let initialAvailable = availableMemory()
            if !polishEnabled() || (initialAvailable > 0 && initialAvailable < Self.senseVoiceWithModelBytes) {
                evictHeavyModels()
            }
            let afterEvict = availableMemory()
            if afterEvict > 0 && afterEvict < Self.senseVoiceMinRequiredBytes {
                fail(.senseVoiceLowMemory)
                return
            }
        }

        let activeSession: AuxVoiceSession
        if let existing = session {
            activeSession = existing
        } else if let created = makeSession(self) {
            session = created
            activeSession = created
        } else {
            fail(.other("语音组件加载失败"))
            return
        }

        refreshPolisherAvailability()
        pendingPartialNotice = nil
        finishRequestedAt = nil
        phase = .preparing
        // 先通知界面展示语音面板并挂载 captureView，再启动隐藏 WKWebView 收音
        onChange?()
        let engineKind: VoiceEngineKind = (mode == .senseVoice) ? .senseVoice : .apple
        activeSession.start(
            localeIdentifier: Self.defaultLocaleIdentifier,
            contextualStrings: vocabulary(),
            maxDuration: Self.defaultMaxDuration,
            engineMode: engineKind.rawValue,
            modelPath: resolvedModelPath
        )
    }

    private func refreshPolisherAvailability() {
        guard polishEnabled(), let polisher else { return }
        availabilityRefreshTask?.cancel()
        availabilityRefreshTask = Task { _ = await polisher.refreshAvailability() }
    }

    /// 出错也不丢已有的文字：有字就停在「已中断」，没有才显示出错卡片
    private func fail(_ failure: VoiceFailure) {
        if transcript.isEmpty {
            resetElapsedClock()
            phase = .failed(failure)
        } else {
            pauseElapsedClock()
            phase = .interrupted(failure)
        }
        onChange?()
    }

    func togglePause() {
        switch phase {
        case .listening:
            pauseElapsedClock()
            phase = .paused
            session?.setPaused(true)
            onChange?()
        case .paused:
            phase = .listening
            resumeElapsedClock()
            session?.setPaused(false)
            onChange?()
        case .interrupted:
            startRecording()
        default:
            break
        }
    }

    func finish() {
        switch phase {
        case .preparing, .listening, .paused:
            finishRequestedAt = .now
            pauseElapsedClock()
            phase = .finalizing
            onChange?()
            session?.finish()
        case .polishing:
            polishGeneration &+= 1
            polishTask?.cancel()
            polishTask = nil
            let base = transcript
            Self.logger.info("voice_polish_commit outcome=manual_skip chars=\(base.count)")
            let notice = pendingPartialNotice
            pendingPartialNotice = nil
            resetElapsedClock()
            phase = .idle
            transcript = ""
            commit(base)
            if let notice {
                onNotice?(notice)
            }
            onChange?()
        case .interrupted:
            finishRequestedAt = .now
            let notice = pendingPartialNotice
            pendingPartialNotice = nil
            conclude(correct(transcript), notice: notice)
        case .failed:
            resetElapsedClock()
            pendingPartialNotice = nil
            phase = .idle
            transcript = ""
            onChange?()
        case .idle, .finalizing:
            break
        }
    }

    private func commit(_ text: String, original: String? = nil) {
        guard !text.isEmpty else { return }
        onCommit?(text, original == text ? nil : original)
    }

    func cancel() {
        polishGeneration &+= 1
        polishTask?.cancel()
        polishTask = nil
        pendingPartialNotice = nil
        keepsResult = false
        keepResultTask?.cancel()
        keepResultTask = nil
        keptText = ""
        resetElapsedClock()
        session?.cancel()
        guard phase != .idle || !transcript.isEmpty else { return }
        phase = .idle
        transcript = ""
        onChange?()
    }

    func releaseSession() {
        availabilityRefreshTask?.cancel()
        availabilityRefreshTask = nil
        cancel()
        session = nil
    }

    // MARK: - 被打断

    /// 宿主失活（下拉控制中心、通知中心，切走应用）：停止录音，文字留在面板上，不上屏。
    /// 第一次请求麦克风权限时弹出的系统窗口也会走到这里，所以准备阶段不动
    func hostWillResignActive() {
        switch phase {
        case .listening, .paused:
            pauseElapsedClock()
            keepResult()
            phase = .finalizing
            onChange?()
            session?.finish()
        case .finalizing:
            if !keepsResult { keepResult() }
        case .polishing:
            polishGeneration &+= 1
            polishTask?.cancel()
            polishTask = nil
            phase = .interrupted(nil)
            onChange?()
        case .failed:
            cancel()
        case .idle, .preparing, .interrupted:
            break
        }
    }

    private func keepResult() {
        keepsResult = true
        keepResultTask?.cancel()
        keepResultTask = Task { [weak self, keepResultLimit] in
            try? await Task.sleep(for: keepResultLimit)
            guard let self, !Task.isCancelled else { return }
            session?.cancel()
            endKeeping("")
        }
    }

    /// `text` 为空表示没有等到最后的结果：留着已经显示的
    private func endKeeping(_ text: String) {
        keepsResult = false
        keepResultTask?.cancel()
        keepResultTask = nil
        if !text.isEmpty { transcript = text }
        if transcript.isEmpty {
            resetElapsedClock()
            phase = .idle
        } else {
            phase = .interrupted(nil)
        }
        onChange?()
    }

    /// 键盘收起或换了输入框：交出已识别的文字，结束这次语音
    func endKeepingText() -> String? {
        let text = transcript
        cancel()
        return text.isEmpty ? nil : text
    }

    /// 接回之前留下的文字。不开麦克风，等用户点继续或完成
    func restore(_ text: String) {
        guard phase == .idle, !text.isEmpty else { return }
        activeASRMode = asrMode()
        resetElapsedClock()
        pendingPartialNotice = nil
        keptText = ""
        transcript = text
        phase = .interrupted(nil)
        // 新的控制器里整理器还不知道本地模型能不能用：现在就问，免得接回来的文字不经整理直接上屏
        refreshPolisherAvailability()
        onChange?()
    }

    // MARK: - 录制计时

    private func resumeElapsedClock() {
        listeningSegmentStart = Date()
        elapsedTimer?.invalidate()
        elapsedTimer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.tickElapsedClock()
            }
        }
        tickElapsedClock()
    }

    private func pauseElapsedClock() {
        if let start = listeningSegmentStart {
            accumulatedListeningTime += max(0, Date().timeIntervalSince(start))
            listeningSegmentStart = nil
        }
        elapsedTimer?.invalidate()
        elapsedTimer = nil
        let next = Int(accumulatedListeningTime)
        if next != elapsedSeconds {
            elapsedSeconds = next
        }
    }

    private func resetElapsedClock() {
        elapsedTimer?.invalidate()
        elapsedTimer = nil
        listeningSegmentStart = nil
        accumulatedListeningTime = 0
        elapsedSeconds = 0
    }

    private func tickElapsedClock() {
        guard phase == .listening else { return }
        let live = listeningSegmentStart.map { max(0, Date().timeIntervalSince($0)) } ?? 0
        let next = Int(accumulatedListeningTime + live)
        if next != elapsedSeconds {
            elapsedSeconds = next
            onChange?()
        }
    }

    // MARK: - AuxVoiceSessionDelegate

    private var acceptsSessionCallbacks: Bool {
        switch phase {
        case .idle, .failed, .polishing, .interrupted:
            return false
        case .preparing, .listening, .paused, .finalizing:
            return true
        }
    }

    /// 接在被打断之前的文字后面。中文之间多出来的空格由规范化去掉
    private func afterKept(_ text: String) -> String {
        keptText.isEmpty ? text : keptText + " " + text
    }

    func voiceSessionDidBeginListening() {
        guard acceptsSessionCallbacks, phase == .preparing else { return }
        phase = .listening
        resumeElapsedClock()
        onChange?()
        if polishEnabled() { polisher?.prewarm() }
    }

    func voiceSessionDidUpdateTranscript(settled: String, pending: String) {
        guard acceptsSessionCallbacks else { return }
        let settled = afterKept(settled)
        transcript = VoiceTextNormalizer.normalize(settled + pending)
        onChange?()
        latestTranscript = (settled, pending)
        guard !keepsResult, polishAheadTask == nil, let polisher, polishEnabled() else { return }
        polishAheadTask = Task { [weak self] in
            try? await Task.sleep(for: Self.polishAheadInterval)
            guard let self, !Task.isCancelled else { return }
            polishAheadTask = nil
            guard !keepsResult else { return }
            let (settled, pending) = latestTranscript
            // 和说完时整理的是同一份文字（规范化、按个人词库纠错之后），整理好的句子才接得上
            let text = correct(VoiceTextNormalizer.normalize(settled + pending))
            let settledText = correct(VoiceTextNormalizer.normalize(settled))
            polisher.polishAhead(text, settledCount: text.commonPrefix(with: settledText).count)
        }
    }

    func voiceSessionDidUpdateLevel(_ level: Float) {
        guard phase == .listening else { return }
        onLevel?(level)
    }

    func voiceSessionDidFinish(transcript text: String) {
        voiceSessionDidFinish(transcript: text, status: VoiceFinishStatus.ok.rawValue)
    }

    func voiceSessionDidFinish(transcript text: String, status: Int) {
        guard acceptsSessionCallbacks else { return }
        let finishStatus = VoiceFinishStatus(rawValue: status) ?? .ok
        let heard = VoiceTextNormalizer.normalize(text)
        let full = VoiceTextNormalizer.normalize(afterKept(text))
        let partialNotice = (finishStatus == .partialRecognitionFailure) ? "部分语音片段未识别" : nil
        if keepsResult {
            pendingPartialNotice = partialNotice
            endKeeping(heard.isEmpty ? "" : full)
            return
        }
        let base = correct(full)
        // 这次录音显示过字、最后却没有结果：也算出错，不能只上屏之前留下的那段
        let lostShownText = heard.isEmpty && transcript != keptText
        // 接着说的这一段没有收到声音，或识别、音频处理失败了（还没显示过字）：也要让用户知道，不能悄悄只上屏前一段
        let recordingFailed = heard.isEmpty
            && (finishStatus == .nativeRecognitionFailed || finishStatus == .audioProcessingFailed
                || finishStatus == .noAudioCaptured)
        guard !base.isEmpty, !lostShownText, !recordingFailed else {
            pendingPartialNotice = nil
            let emptyFailure: VoiceFailure
            switch finishStatus {
            case .noAudioCaptured:
                emptyFailure = .noAudioCaptured
            case .audioProcessingFailed:
                emptyFailure = .audioProcessingFailed
            case .noSpeechDetected:
                emptyFailure = .noSpeechDetected
            case .nativeRecognitionFailed:
                emptyFailure = .nativeRecognitionFailed
            case .noValidText, .ok, .partialRecognitionFailure:
                emptyFailure = .noValidText
            }
            fail(emptyFailure)
            return
        }
        conclude(base, notice: partialNotice)
    }

    /// 录音和识别都结束了：该整理的整理，然后上屏
    private func conclude(_ base: String, notice partialNotice: String?) {
        resetElapsedClock()
        let contentLen = VoicePolishGuard.contentCount(base)

        if polishEnabled(),
           let polisher,
           polisher.knownAvailability == true {
            if contentLen >= Self.minPolishLength {
                phase = .polishing
                transcript = base
                pendingPartialNotice = partialNotice
                onChange?()

                polishGeneration &+= 1
                let gen = polishGeneration, start = finishRequestedAt ?? .now
                polishTask?.cancel()
                polishTask = Task { @MainActor [weak self] in
                    let raw = await polisher.polish(base, since: start)
                    guard let self, self.polishGeneration == gen, self.phase == .polishing else { return }
                    self.polishTask = nil
                    let notice = self.pendingPartialNotice
                    self.pendingPartialNotice = nil
                    let accepted = raw.flatMap { VoicePolishGuard.accept(original: base, polished: $0) }
                    let final = accepted ?? base
                    Self.logger.info(
                        "voice_polish_commit outcome=\(accepted != nil ? "polished" : "guard_fallback", privacy: .public) inChars=\(base.count) outChars=\(final.count)"
                    )
                    self.phase = .idle
                    self.transcript = ""
                    self.commit(final, original: base)
                    if let notice {
                        self.onNotice?(notice)
                    }
                    self.onChange?()
                }
                return
            } else {
                // 短句（< 6 字）仅开放窄范围孤立「呃」清理，不进入整套口语规则与 LLM，避免误伤「额度不足」「嗯嗯」「那个，放这里」
                let narrow = VoiceRulePolisher.stripIsolatedEr(base)
                let final: String
                if narrow != base, let accepted = VoicePolishGuard.accept(original: base, polished: narrow) {
                    final = accepted
                    Self.logger.info("voice_polish_commit outcome=short_er_clean inChars=\(base.count) outChars=\(final.count)")
                } else {
                    final = base
                }
                pendingPartialNotice = nil
                phase = .idle
                transcript = ""
                commit(final, original: base)
                if let partialNotice {
                    onNotice?(partialNotice)
                }
                onChange?()
                return
            }
        }

        pendingPartialNotice = nil
        phase = .idle
        transcript = ""
        commit(base)
        if let partialNotice {
            onNotice?(partialNotice)
        }
        onChange?()
    }

    func voiceSessionDidFail(code: Int, message: String) {
        guard acceptsSessionCallbacks else { return }
        let failure: VoiceFailure
        switch VoiceErrorCode(rawValue: code) {
        case .unsupported:
            failure = .unsupported
        case .modelNotInstalled:
            failure = .modelNotInstalled
        case .senseVoiceModelNotInstalled:
            failure = .senseVoiceModelNotInstalled
        case .microphoneDenied:
            failure = .microphoneDenied
        case .captureFailed, .recognitionFailed, .webContentTerminated, .none:
            failure = .other(message)
        }
        if keepsResult { endKeeping("") } else { fail(failure) }
    }
}
