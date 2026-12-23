import Foundation

/// 面向本地非流式离线语音引擎（SenseVoice-Small）的 16 kHz Int16 PCM 安全分段器。
///
/// 设计目标：
/// 1. **内存安全（177 MiB 红线）**：单段严格不超过 `maxChunkSamples`（5.5 秒），将 SenseVoice
///    前向激活峰值稳控在约 75–85 MiB（含键盘常驻约 110 MiB ≪ 177 MiB）；
/// 2. **短句零截断**：5.5 秒以内的常见口语不经过 Silero VAD 硬切，避免丢失开头 200–300 ms 字头；
/// 3. **停顿自然出字**：连续说话中停顿 ≥ 0.72 秒时在静音中点切分，保留两侧约 360 ms 保护边距，
///    同时记录切分原因、停顿时长与谷底置信度，供转写拼接阶段区分思考停顿与真实句界；
/// 4. **长语音多频带谷底切分**：一口气说满 5.5 秒无明显停顿时，结合宽带与 200–2000 Hz 语音频带
///    在末尾 1.5 秒内寻找持续低能量谷底切开；
/// 5. **静音与环境噪声过滤**：结合语音频带基频周期性与非人声滑动低分位底噪估计，阻挡纯白噪/风声/发动机底噪，
///    同时完整保留未开 AGC 时的轻声与极弱手持人声。
struct VoiceAudioChunker {
    enum SplitReason: String, Equatable {
        case pauseSplit
        case hardCapSplit
        case pauseFlush
        case finish
        /// 停在识别标出的句末，而且听到了下文，标点不用再按停顿长短去猜
        case sentenceEnd

        var shortCode: String {
            switch self {
            case .pauseSplit: return "P"
            case .hardCapSplit: return "C"
            case .pauseFlush: return "M"
            case .finish: return "F"
            case .sentenceEnd: return "S"
            }
        }
    }

    struct EmittedSegment: Equatable {
        let samples: [Int16]
        let reason: SplitReason
        /// 触发自然停顿切分时的检测静音总时长（毫秒；非停顿切分为 0）
        let pauseDurationMs: Int
        /// 本段尾端保留的静音时长（毫秒；用于与下段前导静音相加估算真实段间停顿）
        let trailingSilenceMs: Int
        /// 本段开头之前累积的静音时长（毫秒，含期间裁剪的纯静音）
        let leadingSilenceMs: Int
        /// 硬切谷底置信度（0...1；停顿切分为 1.0，手动/结束为 0）
        let valleyConfidence: Float
    }

    struct CommittedSegment: Equatable {
        let text: String
        let reason: SplitReason
        let pauseDurationMs: Int
        let trailingSilenceMs: Int
        let leadingSilenceMs: Int
        let valleyConfidence: Float
        /// 在本段与上一段有效文本之间是否发生过被拒绝/空返回/推理失败的片段
        let hadInterveningGap: Bool

        init(
            text: String,
            reason: SplitReason,
            pauseDurationMs: Int = 0,
            trailingSilenceMs: Int = 0,
            leadingSilenceMs: Int = 0,
            valleyConfidence: Float = 0,
            hadInterveningGap: Bool = false
        ) {
            self.text = text
            self.reason = reason
            self.pauseDurationMs = pauseDurationMs
            self.trailingSilenceMs = trailingSilenceMs
            self.leadingSilenceMs = leadingSilenceMs
            self.valleyConfidence = valleyConfidence
            self.hadInterveningGap = hadInterveningGap
        }
    }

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
    /// 判定自然停顿所需的连续低能量时长：0.72 秒（兼顾短暂思考停顿不误切与预览及时性）
    static let pauseSilenceSamples = Int(0.72 * Double(sampleRate))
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
    /// - 过滤非周期宽带风声/发动机底噪（语音频带 75–500 Hz 基频周期性相关性 < 0.42）
    /// - 过滤单点/触屏瞬态脉冲（波峰因数高且无法跨越 ≥ 4 个连续 20 ms 步长即 100 ms）
    static let minVoicedBandRMS: Float = 0.00028
    static let minVoicedAutocorr: Float = 0.25
    static let minVoicedPitchCorr: Float = 0.42
    static let maxVoicedCrestFactor: Float = 12.0
    static let minConsecutiveVoicedHops = 4

