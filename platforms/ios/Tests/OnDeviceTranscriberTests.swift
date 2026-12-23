import AVFAudio
import Foundation
import Speech
import XCTest

@MainActor
final class OnDeviceTranscriberTests: XCTestCase {
    private func loadFixturePCM16(named name: String = "voice_zh_16k") throws -> [Int16] {
        let bundle = Bundle(for: type(of: self))
        let url = try XCTUnwrap(
            bundle.url(forResource: name, withExtension: "wav", subdirectory: "Fixtures")
                ?? bundle.url(forResource: name, withExtension: "wav"),
            "缺少测试音频 Fixtures/\(name).wav"
        )
        let file = try AVAudioFile(forReading: url)
        let targetFormat = try XCTUnwrap(
            AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: true)
        )
        let frameCount = AVAudioFrameCount(file.length)
        let readBuffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: frameCount))
        try file.read(into: readBuffer)

        if file.processingFormat == targetFormat, let ptr = readBuffer.int16ChannelData?[0] {
            return Array(UnsafeBufferPointer(start: ptr, count: Int(readBuffer.frameLength)))
        }

        let converter = try XCTUnwrap(AVAudioConverter(from: file.processingFormat, to: targetFormat))
        let outBuffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: frameCount + 32))
        var fed = false
        var err: NSError?
        let status = converter.convert(to: outBuffer, error: &err) { _, outStatus in
            if fed {
                outStatus.pointee = .endOfStream
                return nil
            }
            fed = true
            outStatus.pointee = .haveData
            return readBuffer
        }
        XCTAssertNotEqual(status, .error)
        let ptr = try XCTUnwrap(outBuffer.int16ChannelData?[0])
        return Array(UnsafeBufferPointer(start: ptr, count: Int(outBuffer.frameLength)))
    }

    private func prepareOrSkip(contextualStrings: [String] = []) async throws -> OnDeviceTranscriber {
        do {
            return try await OnDeviceTranscriber.prepare(
                localeIdentifier: "zh_CN",
                contextualStrings: contextualStrings,
                onTranscript: { _, _ in }
            )
        } catch OnDeviceTranscriber.Failure.unsupported {
            throw XCTSkip("当前运行环境不支持离线普通话语音识别")
        } catch OnDeviceTranscriber.Failure.modelNotInstalled {
            throw XCTSkip("当前运行环境尚未安装离线普通话语音模型")
        }
    }

    func testTranscribes16kHzPCMChunks() async throws {
        let samples = try loadFixturePCM16()
        let transcriber = try await prepareOrSkip()

        let bytes = samples.withUnsafeBytes { Data($0) }
        let chunkBytes = 3200
        var offset = 0
        while offset < bytes.count {
            let end = min(offset + chunkBytes, bytes.count)
            transcriber.appendPCM16(bytes.subdata(in: offset..<end), sampleRate: 16_000)
            offset = end
        }

        let raw = await transcriber.finish()
        let normalized = VoiceTextNormalizer.normalize(raw)
        XCTAssertTrue(normalized.contains("糊涂"), "识别结果应包含「糊涂」，实际：\(normalized)")
    }

    func testResamples48kHzPCMChunks() async throws {
        let samples16k = try loadFixturePCM16()
        var samples48k: [Int16] = []
        samples48k.reserveCapacity(samples16k.count * 3)
        for sample in samples16k {
            samples48k.append(sample)
            samples48k.append(sample)
            samples48k.append(sample)
        }

        let transcriber = try await prepareOrSkip()
        let bytes = samples48k.withUnsafeBytes { Data($0) }
        let chunkBytes = 9600
        var offset = 0
        while offset < bytes.count {
            let end = min(offset + chunkBytes, bytes.count)
            transcriber.appendPCM16(bytes.subdata(in: offset..<end), sampleRate: 48_000)
            offset = end
        }

        let raw = await transcriber.finish()
        let normalized = VoiceTextNormalizer.normalize(raw)
        XCTAssertTrue(normalized.contains("糊涂"), "48kHz 重采样识别结果应包含「糊涂」，实际：\(normalized)")
    }

    func testPrefersSpeechTranscriberWhenAvailable() async {
        guard SpeechTranscriber.isAvailable,
              await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: "zh_CN")) != nil else {
            return
        }
        let module = await OnDeviceTranscriber.makeModule(localeIdentifier: "zh_CN")
        XCTAssertTrue(module is SpeechTranscriber, "支持时应优先选择新一代 SpeechTranscriber，实际：\(String(describing: module))")
    }

    func testTranscribesPersonalNameUtteranceWithContextualStrings() async throws {
        let samples = try loadFixturePCM16(named: "voice_ctx_16k")
        let transcriber = try await prepareOrSkip(contextualStrings: ["王方"])

        let bytes = samples.withUnsafeBytes { Data($0) }
        let chunkBytes = 3200
        var offset = 0
        while offset < bytes.count {
            let end = min(offset + chunkBytes, bytes.count)
            transcriber.appendPCM16(bytes.subdata(in: offset..<end), sampleRate: 16_000)
            offset = end
        }

        let raw = await transcriber.finish()
        let normalized = VoiceTextNormalizer.normalize(raw)
        XCTAssertTrue(
            normalized.contains("王方") || normalized.contains("王芳"),
            "转写结果应准确识别同音人名「王方/王芳」（后续由 Rust 个人词库纠错），实际：\(normalized)"
        )
        XCTAssertTrue(
            normalized.contains("明天下午来公司"),
            "转写结果应包含后半句「明天下午来公司」，实际：\(normalized)"
        )
    }
}
