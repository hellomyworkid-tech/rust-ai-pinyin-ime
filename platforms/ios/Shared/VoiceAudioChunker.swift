import Foundation

/// 面向本地非流式离线语音引擎（SenseVoice-Small）的 16 kHz Int16 PCM 安全分段器。
///
/// 设计目标：
/// 1. **内存安全（177 MiB 红线）**：单段严格不超过 `maxChunkSamples`（5.5 秒），将 SenseVoice
///    前向激活峰值稳控在约 75–85 MiB（含键盘常驻约 110 MiB ≪ 177 MiB）；
/// 2. **短句零截断**：5.5 秒以内的常见口语不经过 Silero VAD 硬切，避免丢失开头 200–300 ms 字头；
/// 3. **停顿自然出字**：连续说话中停顿 ≥ 0.48 秒时在静音中点切分，保留两侧约 240 ms 保护边距；
/// 4. **长语音能量谷底切分**：一口气说满 5.5 秒无明显停顿时，在末尾 1.5 秒内寻找最安静的 100 ms 谷底切开；
/// 5. **静音过滤**：纯静音片段不送入推理，防止模型输出孤立标点幻觉（如 `。`）。
struct VoiceAudioChunker {
    /// 纯数值诊断快照（绝不包含任何音频采样或转写文字），供定位空结果与真机排查使用。
    struct Diagnostics: Equatable {
        var totalAppendedSamples: Int = 0
        var maxPeak: Int32 = 0
        var maxVoicedBPRMS: Float = 0
        var estimatedSpeechBandFloorRMS: Float = VoiceAudioChunker.initialSpeechBandFloorRMS
        var pauseSplitCount: Int = 0
        var hardCapSplitCount: Int = 0
        var pauseFlushCount: Int = 0
        var finishEmitCount: Int = 0
        var rejectedSegmentCount: Int = 0
        var silentTrimCount: Int = 0
    }

    static let sampleRate = 16_000
    /// 单次送入模型的硬上限：5.5 秒（88,000 samples ≈ 176 KiB）
    static let maxChunkSamples = Int(5.5 * Double(sampleRate))
    /// 允许触发「停顿出字」的最小累计时长：1.8 秒
    static let minPauseSplitSamples = Int(1.8 * Double(sampleRate))
    /// 判定自然停顿所需的连续低能量时长：0.48 秒
    static let pauseSilenceSamples = Int(0.48 * Double(sampleRate))
    /// 触及硬上限时，回溯寻找最安静谷底的窗口宽度：1.5 秒
    static let valleySearchWindowSamples = Int(1.5 * Double(sampleRate))
    /// 能量窗口长度：100 ms
    static let valleyFrameSamples = Int(0.10 * Double(sampleRate))
    /// 尾段过短（< 150 ms）直接忽略
    static let minFinalSamples = Int(0.15 * Double(sampleRate))

    /// 静音停顿判定的常规上限（实际停顿门限受本段语音能量的 25% 约束，避免极弱连续说话被切碎）
    static let silenceRMSThreshold: Float = 0.0012
    /// 判定片段内包含真实人声的最低峰值（约 -57 dBFS；兼顾未开 AGC 的轻声手持收音）
    static let speechPeakThreshold: Int16 = 45
    /// 判定片段内包含真实人声的最低 40 ms 帧原始 RMS
    static let speechRMSThreshold: Float = 0.00045
    /// 语音频带（200–2000 Hz）有声帧判定阈值与连续时长约束：
    /// - 过滤宽带白噪（lag-1 自相关 r1 ≈ 0，无法形成有声帧）
    /// - 过滤单点/触屏瞬态脉冲（波峰因数高且无法跨越 ≥ 4 个连续 20 ms 步长即 100 ms）
    static let minVoicedBandRMS: Float = 0.00028
    static let minVoicedAutocorr: Float = 0.25
    static let maxVoicedCrestFactor: Float = 12.0
    static let minConsecutiveVoicedHops = 4

