import Foundation
import AVFAudio

@MainActor
class BufferedVoiceTranscriber: VoiceStreamingTranscribing {
    private let resampler: VoiceResampler
    private var pcm = Data()
    var emptyStatus: VoiceFinishStatus { .noValidText }
    private let recognize: (Data) async throws -> String
    init(recognize: @escaping (Data) async throws -> String) throws {
        guard let format = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000, channels: 1, interleaved: true) else {
            throw OnDeviceTranscriber.Failure.recognition("音频格式错误")
        }
        resampler = VoiceResampler(targetFormat: format)
        self.recognize = recognize
    }
    private func append(_ samples: [Int16]) {
        samples.withUnsafeBytes { pcm.append(contentsOf: $0) }
    }
    func appendPCM16(_ data: Data, sampleRate: Double) {
        guard sampleRate.isFinite, sampleRate >= 8000 else { return }
        append(resampler.resampleTo16kPCM16(data, sampleRate: sampleRate))
    }
    func flushForPause() {
        append(resampler.flushConverter())
        resampler.reset()
    }
    func cancel() async { pcm.removeAll() }
    func finishWithOutcome() async -> (transcript: String, status: VoiceFinishStatus, diagnostics: String) {
        flushForPause()
        defer { pcm.removeAll() }
        guard !pcm.isEmpty else { return ("", .noAudioCaptured, "empty") }
        do {
            try Task.checkCancellation()
            let text = try await recognize(pcm)
            return (text, text.isEmpty ? emptyStatus : .ok, "batch")
        } catch { return ("", .nativeRecognitionFailed, "batch failed") }
    }
}

@MainActor
final class CloudTranscriber: BufferedVoiceTranscriber {
    init(api: VoiceAPI) throws {
        try super.init { try await api.transcribe($0) }
    }
}
