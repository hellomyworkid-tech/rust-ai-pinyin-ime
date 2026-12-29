import Foundation
import UIKit

/// 键盘扩展侧的语音输入状态机，解耦 `AuxVoiceSession` 实现细节以便单元测试。
@MainActor
final class VoiceInputController: NSObject, AuxVoiceSessionDelegate {
    enum VoiceFailure: Equatable {
        case openQwenApp
        case noFullAccess
        case unsupported
        case modelNotInstalled
        case senseVoiceModelNotInstalled
        case microphoneDenied
        case lowMemory
        case noAudioCaptured
        case audioProcessingFailed
        case noSpeechDetected
        case nativeRecognitionFailed
        case noValidText
        case other(String)

        var message: String {
            switch self {
            case .openQwenApp: return "录音已暂存。打开 AI 拼音进行本地转写，返回后点麦克风上屏。"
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
            case .openQwenApp, .modelNotInstalled, .senseVoiceModelNotInstalled, .microphoneDenied:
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
            case .openQwenApp, .noFullAccess, .unsupported, .modelNotInstalled,
                 .senseVoiceModelNotInstalled, .microphoneDenied:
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
        case failed(VoiceFailure)
    }

    private static let evictThresholdBytes = 48 * 1024 * 1024
    private static let minRequiredBytes = 24 * 1024 * 1024
    /// 本地 SenseVoice（只读 mmap + ≤ 5.5 秒分段）推理峰值需约 75–85 MiB，叠加安全余量要求卸载重模型后剩余 ≥ 88 MiB
    private static let senseVoiceMinRequiredBytes = 88 * 1024 * 1024
    private static let defaultLocaleIdentifier = "zh_CN"
    private static let defaultMaxDuration: TimeInterval = 180
    private static let polishLengthRange = 6...400

    private let makeSession: @MainActor (AuxVoiceSessionDelegate) -> AuxVoiceSession?
    private let availableMemory: () -> Int
    private let evictHeavyModels: () -> Void
    private let vocabulary: () -> [String]
    private let correct: (String) -> String
    private let polisher: VoicePolishing?
    private let polishEnabled: () -> Bool
    var voiceSettings: () -> IMESettings = { IMESettings() }
    private let asrMode: () -> IMESettings.VoiceASRMode
    private let senseVoiceModelPath: () -> String?
    private var session: AuxVoiceSession?
    private var polishGeneration: UInt64 = 0
    private var polishTask: Task<Void, Never>?
    private var availabilityRefreshTask: Task<Void, Never>?
    private var elapsedTimer: Timer?
    private var listeningSegmentStart: Date?
    private var accumulatedListeningTime: TimeInterval = 0
    private var pendingPartialNotice: String?

    private(set) var phase: Phase = .idle
    private(set) var transcript = ""
    private(set) var activeASRMode: IMESettings.VoiceASRMode = .apple
    private(set) var elapsedSeconds: Int = 0

    var isActive: Bool { phase != .idle }
    var captureView: UIView? { session?.captureView }

    var onChange: (() -> Void)?
    var onLevel: ((Float) -> Void)?
    var onCommit: ((String) -> Void)?
    /// Only streaming engines supply partial hypotheses. The host owns the marked range.
    var onPreview: (@MainActor (String) -> Void)?
    var onDiscardPreview: (@MainActor () -> Void)?
    private var directInsert = false
    private var matchLexicon = true

    private func prepareTranscript(_ text: String) -> String {
        let normalized = VoiceTextNormalizer.normalize(text)
        return matchLexicon && !normalized.isEmpty ? correct(normalized) : normalized
    }
    var onNotice: ((String) -> Void)?

    init(
        makeSession: @escaping @MainActor (AuxVoiceSessionDelegate) -> AuxVoiceSession?,
        availableMemory: @escaping () -> Int,
        evictHeavyModels: @escaping () -> Void,
        vocabulary: @escaping () -> [String] = { [] },
        correct: @escaping (String) -> String = { $0 },
        polisher: VoicePolishing? = nil,
        polishEnabled: @escaping () -> Bool = { false },
        asrMode: @escaping () -> IMESettings.VoiceASRMode = { .apple },
        senseVoiceModelPath: @escaping () -> String? = {
            let model = VoiceASRModelCatalog.defaultModel
            return model.isDownloaded ? model.localURL?.path : nil
        }
    ) {
        self.makeSession = makeSession
        self.availableMemory = availableMemory
        self.evictHeavyModels = evictHeavyModels
        self.vocabulary = vocabulary
        self.correct = correct
        self.polisher = polisher
        self.polishEnabled = polishEnabled
        self.asrMode = asrMode
        self.senseVoiceModelPath = senseVoiceModelPath
        super.init()
    }

    func begin(hasFullAccess: Bool) {
        guard hasFullAccess else {
            transcript = ""
            phase = .failed(.noFullAccess)
            onChange?()
            return
        }

        let config = voiceSettings()
        directInsert = config.voiceDirectInsertEnabled
        matchLexicon = config.voiceLexiconMatchEnabled
        let mode = asrMode()
        activeASRMode = mode

        let resolvedModelPath: String?
        let engineKind: VoiceEngineKind
        var configuration: Data?
        switch mode {
        case .cloud:
            let api = voiceSettings().voiceAPI
            guard api.valid, let data = try? JSONEncoder().encode(api) else {
                phase = .failed(.other("请在 App 中配置云端语音")); onChange?(); return
            }
            configuration = data
            engineKind = .cloud
            resolvedModelPath = nil
        case .qwen3ASR:
            guard let dir = QwenBundle.directory, QwenBundle.installed(dir) else {
                phase = .failed(.senseVoiceModelNotInstalled); onChange?(); return
            }
            let result = QwenBundle.result(dir)
            if QwenBundle.fresh(result), let text = try? String(contentsOf: result, encoding: .utf8), !text.isEmpty {
                do { try FileManager.default.removeItem(at: result) }
                catch { phase = .failed(.other("无法读取共享结果")); onChange?(); return }
                phase = .finalizing
                voiceSessionDidFinish(transcript: text, status: VoiceFinishStatus.ok.rawValue)
                return
            }
            if QwenBundle.fresh(QwenBundle.audio(dir)) {
                phase = .failed(.openQwenApp); onChange?(); return
            }
            engineKind = .qwen3ASR
            resolvedModelPath = dir.path
        case .apple:
            engineKind = .apple
            resolvedModelPath = nil
            let initialAvailable = availableMemory()
            if initialAvailable > 0 && initialAvailable < Self.evictThresholdBytes {
                evictHeavyModels()
                let afterEvict = availableMemory()
                if afterEvict > 0 && afterEvict < Self.minRequiredBytes {
                    transcript = ""
                    phase = .failed(.lowMemory)
                    onChange?()
                    return
                }
            }
        case .senseVoice:
            engineKind = .senseVoice
            guard let path = senseVoiceModelPath(), !path.isEmpty else {
                transcript = ""
                phase = .failed(.senseVoiceModelNotInstalled)
                onChange?()
                return
            }
            resolvedModelPath = path
            // 先让本地选词 LLM 让出内存，确保 SenseVoice 与 Qwen2.5 不会在 177 MiB 键盘进程内同时驻留
            evictHeavyModels()
            let afterEvict = availableMemory()
            if afterEvict > 0 && afterEvict < Self.senseVoiceMinRequiredBytes {
                transcript = ""
                phase = .failed(.lowMemory)
                onChange?()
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
            transcript = ""
            phase = .failed(.other("语音组件加载失败"))
            onChange?()
            return
        }

        if !voiceSettings().voiceAIPolishEnabled, polishEnabled(), let polisher {
            availabilityRefreshTask?.cancel()
            if polisher.knownAvailability == true {
                polisher.prewarm()
                availabilityRefreshTask = Task { _ = await polisher.refreshAvailability() }
            } else {
                availabilityRefreshTask = Task { @MainActor [weak self] in
                    let available = await polisher.refreshAvailability()
                    guard !Task.isCancelled, self != nil, available else { return }
                    polisher.prewarm()
                }
            }
        }

        resetElapsedClock()
        pendingPartialNotice = nil
        transcript = ""
        phase = .preparing
        // 先通知界面展示语音面板并挂载 captureView，再启动隐藏 WKWebView 收音
        onChange?()
        activeSession.start(
            localeIdentifier: Self.defaultLocaleIdentifier,
            contextualStrings: matchLexicon && mode == .apple ? vocabulary() : [],
            maxDuration: mode == .qwen3ASR ? 30 : Self.defaultMaxDuration,
            engineMode: engineKind.rawValue,
            modelPath: resolvedModelPath, cloudConfiguration: configuration
        )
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
        default:
            break
        }
    }

    func finish() {
        switch phase {
        case .preparing, .listening, .paused:
            pauseElapsedClock()
            phase = .finalizing
            onChange?()
            session?.finish()
        case .polishing:
            polishGeneration &+= 1
            polishTask?.cancel()
            polishTask = nil
            let base = transcript
            let notice = pendingPartialNotice
            pendingPartialNotice = nil
            resetElapsedClock()
            phase = .idle
            transcript = ""
            if !base.isEmpty {
                onCommit?(base)
            }
            if let notice {
                onNotice?(notice)
            }
            onChange?()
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

    func cancel() {
        polishGeneration &+= 1
        polishTask?.cancel()
        polishTask = nil
        pendingPartialNotice = nil
        resetElapsedClock()
        session?.cancel()
        onDiscardPreview?()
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
        case .idle, .failed, .polishing:
            return false
        case .preparing, .listening, .paused, .finalizing:
            return true
        }
    }

    func voiceSessionDidBeginListening() {
        guard acceptsSessionCallbacks, phase == .preparing else { return }
        phase = .listening
        resumeElapsedClock()
        onChange?()
    }

    func voiceSessionDidUpdateTranscript(_ text: String) {
        guard acceptsSessionCallbacks else { return }
        let next = directInsert ? prepareTranscript(text) : VoiceTextNormalizer.normalize(text)
        guard next != transcript else { return }
        transcript = next
        if directInsert { onPreview?(next) }
        onChange?()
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
        resetElapsedClock()
        let finishStatus = VoiceFinishStatus(rawValue: status) ?? .ok
        let base = prepareTranscript(text)
        guard !base.isEmpty else {
            onDiscardPreview?()
            pendingPartialNotice = nil
            transcript = ""
            let emptyFailure: VoiceFailure
            switch finishStatus {
            case .noAudioCaptured:
                emptyFailure = .noAudioCaptured
            case .audioProcessingFailed:
                emptyFailure = .audioProcessingFailed
            case .noSpeechDetected:
                emptyFailure = .noSpeechDetected
            case .nativeRecognitionFailed:
                emptyFailure = activeASRMode == .cloud ? .other("云端识别失败，请检查网络和配置") : .nativeRecognitionFailed
            case .stagedForQwen:
                emptyFailure = .openQwenApp
            case .noValidText, .ok, .partialRecognitionFailure:
                emptyFailure = .noValidText
            }
            phase = .failed(emptyFailure)
            onChange?()
            return
        }

        let partialNotice = (finishStatus == .partialRecognitionFailure) ? "部分语音片段未识别" : nil

        let settings = voiceSettings()
        let cloud = settings.voiceAIPolishEnabled ? CloudChat(settings) : nil
        let local = !settings.voiceAIPolishEnabled && polishEnabled() && polisher?.knownAvailability == true
            && Self.polishLengthRange.contains(VoicePolishGuard.contentCount(base))
        if cloud != nil || local {
            let selectedPolisher = self.polisher
            let terms = matchLexicon ? VoiceTerms.relevant(vocabulary(), in: base) : []
            phase = .polishing
            if directInsert && transcript != base { onPreview?(base) }
            transcript = base
            pendingPartialNotice = partialNotice
            onChange?()

            polishGeneration &+= 1
            let gen = polishGeneration
            polishTask?.cancel()
            polishTask = Task { @MainActor [weak self] in
                let raw = await VoiceTerms.$protectedWords.withValue(terms) { () async -> String? in
                    if let cloud { return await cloud.polishTranscript(base) }
                    return await selectedPolisher?.polish(base)
                }
                guard let self, self.polishGeneration == gen, self.phase == .polishing else { return }
                self.polishTask = nil
                let notice = self.pendingPartialNotice
                self.pendingPartialNotice = nil
                let accepted = raw.flatMap { VoicePolishGuard.accept(original: base, polished: $0) }
                let final = accepted.flatMap { value in terms.allSatisfy { value.contains($0) } ? value : nil } ?? base
                self.phase = .idle
                self.transcript = ""
                if !final.isEmpty {
                    self.onCommit?(final)
                }
                if let notice {
                    self.onNotice?(notice)
                }
                self.onChange?()
            }
            return
        }

        pendingPartialNotice = nil
        phase = .idle
        transcript = ""
        onCommit?(base)
        if let partialNotice {
            onNotice?(partialNotice)
        }
        onChange?()
    }

    func voiceSessionDidFail(code: Int, message: String) {
        guard acceptsSessionCallbacks else { return }
        resetElapsedClock()
        onDiscardPreview?()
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
        phase = .failed(failure)
        onChange?()
    }
}
