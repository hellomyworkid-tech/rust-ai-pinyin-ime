import AVFAudio
import Foundation
import Speech

/// Apple Speech 框架（iOS 26+）本地端侧流式转写器。
///
/// 不依赖 UIKit，且不继承 NSObject / 不加 `@objc`，因此可同时编译进 `AIPinyinAux`、主 App、单元测试与 Mac 命令行验证程序。
@MainActor
final class OnDeviceTranscriber {
    enum Failure: Error, Equatable {
        case unsupported
        case modelNotInstalled
        case recognition(String)
    }

    private let analyzer: SpeechAnalyzer
    private let targetFormat: AVAudioFormat
    private let continuation: AsyncStream<AnalyzerInput>.Continuation
    /// 已经定稿的文字，和后面还会变的文字
    private let onTranscript: @MainActor (_ settled: String, _ pending: String) -> Void

    private var resultsTask: Task<Void, Never>?
    private var converter: AVAudioConverter?
    private var converterInputRate: Double = 0
    private var finalized = ""
    private var volatile = ""
    private var isFinished = false
    private(set) var receivedInputSamples = 0
    private(set) var yieldedOutputSamples = 0

    private init(
        analyzer: SpeechAnalyzer,
        targetFormat: AVAudioFormat,
        continuation: AsyncStream<AnalyzerInput>.Continuation,
        onTranscript: @escaping @MainActor (_ settled: String, _ pending: String) -> Void
    ) {
        self.analyzer = analyzer
        self.targetFormat = targetFormat
        self.continuation = continuation
        self.onTranscript = onTranscript
    }

    private static func supportedCandidates(localeIdentifier: String) async -> [(module: any SpeechModule, locale: Locale)] {
        let target = Locale(identifier: localeIdentifier)
        var candidates: [(module: any SpeechModule, locale: Locale)] = []

        // 优先使用 SpeechTranscriber（iOS 26 新一代端到端离线模型）：
        // 实测 60 条真人语音 MER 16.53%（0 丢句），显著优于旧版 DictationTranscriber（49.95%，12/60 丢句）；
        // 个人词库同音专名纠错（如 王芳→王方、小彤→晓彤）已由后端 Rust 引擎 correctVoiceTranscript 承接。
        if SpeechTranscriber.isAvailable,
           let locale = await SpeechTranscriber.supportedLocale(equivalentTo: target) {
            let module = SpeechTranscriber(
                locale: locale,
                transcriptionOptions: [],
                reportingOptions: [.volatileResults],
                attributeOptions: []
            )
            candidates.append((module, locale))
        }
        // 回退到 DictationTranscriber（兼容不支持 SpeechTranscriber 或仅预装旧资产的设备；
        // 不能传入 .shortForm 否则 final 结果为空）
        if let locale = await DictationTranscriber.supportedLocale(equivalentTo: target) {
            let module = DictationTranscriber(
                locale: locale,
                contentHints: [],
                transcriptionOptions: [.punctuation],
                reportingOptions: [.volatileResults],
                attributeOptions: []
            )
            candidates.append((module, locale))
        }
        return candidates
    }

    private static func makeModuleAndLocale(
        localeIdentifier: String,
        requireInstalled: Bool
    ) async -> (module: any SpeechModule, locale: Locale)? {
        let candidates = await supportedCandidates(localeIdentifier: localeIdentifier)
        if !requireInstalled {
            return candidates.first
        }
        for candidate in candidates {
            if await isModuleInstalled(candidate.module, locale: candidate.locale) {
                return candidate
            }
        }
        return nil
    }

    static func makeModule(localeIdentifier: String) async -> (any SpeechModule)? {
        await makeModuleAndLocale(localeIdentifier: localeIdentifier, requireInstalled: false)?.module
    }