    /// 自适应语音频带底噪初始值与合法区间：
    /// 仅基于非人声帧的滑动低分位（P20）上调，避免在波动街头底噪下卡死于 0.0020，也绝不被真实人声抬高。
    private static let initialSpeechBandFloorRMS: Float = 0.00012
    private static let minSpeechBandFloorRMS: Float = 0.00005
    private static let maxSpeechBandFloorRMS: Float = 0.0150
    /// 40 ms 分析窗与 20 ms 步长
    private static let analysisFrameSamples = 640
    private static let analysisHopSamples = 320
    /// 滑动非人声底噪窗口容量（25 × 40 ms = 1.0 s）及开始上调所需最少非人声帧数（18 帧 ≈ 0.72 s）
    private static let noiseFloorWindowCapacity = 25
    private static let minNonVoicedFramesForFloorRise = 18
    /// 已建立说话人音量后，过滤句末残留环境底噪/呼吸声的相对比例与上限（-24 dB，最高 0.0030）
    private static let sessionRelativeFloorRatio: Float = 0.06
    private static let sessionRelativeFloorCap: Float = 0.0030

    private var pending: [Int16] = []
    /// 跨 `append` 累积不足 640 点的尾数，确保底噪估计与分块大小完全无关
    private var analysisRemainder: [Int16] = []
    private var speechBandFloorRMS: Float = VoiceAudioChunker.initialSpeechBandFloorRMS
    private var recentNonVoicedBP: [Float] = []
    /// 距上一次送出有效片段期间被裁剪掉的纯静音采样数，用于准确累计段间总停顿时长
    private var trimmedSilenceSamplesSinceLastEmit: Int = 0
    /// 本会话已确认发出的最强语音频带能量，用于拦截正常音量说话后拖尾的极低环境音（如误吐 `The.`）
    private var sessionSpeechBPRMS: Float = 0
    /// 底噪分析通道的连续 200–2000 Hz IIR 滤波状态
    private var nfHP: Float = 0
    private var nfPrevX: Float = 0
    private var nfLP1: Float = 0
    private var nfLP2: Float = 0
    private var nfFrameBP: [Float] = [Float](repeating: 0, count: VoiceAudioChunker.analysisFrameSamples)
    private(set) var diagnostics = Diagnostics()

    init() {
        pending.reserveCapacity(Self.maxChunkSamples + 4096)
        analysisRemainder.reserveCapacity(Self.analysisFrameSamples * 2)
        recentNonVoicedBP.reserveCapacity(Self.noiseFloorWindowCapacity)
    }

    var bufferedSampleCount: Int { pending.count }
    var estimatedNoiseFloorRMS: Float { speechBandFloorRMS }

    /// 追加一段 16 kHz 单声道 Int16 PCM 采样，返回所有已就绪可立即送入 SenseVoice 推理的分段（兼容旧接口）。
    mutating func append(_ samples: [Int16]) -> [[Int16]] {
        appendSegments(samples).map(\.samples)
    }

