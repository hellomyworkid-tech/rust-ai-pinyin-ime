import AVFAudio
import Foundation
import os

@_silgen_name("ime_sv_load")
private func ime_sv_load(_ modelPath: UnsafePointer<CChar>, _ useITN: Int32) -> UnsafeMutableRawPointer?

@_silgen_name("ime_sv_free")
private func ime_sv_free(_ handle: UnsafeMutableRawPointer?)

@_silgen_name("ime_sv_transcribe_pcm16_marks")
private func ime_sv_transcribe_pcm16_marks(
    _ handle: UnsafeMutableRawPointer?,
    _ samples: UnsafePointer<Int16>?,
    _ nSamples: Int32,
    _ lang: UnsafePointer<CChar>?,
    _ nThreads: Int32,
    _ marks: UnsafeMutableRawPointer?,
    _ markCap: Int32,
    _ nMarks: UnsafeMutablePointer<Int32>?
) -> UnsafeMutablePointer<CChar>?

@_silgen_name("ime_sv_free_string")
private func ime_sv_free_string(_ text: UnsafeMutablePointer<CChar>?)

/// 基于 `SenseVoice.cpp`（只读 mmap + CPU 后端）的端侧离线语音识别器。
///
/// 特点：
/// - 权重文件通过只读 `mmap` 映射，不计入 iOS 键盘扩展的 `phys_footprint`；
/// - 说话期间经由 `VoiceAudioChunker` 控制实时预览窗口 ≤ 5.5 秒，保证边说边出字；
/// - 编码器与 CTC 内存优化后 20 秒整段峰值仅 ~50.8 MiB：在 ≤ 20 秒上限内把跨切片的话整段重解，用无接缝的结果换掉拼接的文字；
/// - 边说边定稿：重解以后，已经听到下文的句子就定下来，只留最后没说完的和后面的话一起重解。说多长，收尾都只剩最后一两句；
/// - `finish()` / `cancel()` 完成后立即调用 `ime_sv_free` 释放计算图缓冲，把内存交还给后续的本地 LLM 整理或选词。
@MainActor
final class SenseVoiceTranscriber {
    nonisolated private static let targetSampleRate: Double = 16_000
    nonisolated private static let inferenceThreads: Int32 = 4
    /// 单句整段重解的有效语音缓冲上限（20 秒 @ 16 kHz ≈ 640 KB Int16；真模型实测 20 秒峰值 50.8 MiB）
    /// 注意：仅累积 `VoiceAudioChunker` 切出的有效语音段，不含长静音等待；超上限前会自动结算前一段，确保任意时长长口述都不退回 5.5 秒硬切。
    nonisolated private static let maxFullUtteranceSamples: Int = 16_000 * 20
    /// 没定稿的话攒到 8 秒，就看看哪些句子可以定稿了
    nonisolated private static let settleMinSamples: Int = 16_000 * 8
    /// 两段之间累计静音 ≥ 1.4 秒视为明确句界，结算前一句（保留 < 1.4 秒的短句内思考停顿做整句重解）
    nonisolated private static let sentencePauseSettleMs: Int = 1_400
    nonisolated private static let minFullUtteranceSamples: Int = 1_600

    private struct Decoded: Sendable {
        let text: String
        let marks: [VoiceAudioChunker.Mark]
    }

    /// 还没定稿的一段录音：切出来的有效语音接在一起，不含长停顿，至多 20 秒。
    /// 定稿在解码队列里排队，轮到时才取录音，那时前面的任务可能已经把开头定稿、去掉了，所以是引用类型
    private final class OpenSpan {
        var samples: [Int16] = []
        /// 现在显示的文字是几次解码拼起来的。只有一次就不用整段重解
        var pieces = 0
        var lastSegment: VoiceAudioChunker.EmittedSegment?
        var isSettling = false
    }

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