    private static func isModuleInstalled(_ module: any SpeechModule, locale: Locale) async -> Bool {
        let reportedInstalled: Bool
        if await AssetInventory.status(forModules: [module]) == .installed {
            reportedInstalled = true
        } else {
            let targetBCP47 = locale.identifier(.bcp47).lowercased()
            if module is SpeechTranscriber {
                let installed = await SpeechTranscriber.installedLocales
                reportedInstalled = installed.contains { $0.identifier(.bcp47).lowercased() == targetBCP47 }
            } else if module is DictationTranscriber {
                let installed = await DictationTranscriber.installedLocales
                reportedInstalled = installed.contains { $0.identifier(.bcp47).lowercased() == targetBCP47 }
            } else {
                reportedInstalled = false
            }
        }
        guard reportedInstalled else {
            return false
        }
        // 部分环境（如 iOS 模拟器或残缺资产状态）会误报已安装但无法返回可用音频格式，
        // 必须同时确认 bestAvailableAudioFormat 非空才视为可运行，否则自动回退下一候选。
        return await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [module]) != nil
    }

    static func modelStatus(localeIdentifier: String) async -> AssetInventory.Status {
        let candidates = await supportedCandidates(localeIdentifier: localeIdentifier)
        guard let primary = candidates.first else {
            return .unsupported
        }
        // 以首选模型（SpeechTranscriber）为准展示安装状态，便于老版本用户从设置页下载升级；
        // 键盘内实际录音（prepare）仍会按候选顺序回退到已安装的旧模型，升级前不中断使用。
        if await isModuleInstalled(primary.module, locale: primary.locale) {
            return .installed
        }
        return await AssetInventory.status(forModules: [primary.module])
    }

    static func installModel(
        localeIdentifier: String,
        progress: @escaping @MainActor (Double) -> Void
    ) async throws {
        guard let (module, locale) = await makeModuleAndLocale(
            localeIdentifier: localeIdentifier,
            requireInstalled: false
        ) else {
            throw Failure.unsupported
        }
        _ = try? await AssetInventory.reserve(locale: locale)
        guard let request = try await AssetInventory.assetInstallationRequest(supporting: [module]) else {
            progress(1.0)
            return
        }
        let pollTask = Task { @MainActor in
            while !Task.isCancelled {
                progress(request.progress.fractionCompleted)
                try? await Task.sleep(for: .milliseconds(300))
            }
        }
        defer { pollTask.cancel() }
        try await request.downloadAndInstall()
        progress(1.0)
    }

    static func prepare(
        localeIdentifier: String,
        contextualStrings: [String] = [],
        onTranscript: @escaping @MainActor (_ settled: String, _ pending: String) -> Void
    ) async throws -> OnDeviceTranscriber {
        let candidates = await supportedCandidates(localeIdentifier: localeIdentifier)
        guard !candidates.isEmpty else {
            throw Failure.unsupported
        }

        var installedCandidates: [(module: any SpeechModule, format: AVAudioFormat)] = []
        for candidate in candidates {
            if await isModuleInstalled(candidate.module, locale: candidate.locale),
               let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [candidate.module]) {
                installedCandidates.append((candidate.module, format))
            }
        }
        guard !installedCandidates.isEmpty else {
            throw Failure.modelNotInstalled
        }

        var lastErrorMessage: String?
        for (module, format) in installedCandidates {
            let analyzer = SpeechAnalyzer(modules: [module])
            if !contextualStrings.isEmpty {
                let context = AnalysisContext()
                context.contextualStrings[.general] = contextualStrings
                try? await analyzer.setContext(context)
            }
            do {
                try await analyzer.prepareToAnalyze(in: format)
            } catch {
                lastErrorMessage = error.localizedDescription
                continue
            }

            let (stream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
            do {
                try await analyzer.start(inputSequence: stream)
            } catch {
                continuation.finish()
                lastErrorMessage = error.localizedDescription
                continue
            }

            let transcriber = OnDeviceTranscriber(
                analyzer: analyzer,
                targetFormat: format,
                continuation: continuation,
                onTranscript: onTranscript
            )
            transcriber.startReadingResults(from: module)
            return transcriber
        }
        throw Failure.recognition(lastErrorMessage ?? "无法启动端侧语音识别")
    }

    private func startReadingResults(from module: any SpeechModule) {
        if let speechModule = module as? SpeechTranscriber {
            resultsTask = Task { [weak self] in
                do {
                    for try await result in speechModule.results {
                        guard let self else { break }
                        let piece = String(result.text.characters)
                        self.handleResult(piece, isFinal: result.isFinal)
                    }
                } catch {
                    // 取消或结束时静默退出
                }
            }
        } else if let dictationModule = module as? DictationTranscriber {
            resultsTask = Task { [weak self] in
                do {
                    for try await result in dictationModule.results {
                        guard let self else { break }
                        let piece = String(result.text.characters)
                        self.handleResult(piece, isFinal: result.isFinal)
                    }
                } catch {
                    // 取消或结束时静默退出
                }
            }
        }
    }

    private func handleResult(_ text: String, isFinal: Bool) {
        if isFinal {
            finalized += text
            volatile = ""
        } else {
            volatile = text
        }
        onTranscript(finalized, volatile)
    }

    func appendPCM16(_ data: Data, sampleRate: Double) {
        guard !isFinished, sampleRate > 0 else { return }
        let frameCount = data.count / MemoryLayout<Int16>.size
        guard frameCount > 0 else { return }
        receivedInputSamples += frameCount

        guard let inFormat = AVAudioFormat(
            commonFormat: .pcmFormatInt16,
            sampleRate: sampleRate,
            channels: 1,
            interleaved: true
        ), let inBuffer = AVAudioPCMBuffer(
            pcmFormat: inFormat,
            frameCapacity: AVAudioFrameCount(frameCount)
        ) else {
            return
        }

        inBuffer.frameLength = AVAudioFrameCount(frameCount)
        data.withUnsafeBytes { raw in
            guard let src = raw.baseAddress, let dst = inBuffer.int16ChannelData?[0] else { return }
            memcpy(dst, src, frameCount * MemoryLayout<Int16>.size)
        }

        if inFormat == targetFormat {
            yieldedOutputSamples += frameCount
            continuation.yield(AnalyzerInput(buffer: inBuffer))
            return
        }

        if converter == nil || converterInputRate != sampleRate {
            converter = AVAudioConverter(from: inFormat, to: targetFormat)
            converterInputRate = sampleRate
        }
        guard let converter else { return }

        let outCapacity = AVAudioFrameCount(Double(frameCount) * targetFormat.sampleRate / sampleRate) + 16
        guard let outBuffer = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: outCapacity) else {
            return
        }

        var fed = false
        var error: NSError?
        let status = converter.convert(to: outBuffer, error: &error) { _, outStatus in
            if fed {
                outStatus.pointee = .noDataNow
                return nil
            }
            fed = true
            outStatus.pointee = .haveData
            return inBuffer
        }

        if status != .error && outBuffer.frameLength > 0 {
            yieldedOutputSamples += Int(outBuffer.frameLength)
            continuation.yield(AnalyzerInput(buffer: outBuffer))
        }
    }

    func flushForPause() {
        // Apple Speech 为实时流式转写，暂停时只需停止推送新帧，已有转写会自动保留
    }

    func finish() async -> String {
        guard !isFinished else { return finalized + volatile }
        isFinished = true
        flushConverterAndAppendTrailingSilence()
        continuation.finish()
        try? await analyzer.finalizeAndFinishThroughEndOfInput()
        if let task = resultsTask {
            await task.value
            resultsTask = nil
        }
        return finalized + volatile
    }

    private func flushConverterAndAppendTrailingSilence() {
        if let converter,
           let drainBuffer = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: 256) {
            var error: NSError?
            let status = converter.convert(to: drainBuffer, error: &error) { _, outStatus in
                outStatus.pointee = .endOfStream
                return nil
            }
            if status != .error && drainBuffer.frameLength > 0 {
                continuation.yield(AnalyzerInput(buffer: drainBuffer))
            }
        }
        // 补 120ms 静音帧，让端侧声学解码器充分收束句末音节
        let silenceFrames = AVAudioFrameCount(max(1, Int(targetFormat.sampleRate * 0.12)))
        if let silence = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: silenceFrames) {
            silence.frameLength = silenceFrames
            if let ch = silence.int16ChannelData?[0] {
                memset(ch, 0, Int(silenceFrames) * MemoryLayout<Int16>.size)
            } else if let ch = silence.floatChannelData?[0] {
                memset(ch, 0, Int(silenceFrames) * MemoryLayout<Float>.size)
            }
            continuation.yield(AnalyzerInput(buffer: silence))
        }
    }

    func cancel() async {
        guard !isFinished else { return }
        isFinished = true
        continuation.finish()
        await analyzer.cancelAndFinishNow()
        resultsTask?.cancel()
        resultsTask = nil
    }
}