    /// 自适应语音频带底噪初始值与合法区间（仅在连续 ≥ 1.0 s 平稳时抬升，避免吞掉轻声人声）
    private static let initialSpeechBandFloorRMS: Float = 0.00012
    private static let minSpeechBandFloorRMS: Float = 0.00005
    private static let maxSpeechBandFloorRMS: Float = 0.0020
    /// 40 ms 分析窗与 20 ms 步长
    private static let analysisFrameSamples = 640
    private static let analysisHopSamples = 320
    /// 平稳环境噪声自适应收敛所需的最少连续平稳帧数（25 × 40 ms = 1.0 s）
    private static let stationaryFramesForFloorRise = 25
    /// 已建立说话人音量后，过滤句末残留环境底噪/呼吸声的相对比例与上限（-24 dB，最高 0.0030）
    private static let sessionRelativeFloorRatio: Float = 0.06
    private static let sessionRelativeFloorCap: Float = 0.0030

    private var pending: [Int16] = []
    /// 跨 `append` 累积不足 640 点的尾数，确保底噪估计与分块大小完全无关
    private var analysisRemainder: [Int16] = []
    private var speechBandFloorRMS: Float = VoiceAudioChunker.initialSpeechBandFloorRMS
    private var stationaryFrameCount: Int = 0
    private var stationaryMinBP: Float = .greatestFiniteMagnitude
    private var stationaryMaxBP: Float = 0
    /// 本会话已确认发出的最强语音频带能量，用于拦截正常音量说话后拖尾的极低环境音（如误吐 `The.`）
    private var sessionSpeechBPRMS: Float = 0
    /// 底噪分析通道的连续 200–2000 Hz IIR 滤波状态
    private var nfHP: Float = 0
    private var nfPrevX: Float = 0
    private var nfLP1: Float = 0
    private var nfLP2: Float = 0
    private(set) var diagnostics = Diagnostics()

    init() {
        pending.reserveCapacity(Self.maxChunkSamples + 4096)
        analysisRemainder.reserveCapacity(Self.analysisFrameSamples * 2)
    }

    var bufferedSampleCount: Int { pending.count }
    var estimatedNoiseFloorRMS: Float { speechBandFloorRMS }

