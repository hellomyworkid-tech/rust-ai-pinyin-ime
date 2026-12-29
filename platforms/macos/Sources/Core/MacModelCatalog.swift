import Foundation

/// macOS 版进程内 llama.cpp 可下载本地模型目录。
struct MacLocalModel: Identifiable, Equatable {
    let id: String
    let title: String
    let fileName: String
    let downloadURL: URL
    let bytes: Int64
    let sha256: String
    let note: String

    func localURL(in directory: URL = AppPaths.shared.modelsDirectory) -> URL {
        directory.appendingPathComponent(fileName)
    }

    func isDownloaded(in directory: URL = AppPaths.shared.modelsDirectory) -> Bool {
        let url = localURL(in: directory)
        guard let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value else {
            return false
        }
        return size == bytes
    }
}

enum MacModelCatalog {
    static let defaultModelID = "qwen2.5-0.5b-q4km"

    static let all: [MacLocalModel] = [
        MacLocalModel(
            id: "qwen2.5-0.5b-q4km",
            title: "通义千问 2.5 · 0.5B (Q4_K_M)",
            fileName: "qwen2.5-0.5b-instruct-q4_k_m.gguf",
            downloadURL: URL(string: "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf")!,
            bytes: 491_400_032,
            sha256: "74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db",
            note: "推荐：进程内打分约 20–50ms，内存占用约 65 MB，准确率与延迟最均衡"
        ),
        MacLocalModel(
            id: "qwen3-0.6b-q4km",
            title: "通义千问 3 · 0.6B (Q4_K_M)",
            fileName: "Qwen3-0.6B-Q4_K_M.gguf",
            downloadURL: URL(string: "https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/resolve/main/Qwen3-0.6B-Q4_K_M.gguf")!,
            bytes: 396_705_472,
            sha256: "ac2d97712095a558e31573f62f466a3f9d93990898b0ec79d7c974c1780d524a",
            note: "体积更小（约 378 MB），中文同音消歧准确率相当"
        ),
    ]

    static func find(_ id: String?) -> MacLocalModel? {
        guard let id else { return nil }
        return all.first { $0.id == id }
    }
}
