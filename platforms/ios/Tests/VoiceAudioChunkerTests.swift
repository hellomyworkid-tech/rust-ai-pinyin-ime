import AVFAudio
import Darwin
import Foundation
import XCTest

final class VoiceAudioChunkerTests: XCTestCase {
    private func makeTone(seconds: Double, amplitude: Int16 = 6000, freqHz: Double = 440) -> [Int16] {
        let count = Int(seconds * Double(VoiceAudioChunker.sampleRate))
        var samples = [Int16](repeating: 0, count: count)
        for i in 0..<count {
            let t = Double(i) / Double(VoiceAudioChunker.sampleRate)
            samples[i] = Int16(Double(amplitude) * sin(2.0 * .pi * freqHz * t))
        }
        return samples
    }

    private func makeSilence(seconds: Double) -> [Int16] {
        [Int16](repeating: 0, count: Int(seconds * Double(VoiceAudioChunker.sampleRate)))
    }

    func testShortUtteranceIsNotSplitUntilFinish() {
        var chunker = VoiceAudioChunker()
        let speech = makeTone(seconds: 3.2)

        let mid = chunker.append(speech)
        XCTAssertTrue(mid.isEmpty, "5.5 秒以内连续短句不应提前切分，避免截断字头")

        let tail = chunker.finish()
        XCTAssertEqual(tail?.count, speech.count)
        XCTAssertEqual(chunker.bufferedSampleCount, 0)
    }

    func testPauseAfterSpeechSplitsAtSilenceMidpointWithPadding() {
        var chunker = VoiceAudioChunker()
        let speech = makeTone(seconds: 2.0)
        let silence = makeSilence(seconds: 0.60)

        let first = chunker.append(speech)
        XCTAssertTrue(first.isEmpty)

        let ready = chunker.append(silence)
        XCTAssertEqual(ready.count, 1, "说完 >=1.8 秒且停顿 >=0.48 秒时应自动切分出字")
        // 切点应在末尾静音中点附近，给第一段留出保护尾白，也给下一段留出前导静音
        XCTAssertGreaterThan(ready[0].count, speech.count)
        XCTAssertLessThan(ready[0].count, speech.count + silence.count)
        XCTAssertGreaterThan(chunker.bufferedSampleCount, 0)
        XCTAssertNil(chunker.finish(), "剩余纯静音段不应触发推理")
    }

    func testContinuousLongSpeechSplitsAtLowestEnergyValleyWithinHardCap() {
        var chunker = VoiceAudioChunker()
        // 4.6s 强语音 + 0.3s 极低谷底 + 2.1s 强语音（共 7.0s，超过 5.5s 硬上限）
        let part1 = makeTone(seconds: 4.6, amplitude: 8000)
        let valley = makeTone(seconds: 0.3, amplitude: 300)
        let part2 = makeTone(seconds: 2.1, amplitude: 8000)
        let full = part1 + valley + part2

        let ready = chunker.append(full)
        XCTAssertEqual(ready.count, 1)
        XCTAssertLessThanOrEqual(ready[0].count, VoiceAudioChunker.maxChunkSamples)
        // 切点应落在 4.6s..4.9s 的低能量谷底内
        let cutSeconds = Double(ready[0].count) / Double(VoiceAudioChunker.sampleRate)
        XCTAssertGreaterThanOrEqual(cutSeconds, 4.55)
        XCTAssertLessThanOrEqual(cutSeconds, 4.95)

        let tail = chunker.finish()
        XCTAssertNotNil(tail)
        XCTAssertEqual((ready[0].count) + (tail?.count ?? 0), full.count)
    }

    func testPureSilenceIsDroppedOnAppendAndFinish() {
        var chunker = VoiceAudioChunker()
        let ready = chunker.append(makeSilence(seconds: 7.0))
        XCTAssertTrue(ready.isEmpty)
        XCTAssertNil(chunker.finish())
    }

