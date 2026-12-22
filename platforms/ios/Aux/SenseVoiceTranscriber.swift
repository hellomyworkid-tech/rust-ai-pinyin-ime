import AVFAudio
import Foundation
import os

@_silgen_name("ime_sv_load")
private func ime_sv_load(_ modelPath: UnsafePointer<CChar>, _ useITN: Int32) -> UnsafeMutableRawPointer?

@_silgen_name("ime_sv_free")
private func ime_sv_free(_ handle: UnsafeMutableRawPointer?)

@_silgen_name("ime_sv_transcribe_pcm16")
private func ime_sv_transcribe_pcm16(
    _ handle: UnsafeMutableRawPointer?,
    _ samples: UnsafePointer<Int16>,
    _ nSamples: Int32,
    _ lang: UnsafePointer<CChar>?,
    _ nThreads: Int32
) -> UnsafeMutablePointer<CChar>?

@_silgen_name("ime_sv_free_string")
private func ime_sv_free_string(_ text: UnsafeMutablePointer<CChar>?)

/// 基于 `SenseVoice.cpp`（只读 mmap + CPU 后端）的端侧离线语音识别器。
///
/// 特点：
/// - 权重文件通过只读 `mmap` 映射，不计入 iOS 键盘扩展的 `phys_footprint`；
/// - 说话期间经由 `VoiceAudioChunker` 控制实时预览窗口 ≤ 5.5 秒，保证边说边出字；
/// - 编码器与 CTC 内存优化后 25 秒整段峰值仅 ~57 MiB：单段连续说话（≤ 25 秒）且触发过分段切分时，
///   在松手结束前跳过重复尾段解码、直接做一次整段重新识别并用无接缝结果替换分段拼接文本，消除“在说话中间被切断”的断句与错字问题；
/// - `finish()` / `cancel()` 完成后立即调用 `ime_sv_free` 释放计算图缓冲，把内存交还给后续的本地 LLM 整理或选词。
@MainActor
final class SenseVoiceTranscriber {
    nonisolated private static let targetSampleRate: Double = 16_000
    nonisolated private static let inferenceThreads: Int32 = 4
    /// 整段重解连续音频缓冲上限（25 秒 @ 16 kHz ≈ 800 KB Int16；真模型实测 20 秒峰值 50.8 MiB、30 秒峰值 63.3 MiB，25 秒约 57 MiB）
    nonisolated private static let maxFullUtteranceSamples: Int = 16_000 * 25
    nonisolated private static let minFullUtteranceSamples: Int = 1_600

    /// 跨线程共享的原生句柄与取消标志：所有 `ime_sv_*` 调用都在同一条串行队列上执行，确保无数据竞争。
    private final class NativeRuntime: @unchecked Sendable {
        let queue = DispatchQueue(label: "com.zengji.aipinyin.sensevoice", qos: .userInitiated)
        private let cancelLock = OSAllocatedUnfairLock(initialState: false)
        private var handle: UnsafeMutableRawPointer?

        var isCancelled: Bool {
            cancelLock.withLock { $0 }
        }

        func markCancelled() {
            cancelLock.withLock { $0 = true }
        }

        func load(modelPath: String) async throws {
            try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
                queue.async {
                    guard !self.isCancelled else {
                        cont.resume(throwing: OnDeviceTranscriber.Failure.recognition("已取消加载"))
                        return
                    }
                    let loaded = modelPath.withCString { ime_sv_load($0, 1) }
                    guard let loaded else {
                        cont.resume(throwing: OnDeviceTranscriber.Failure.recognition("本地语音模型加载失败，请尝试重新下载"))
                        return
                    }
                    self.handle = loaded
                    cont.resume(returning: ())
                }
            }
        }

        func decodeSegment(_ samples: [Int16], language: String = "auto") async -> String? {
            await withCheckedContinuation { (cont: CheckedContinuation<String?, Never>) in
                queue.async {
                    guard !self.isCancelled, let handle = self.handle, !samples.isEmpty else {
                        cont.resume(returning: nil)
                        return
                    }
                    let result: String? = samples.withUnsafeBufferPointer { buf in
                        guard let base = buf.baseAddress else { return nil }
                        let raw = language.withCString { langPtr in
                            ime_sv_transcribe_pcm16(handle, base, Int32(buf.count), langPtr, SenseVoiceTranscriber.inferenceThreads)
                        }
                        guard let raw else { return nil }
                        defer { ime_sv_free_string(raw) }
                        return String(cString: raw)
                    }
                    cont.resume(returning: result)
                }
            }
        }

