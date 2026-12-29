import Foundation

/// Stage protected 16 kHz audio for the app; never attempt to map 708 MB into the keyboard.
@MainActor
final class Qwen3ASRTranscriber: BufferedVoiceTranscriber {
    override var emptyStatus: VoiceFinishStatus { .stagedForQwen }
    init(directory: URL) throws {
        try super.init { pcm in
            guard QwenBundle.installed(directory) else { throw CocoaError(.fileNoSuchFile) }
            try pcm.write(to: QwenBundle.audio(directory), options: [.atomic, .completeFileProtection])
            return ""
        }
    }
}
