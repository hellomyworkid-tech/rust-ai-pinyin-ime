import AVFAudio
import Foundation

@MainActor
final class VoiceResampler {
    private static let targetSampleRate: Double = 16000
    private let targetFormat: AVAudioFormat
    private var converter: AVAudioConverter?
    private var converterInputRate: Double = 0
    init(targetFormat: AVAudioFormat) { self.targetFormat = targetFormat }
    func reset() { converter?.reset() }

    // MARK: - 16 kHz 重采样

    func resampleTo16kPCM16(_ data: Data, sampleRate: Double) -> [Int16] {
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

    func flushConverter() -> [Int16] {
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
