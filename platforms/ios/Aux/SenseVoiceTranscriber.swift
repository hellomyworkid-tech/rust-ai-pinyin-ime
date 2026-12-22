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
/// - 编码器与 CTC 内存优化后 20 秒整段峰值仅 ~50.8 MiB：按自然停顿分句并在 ≤ 20 秒上限内对跨切片语句
///   做整段重解（跳过重复尾段解码、直接用无接缝结果替换分段拼接文本），同时消除 25 秒以上长口述退回 5.5 秒硬切的问题；
/// - `finish()` / `cancel()` 完成后立即调用 `ime_sv_free` 释放计算图缓冲，把内存交还给后续的本地 LLM 整理或选词。
@MainActor
final class SenseVoiceTranscriber {
    nonisolated private static let targetSampleRate: Double = 16_000
    nonisolated private static let inferenceThreads: Int32 = 4
    /// 单句整段重解的有效语音缓冲上限（20 秒 @ 16 kHz ≈ 640 KB Int16；真模型实测 20 秒峰值 50.8 MiB）
    /// 注意：仅累积 `VoiceAudioChunker` 切出的有效语音段，不含长静音等待；超上限前会自动结算前一段，确保任意时长长口述都不退回 5.5 秒硬切。
    nonisolated private static let maxFullUtteranceSamples: Int = 16_000 * 20
    /// 已累积有效语音达到 10 秒后，遇自然停顿即提前结算本句整段重解，避免长口述推到 20 秒硬上限，同时降低收尾等待耗时
    nonisolated private static let pauseSettleMinSamples: Int = 16_000 * 10
    /// 两段之间累计静音 ≥ 1.4 秒视为明确句界，结算前一句（保留 < 1.4 秒的短句内思考停顿做整句重解）
    nonisolated private static let sentencePauseSettleMs: Int = 1_400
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
                        // 主动通知 libmalloc 归还空闲页，避免连续多次语音识别后常驻物理内存停留在 +25~30 MiB
                        malloc_zone_pressure_relief(nil, 0)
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
    /// 当前连续说话区间的有效语音 16 kHz PCM 缓冲（至多 20 秒，仅含切出的语音段不含长停顿），供分句或结束时整段重解
    private var currentSpanPCM: [Int16] = []
    private var lastSpanSegment: VoiceAudioChunker.EmittedSegment?
    private var spanDispatchedCount = 0
    /// 仅在串行 `decodeTailTask` 队列内部读写，避免连续快速暂停时读到前一段尚未更新的旧下标导致前一段文字被覆盖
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
        let segments = chunker.appendSegments(samples16k)
        observeChunkerRejections()
        for seg in segments {
            takeSegment(seg)
        }
    }

    /// 接管 `VoiceAudioChunker` 产出的有效语音段：
    /// - 若前一段曾因自然停顿切分且段间总停顿 ≥ 1.4 秒，先结算前一句；
    /// - 若本段加入将超过 20 秒单句重解上限，先结算已累积的语音段再开启新区间；
    /// - 若本段本身在自然停顿处结束且当前区间已满 10 秒，立即结算本句整段重解，避免长口述退回 5.5 秒硬切。
    private func takeSegment(_ seg: VoiceAudioChunker.EmittedSegment) {
        if !currentSpanPCM.isEmpty {
            let longGapFromPrevPause: Bool
            if let prev = lastSpanSegment, prev.reason == .pauseSplit {
                longGapFromPrevPause = (prev.trailingSilenceMs + seg.leadingSilenceMs) >= Self.sentencePauseSettleMs
            } else {
                longGapFromPrevPause = false
            }
            if longGapFromPrevPause || (currentSpanPCM.count + seg.samples.count > Self.maxFullUtteranceSamples) {
                closeCurrentSpan(like: lastSpanSegment)
            }
        }

        enqueueSegmentDecode(seg)
        currentSpanPCM.append(contentsOf: seg.samples)
        lastSpanSegment = seg

        if seg.reason == .pauseSplit && currentSpanPCM.count >= Self.pauseSettleMinSamples {
            closeCurrentSpan(like: seg)
        }
    }

    private func closeCurrentSpan(like template: VoiceAudioChunker.EmittedSegment?) {
        let pcm = currentSpanPCM
        let count = spanDispatchedCount
        currentSpanPCM.removeAll(keepingCapacity: false)
        spanDispatchedCount = 0
        lastSpanSegment = nil

        let previous = decodeTailTask
        let runtime = self.runtime
        decodeTailTask = Task { @MainActor [weak self] in
            await previous?.value
            guard let self, !Task.isCancelled, !runtime.isCancelled else { return }
            if count >= 2, pcm.count >= Self.minFullUtteranceSamples {
                _ = await self.applyFullUtteranceRedecode(
                    samples: pcm,
                    replacingFrom: self.spanStartSegmentIndex,
                    isFinal: false,
                    like: template
                )
            }
            self.spanStartSegmentIndex = self.committedSegments.count
        }
    }

    func flushForPause() {
        guard !isFinished else { return }
        let drained = flushConverter()
        if !drained.isEmpty {
            convertedSamples += drained.count
            let ready = chunker.appendSegments(drained)
            observeChunkerRejections()
            for seg in ready {
                takeSegment(seg)
            }
        }
        // 重建重采样滤波器状态，避免暂停前后的残余抽头互相污染
        converter?.reset()
        let segment = chunker.flushSegmentForPause()
        observeChunkerRejections()

        if let segment,
           !currentSpanPCM.isEmpty,
           currentSpanPCM.count + segment.samples.count > Self.maxFullUtteranceSamples {
            closeCurrentSpan(like: lastSpanSegment)
        }

        // 手动暂停前若该段已跨越多个切片且在 20 秒内，跳过尾段重复解码、直接做一次整段重解（仅在重解失败时回退解码尾段）
        var combinedPCM = currentSpanPCM
        if let segment {
            combinedPCM.append(contentsOf: segment.samples)
        }
        let template = segment ?? lastSpanSegment
        let totalPausedChunks = spanDispatchedCount + (segment != nil ? 1 : 0)
        let shouldRedecodePaused = totalPausedChunks >= 2
            && combinedPCM.count >= Self.minFullUtteranceSamples
            && combinedPCM.count <= Self.maxFullUtteranceSamples

        currentSpanPCM.removeAll(keepingCapacity: false)
        spanDispatchedCount = 0
        lastSpanSegment = nil

        if shouldRedecodePaused {
            let fallbackRejected = hadRejectedBeforeNextDispatch
            hadRejectedBeforeNextDispatch = false
            let previous = decodeTailTask
            let runtime = self.runtime
            decodeTailTask = Task { @MainActor [weak self] in
                await previous?.value
                guard let self, !Task.isCancelled, !runtime.isCancelled else { return }
                let startIdx = self.spanStartSegmentIndex
                let ok = await self.applyFullUtteranceRedecode(
                    samples: combinedPCM,
                    replacingFrom: startIdx,
                    isFinal: false,
                    like: template
                )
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
            let runtime = self.runtime
            decodeTailTask = Task { @MainActor [weak self] in
                await previous?.value
                guard let self, !Task.isCancelled, !runtime.isCancelled else { return }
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
                let ready = chunker.appendSegments(drained)
                observeChunkerRejections()
                for seg in ready {
                    takeSegment(seg)
                }
            }
            let tail = chunker.finishSegment()
            observeChunkerRejections()

            if let tail,
               !currentSpanPCM.isEmpty,
               currentSpanPCM.count + tail.samples.count > Self.maxFullUtteranceSamples {
                closeCurrentSpan(like: lastSpanSegment)
            }

            // 当前句触发过 ≥ 2 次分段（含尾段）且总长 ≤ 20 秒时，跳过单独解码尾段，直接整段重解以节省收尾等待耗时；
            // 仅当整段重解失败或返回空串时，才回退解码尾段兜底，保证绝不丢字。
            var fullSamples = currentSpanPCM
            if let tail {
                fullSamples.append(contentsOf: tail.samples)
            }
            let template = tail ?? lastSpanSegment
            let totalSpanChunks = spanDispatchedCount + (tail != nil ? 1 : 0)
            let shouldRedecode = totalSpanChunks >= 2
                && fullSamples.count >= Self.minFullUtteranceSamples
                && fullSamples.count <= Self.maxFullUtteranceSamples
                && !runtime.isCancelled

            currentSpanPCM.removeAll(keepingCapacity: false)
            spanDispatchedCount = 0
            lastSpanSegment = nil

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
                    isFinal: true,
                    like: template
                )
                if !ok, let tail {
                    await decodeAndCommitSegment(tail, hadRejectedBefore: fallbackRejected)
                }
                spanStartSegmentIndex = committedSegments.count
            } else {
                if let tail {
                    enqueueSegmentDecode(tail)
                }
                if let pending = decodeTailTask {
                    await pending.value
                    decodeTailTask = nil
                }
                spanStartSegmentIndex = committedSegments.count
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
        lastSpanSegment = nil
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
        isFinal: Bool,
        like template: VoiceAudioChunker.EmittedSegment? = nil
    ) async -> Bool {
        guard !samples.isEmpty, !runtime.isCancelled else { return false }
        guard let redecoded = await runtime.decodeSegment(samples, language: "auto"),
              !runtime.isCancelled,
              VoiceAudioChunker.isMeaningfulTranscript(redecoded) else {
            return false
        }
        let clampedStart = min(max(0, startIndex), committedSegments.count)
        let firstReplaced = clampedStart < committedSegments.count ? committedSegments[clampedStart] : nil
        let hadGap = clampedStart > 0 && (firstReplaced?.hadInterveningGap ?? false)
        let leadingMs = firstReplaced?.leadingSilenceMs ?? template?.leadingSilenceMs ?? 0
        committedSegments.removeSubrange(clampedStart...)
        committedSegments.append(VoiceAudioChunker.CommittedSegment(
            text: redecoded,
            reason: isFinal ? .finish : (template?.reason ?? .pauseFlush),
            pauseDurationMs: isFinal ? 0 : (template?.pauseDurationMs ?? 0),
            trailingSilenceMs: isFinal ? 0 : (template?.trailingSilenceMs ?? 0),
            leadingSilenceMs: leadingMs,
            valleyConfidence: template?.valleyConfidence ?? 0,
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