    /// 追加一段 16 kHz 单声道 Int16 PCM 采样，返回所有已就绪可立即送入 SenseVoice 推理的分段。
    mutating func append(_ samples: [Int16]) -> [[Int16]] {
        guard !samples.isEmpty else { return [] }
        diagnostics.totalAppendedSamples += samples.count
        updateNoiseFloor(with: samples)
        pending.append(contentsOf: samples)

        var ready: [[Int16]] = []

        // 1) 硬上限循环保护：无论一次塞入多少采样，每段都不会超过 maxChunkSamples
        while pending.count >= Self.maxChunkSamples {
            let cut = findLowestEnergyCut(in: pending, limit: Self.maxChunkSamples)
            let segment = Array(pending[0..<cut])
            pending.removeFirst(cut)
            let eval = Self.analyzeSpeech(
                segment,
                speechBandFloor: speechBandFloorRMS,
                sessionSpeechBP: sessionSpeechBPRMS
            )
            recordEvaluation(eval)
            if eval.isSpeech {
                sessionSpeechBPRMS = max(sessionSpeechBPRMS, eval.peakVoicedBPRMS)
                diagnostics.hardCapSplitCount += 1
                ready.append(segment)
            } else {
                diagnostics.rejectedSegmentCount += 1
            }
        }

        // 2) 自然停顿切分：累计 >= 1.8 秒且末尾持续低于动态静音阈值 >= 0.48 秒时在静音中点切分
        if pending.count >= Self.minPauseSplitSamples {
            let cut = pending.count - (Self.pauseSilenceSamples / 2)
            let prefixEnd = pending.count - Self.pauseSilenceSamples
            if cut >= Self.minFinalSamples, prefixEnd >= Self.minFinalSamples {
                let eval = Self.analyzeSpeech(
                    pending,
                    start: 0,
                    end: prefixEnd,
                    speechBandFloor: speechBandFloorRMS,
                    sessionSpeechBP: sessionSpeechBPRMS
                )
                recordEvaluation(eval)
                if eval.isSpeech {
                    // 动态尾部停顿门限：严格要求尾部明显回落到本段语音频带峰值的 25% 以下；
                    // 若极弱语音/强底噪下无法与底噪拉开明显落差，则不提前切分，等待自然结束或 5.5s 硬上限。
                    let relativePauseLimit = eval.peakVoicedBPRMS * 0.25
                    let distinguishableFloor = max(speechBandFloorRMS * 1.10, 0.00010)
                    if relativePauseLimit >= distinguishableFloor {
                        let dynamicSilenceLimit = min(
                            relativePauseLimit,
                            max(speechBandFloorRMS * 1.65, Self.silenceRMSThreshold)
                        )
                        if Self.isTrailingSilenceBand(
                            pending,
                            length: Self.pauseSilenceSamples,
                            thresholdBP: dynamicSilenceLimit
                        ) {
                            let prefix = Array(pending[0..<cut])
                            sessionSpeechBPRMS = max(sessionSpeechBPRMS, eval.peakVoicedBPRMS)
                            diagnostics.pauseSplitCount += 1
                            ready.append(prefix)
                            pending.removeFirst(cut)
                        }
                    }
                } else if pending.count >= Int(2.4 * Double(Self.sampleRate)) {
                    // 长时间无有效人声（纯静音或平稳底噪）：仅裁剪最旧头部，保留 0.6 秒前导缓冲以防丢字头
                    let keep = min(pending.count, Int(0.6 * Double(Self.sampleRate)))
                    pending.removeFirst(pending.count - keep)
                    diagnostics.silentTrimCount += 1
                }
            }
        }

        return ready
    }

    /// 暂停录音时主动冲刷当前已录到的有效人声，让用户在暂停状态下即可提前看到转写预览。
    mutating func flushForPause() -> [Int16]? {
        guard let segment = drainRemaining(isPauseFlush: true) else { return nil }
        return segment
    }

    /// 结束收音并冲刷剩余缓冲区。若尾段长度足够且包含真实人声则返回，否则返回 nil。
    mutating func finish() -> [Int16]? {
        drainRemaining(isPauseFlush: false)
    }

    private mutating func drainRemaining(isPauseFlush: Bool) -> [Int16]? {
        guard !pending.isEmpty else { return nil }
        let remaining = pending
        pending.removeAll(keepingCapacity: false)
        guard remaining.count >= Self.minFinalSamples else {
            diagnostics.rejectedSegmentCount += 1
            return nil
        }
        let eval = Self.analyzeSpeech(
            remaining,
            speechBandFloor: speechBandFloorRMS,
            sessionSpeechBP: sessionSpeechBPRMS
        )
        recordEvaluation(eval)
        guard eval.isSpeech else {
            diagnostics.rejectedSegmentCount += 1
            return nil
        }
        sessionSpeechBPRMS = max(sessionSpeechBPRMS, eval.peakVoicedBPRMS)
        if isPauseFlush {
            diagnostics.pauseFlushCount += 1
        } else {
            diagnostics.finishEmitCount += 1
        }
        return remaining
    }

    /// 丢弃所有缓冲采样并重置自适应底噪与会话状态。
    mutating func reset() {
        pending.removeAll(keepingCapacity: false)
        analysisRemainder.removeAll(keepingCapacity: false)
        speechBandFloorRMS = Self.initialSpeechBandFloorRMS
        stationaryFrameCount = 0
        stationaryMinBP = .greatestFiniteMagnitude
        stationaryMaxBP = 0
        sessionSpeechBPRMS = 0
        nfHP = 0
        nfPrevX = 0
        nfLP1 = 0
        nfLP2 = 0
        diagnostics = Diagnostics()
    }

