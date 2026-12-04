import Foundation
import UIKit

/// 键盘扩展侧的语音输入状态机，解耦 `AuxVoiceSession` 实现细节以便单元测试。
@MainActor
final class VoiceInputController: NSObject, AuxVoiceSessionDelegate {
    enum VoiceFailure: Equatable {
        case noFullAccess
        case unsupported
        case modelNotInstalled
        case microphoneDenied
        case lowMemory
        case other(String)

        var message: String {
            switch self {
            case .noFullAccess:
                return "请到「设置 › 通用 › 键盘 › 键盘 › AI 拼音」打开「允许完全访问」后使用语音输入"
            case .unsupported:
                return "这台设备不支持离线普通话识别"
            case .modelNotInstalled:
                return "离线语音模型还没下载，请打开 AI 拼音 App 下载（只需一次）"
            case .microphoneDenied:
                return "麦克风权限未开启，请在 AI 拼音 App 或系统设置中允许"
            case .lowMemory:
                return "内存不足，请稍后再试"
            case .other(let msg):
                return "语音识别出错：\(msg)"
            }
        }

        var showsOpenAppLink: Bool {
            switch self {
            case .modelNotInstalled, .microphoneDenied:
                return true
            default:
                return false
            }
        }
    }

    enum Phase: Equatable {
        case idle
        case preparing
        case listening
        case finalizing
        case polishing
        case failed(VoiceFailure)
    }

    private static let evictThresholdBytes = 48 * 1024 * 1024
    private static let minRequiredBytes = 24 * 1024 * 1024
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
    private var session: AuxVoiceSession?
    private var polishGeneration: UInt64 = 0
    private var polishTask: Task<Void, Never>?

    private(set) var phase: Phase = .idle
    private(set) var transcript = ""

    var isActive: Bool { phase != .idle }
    var captureView: UIView? { session?.captureView }

    var onChange: (() -> Void)?
    var onLevel: ((Float) -> Void)?
    var onCommit: ((String) -> Void)?

    init(
        makeSession: @escaping @MainActor (AuxVoiceSessionDelegate) -> AuxVoiceSession?,
        availableMemory: @escaping () -> Int,
        evictHeavyModels: @escaping () -> Void,
        vocabulary: @escaping () -> [String] = { [] },
        correct: @escaping (String) -> String = { $0 },
        polisher: VoicePolishing? = nil,
        polishEnabled: @escaping () -> Bool = { false }
    ) {
        self.makeSession = makeSession
        self.availableMemory = availableMemory
        self.evictHeavyModels = evictHeavyModels
        self.vocabulary = vocabulary
        self.correct = correct
        self.polisher = polisher
        self.polishEnabled = polishEnabled
        super.init()
    }

    func begin(hasFullAccess: Bool) {
        guard hasFullAccess else {
            transcript = ""
            phase = .failed(.noFullAccess)
            onChange?()
            return
        }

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

        if polishEnabled(), let polisher {
            polisher.prewarm()
            if polisher.knownAvailability == nil {
                Task { _ = await polisher.refreshAvailability() }
            }
        }

        transcript = ""
        phase = .preparing
        // 先通知界面展示语音面板并挂载 captureView，再启动隐藏 WKWebView 收音
        onChange?()
        activeSession.start(
            localeIdentifier: Self.defaultLocaleIdentifier,
            contextualStrings: vocabulary(),
            maxDuration: Self.defaultMaxDuration
        )
    }

    func finish() {
        switch phase {
        case .preparing, .listening:
            phase = .finalizing
            onChange?()
            session?.finish()
        case .polishing:
            polishGeneration &+= 1
            polishTask?.cancel()
            polishTask = nil
            let base = transcript
            phase = .idle
            transcript = ""
            if !base.isEmpty {
                onCommit?(base)
            }
            onChange?()
        case .failed:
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
        session?.cancel()
        guard phase != .idle || !transcript.isEmpty else { return }
        phase = .idle
        transcript = ""
        onChange?()
    }

    func releaseSession() {
        cancel()
        session = nil
    }

    // MARK: - AuxVoiceSessionDelegate

    private var acceptsSessionCallbacks: Bool {
        switch phase {
        case .idle, .failed, .polishing:
            return false
        case .preparing, .listening, .finalizing:
            return true
        }
    }

    func voiceSessionDidBeginListening() {
        guard acceptsSessionCallbacks else { return }
        phase = .listening
        onChange?()
    }

    func voiceSessionDidUpdateTranscript(_ text: String) {
        guard acceptsSessionCallbacks else { return }
        transcript = VoiceTextNormalizer.normalize(text)
        onChange?()
    }

    func voiceSessionDidUpdateLevel(_ level: Float) {
        guard acceptsSessionCallbacks else { return }
        onLevel?(level)
    }

    func voiceSessionDidFinish(transcript text: String) {
        guard acceptsSessionCallbacks else { return }
        let base = correct(VoiceTextNormalizer.normalize(text))
        guard !base.isEmpty else {
            phase = .idle
            transcript = ""
            onChange?()
            return
        }

        if polishEnabled(),
           let polisher,
           polisher.knownAvailability == true,
           Self.polishLengthRange.contains(VoicePolishGuard.contentCount(base)) {
            phase = .polishing
            transcript = base
            onChange?()

            polishGeneration &+= 1
            let gen = polishGeneration
            polishTask?.cancel()
            polishTask = Task { @MainActor [weak self] in
                let raw = await polisher.polish(base)
                guard let self, self.polishGeneration == gen, self.phase == .polishing else { return }
                self.polishTask = nil
                let final = raw.flatMap { VoicePolishGuard.accept(original: base, polished: $0) } ?? base
                self.phase = .idle
                self.transcript = ""
                if !final.isEmpty {
                    self.onCommit?(final)
                }
                self.onChange?()
            }
            return
        }

        phase = .idle
        transcript = ""
        onCommit?(base)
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
        case .microphoneDenied:
            failure = .microphoneDenied
        case .captureFailed, .recognitionFailed, .webContentTerminated, .none:
            failure = .other(message)
        }
        phase = .failed(failure)
        onChange?()
    }
}