    /// 追加一段 16 kHz 单声道 Int16 PCM 采样，返回带切分原因与停顿元数据的已就绪分段。
    mutating func appendSegments(_ samples: [Int16]) -> [EmittedSegment] {
        guard !samples.isEmpty else { return [] }
        diagnostics.totalAppendedSamples += samples.count
        updateNoiseFloor(with: samples)
        pending.append(contentsOf: samples)

        var ready: [EmittedSegment] = []

        // 1) 硬上限循环保护：无论一次塞入多少采样，每段都不会超过 maxChunkSamples
        while pending.count >= Self.maxChunkSamples {
            let valley = findBestValleyCut(in: pending, limit: Self.maxChunkSamples)
            let segment = Array(pending[0..<valley.cut])
            pending.removeFirst(valley.cut)
            let eval = Self.analyzeSpeech(
                segment,
                speechBandFloor: speechBandFloorRMS,
                sessionSpeechBP: sessionSpeechBPRMS
            )
            recordEvaluation(eval)
            if eval.isSpeech {
                let leadMs = consumeLeadingSilenceMs(for: segment, peakVoicedBP: eval.peakVoicedBPRMS)
                sessionSpeechBPRMS = max(sessionSpeechBPRMS, eval.peakVoicedBPRMS)
                diagnostics.hardCapSplitCount += 1
                ready.append(EmittedSegment(
                    samples: segment,
                    reason: .hardCapSplit,
                    pauseDurationMs: 0,
                    trailingSilenceMs: 0,
                    leadingSilenceMs: leadMs,
                    valleyConfidence: valley.confidence
                ))
            } else {
                trimmedSilenceSamplesSinceLastEmit += segment.count
                diagnostics.rejectedSegmentCount += 1
            }
        }

        // 2) 自然停顿切分：累计 >= 1.8 秒且末尾持续低于动态静音阈值 >= 0.72 秒时在静音中点切分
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
                            let trailingSilenceSamples = Self.measureTrailingSilenceSamples(
                                pending,
                                minimumSamples: Self.pauseSilenceSamples,
                                thresholdBP: dynamicSilenceLimit
                            )
                            let keptInPrevSamples = max(
                                Self.pauseSilenceSamples / 2,
                                trailingSilenceSamples - (Self.pauseSilenceSamples / 2)
                            )
                            let pauseMs = Self.samplesToMs(trailingSilenceSamples)
                            let tailKeptMs = Self.samplesToMs(keptInPrevSamples)
                            let prefix = Array(pending[0..<cut])
                            let leadMs = consumeLeadingSilenceMs(for: prefix, peakVoicedBP: eval.peakVoicedBPRMS)
                            sessionSpeechBPRMS = max(sessionSpeechBPRMS, eval.peakVoicedBPRMS)
                            diagnostics.pauseSplitCount += 1
                            ready.append(EmittedSegment(
                                samples: prefix,
                                reason: .pauseSplit,
                                pauseDurationMs: pauseMs,
                                trailingSilenceMs: tailKeptMs,
                                leadingSilenceMs: leadMs,
                                valleyConfidence: 1.0
                            ))
                            pending.removeFirst(cut)
                        }
                    }
                } else if pending.count >= Int(2.4 * Double(Self.sampleRate)) {
                    // 长时间无有效人声（纯静音或平稳底噪）：仅裁剪最旧头部，保留 0.6 秒前导缓冲以防丢字头
                    let keep = min(pending.count, Int(0.6 * Double(Self.sampleRate)))
                    let removed = pending.count - keep
                    pending.removeFirst(removed)
                    trimmedSilenceSamplesSinceLastEmit += removed
                    diagnostics.silentTrimCount += 1
                }
            }
        }

        return ready
    }

    /// 暂停录音时主动冲刷当前已录到的有效人声，让用户在暂停状态下即可提前看到转写预览（兼容旧接口）。
    mutating func flushForPause() -> [Int16]? {
        flushSegmentForPause()?.samples
    }

    /// 暂停录音时主动冲刷当前已录到的有效人声（带元数据）。
    mutating func flushSegmentForPause() -> EmittedSegment? {
        drainRemaining(isPauseFlush: true)
    }

    /// 结束收音并冲刷剩余缓冲区。若尾段长度足够且包含真实人声则返回，否则返回 nil（兼容旧接口）。
    mutating func finish() -> [Int16]? {
        finishSegment()?.samples
    }

    /// 结束收音并冲刷剩余缓冲区（带元数据）。
    mutating func finishSegment() -> EmittedSegment? {
        drainRemaining(isPauseFlush: false)
    }

    private mutating func drainRemaining(isPauseFlush: Bool) -> EmittedSegment? {
        guard !pending.isEmpty else { return nil }
        let remaining = pending
        pending.removeAll(keepingCapacity: false)
        guard remaining.count >= Self.minFinalSamples else {
            trimmedSilenceSamplesSinceLastEmit += remaining.count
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
            trimmedSilenceSamplesSinceLastEmit += remaining.count
            diagnostics.rejectedSegmentCount += 1
            return nil
        }
        let leadMs = consumeLeadingSilenceMs(for: remaining, peakVoicedBP: eval.peakVoicedBPRMS)
        sessionSpeechBPRMS = max(sessionSpeechBPRMS, eval.peakVoicedBPRMS)
        if isPauseFlush {
            diagnostics.pauseFlushCount += 1
        } else {
            diagnostics.finishEmitCount += 1
        }
        return EmittedSegment(
            samples: remaining,
            reason: isPauseFlush ? .pauseFlush : .finish,
            pauseDurationMs: 0,
            trailingSilenceMs: 0,
            leadingSilenceMs: leadMs,
            valleyConfidence: 0
        )
    }

    /// 丢弃所有缓冲采样并重置自适应底噪与会话状态。
    mutating func reset() {
        pending.removeAll(keepingCapacity: false)
        analysisRemainder.removeAll(keepingCapacity: false)
        speechBandFloorRMS = Self.initialSpeechBandFloorRMS
        recentNonVoicedBP.removeAll(keepingCapacity: true)
        trimmedSilenceSamplesSinceLastEmit = 0
        sessionSpeechBPRMS = 0
        nfHP = 0
        nfPrevX = 0
        nfLP1 = 0
        nfLP2 = 0
        diagnostics = Diagnostics()
    }

    private mutating func consumeLeadingSilenceMs(for segment: [Int16], peakVoicedBP: Float) -> Int {
        let thresholdBP = min(
            max(peakVoicedBP * 0.25, Self.minVoicedBandRMS),
            max(speechBandFloorRMS * 1.65, Self.silenceRMSThreshold)
        )
        let leadSamples = Self.measureLeadingSilenceSamples(segment, thresholdBP: thresholdBP)
        let totalMs = Self.samplesToMs(leadSamples + trimmedSilenceSamplesSinceLastEmit)
        trimmedSilenceSamplesSinceLastEmit = 0
        return totalMs
    }

    private static func samplesToMs(_ samples: Int) -> Int {
        max(0, Int((Double(samples) * 1000.0 / Double(sampleRate)).rounded()))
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

    /// 拼接多段 SenseVoice 转写结果（无边界元数据的简单接口）：
    /// 相邻两段均为英文/数字边界时补一个空格，中文边界直接拼接。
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

    /// 明确未完的近似/数值引导短语后缀：后接数值或非新起句成分时可直接消去段间假句号（如「大概是。」+「320。」→「大概是320。」）。
    /// 不对泛化高频尾字（如「是」「能」「的」「一个」）一刀切去句号，避免误合「我只要一个。明天送到。」。
    private static let directJoinIntroducerSuffixes = [
        "差不多是", "差不多有",
        "大概是", "大约是", "应该是", "也就是", "指的是", "约等于", "一共是", "总共是", "分别是",
        "大概有", "大约有", "等于",
    ]
    private static let newClauseStarterPrefixes = [
        "我们", "你们", "他们", "但是", "不过", "然后", "所以", "而且", "因为", "如果",
        "明天", "今天", "昨天", "另外", "还有",
        "我", "你", "他", "她", "它",
    ]
    private static let pauseBoundarySoftenThresholdMs = 1_350
    private static let introducerDirectJoinMaxPauseMs = 2_000

    /// 基于切分原因、停顿时长、谷底置信度与间隔标志的结构化转写拼接：
    /// - 保留问号/叹号、最后一段末尾标点、用户手动暂停（`.pauseFlush`）及有中间空/失败段（`hadInterveningGap`）的边界；
    /// - 绝不在数字与数字之间去掉分隔标点（防止 `3。` + `20` 粘成 `320`）；
    /// - 后段以孤立「呃，」开头时保留逗号锚点（不删为空串），保证后续整理规则稳定识别且关闭整理时不丢失原词；
    /// - 对思考停顿造成的段间假句号：先按未完数值引导词做直接接续，其余中等停顿弱化为逗号；长停顿保留句号。
    static func joinCommittedSegments(_ segments: [CommittedSegment], isFinal: Bool = true) -> String {
        _ = isFinal
        var result = ""
        var prevSeg: CommittedSegment?
        var gapBeforeNext = false

        for seg in segments {
            let piece = seg.text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard isMeaningfulTranscript(piece) else {
                if prevSeg != nil {
                    gapBeforeNext = true
                }
                continue
            }

            guard let prev = prevSeg else {
                result = piece
                prevSeg = seg
                gapBeforeNext = false
                continue
            }

            let hasGap = seg.hadInterveningGap || gapBeforeNext
            gapBeforeNext = false

            if !hasGap, result.hasSuffix("。") {
                let prevBody = String(result.dropLast())
                let isDigitBoundary = endsWithASCIIDigit(prevBody) && startsWithASCIIDigit(piece)
                let nextStartsWithEr = startsWithIsolatedEr(piece)

                switch prev.reason {
                case .pauseFlush, .finish, .sentenceEnd:
                    break
                case .pauseSplit:
                    let totalPauseMs = effectivePauseMs(prev: prev, next: seg)
                    if !isDigitBoundary,
                       !nextStartsWithEr,
                       totalPauseMs <= introducerDirectJoinMaxPauseMs,
                       shouldDirectJoinIncompleteIntroducer(prevBody: prevBody, nextPiece: piece) {
                        result = prevBody
                    } else if totalPauseMs < pauseBoundarySoftenThresholdMs {
                        result = prevBody + "，"
                    }
                case .hardCapSplit:
                    if !isDigitBoundary, !nextStartsWithEr {
                        if shouldDirectJoinIncompleteIntroducer(prevBody: prevBody, nextPiece: piece) {
                            result = prevBody
                        } else if prev.valleyConfidence < 0.35,
                                  endsWithHan(prevBody),
                                  startsWithHan(piece) {
                            // 连续说话无明显低能量谷底的硬上限切分：去除窗口边缘合成句号
                            result = prevBody
                        } else {
                            // 存在谷底或边界不确定时弱化为逗号，不盲删句号
                            result = prevBody + "，"
                        }
                    } else {
                        result = prevBody + "，"
                    }
                }
            }

            if !result.isEmpty,
               let last = result.unicodeScalars.last,
               let first = piece.unicodeScalars.first,
               isASCIIAlnum(first),
               isASCIIAlnum(last) || (first.properties.isAlphabetic && ".,?!;:".unicodeScalars.contains(last)) {
                result.append(" ")
            }
            result.append(piece)
            prevSeg = seg
        }

        return result
    }

    /// 识别结果里的一个标点
    struct Mark: Equatable {
        /// 到这个标点为止的 UTF-8 字节数
        let textEnd: Int
        /// 标点前最后一个字、标点后第一个字在录音里的位置。后面没有字时为 nil
        let lastSample: Int
        let nextSample: Int?
    }

    /// 一句话后面又听到这么久的声音，才算听到了下文：1.2 秒
    static let heardSamples = sampleRate * 12 / 10
    /// 攒到这么长还没有句末，就停在逗号：12 秒
    static let commaCutSamples = sampleRate * 12

    /// 还在接着说的时候，这段识别结果可以定稿到哪里：最后一个已经听到下文的句末。
    /// 没有下文时，识别总会在末尾补一个句号，不能当真
    static func settlingCut(in text: String, marks: [Mark], samples: [Int16]) -> (textEnd: Int, sample: Int)? {
        let utf8 = Array(text.utf8)
        func lastCut(at ends: [String]) -> (textEnd: Int, sample: Int)? {
            for mark in marks.reversed() {
                guard let next = mark.nextSample, samples.count - next >= heardSamples, mark.textEnd < utf8.count else { continue }
                let head = utf8[..<mark.textEnd]
                // 英文标点后面要有空格，「3.5」「10:30」里的不算
                let ended = ends.contains { head.suffix($0.utf8.count).elementsEqual($0.utf8) && ($0.utf8.count > 1 || utf8[mark.textEnd] == 0x20) }
                if ended { return (mark.textEnd, quietestSample(in: samples, between: mark.lastSample, and: next)) }
            }
            return nil
        }
        return lastCut(at: ["。", "？", "！", "；", ".", "?", "!"])
            ?? (samples.count >= commaCutSamples ? lastCut(at: ["，", ","]) : nil)
    }

    /// 两个字之间最安静的 50 毫秒的中点
    private static func quietestSample(in samples: [Int16], between start: Int, and end: Int) -> Int {
        let window = sampleRate / 20
        guard end - start > window else { return (start + end) / 2 }
        var energy = samples[start..<(start + window)].reduce(0) { $0 + abs(Int($1)) }
        var least = energy
        var quietest = start
        for i in start..<(end - window) {
            energy += abs(Int(samples[i + window])) - abs(Int(samples[i]))
            if energy < least { (least, quietest) = (energy, i + 1) }
        }
        return quietest + window / 2
    }

    /// 把全文分成两截：前 `settledCount` 段不会再变，由它们定下来的文字；后面还可能变的文字。
    /// 两段之间的标点要看后一段才定，所以定下来的只到两边一样的地方
    static func joinCommittedSegments(_ segments: [CommittedSegment], settledCount: Int) -> (settled: String, pending: String) {
        let text = joinCommittedSegments(segments, isFinal: false)
        let settled = text.commonPrefix(with: joinCommittedSegments(Array(segments.prefix(settledCount)), isFinal: false))
        return (settled, String(text.dropFirst(settled.count)))
    }

    private static func effectivePauseMs(prev: CommittedSegment, next: CommittedSegment) -> Int {
        if prev.trailingSilenceMs > 0 || next.leadingSilenceMs > 0 {
            return max(prev.pauseDurationMs, prev.trailingSilenceMs + next.leadingSilenceMs)
        }
        return prev.pauseDurationMs
    }

    private static func shouldDirectJoinIncompleteIntroducer(prevBody: String, nextPiece: String) -> Bool {
        guard directJoinIntroducerSuffixes.contains(where: { prevBody.hasSuffix($0) }) else {
            return false
        }
        guard let first = nextPiece.first else { return false }
        let boundaryPunct: Set<Character> = ["，", ",", "、", "。", ".", "？", "?", "！", "!", "；", ";", "：", ":"]
        if boundaryPunct.contains(first) || first == "呃" || first == "嗯" || first == "额" {
            return false
        }
        if newClauseStarterPrefixes.contains(where: { nextPiece.hasPrefix($0) }) {
            return false
        }
        return true
    }

    private static func startsWithIsolatedEr(_ piece: String) -> Bool {
        guard piece.hasPrefix("呃") else { return false }
        var rest = piece.dropFirst()
        while rest.first == "呃" {
            rest = rest.dropFirst()
        }
        guard let next = rest.first else { return false }
        return next == "，" || next == "," || next == "、" || next == "。" || next == "." || next == "…" || next == " "
    }

    private static func endsWithASCIIDigit(_ text: String) -> Bool {
        guard let last = text.unicodeScalars.last else { return false }
        return (0x30...0x39).contains(last.value) || (0xFF10...0xFF19).contains(last.value)
    }

    private static func startsWithASCIIDigit(_ text: String) -> Bool {
        guard let first = text.unicodeScalars.first else { return false }
        return (0x30...0x39).contains(first.value) || (0xFF10...0xFF19).contains(first.value)
    }

    private static func endsWithHan(_ text: String) -> Bool {
        guard let last = text.unicodeScalars.last else { return false }
        let v = last.value
        return (0x4E00...0x9FFF).contains(v) || (0x3400...0x4DBF).contains(v)
    }

    private static func startsWithHan(_ text: String) -> Bool {
        guard let first = text.unicodeScalars.first else { return false }
        let v = first.value
        return (0x4E00...0x9FFF).contains(v) || (0x3400...0x4DBF).contains(v)
    }

    /// 返回段末标点类别单字符编码（不含原文，仅供诊断日志定位假句界来源）。
    static func trailingPunctuationCode(_ text: String) -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let last = trimmed.last else { return "n" }
        switch last {
        case "。", ".": return "p"
        case "，", ",", "、": return "c"
        case "？", "?": return "q"
        case "！", "!": return "e"
        case "；", ";": return "s"
        default: return "n"
        }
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

            let passesEnergy = bpRMS >= requiredBP
            if passesEnergy
                && rawRMS >= speechRMSThreshold
                && r1 >= minVoicedAutocorr
                && crest <= maxVoicedCrestFactor
                && Self.pitchPeriodicity(bp, offset: pos, frameLength: win) >= minVoicedPitchCorr {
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

    /// 估算 40 ms 语音频带帧内 75–500 Hz（lag 32...208）的归一化自相关基频峰值：
    /// 真实语音元音与测试正弦波均 ≥ 0.45–1.00，而宽带白噪/风声/车流发动机非周期底噪通常 ≤ 0.20–0.38。
    private static func pitchPeriodicity(_ bp: [Float], offset: Int, frameLength: Int) -> Float {
        let corrLen = min(320, frameLength - 208)
        guard corrLen >= 160, offset + corrLen + 208 <= bp.count else { return 0 }
        var e0: Double = 0
        for i in 0..<corrLen {
            let v = Double(bp[offset + i])
            e0 += v * v
        }
        guard e0 > 1e-12 else { return 0 }

        var best: Double = 0
        var lag = 32
        while lag <= 208 {
            var dot: Double = 0
            var e1: Double = 0
            let shifted = offset + lag
            for i in 0..<corrLen {
                let a = Double(bp[offset + i])
                let b = Double(bp[shifted + i])
                dot += a * b
                e1 += b * b
            }
            let denom = sqrt(e0 * e1)
            if denom > 1e-12 {
                let c = dot / denom
                if c > best {
                    best = c
                    if best >= 0.70 {
                        return Float(best)
                    }
                }
            }
            lag += 4
        }
        return Float(best)
    }

    private mutating func updateNoiseFloor(with samples: [Int16]) {
        let frame = Self.analysisFrameSamples
        analysisRemainder.append(contentsOf: samples)
        var offset = 0
        while offset + frame <= analysisRemainder.count {
            var sumSqBP: Double = 0
            for i in 0..<frame {
                let x = Float(analysisRemainder[offset + i]) / 32768.0
                nfHP = 0.925 * (nfHP + x - nfPrevX)
                nfPrevX = x
                nfLP1 += 0.45 * (nfHP - nfLP1)
                nfLP2 += 0.45 * (nfLP1 - nfLP2)
                nfFrameBP[i] = nfLP2
                let b = Double(nfLP2)
                sumSqBP += b * b
            }
            let e = Float(sqrt(sumSqBP / Double(frame)))
            offset += frame

            // 环境突降（更安静帧）：快速下调底噪估计，并在能量骤降时重置历史高噪声滑窗
            if e >= Self.minSpeechBandFloorRMS && e < speechBandFloorRMS {
                if e < speechBandFloorRMS * 0.50 {
                    recentNonVoicedBP.removeAll(keepingCapacity: true)
                }
                speechBandFloorRMS = max(Self.minSpeechBandFloorRMS, speechBandFloorRMS * 0.72 + e * 0.28)
                continue
            }

            // 疑似真实人声帧（具有明显 75–500 Hz 周期性）：冻结底噪上调，绝不让说话声抬高底噪
            if e >= Self.minVoicedBandRMS {
                let pitch = Self.pitchPeriodicity(nfFrameBP, offset: 0, frameLength: frame)
                if pitch >= Self.minVoicedPitchCorr {
                    continue
                }
            }

            // 非人声背景帧：滑动窗口取 20% 低分位平滑收敛（适配波动风声/车流，上限 0.015）
            if e > 0 && e <= Self.maxSpeechBandFloorRMS {
                if recentNonVoicedBP.count >= Self.noiseFloorWindowCapacity {
                    recentNonVoicedBP.removeFirst()
                }
                recentNonVoicedBP.append(e)
                if recentNonVoicedBP.count >= Self.minNonVoicedFramesForFloorRise {
                    let sorted = recentNonVoicedBP.sorted()
                    let p20Idx = max(0, min(sorted.count - 1, Int(Double(sorted.count - 1) * 0.20)))
                    let target = min(Self.maxSpeechBandFloorRMS, sorted[p20Idx])
                    if target > speechBandFloorRMS {
                        speechBandFloorRMS = min(Self.maxSpeechBandFloorRMS, speechBandFloorRMS * 0.75 + target * 0.25)
                    }
                }
            }
        }
        if offset > 0 {
            analysisRemainder.removeFirst(offset)
        }
        diagnostics.estimatedSpeechBandFloorRMS = speechBandFloorRMS
    }

    private static func measureLeadingSilenceSamples(_ samples: [Int16], thresholdBP: Float) -> Int {
        let subFrame = analysisFrameSamples
        guard samples.count >= subFrame else { return 0 }
        var hp: Float = 0
        var prevX: Float = 0
        var lp1: Float = 0
        var lp2: Float = 0
        var offset = 0
        while offset + subFrame <= samples.count {
            var sumSqBP: Double = 0
            for i in offset..<(offset + subFrame) {
                let x = Float(samples[i]) / 32768.0
                hp = 0.925 * (hp + x - prevX)
                prevX = x
                lp1 += 0.45 * (hp - lp1)
                lp2 += 0.45 * (lp1 - lp2)
                let b = Double(lp2)
                sumSqBP += b * b
            }
            let e = Float(sqrt(sumSqBP / Double(subFrame)))
            if e >= thresholdBP {
                return offset
            }
            offset += subFrame
        }
        return offset
    }

    private static func measureTrailingSilenceSamples(_ samples: [Int16], minimumSamples: Int, thresholdBP: Float) -> Int {
        let subFrame = analysisFrameSamples
        guard samples.count >= subFrame else { return minimumSamples }
        // 只需检查末尾最多 3.0 秒即可区分思考停顿与长停顿
        let maxLookback = min(samples.count, Int(3.0 * Double(sampleRate)))
        let start = samples.count - maxLookback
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
        var frameEnergies: [(len: Int, rms: Float)] = []
        frameEnergies.reserveCapacity(maxLookback / subFrame + 1)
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
            frameEnergies.append((end - offset, Float(sqrt(sumSqBP / Double(end - offset)))))
            offset = end
        }
        var silentSamples = 0
        for item in frameEnergies.reversed() {
            if item.rms < thresholdBP {
                silentSamples += item.len
            } else {
                break
            }
        }
        return max(minimumSamples, silentSamples)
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

    /// 在 `[limit - valleySearchWindowSamples, limit]` 中结合归一化宽带能量与 200–2000 Hz 语音频带能量，
    /// 优先寻找持续 150–200 ms 的低能量谷底，并返回切点及谷底置信度（0...1）。
    private func findBestValleyCut(in samples: [Int16], limit: Int) -> (cut: Int, confidence: Float) {
        let windowStart = max(Self.minFinalSamples, limit - Self.valleySearchWindowSamples)
        let frame = Self.valleyFrameSamples
        let step = frame / 2
        guard limit - windowStart >= frame else { return (limit, 0) }

        // 先对搜索窗口做 200–2000 Hz 滤波（含 10 ms 预热），兼顾风声（宽带占优）与发动机声（语音频带占优）
        let primeStart = max(0, windowStart - 160)
        let windowLen = limit - windowStart
        var bpWindow = [Float](repeating: 0, count: windowLen)
        var hp: Float = 0
        var prevX: Float = 0
        var lp1: Float = 0
        var lp2: Float = 0
        for i in primeStart..<limit {
            let x = Float(samples[i]) / 32768.0
            hp = 0.925 * (hp + x - prevX)
            prevX = x
            lp1 += 0.45 * (hp - lp1)
            lp2 += 0.45 * (lp1 - lp2)
            if i >= windowStart {
                bpWindow[i - windowStart] = lp2
            }
        }

        var rawEnergies: [Float] = []
        var bpEnergies: [Float] = []
        var cuts: [Int] = []
        var pos = windowStart
        while pos + frame <= limit {
            rawEnergies.append(Self.rms(samples, start: pos, end: pos + frame))
            let bpOffset = pos - windowStart
            var sumSqBP: Double = 0
            for k in 0..<frame {
                let v = Double(bpWindow[bpOffset + k])
                sumSqBP += v * v
            }
            bpEnergies.append(Float(sqrt(sumSqBP / Double(frame))))
            cuts.append(pos + frame / 2)
            pos += step
        }
        let n = cuts.count
        guard n > 0 else { return (limit, 0) }

        let rawSorted = rawEnergies.sorted()
        let bpSorted = bpEnergies.sorted()
        let p75Idx = min(n - 1, Int(Double(n - 1) * 0.75))
        let rawRef = max(rawSorted[p75Idx], 1e-6)
        let bpRef = max(bpSorted[p75Idx], 1e-6)

        var frameScores = [Float](repeating: 0, count: n)
        for i in 0..<n {
            let normRaw = min(2.0, rawEnergies[i] / rawRef)
            let normBP = min(2.0, bpEnergies[i] / bpRef)
            frameScores[i] = 0.5 * normRaw + 0.5 * normBP
        }

        // 结合相邻 50 ms 步长形成 150–200 ms 持续谷底评分，降低单帧瞬时抖动误切
        var bestIdx = 0
        var bestScore = Float.greatestFiniteMagnitude
        for i in 0..<n {
            let sustained: Float
            if n == 1 {
                sustained = frameScores[i]
            } else if i == 0 {
                sustained = 0.65 * frameScores[0] + 0.35 * frameScores[1]
            } else if i == n - 1 {
                sustained = 0.65 * frameScores[n - 1] + 0.35 * frameScores[n - 2]
            } else {
                sustained = 0.50 * frameScores[i] + 0.25 * frameScores[i - 1] + 0.25 * frameScores[i + 1]
            }
            if sustained < bestScore {
                bestScore = sustained
                bestIdx = i
            }
        }

        let confidence = max(0, min(1, (1.0 - bestScore) / 0.80))
        return (cuts[bestIdx], confidence)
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