    private mutating func recordEvaluation(_ eval: SpeechEvaluation) {
        if eval.maxPeak > diagnostics.maxPeak {
            diagnostics.maxPeak = eval.maxPeak
        }
        if eval.peakVoicedBPRMS > diagnostics.maxVoicedBPRMS {
            diagnostics.maxVoicedBPRMS = eval.peakVoicedBPRMS
        }
        diagnostics.estimatedSpeechBandFloorRMS = speechBandFloorRMS
    }

    // MARK: - 文本拼接与过滤

    /// 过滤模型在静音/噪声下可能产出的纯标点输出（如单个 `。` 或 `,`）。
    static func isMeaningfulTranscript(_ text: String) -> Bool {
        text.unicodeScalars.contains { scalar in
            let v = scalar.value
            if (0x4E00...0x9FFF).contains(v) || (0x3400...0x4DBF).contains(v) {
                return true
            }
            return CharacterSet.alphanumerics.contains(scalar)
        }
    }

    /// 拼接多段 SenseVoice 转写结果：相邻两段均为英文/数字边界时补一个空格，中文边界直接拼接。
    static func joinSegments(_ segments: [String]) -> String {
        var result = ""
        for raw in segments {
            let piece = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard isMeaningfulTranscript(piece) else { continue }
            if !result.isEmpty,
               let last = result.unicodeScalars.last,
               let first = piece.unicodeScalars.first,
               isASCIIAlnum(last),
               isASCIIAlnum(first) {
                result.append(" ")
            }
            result.append(piece)
        }
        return result
    }

    // MARK: - 语音频带能量、有声连续性与自适应底噪

    struct SpeechEvaluation {
        let isSpeech: Bool
        let peakVoicedBPRMS: Float
        let maxPeak: Int32
        let bestVoicedRun: Int
    }

    static func containsSpeech(_ samples: [Int16], noiseFloor: Float = 0) -> Bool {
        analyzeSpeech(samples, speechBandFloor: noiseFloor, sessionSpeechBP: 0).isSpeech
    }