        func release() async {
            await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
                queue.async {
                    if let h = self.handle {
                        self.handle = nil
                        ime_sv_free(h)
                    }
                    cont.resume(returning: ())
                }
            }
        }

        deinit {
            if let h = handle {
                handle = nil
                ime_sv_free(h)
            }
        }
    }

    struct FinishSummary: Equatable {
        let transcript: String
        let status: VoiceFinishStatus
        let receivedChunks: Int
        let receivedInputSamples: Int
        let convertedSamples: Int
        let dispatchedSegments: Int
        let dispatchedSamples: Int
        let nativeFailureCount: Int
        let emptyReturnCount: Int
        let filteredEmptyCount: Int
        let meaningfulSegmentCount: Int
        /// 仅含切分原因、停顿/谷底数值与段末标点编码（不含任何原文），用于定位假句界来源
        let segmentTimeline: String
        let chunkerDiagnostics: VoiceAudioChunker.Diagnostics
    }

    private let runtime: NativeRuntime
    private let targetFormat: AVAudioFormat
    private let onTranscript: @MainActor (String) -> Void

    private var converter: AVAudioConverter?
    private var converterInputRate: Double = 0
    private var chunker = VoiceAudioChunker()
    private var committedSegments: [VoiceAudioChunker.CommittedSegment] = []
    /// 当前连续说话区间的完整 16 kHz PCM 缓冲（至多 25 秒），供结束时整段重解以消除分段切口
    private var currentSpanPCM: [Int16] = []
    private var spanExceededCap = false
    private var spanDispatchedCount = 0
    private var spanStartSegmentIndex = 0
    private var fullUtteranceRedecoded = false
    private var lastObservedRejectedCount = 0
    private var hadRejectedBeforeNextDispatch = false
    private var hadGapBeforeNextCommitted = false
    private var decodeTailTask: Task<Void, Never>?
    private var isFinished = false

    private var receivedChunks = 0
    private var receivedInputSamples = 0
    private var convertedSamples = 0
    private var dispatchedSegments = 0
    private var dispatchedSamples = 0
    private var nativeFailureCount = 0
    private var emptyReturnCount = 0
    private var filteredEmptyCount = 0
    private var meaningfulSegmentCount = 0

    private init(
        runtime: NativeRuntime,
        targetFormat: AVAudioFormat,
        onTranscript: @escaping @MainActor (String) -> Void
    ) {
        self.runtime = runtime
        self.targetFormat = targetFormat
        self.onTranscript = onTranscript
    }

    static func prepare(
        modelPath: String,
        onTranscript: @escaping @MainActor (String) -> Void
    ) async throws -> SenseVoiceTranscriber {
        guard !modelPath.isEmpty, FileManager.default.fileExists(atPath: modelPath) else {
            throw OnDeviceTranscriber.Failure.modelNotInstalled
        }
        guard let targetFormat = AVAudioFormat(
            commonFormat: .pcmFormatInt16,
            sampleRate: targetSampleRate,
            channels: 1,
            interleaved: true
        ) else {
            throw OnDeviceTranscriber.Failure.recognition("无法初始化 16 kHz 音频格式")
        }

        let runtime = NativeRuntime()
        try await runtime.load(modelPath: modelPath)
        return SenseVoiceTranscriber(
            runtime: runtime,
            targetFormat: targetFormat,
            onTranscript: onTranscript
        )
    }

    func appendPCM16(_ data: Data, sampleRate: Double) {
        guard !isFinished, sampleRate > 0 else { return }
        let frameCount = data.count / MemoryLayout<Int16>.size
        guard frameCount > 0 else { return }
        receivedChunks += 1
        receivedInputSamples += frameCount

        let samples16k = resampleTo16kPCM16(data, sampleRate: sampleRate)
        guard !samples16k.isEmpty else { return }
        convertedSamples += samples16k.count
        recordSpanPCM(samples16k)
        let segments = chunker.appendSegments(samples16k)
        observeChunkerRejections()
        for seg in segments {
            enqueueSegmentDecode(seg)
        }
    }

    private func recordSpanPCM(_ samples: [Int16]) {
        guard !spanExceededCap, !samples.isEmpty else { return }
        if currentSpanPCM.count + samples.count > Self.maxFullUtteranceSamples {
            spanExceededCap = true
            currentSpanPCM.removeAll(keepingCapacity: false)
            return
        }
        currentSpanPCM.append(contentsOf: samples)
    }

    private func resetCurrentSpanForNextUtterance() {
        currentSpanPCM.removeAll(keepingCapacity: false)
        spanExceededCap = false
        spanDispatchedCount = 0
        spanStartSegmentIndex = committedSegments.count
    }

    func flushForPause() {
        guard !isFinished else { return }
        let drained = flushConverter()
        if !drained.isEmpty {
            convertedSamples += drained.count
            recordSpanPCM(drained)
            let ready = chunker.appendSegments(drained)
            observeChunkerRejections()
            for seg in ready {
                enqueueSegmentDecode(seg)
            }
        }
        // 重建重采样滤波器状态，避免暂停前后的残余抽头互相污染
        converter?.reset()
        let segment = chunker.flushSegmentForPause()
        observeChunkerRejections()
        // 手动暂停前若该段已跨越多个切片且在 25 秒内，跳过尾段重复解码、直接做一次整段重解（仅在重解失败时回退解码尾段）
        let totalPausedChunks = spanDispatchedCount + (segment != nil ? 1 : 0)
        let shouldRedecodePaused = !spanExceededCap
            && totalPausedChunks >= 2
            && currentSpanPCM.count >= Self.minFullUtteranceSamples
        let pausedPCM = shouldRedecodePaused ? currentSpanPCM : []
        currentSpanPCM.removeAll(keepingCapacity: false)
        spanExceededCap = false
        spanDispatchedCount = 0
        if shouldRedecodePaused {
            let startIdx = spanStartSegmentIndex
            let fallbackRejected = hadRejectedBeforeNextDispatch
            hadRejectedBeforeNextDispatch = false
            let previous = decodeTailTask
            let runtime = self.runtime
            decodeTailTask = Task { @MainActor [weak self] in
                await previous?.value
                guard let self, !Task.isCancelled, !runtime.isCancelled else { return }
                let ok = await self.applyFullUtteranceRedecode(samples: pausedPCM, replacingFrom: startIdx, isFinal: false)
                if !ok, let segment {
                    await self.decodeAndCommitSegment(segment, hadRejectedBefore: fallbackRejected)
                }
                self.spanStartSegmentIndex = self.committedSegments.count
            }
        } else {
            if let segment {
                enqueueSegmentDecode(segment)
            }
            let previous = decodeTailTask
            decodeTailTask = Task { @MainActor [weak self] in
                await previous?.value
                guard let self else { return }
                self.spanStartSegmentIndex = self.committedSegments.count
            }
        }
    }

    func finish() async -> String {
        await finishWithSummary().transcript
    }

    func finishWithSummary() async -> FinishSummary {
        if !isFinished {
            isFinished = true

            // 冲刷重采样滤波器尾帧 + 剩余音频缓冲区
            let drained = flushConverter()
            if !drained.isEmpty {
                convertedSamples += drained.count
                recordSpanPCM(drained)
                let ready = chunker.appendSegments(drained)
                observeChunkerRejections()
                for seg in ready {
                    enqueueSegmentDecode(seg)
                }
            }
            let tail = chunker.finishSegment()
            observeChunkerRejections()

            // 连续说话触发过 ≥ 2 次分段（含尾段）且总长 ≤ 25 秒时，跳过单独解码尾段，直接整段重解以节省收尾等待耗时；
            // 仅当整段重解失败或返回空串时，才回退解码尾段兜底，保证绝不丢字。
            let totalSpanChunks = spanDispatchedCount + (tail != nil ? 1 : 0)
            let shouldRedecode = !spanExceededCap
                && totalSpanChunks >= 2
                && currentSpanPCM.count >= Self.minFullUtteranceSamples
                && !runtime.isCancelled
            let fullSamples = shouldRedecode ? currentSpanPCM : []
            currentSpanPCM.removeAll(keepingCapacity: false)

            if shouldRedecode {
                let fallbackRejected = hadRejectedBeforeNextDispatch
                hadRejectedBeforeNextDispatch = false
                if let pending = decodeTailTask {
                    await pending.value
                    decodeTailTask = nil
                }
                let ok = await applyFullUtteranceRedecode(
                    samples: fullSamples,
                    replacingFrom: spanStartSegmentIndex,
                    isFinal: true
                )
                if !ok, let tail {
                    await decodeAndCommitSegment(tail, hadRejectedBefore: fallbackRejected)
                }
            } else {
                if let tail {
                    enqueueSegmentDecode(tail)
                }
                if let pending = decodeTailTask {
                    await pending.value
                    decodeTailTask = nil
                }
            }

            // 立即释放 SenseVoice 计算图缓冲与 mmap，把内存空间还给后续本地 LLM 语音整理与选词
            await runtime.release()
        }

        let joined = VoiceAudioChunker.joinCommittedSegments(committedSegments, isFinal: true)
        let baseTimeline = Self.formatSegmentTimeline(committedSegments)
        let timeline = fullUtteranceRedecoded ? "\(baseTimeline)|full" : baseTimeline
        let status: VoiceFinishStatus
        if !joined.isEmpty {
            status = nativeFailureCount > 0 ? .partialRecognitionFailure : .ok
        } else if receivedInputSamples == 0 {
            status = .noAudioCaptured
        } else if convertedSamples == 0 {
            status = .audioProcessingFailed
        } else if dispatchedSegments == 0 {
            status = .noSpeechDetected
        } else if nativeFailureCount > 0 && emptyReturnCount == 0 && filteredEmptyCount == 0 {
            status = .nativeRecognitionFailed
        } else {
            status = .noValidText
        }

        return FinishSummary(
            transcript: joined,
            status: status,
            receivedChunks: receivedChunks,
            receivedInputSamples: receivedInputSamples,
            convertedSamples: convertedSamples,
            dispatchedSegments: dispatchedSegments,
            dispatchedSamples: dispatchedSamples,
            nativeFailureCount: nativeFailureCount,
            emptyReturnCount: emptyReturnCount,
            filteredEmptyCount: filteredEmptyCount,
            meaningfulSegmentCount: meaningfulSegmentCount,
            segmentTimeline: timeline,
            chunkerDiagnostics: chunker.diagnostics
        )
    }

    func cancel() async {
        guard !isFinished else { return }
        isFinished = true
        runtime.markCancelled()
        chunker.reset()
        currentSpanPCM.removeAll(keepingCapacity: false)
        spanExceededCap = false
        spanDispatchedCount = 0
        decodeTailTask?.cancel()
        if let pending = decodeTailTask {
            await pending.value
            decodeTailTask = nil
        }
        await runtime.release()
    }

    // MARK: - 串行分段调度

    private func observeChunkerRejections() {
        let currentRejected = chunker.diagnostics.rejectedSegmentCount
        if currentRejected > lastObservedRejectedCount {
            lastObservedRejectedCount = currentRejected
            if dispatchedSegments > 0 {
                hadRejectedBeforeNextDispatch = true
            }
        }
    }

    private func enqueueSegmentDecode(_ segment: VoiceAudioChunker.EmittedSegment) {
        let hadRejectedBefore = hadRejectedBeforeNextDispatch
        hadRejectedBeforeNextDispatch = false
        dispatchedSegments += 1
        spanDispatchedCount += 1
        dispatchedSamples += segment.samples.count
        let previous = decodeTailTask
        let runtime = self.runtime
        decodeTailTask = Task { @MainActor [weak self] in
            await previous?.value
            guard let self, !Task.isCancelled, !runtime.isCancelled else { return }
            await self.decodeAndCommitSegment(segment, hadRejectedBefore: hadRejectedBefore, alreadyCounted: true)
        }
    }

    private func decodeAndCommitSegment(
        _ segment: VoiceAudioChunker.EmittedSegment,
        hadRejectedBefore: Bool,
        alreadyCounted: Bool = false
    ) async {
        if !alreadyCounted {
            dispatchedSegments += 1
            dispatchedSamples += segment.samples.count
        }
        let decoded = await runtime.decodeSegment(segment.samples, language: "auto")
        guard !Task.isCancelled, !runtime.isCancelled else { return }
        guard let text = decoded else {
            nativeFailureCount += 1
            if !committedSegments.isEmpty {
                hadGapBeforeNextCommitted = true
            }
            return
        }
        if text.isEmpty {
            emptyReturnCount += 1
            if !committedSegments.isEmpty {
                hadGapBeforeNextCommitted = true
            }
            return
        }
        if VoiceAudioChunker.isMeaningfulTranscript(text) {
            meaningfulSegmentCount += 1
            let hasGap = !committedSegments.isEmpty && (hadRejectedBefore || hadGapBeforeNextCommitted)
            hadGapBeforeNextCommitted = false
            committedSegments.append(VoiceAudioChunker.CommittedSegment(
                text: text,
                reason: segment.reason,
                pauseDurationMs: segment.pauseDurationMs,
                trailingSilenceMs: segment.trailingSilenceMs,
                leadingSilenceMs: segment.leadingSilenceMs,
                valleyConfidence: segment.valleyConfidence,
                hadInterveningGap: hasGap
            ))
            let joined = VoiceAudioChunker.joinCommittedSegments(committedSegments, isFinal: false)
            onTranscript(joined)
        } else {
            filteredEmptyCount += 1
            if !committedSegments.isEmpty {
                hadGapBeforeNextCommitted = true
            }
        }
    }

    @discardableResult
    private func applyFullUtteranceRedecode(
        samples: [Int16],
        replacingFrom startIndex: Int,
        isFinal: Bool
    ) async -> Bool {
        guard !samples.isEmpty, !runtime.isCancelled else { return false }
        guard let redecoded = await runtime.decodeSegment(samples, language: "auto"),
              !runtime.isCancelled,
              VoiceAudioChunker.isMeaningfulTranscript(redecoded) else {
            return false
        }
        let clampedStart = min(max(0, startIndex), committedSegments.count)
        let hadGap = clampedStart > 0 && (committedSegments[clampedStart...].first?.hadInterveningGap ?? false)
        committedSegments.removeSubrange(clampedStart...)
        committedSegments.append(VoiceAudioChunker.CommittedSegment(
            text: redecoded,
            reason: isFinal ? .finish : .pauseFlush,
            pauseDurationMs: 0,
            trailingSilenceMs: 0,
            leadingSilenceMs: 0,
            valleyConfidence: 0,
            hadInterveningGap: hadGap
        ))
        if meaningfulSegmentCount == 0 {
            meaningfulSegmentCount = 1
        }
        fullUtteranceRedecoded = true
        let joined = VoiceAudioChunker.joinCommittedSegments(committedSegments, isFinal: isFinal)
        onTranscript(joined)
        return true
    }

    private static func formatSegmentTimeline(_ segments: [VoiceAudioChunker.CommittedSegment]) -> String {
        guard !segments.isEmpty else { return "none" }
        return segments.map { seg in
            let metric: Int
            switch seg.reason {
            case .pauseSplit: metric = seg.pauseDurationMs
            case .hardCapSplit: metric = Int((seg.valleyConfidence * 100).rounded())
            case .pauseFlush, .finish: metric = seg.leadingSilenceMs
            }
            let punct = VoiceAudioChunker.trailingPunctuationCode(seg.text)
            let gap = seg.hadInterveningGap ? "g" : ""
            return "\(seg.reason.shortCode)\(metric)\(punct)\(gap)"
        }.joined(separator: ",")
    }

    // MARK: - 16 kHz 重采样

    private func resampleTo16kPCM16(_ data: Data, sampleRate: Double) -> [Int16] {
        let frameCount = data.count / MemoryLayout<Int16>.size
        guard frameCount > 0 else { return [] }

        if abs(sampleRate - Self.targetSampleRate) < 1.0 {
            var samples = [Int16](repeating: 0, count: frameCount)
            _ = samples.withUnsafeMutableBytes { dst in
                data.copyBytes(to: dst, count: frameCount * MemoryLayout<Int16>.size)
            }
            return samples
        }

        guard let inFormat = AVAudioFormat(
            commonFormat: .pcmFormatInt16,
            sampleRate: sampleRate,
            channels: 1,
            interleaved: true
        ), let inBuffer = AVAudioPCMBuffer(
            pcmFormat: inFormat,
            frameCapacity: AVAudioFrameCount(frameCount)
        ) else {
            return []
        }

        inBuffer.frameLength = AVAudioFrameCount(frameCount)
        data.withUnsafeBytes { raw in
            guard let src = raw.baseAddress, let dst = inBuffer.int16ChannelData?[0] else { return }
            memcpy(dst, src, frameCount * MemoryLayout<Int16>.size)
        }

        if converter == nil || converterInputRate != sampleRate {
            converter = AVAudioConverter(from: inFormat, to: targetFormat)
            converterInputRate = sampleRate
        }
        guard let converter else { return [] }

        let outCapacity = AVAudioFrameCount(Double(frameCount) * Self.targetSampleRate / sampleRate) + 16
        guard let outBuffer = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: outCapacity) else {
            return []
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

        guard status != .error,
              outBuffer.frameLength > 0,
              let ptr = outBuffer.int16ChannelData?[0] else {
            return []
        }
        return Array(UnsafeBufferPointer(start: ptr, count: Int(outBuffer.frameLength)))
    }

    private func flushConverter() -> [Int16] {
        guard let converter,
              let drainBuffer = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: 256) else {
            return []
        }
        var error: NSError?
        let status = converter.convert(to: drainBuffer, error: &error) { _, outStatus in
            outStatus.pointee = .endOfStream
            return nil
        }
        guard status != .error,
              drainBuffer.frameLength > 0,
              let ptr = drainBuffer.int16ChannelData?[0] else {
            return []
        }
        return Array(UnsafeBufferPointer(start: ptr, count: Int(drainBuffer.frameLength)))
    }
}
