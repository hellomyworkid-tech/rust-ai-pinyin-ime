import Foundation

/// 可按需下载的本地离线语音识别模型（App 下载到 AppGroup.modelsDirectory，键盘用只读 mmap 加载）。
struct VoiceASRModel: Identifiable, Equatable {
    let id: String
    let title: String
    let subtitle: String
    let fileName: String
    let downloadURL: URL
    /// 文件字节数（用于下载进度与完整性校验）
    let bytes: Int64
    /// 键盘内单次推理（≤ 5.5 秒分段）包含键盘常驻在内的预估峰值内存（MiB，上限 177）
    let estimatedPeakMiB: Int
    /// 文件 SHA-256（十六进制小写），下载后校验通过再落盘给键盘
    let sha256: String?

    var localURL: URL? { AppGroup.modelsDirectory?.appendingPathComponent(fileName) }

    var isDownloaded: Bool {
        guard let url = localURL,
              let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value else {
            return false
        }
        return size == bytes
    }
}

enum VoiceASRModelCatalog {
    /// 阿里 FunAudioLLM SenseVoice-Small（Q4_K 量化，GGUF）：
    /// 60 条真人语音实测（WenetSpeech 网络/会议 + Common Voice 21 中文 + ASCEND 中英混说）MER 12.58%，
    /// 较 Apple SpeechTranscriber（16.53%）错误率再降约 24%，中英混说优势尤为显著；
    /// 配合只读 mmap（权重页不计 phys_footprint）与 ≤ 5.5 秒自动分段，推理峰值可稳控在 177 MiB 红线内。
    static let senseVoiceSmallQ4K = VoiceASRModel(
        id: "sensevoice-small-q4k",
        title: "SenseVoice-Small",
        subtitle: "离线中文与中英混说识别模型（Q4_K）",
        fileName: "sense-voice-small-q4_k.gguf",
        downloadURL: URL(string: "https://huggingface.co/lovemefan/sense-voice-gguf/resolve/main/sense-voice-small-q4_k.gguf")!,
        bytes: 182_278_688,
        estimatedPeakMiB: 115,
        sha256: "c8e7bf77acd860c5b83d2106da44aa7b985026ef4e7dbf5236c7f0f4001d9e9b"
    )

    static let all: [VoiceASRModel] = [senseVoiceSmallQ4K]

    static var defaultModel: VoiceASRModel { senseVoiceSmallQ4K }

    static func find(_ id: String?) -> VoiceASRModel? { all.first { $0.id == id } }
}