    /// 回归：真实 iPhone 未开 AGC 时手持收音幅度约 peak 250–550 / rms 0.002–0.004，
    /// 必须全程保留、停顿自然切分且绝不误判为静音丢弃。
    func testQuietHandheldSpeechWithoutAGCIsPreservedAndPauseSplit() {
        var chunker = VoiceAudioChunker()
        let ambientLead = makeTone(seconds: 1.4, amplitude: 18, freqHz: 120)
        let softSpeech = makeTone(seconds: 2.2, amplitude: 320, freqHz: 320) // rms ≈ 0.0069? 320/32768*0.707 = 0.0069; test even quieter!
        let ultraSoftSpeech = makeTone(seconds: 2.2, amplitude: 140, freqHz: 320) // peak=140, rms ≈ 0.0030
        let ambientTail = makeTone(seconds: 0.7, amplitude: 18, freqHz: 120)

        var emitted: [[Int16]] = []
        let stream = ambientLead + ultraSoftSpeech + ambientTail
        let step = 682 // 模拟 WKWebView 48kHz->16kHz 42ms 实时帧
        var offset = 0
        while offset < stream.count {
            let end = min(offset + step, stream.count)
            emitted.append(contentsOf: chunker.append(Array(stream[offset..<end])))
            offset = end
        }
        if let tail = chunker.finish() {
            emitted.append(tail)
        }
        XCTAssertFalse(emitted.isEmpty, "轻声手持收音（peak=140, rms≈0.003）绝不能被分段器静默丢弃")
        let totalSamples = emitted.reduce(0) { $0 + $1.count }
        XCTAssertGreaterThanOrEqual(totalSamples, ultraSoftSpeech.count)

        // 暂停主动冲刷也应立刻产出已缓冲的轻声人声
        var pauseChunker = VoiceAudioChunker()
        _ = pauseChunker.append(Array(softSpeech.prefix(16_000)))
        let flushed = pauseChunker.flushForPause()
        XCTAssertNotNil(flushed)
        XCTAssertEqual(pauseChunker.bufferedSampleCount, 0)
    }

    func testStationaryLowLevelRoomNoiseIsFilteredByAdaptiveNoiseFloor() {
        var chunker = VoiceAudioChunker()
        // 3.5 秒高度平稳的环境底噪（无起伏人声峰值）：自适应底噪收敛后不应触发无效推理
        let count = Int(3.5 * Double(VoiceAudioChunker.sampleRate))
        var noise = [Int16](repeating: 0, count: count)
        var state: UInt32 = 0x12345678
        for i in 0..<count {
            state = state &* 1664525 &+ 1013904223
            let v = Int32((state >> 16) & 0xFF) - 128 // [-128, 127], rms ≈ 0.0022 平稳白噪
            noise[i] = Int16(v)
        }
        var emitted: [[Int16]] = []
        let step = 682
        var offset = 0
        while offset < noise.count {
            let end = min(offset + step, noise.count)
            emitted.append(contentsOf: chunker.append(Array(noise[offset..<end])))
            offset = end
        }
        XCTAssertTrue(emitted.isEmpty, "平稳环境白噪不应触发分段推理")
        XCTAssertNil(chunker.finish(), "纯平稳环境白噪结束时不应送入 SenseVoice")
    }