    static func analyzeSpeech(
        _ samples: [Int16],
        start: Int = 0,
        end: Int? = nil,
        speechBandFloor: Float = 0,
        sessionSpeechBP: Float = 0
    ) -> SpeechEvaluation {
        let endIdx = end ?? samples.count
        let count = endIdx - start
        guard count >= analysisFrameSamples else {
            return SpeechEvaluation(isSpeech: false, peakVoicedBPRMS: 0, maxPeak: 0, bestVoicedRun: 0)
        }

        // 轻量化 200–2000 Hz 语音频带 IIR 滤波（1 阶高通抑制直流与工频嗡声 + 2 阶低通衰减高频白噪约 9 dB）
        var bp = [Float](repeating: 0, count: count)
        var hp: Float = 0
        var prevX: Float = 0
        var lp1: Float = 0
        var lp2: Float = 0
        var maxPeak: Int32 = 0
        for j in 0..<count {
            let s = samples[start + j]
            let a = abs(Int32(s))
            if a > maxPeak { maxPeak = a }
            let x = Float(s) / 32768.0
            hp = 0.925 * (hp + x - prevX)
            prevX = x
            lp1 += 0.45 * (hp - lp1)
            lp2 += 0.45 * (lp1 - lp2)
            bp[j] = lp2
        }
        guard maxPeak >= Int32(speechPeakThreshold) else {
            return SpeechEvaluation(isSpeech: false, peakVoicedBPRMS: 0, maxPeak: maxPeak, bestVoicedRun: 0)
        }

        let sessionFloor = sessionSpeechBP > 0
            ? min(sessionRelativeFloorCap, sessionSpeechBP * sessionRelativeFloorRatio)
            : 0
        let requiredBP = max(minVoicedBandRMS, max(speechBandFloor * 1.45, sessionFloor))

        let win = analysisFrameSamples
        let hop = analysisHopSamples
        var run = 0
        var bestRun = 0
        var maxRawRMS: Float = 0
        var peakVoicedBP: Float = 0

        var pos = 0
        while pos + win <= count {
            var sumSq: Double = 0
            var sumX1: Double = 0
            var sumSqBP: Double = 0
            var framePeakNorm: Float = 0
            var prev = Float(samples[start + pos]) / 32768.0
            for k in 0..<win {
                let x = Float(samples[start + pos + k]) / 32768.0
                let ax = abs(x)
                if ax > framePeakNorm { framePeakNorm = ax }
                let xd = Double(x)
                sumSq += xd * xd
                if k > 0 {
                    sumX1 += xd * Double(prev)
                }
                prev = x
                let b = Double(bp[pos + k])
                sumSqBP += b * b
            }
            let rawRMS = Float(sqrt(sumSq / Double(win)))
            let bpRMS = Float(sqrt(sumSqBP / Double(win)))
            if rawRMS > maxRawRMS { maxRawRMS = rawRMS }
            let r1 = sumSq > 1e-12 ? Float(sumX1 / sumSq) : 0
            let crest = rawRMS > 1e-7 ? (framePeakNorm / rawRMS) : 0

            // 明显高于底噪上限的真实语音直接通过能量检查（仍需满足句尾相对底线与有声连续性，阻挡强脉冲与白噪）
            let passesEnergy = (bpRMS >= 0.0035 && bpRMS >= sessionFloor) || (bpRMS >= requiredBP)
            if passesEnergy
                && rawRMS >= speechRMSThreshold
                && r1 >= minVoicedAutocorr
                && crest <= maxVoicedCrestFactor {
                run += 1
                if run > bestRun { bestRun = run }
                if bpRMS > peakVoicedBP { peakVoicedBP = bpRMS }
            } else {
                run = 0
            }
            pos += hop
        }

        let isSpeech = bestRun >= minConsecutiveVoicedHops && maxRawRMS >= speechRMSThreshold
        return SpeechEvaluation(
            isSpeech: isSpeech,
            peakVoicedBPRMS: peakVoicedBP,
            maxPeak: maxPeak,
            bestVoicedRun: bestRun
        )
    }

    private mutating func updateNoiseFloor(with samples: [Int16]) {
        let frame = Self.analysisFrameSamples
        analysisRemainder.append(contentsOf: samples)
        var offset = 0
        while offset + frame <= analysisRemainder.count {
            var sumSqBP: Double = 0
            for i in offset..<(offset + frame) {
                let x = Float(analysisRemainder[i]) / 32768.0
                nfHP = 0.925 * (nfHP + x - nfPrevX)
                nfPrevX = x
                nfLP1 += 0.45 * (nfHP - nfLP1)
                nfLP2 += 0.45 * (nfLP1 - nfLP2)
                let b = Double(nfLP2)
                sumSqBP += b * b
            }
            let e = Float(sqrt(sumSqBP / Double(frame)))
            offset += frame

            // 发现更安静帧：快速下调底噪估计（排除纯 0 数字断帧）
            if e >= Self.minSpeechBandFloorRMS && e < speechBandFloorRMS {
                speechBandFloorRMS = max(Self.minSpeechBandFloorRMS, speechBandFloorRMS * 0.72 + e * 0.28)
                stationaryFrameCount = 0
                stationaryMinBP = .greatestFiniteMagnitude
                stationaryMaxBP = 0
                continue
            }

            // 仅在连续 >= 1.0 s 语音频带能量高度平稳（起伏 < 1.35 倍）且低于 maxSpeechBandFloorRMS 时抬升底噪
            if e > 0 && e <= Self.maxSpeechBandFloorRMS {
                let nextMin = min(stationaryMinBP, e)
                let nextMax = max(stationaryMaxBP, e)
                if stationaryFrameCount == 0 || (nextMin > 0 && nextMax <= nextMin * 1.35) {
                    stationaryFrameCount += 1
                    stationaryMinBP = nextMin
                    stationaryMaxBP = nextMax
                    if stationaryFrameCount >= Self.stationaryFramesForFloorRise {
                        let target = min(Self.maxSpeechBandFloorRMS, (stationaryMinBP + stationaryMaxBP) * 0.5)
                        speechBandFloorRMS = min(Self.maxSpeechBandFloorRMS, speechBandFloorRMS * 0.75 + target * 0.25)
                    }
                } else {
                    stationaryFrameCount = 1
                    stationaryMinBP = e
                    stationaryMaxBP = e
                }
            } else {
                stationaryFrameCount = 0
                stationaryMinBP = .greatestFiniteMagnitude
                stationaryMaxBP = 0
            }
        }
        if offset > 0 {
            analysisRemainder.removeFirst(offset)
        }
        diagnostics.estimatedSpeechBandFloorRMS = speechBandFloorRMS
    }