        /// 识别一段录音，返回文字和里面每个标点的位置
        func decode(_ samples: [Int16], language: String = "auto") async -> Decoded? {
            await withCheckedContinuation { (cont: CheckedContinuation<Decoded?, Never>) in
                queue.async {
                    guard !self.isCancelled, let handle = self.handle, !samples.isEmpty else {
                        cont.resume(returning: nil)
                        return
                    }
                    var marks = [(textEnd: Int32, last: Int32, next: Int32)](repeating: (0, 0, 0), count: 128)
                    var markCount: Int32 = 0
                    let raw = samples.withUnsafeBufferPointer { buf in
                        marks.withUnsafeMutableBytes { marks in
                            language.withCString {
                                ime_sv_transcribe_pcm16_marks(
                                    handle, buf.baseAddress, Int32(buf.count), $0, SenseVoiceTranscriber.inferenceThreads,
                                    marks.baseAddress, 128, &markCount
                                )
                            }
                        }
                    }
                    guard let raw else {
                        cont.resume(returning: nil)
                        return
                    }
                    defer { ime_sv_free_string(raw) }
                    cont.resume(returning: Decoded(text: String(cString: raw), marks: marks.prefix(Int(markCount)).map {
                        VoiceAudioChunker.Mark(textEnd: Int($0.textEnd), lastSample: Int($0.last), nextSample: $0.next < 0 ? nil : Int($0.next))
                    }))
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
    /// 已经定稿的文字，和后面还会变的文字
    private let onTranscript: @MainActor (_ settled: String, _ pending: String) -> Void

    private var converter: AVAudioConverter?
    private var converterInputRate: Double = 0
    private var chunker = VoiceAudioChunker()
    private var committedSegments: [VoiceAudioChunker.CommittedSegment] = []
    private var span = OpenSpan()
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
        onTranscript: @escaping @MainActor (_ settled: String, _ pending: String) -> Void
    ) {
        self.runtime = runtime
        self.targetFormat = targetFormat
        self.onTranscript = onTranscript
    }

    static func prepare(
        modelPath: String,
        onTranscript: @escaping @MainActor (_ settled: String, _ pending: String) -> Void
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

    /// 接管 `VoiceAudioChunker` 切出来的一段：先单独解码，马上出字；攒够了再看哪些句子可以定稿
    private func takeSegment(_ segment: VoiceAudioChunker.EmittedSegment) {
        if let previous = span.lastSegment {
            let longPause = previous.reason == .pauseSplit
                && previous.trailingSilenceMs + segment.leadingSilenceMs >= Self.sentencePauseSettleMs
            if longPause || span.samples.count + segment.samples.count > Self.maxFullUtteranceSamples { closeSpan() }
        }
        enqueueSegmentDecode(segment)
        span.samples += segment.samples
        span.lastSegment = segment
        if span.samples.count >= Self.settleMinSamples { settleHeardSentences() }
    }

    /// 排到解码队列后面
    private func enqueue(_ work: @escaping @MainActor (SenseVoiceTranscriber) async -> Void) {
        let previous = decodeTailTask
        decodeTailTask = Task { [weak self] in
            await previous?.value
            guard let self, !Task.isCancelled, !runtime.isCancelled else { return }
            await work(self)
        }
    }

    /// 还在接着说：整段重解一次，把已经听到下文的句子定稿，最后没说完的留着和后面的话一起重解。
    /// 断在识别标出的句末，不断在切片的地方：切片处的标点只能按停顿长短去猜
    private func settleHeardSentences() {
        let span = span
        guard !span.isSettling else { return }
        span.isSettling = true
        let count = span.samples.count, pieces = span.pieces, lastSegment = span.lastSegment
        enqueue { me in
            defer { span.isSettling = false }
            // 已经点了说完：收尾会整段重解，不用再做这一次
            guard !me.isFinished else { return }
            let samples = Array(span.samples.prefix(count))
            guard let decoded = await me.runtime.decode(samples), !me.runtime.isCancelled,
                  VoiceAudioChunker.isMeaningfulTranscript(decoded.text) else { return }
            if let cut = VoiceAudioChunker.settlingCut(in: decoded.text, marks: decoded.marks, samples: samples) {
                let utf8 = decoded.text.utf8
                let settled = String(decoding: utf8.prefix(cut.textEnd), as: UTF8.self)
                me.replaceOpenText(with: [settled, String(decoding: utf8.dropFirst(cut.textEnd), as: UTF8.self)], like: lastSegment)
                me.spanStartSegmentIndex += 1
                span.samples.removeFirst(cut.sample)
            } else {
                me.replaceOpenText(with: [decoded.text], like: lastSegment)
            }
            // 刚换上的算一次，解码期间又来的另算
            span.pieces -= pieces - 1
            me.publishTranscript()
        }
    }

    /// 这一段说完了：全部定稿，后面的话另起一段
    private func closeSpan() {
        let span = span
        self.span = OpenSpan()
        enqueue { await $0.settle(span) }
    }

    /// 把一段录音全部定稿。`tail` 是最后还没解码的一截：能整段重解就不单独解码它；重解失败才单独解码，保证不丢字
    private func settle(
        _ span: OpenSpan,
        tail: VoiceAudioChunker.EmittedSegment? = nil,
        hadRejectedBeforeTail: Bool = false,
        isFinal: Bool = false
    ) async {
        var redecoded: Decoded?
        let samples = span.samples + (tail?.samples ?? [])
        if span.pieces + (tail == nil ? 0 : 1) >= 2,
           (Self.minFullUtteranceSamples...Self.maxFullUtteranceSamples).contains(samples.count) {
            redecoded = await runtime.decode(samples)
        }
        if let text = redecoded?.text, !runtime.isCancelled, VoiceAudioChunker.isMeaningfulTranscript(text) {
            replaceOpenText(with: [text], like: tail ?? span.lastSegment, isFinal: isFinal)
        } else if let tail {
            await decodeAndCommitSegment(tail, hadRejectedBefore: hadRejectedBeforeTail)
        }
        spanStartSegmentIndex = committedSegments.count
        publishTranscript()
    }

    /// 用整段重解的结果换掉还没定稿的文字。给了两截时，前一截停在识别标出的句末
    private func replaceOpenText(with parts: [String], like lastSegment: VoiceAudioChunker.EmittedSegment?, isFinal: Bool = false) {
        let start = min(spanStartSegmentIndex, committedSegments.count)
        let first = start < committedSegments.count ? committedSegments[start] : nil
        committedSegments.removeSubrange(start...)
        for part in parts.dropLast() {
            committedSegments.append(VoiceAudioChunker.CommittedSegment(
                text: part,
                reason: .sentenceEnd,
                leadingSilenceMs: first?.leadingSilenceMs ?? 0,
                hadInterveningGap: start > 0 && first?.hadInterveningGap ?? false
            ))
        }
        let isWhole = parts.count == 1
        committedSegments.append(VoiceAudioChunker.CommittedSegment(
            text: parts.last ?? "",
            reason: isFinal ? .finish : (lastSegment?.reason ?? .pauseFlush),
            pauseDurationMs: isFinal ? 0 : (lastSegment?.pauseDurationMs ?? 0),
            trailingSilenceMs: isFinal ? 0 : (lastSegment?.trailingSilenceMs ?? 0),
            leadingSilenceMs: isWhole ? first?.leadingSilenceMs ?? lastSegment?.leadingSilenceMs ?? 0 : 0,
            valleyConfidence: lastSegment?.valleyConfidence ?? 0,
            hadInterveningGap: isWhole && start > 0 && first?.hadInterveningGap ?? false
        ))
        meaningfulSegmentCount = max(meaningfulSegmentCount, 1)
        fullUtteranceRedecoded = true
    }

    private func publishTranscript() {
        let (settled, pending) = VoiceAudioChunker.joinCommittedSegments(committedSegments, settledCount: spanStartSegmentIndex)
        onTranscript(settled, pending)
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

        if let segment, span.samples.count + segment.samples.count > Self.maxFullUtteranceSamples { closeSpan() }
        let span = span, hadRejected = takeRejectedFlag()
        self.span = OpenSpan()
        enqueue { await $0.settle(span, tail: segment, hadRejectedBeforeTail: hadRejected) }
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

            if let tail, span.samples.count + tail.samples.count > Self.maxFullUtteranceSamples { closeSpan() }
            await decodeTailTask?.value
            decodeTailTask = nil
            await settle(span, tail: tail, hadRejectedBeforeTail: takeRejectedFlag(), isFinal: true)
            span = OpenSpan()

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
        // 正在收尾时也要停：排着的解码不再跑，收尾那边会自己释放
        runtime.markCancelled()
        guard !isFinished else { return }
        isFinished = true
        chunker.reset()
        span = OpenSpan()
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

    /// 上一段之后有没有被丢掉的声音。看过就清掉
    private func takeRejectedFlag() -> Bool {
        defer { hadRejectedBeforeNextDispatch = false }
        return hadRejectedBeforeNextDispatch
    }

    private func enqueueSegmentDecode(_ segment: VoiceAudioChunker.EmittedSegment) {
        let hadRejected = takeRejectedFlag()
        dispatchedSegments += 1
        dispatchedSamples += segment.samples.count
        span.pieces += 1
        enqueue { await $0.decodeAndCommitSegment(segment, hadRejectedBefore: hadRejected, alreadyCounted: true) }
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
        let decoded = await runtime.decode(segment.samples)?.text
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
            publishTranscript()
        } else {
            filteredEmptyCount += 1
            if !committedSegments.isEmpty {
                hadGapBeforeNextCommitted = true
            }
        }
    }

    @discardableResult
    private static func formatSegmentTimeline(_ segments: [VoiceAudioChunker.CommittedSegment]) -> String {
        guard !segments.isEmpty else { return "none" }
        return segments.map { seg in
            let metric: Int
            switch seg.reason {
            case .pauseSplit: metric = seg.pauseDurationMs
            case .hardCapSplit: metric = Int((seg.valleyConfidence * 100).rounded())
            case .pauseFlush, .finish, .sentenceEnd: metric = seg.leadingSilenceMs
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