    /// 回归（P1）：1 秒短白噪声（底噪未收敛）与 16 kHz / 48 kHz 单点脉冲绝不可误送入模型产出幻觉词。
    func testShortWhiteNoiseAndSingleSampleImpulseAreBlocked() throws {
        // 10 组不同种子的 1 秒白噪声 [-128, 127]
        for seedIdx in 1...10 {
            var chunker = VoiceAudioChunker()
            var state = UInt32(seedIdx &* 99991 &+ 7)
            var noise = [Int16](repeating: 0, count: VoiceAudioChunker.sampleRate)
            for i in 0..<noise.count {
                state = state &* 1664525 &+ 1013904223
                noise[i] = Int16(Int32((state >> 16) & 0xFF) - 128)
            }
            var emitted: [[Int16]] = []
            var offset = 0
            while offset < noise.count {
                let end = min(offset + 682, noise.count)
                emitted.append(contentsOf: chunker.append(Array(noise[offset..<end])))
                offset = end
            }
            XCTAssertTrue(emitted.isEmpty, "1 秒短白噪 seed=\(seedIdx) 不应提前切出分段")
            XCTAssertNil(chunker.finish(), "1 秒短白噪 seed=\(seedIdx) 结束时不应送入模型")
        }

        // 16 kHz 单点脉冲 1600
        var impulse16k = [Int16](repeating: 0, count: VoiceAudioChunker.sampleRate)
        impulse16k[8_000] = 1600
        var impChunker = VoiceAudioChunker()
        XCTAssertTrue(impChunker.append(impulse16k).isEmpty)
        XCTAssertNil(impChunker.finish(), "16 kHz 单点脉冲不应被误判为人声")

        // 48 kHz 单点脉冲经 AVAudioConverter 重采样后的振铃同样不应误触发
        let inFmt = try XCTUnwrap(AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 48_000, channels: 1, interleaved: true))
        let outFmt = try XCTUnwrap(AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: true))
        let converter = try XCTUnwrap(AVAudioConverter(from: inFmt, to: outFmt))
        let inBuf = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: inFmt, frameCapacity: 48_000))
        inBuf.frameLength = 48_000
        if let ptr = inBuf.int16ChannelData?[0] {
            memset(ptr, 0, 48_000 * MemoryLayout<Int16>.size)
            ptr[24_000] = 1600
        }
        let outBuf = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: outFmt, frameCapacity: 16_032))
        var fed = false
        converter.convert(to: outBuf, error: nil) { _, st in
            if fed { st.pointee = .endOfStream; return nil }
            fed = true; st.pointee = .haveData; return inBuf
        }
        let resampledImpulse = Array(UnsafeBufferPointer(
            start: try XCTUnwrap(outBuf.int16ChannelData?[0]),
            count: Int(outBuf.frameLength)
        ))
        var imp48Chunker = VoiceAudioChunker()
        XCTAssertTrue(imp48Chunker.append(resampledImpulse).isEmpty)
        XCTAssertNil(imp48Chunker.finish(), "48 kHz 重采样单点脉冲振铃不应被误判为人声")
    }

    /// 回归（P2）：底噪分析窗必须跨块累积余数，320/640/682/735 分块对同一条 3.5 秒噪声给出完全一致的底噪且零放行。
    func testNoiseFloorIsInvariantAcrossChunkSizes() {
        let count = Int(3.5 * Double(VoiceAudioChunker.sampleRate))
        var noise = [Int16](repeating: 0, count: count)
        var state: UInt32 = 0x12345678
        for i in 0..<count {
            state = state &* 1664525 &+ 1013904223
            noise[i] = Int16(Int32((state >> 16) & 0xFF) - 128)
        }

        var baselineFloor: Float?
        for step in [320, 640, 682, 735] {
            var chunker = VoiceAudioChunker()
            var emitted = 0
            var offset = 0
            while offset < noise.count {
                let end = min(offset + step, noise.count)
                emitted += chunker.append(Array(noise[offset..<end])).count
                offset = end
            }
            if chunker.finish() != nil { emitted += 1 }
            XCTAssertEqual(emitted, 0, "分块大小 \(step) 下 3.5 秒平稳白噪不应触发推理")
            if let base = baselineFloor {
                XCTAssertEqual(chunker.estimatedNoiseFloorRMS, base, accuracy: 1e-6, "分块大小 \(step) 底噪估计应完全一致")
            } else {
                baselineFloor = chunker.estimatedNoiseFloorRMS
            }
        }
    }

    /// 回归（P1）：正常音量说完停顿后，句尾拖带的极低环境嗡声/呼吸残余段不应单独触发解码（防止误吐 `The.`）。
    func testTrailingRoomToneAfterStrongSpeechIsRejected() {
        var chunker = VoiceAudioChunker()
        let speech = makeTone(seconds: 2.2, amplitude: 4500, freqHz: 320)
        let pauseSilence = makeSilence(seconds: 0.65)
        let trailingHum = makeTone(seconds: 1.2, amplitude: 90, freqHz: 260)

        let ready = chunker.append(speech + pauseSilence)
        XCTAssertEqual(ready.count, 1, "主句说完停顿应正常切出第一段")
        let tailMid = chunker.append(trailingHum)
        XCTAssertTrue(tailMid.isEmpty)
        XCTAssertNil(chunker.finish(), "明显低于本会话主说话音量的句尾环境残余段应被过滤")
    }

    /// 回归（P2）：极弱连续语音（约 0.005× 幅度、带正常音节起伏且无停顿）停顿阈值不得倒挂超过自身语音能量而把整句切碎。
    func testUltraQuietContinuousSpeechIsNotFragmented() {
        var chunker = VoiceAudioChunker()
        let count = Int(3.6 * Double(VoiceAudioChunker.sampleRate))
        var ultraQuiet = [Int16](repeating: 0, count: count)
        for i in 0..<count {
            let t = Double(i) / Double(VoiceAudioChunker.sampleRate)
            // 模拟每秒 3.5 个音节的连续轻声说话（无 >=0.48s 停顿，峰值约 64，整体 RMS ≈ 0.00075）
            let syllableEnv = 0.35 + 0.65 * abs(sin(.pi * 3.5 * t))
            ultraQuiet[i] = Int16(round(64.0 * syllableEnv * sin(2.0 * .pi * 320.0 * t)))
        }
        var midEmitted: [[Int16]] = []
        var offset = 0
        while offset < ultraQuiet.count {
            let end = min(offset + 682, ultraQuiet.count)
            midEmitted.append(contentsOf: chunker.append(Array(ultraQuiet[offset..<end])))
            offset = end
        }
        XCTAssertTrue(midEmitted.isEmpty, "极弱连续说话中途无停顿时不应被误切碎")
        let finalSeg = chunker.finish()
        XCTAssertNotNil(finalSeg, "极弱连续说话结束时应完整吐出整段")
        XCTAssertEqual(finalSeg?.count, ultraQuiet.count)
    }

    func testJoinSegmentsAndMeaningfulTranscriptFilter() {
        XCTAssertFalse(VoiceAudioChunker.isMeaningfulTranscript(""))
        XCTAssertFalse(VoiceAudioChunker.isMeaningfulTranscript("。"))
        XCTAssertFalse(VoiceAudioChunker.isMeaningfulTranscript(" ，！？ "))
        XCTAssertTrue(VoiceAudioChunker.isMeaningfulTranscript("好。"))
        XCTAssertTrue(VoiceAudioChunker.isMeaningfulTranscript("OK"))

        XCTAssertEqual(
            VoiceAudioChunker.joinSegments(["今天下午开会，", "。", "记得带电脑。"]),
            "今天下午开会，记得带电脑。"
        )
        XCTAssertEqual(
            VoiceAudioChunker.joinSegments(["hello", "world"]),
            "hello world"
        )
        XCTAssertEqual(
            VoiceAudioChunker.joinSegments(["这是", "iPhone", "测试"]),
            "这是iPhone测试"
        )
    }

    func testIMESettingsVoiceASRModeDefaultsAndRoundTrips() throws {
        // 旧版 JSON 不包含 voiceASRMode 时应平滑回退为 .apple
        let legacyJSON = Data(#"{"aiMode":"local","voiceInput":true}"#.utf8)
        let legacy = try JSONDecoder().decode(IMESettings.self, from: legacyJSON)
        XCTAssertEqual(legacy.voiceASRMode, .apple)

        // 未知值不应破坏整份设置，自动回退为 .apple
        let unknownJSON = Data(#"{"aiMode":"local","voiceASRMode":"future_engine"}"#.utf8)
        let unknown = try JSONDecoder().decode(IMESettings.self, from: unknownJSON)
        XCTAssertEqual(unknown.aiMode, .local)
        XCTAssertEqual(unknown.voiceASRMode, .apple)

        // 正常写入与读回 .senseVoice
        var settings = IMESettings()
        settings.voiceASRMode = .senseVoice
        let encoded = try JSONEncoder().encode(settings)
        let decoded = try JSONDecoder().decode(IMESettings.self, from: encoded)
        XCTAssertEqual(decoded.voiceASRMode, .senseVoice)
    }

    func testVoiceASRModelCatalogMetadataIsComplete() {
        let model = VoiceASRModelCatalog.defaultModel
        XCTAssertEqual(model.id, "sensevoice-small-q4k")
        XCTAssertEqual(model.bytes, 182_278_688)
        XCTAssertEqual(model.sha256?.count, 64)
        XCTAssertEqual(model.installedBytes, model.bytes)
        XCTAssertFalse(model.isXZCompressed)
        XCTAssertTrue(model.fileName.hasSuffix(".gguf"))
    }

    func testRealSenseVoiceGGUFEndToEndIfModelProvided() throws {
        guard let modelPath = ProcessInfo.processInfo.environment["IME_SENSEVOICE_TEST_MODEL"],
              !modelPath.isEmpty,
              FileManager.default.fileExists(atPath: modelPath) else {
            throw XCTSkip("未设置 IME_SENSEVOICE_TEST_MODEL，跳过真 GGUF SenseVoice 端到端测试")
        }

        // 动态加载嵌入的 AIPinyinAux.framework，验证对外 C 符号 ime_sv_* 在模拟器 arm64 上可端到端转写
        _ = AuxBridgeLoader.shared()
        typealias LoadFn = @convention(c) (UnsafePointer<CChar>, Int32) -> UnsafeMutableRawPointer?
        typealias FreeFn = @convention(c) (UnsafeMutableRawPointer?) -> Void
        typealias TranscribeFn = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<Int16>, Int32, UnsafePointer<CChar>?, Int32) -> UnsafeMutablePointer<CChar>?
        typealias FreeStrFn = @convention(c) (UnsafeMutablePointer<CChar>?) -> Void

        let rtldDefault = UnsafeMutableRawPointer(bitPattern: -2)
        let loadSym = try XCTUnwrap(dlsym(rtldDefault, "ime_sv_load"))
        let freeSym = try XCTUnwrap(dlsym(rtldDefault, "ime_sv_free"))
        let transSym = try XCTUnwrap(dlsym(rtldDefault, "ime_sv_transcribe_pcm16"))
        let freeStrSym = try XCTUnwrap(dlsym(rtldDefault, "ime_sv_free_string"))

        let svLoad = unsafeBitCast(loadSym, to: LoadFn.self)
        let svFree = unsafeBitCast(freeSym, to: FreeFn.self)
        let svTranscribe = unsafeBitCast(transSym, to: TranscribeFn.self)
        let svFreeStr = unsafeBitCast(freeStrSym, to: FreeStrFn.self)

        let bundle = Bundle(for: type(of: self))
        let wavURL = try XCTUnwrap(
            bundle.url(forResource: "voice_zh_16k", withExtension: "wav", subdirectory: "Fixtures")
                ?? bundle.url(forResource: "voice_zh_16k", withExtension: "wav")
        )
        let file = try AVAudioFile(forReading: wavURL)
        let targetFmt = try XCTUnwrap(AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: true))
        let fc = AVAudioFrameCount(file.length)
        let buf = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: fc))
        try file.read(into: buf)
        let pcm: [Int16]
        if file.processingFormat == targetFmt, let p = buf.int16ChannelData?[0] {
            pcm = Array(UnsafeBufferPointer(start: p, count: Int(buf.frameLength)))
        } else {
            let conv = try XCTUnwrap(AVAudioConverter(from: file.processingFormat, to: targetFmt))
            let out = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: targetFmt, frameCapacity: fc + 32))
            var fed = false
            conv.convert(to: out, error: nil) { _, st in
                if fed { st.pointee = .endOfStream; return nil }
                fed = true; st.pointee = .haveData; return buf
            }
            let p = try XCTUnwrap(out.int16ChannelData?[0])
            pcm = Array(UnsafeBufferPointer(start: p, count: Int(out.frameLength)))
        }

        let handle = try XCTUnwrap(modelPath.withCString { svLoad($0, 1) }, "加载 SenseVoice GGUF 失败")
        defer { svFree(handle) }

        let rawPtr = pcm.withUnsafeBufferPointer { bufPtr in
            "auto".withCString { langPtr in
                svTranscribe(handle, bufPtr.baseAddress!, Int32(bufPtr.count), langPtr, 4)
            }
        }
        let cStr = try XCTUnwrap(rawPtr, "SenseVoice 转写返回空指针")
        defer { svFreeStr(cStr) }
        let transcript = VoiceTextNormalizer.normalize(String(cString: cStr))
        XCTAssertTrue(transcript.contains("糊涂"), "SenseVoice 端到端转写应包含「糊涂」，实际：\(transcript)")
        XCTAssertTrue(transcript.contains("公司开会"), "SenseVoice 端到端转写应包含「公司开会」，实际：\(transcript)")

        // 模拟真实 iPhone 未开 AGC 手持轻声收音（0.02× 幅度，rms≈0.00246 / peak≈415）经 42ms 实时流 + VoiceAudioChunker 端到端转写
        let quietPCM = pcm.map { Int16(clamping: Int(round(Double($0) * 0.02))) }
        let leadSilence = [Int16](repeating: 0, count: 4_800) // 0.3s 前导静音
        let tailSilence = [Int16](repeating: 0, count: 16_000) // 1.0s 尾白
        let quietStream = leadSilence + quietPCM + tailSilence
        var chunker = VoiceAudioChunker()
        var decodedSegments: [String] = []
        let step = 682
        var offset = 0
        while offset < quietStream.count {
            let end = min(offset + step, quietStream.count)
            for seg in chunker.append(Array(quietStream[offset..<end])) {
                if let p = seg.withUnsafeBufferPointer({ bp in
                    "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
                }) {
                    defer { svFreeStr(p) }
                    decodedSegments.append(String(cString: p))
                }
            }
            offset = end
        }
        if let tail = chunker.finish(),
           let p = tail.withUnsafeBufferPointer({ bp in
               "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
           }) {
            defer { svFreeStr(p) }
            decodedSegments.append(String(cString: p))
        }
        let quietTranscript = VoiceTextNormalizer.normalize(VoiceAudioChunker.joinSegments(decodedSegments))
        XCTAssertTrue(quietTranscript.contains("糊涂"), "低音量手持流式分段转写应包含「糊涂」，实际：\(quietTranscript)")
        XCTAssertTrue(
            quietTranscript.contains("公司") && quietTranscript.contains("开会"),
            "低音量手持流式分段转写应完整保留「公司」「开会」，实际：\(quietTranscript)"
        )

        // 回归（P2）：0.005× 极弱连续语音应整段保留而不被切碎
        let ultraQuietPCM = pcm.map { Int16(clamping: Int(round(Double($0) * 0.005))) }
        let ultraStream = leadSilence + ultraQuietPCM + tailSilence
        var ultraChunker = VoiceAudioChunker()
        var ultraSegments: [String] = []
        var uOff = 0
        while uOff < ultraStream.count {
            let end = min(uOff + step, ultraStream.count)
            for seg in ultraChunker.append(Array(ultraStream[uOff..<end])) {
                if let p = seg.withUnsafeBufferPointer({ bp in
                    "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
                }) {
                    defer { svFreeStr(p) }
                    ultraSegments.append(String(cString: p))
                }
            }
            uOff = end
        }
        if let tail = ultraChunker.finish(),
           let p = tail.withUnsafeBufferPointer({ bp in
               "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
           }) {
            defer { svFreeStr(p) }
            ultraSegments.append(String(cString: p))
        }
        XCTAssertEqual(ultraSegments.count, 1, "0.005× 极弱连续语音应保持单段完整不切碎")
        let ultraTranscript = VoiceTextNormalizer.normalize(VoiceAudioChunker.joinSegments(ultraSegments))
        XCTAssertTrue(ultraTranscript.contains("公司开会"), "0.005× 极弱语音应完整转写「公司开会」，实际：\(ultraTranscript)")

        // 回归（P1）：先出现 3.5 秒平稳背景白噪后再轻声说话（0.01× + 同幅白噪），不得整句丢失
        var lcg: UInt32 = 0x12345678
        func nextNoise() -> Int16 {
            lcg = lcg &* 1664525 &+ 1013904223
            return Int16(Int32((lcg >> 16) & 0xFF) - 128)
        }
        var noisyStream: [Int16] = (0..<56_000).map { _ in nextNoise() }
        for s in pcm {
            noisyStream.append(Int16(clamping: Int(round(Double(s) * 0.01)) + Int(nextNoise())))
        }
        for _ in 0..<16_000 { noisyStream.append(nextNoise()) }
        var noisyChunker = VoiceAudioChunker()
        var noisySegments: [String] = []
        var nOff = 0
        while nOff < noisyStream.count {
            let end = min(nOff + step, noisyStream.count)
            for seg in noisyChunker.append(Array(noisyStream[nOff..<end])) {
                if let p = seg.withUnsafeBufferPointer({ bp in
                    "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
                }) {
                    defer { svFreeStr(p) }
                    noisySegments.append(String(cString: p))
                }
            }
            nOff = end
        }
        if let tail = noisyChunker.finish(),
           let p = tail.withUnsafeBufferPointer({ bp in
               "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
           }) {
            defer { svFreeStr(p) }
            noisySegments.append(String(cString: p))
        }
        let noisyTranscript = VoiceTextNormalizer.normalize(VoiceAudioChunker.joinSegments(noisySegments))
        XCTAssertTrue(noisyTranscript.contains("公司开会"), "3.5 秒前导背景白噪下的轻声语音应成功保留并识别，实际：\(noisyTranscript)")

        // 纯静音与 1 秒白噪直接送入 C shim：必须成功返回非空指针且内容为空串（区分原生错误 nullptr 与无语音空串，且不吐出 `그.`）
        let pureSilence = [Int16](repeating: 0, count: 16_000 * 2)
        let silPtr = try XCTUnwrap(
            pureSilence.withUnsafeBufferPointer { bp in
                "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
            },
            "纯静音应正常返回空字符串而非原生错误空指针"
        )
        defer { svFreeStr(silPtr) }
        XCTAssertEqual(String(cString: silPtr), "", "纯静音不应产出韩文幻觉字符")

        var wnState: UInt32 = 0x12345678
        let shortWhite: [Int16] = (0..<16_000).map { _ in
            wnState = wnState &* 1664525 &+ 1013904223
            return Int16(Int32((wnState >> 16) & 0xFF) - 128)
        }
        let wnPtr = try XCTUnwrap(
            shortWhite.withUnsafeBufferPointer { bp in
                "auto".withCString { svTranscribe(handle, bp.baseAddress!, Int32(bp.count), $0, 4) }
            },
            "1 秒白噪应正常返回空字符串而非原生错误空指针"
        )
        defer { svFreeStr(wnPtr) }
        XCTAssertEqual(String(cString: wnPtr), "", "1 秒白噪（含 <|yue|>/<|ko|> + <|EMO_UNKNOWN|>）不应产出孤立韩文幻觉")
    }
}