    private static func isTrailingSilenceBand(_ samples: [Int16], length: Int, thresholdBP: Float) -> Bool {
        guard samples.count >= length, length > 0 else { return false }
        let start = samples.count - length
        // 向前预热 10 ms（160 点），消除滤波器起步瞬态
        let primeStart = max(0, start - 160)
        var hp: Float = 0
        var prevX: Float = 0
        var lp1: Float = 0
        var lp2: Float = 0
        for i in primeStart..<start {
            let x = Float(samples[i]) / 32768.0
            hp = 0.925 * (hp + x - prevX)
            prevX = x
            lp1 += 0.45 * (hp - lp1)
            lp2 += 0.45 * (lp1 - lp2)
        }
        let subFrame = analysisFrameSamples // 40 ms
        var offset = start
        while offset < samples.count {
            let end = min(offset + subFrame, samples.count)
            var sumSqBP: Double = 0
            for i in offset..<end {
                let x = Float(samples[i]) / 32768.0
                hp = 0.925 * (hp + x - prevX)
                prevX = x
                lp1 += 0.45 * (hp - lp1)
                lp2 += 0.45 * (lp1 - lp2)
                let b = Double(lp2)
                sumSqBP += b * b
            }
            let e = Float(sqrt(sumSqBP / Double(end - offset)))
            if e >= thresholdBP {
                return false
            }
            offset = end
        }
        return true
    }

    /// 在 `[limit - valleySearchWindowSamples, limit]` 中找平均能量最低的 100 ms 窗口中点。
    private func findLowestEnergyCut(in samples: [Int16], limit: Int) -> Int {
        let windowStart = max(Self.minFinalSamples, limit - Self.valleySearchWindowSamples)
        let frame = Self.valleyFrameSamples
        let step = frame / 2
        guard limit - windowStart >= frame else { return limit }

        var bestCut = limit
        var bestRMS = Float.greatestFiniteMagnitude
        var pos = windowStart
        while pos + frame <= limit {
            let e = Self.rms(samples, start: pos, end: pos + frame)
            if e < bestRMS {
                bestRMS = e
                bestCut = pos + frame / 2
            }
            pos += step
        }
        return bestCut
    }

    private static func rms(_ samples: [Int16], start: Int, end: Int) -> Float {
        let count = end - start
        guard count > 0 else { return 0 }
        var sumSq: Double = 0
        for i in start..<end {
            let norm = Double(samples[i]) / 32768.0
            sumSq += norm * norm
        }
        return Float(sqrt(sumSq / Double(count)))
    }

    private static func isASCIIAlnum(_ scalar: UnicodeScalar) -> Bool {
        let v = scalar.value
        return (0x30...0x39).contains(v) || (0x41...0x5A).contains(v) || (0x61...0x7A).contains(v)
    }
}
