import Foundation

/// 可下载的本地模型。App 下载到 AppGroup.modelsDirectory，键盘用 mmap 只读加载。
struct LocalModel: Identifiable, Equatable {
    /// 同一个模型以前发布的文件。已经下载的继续能用，这一版装好后才删
    struct EarlierFile: Equatable {
        let id: String
        let fileName: String
        let bytes: Int64
    }

    /// 和文件一一对应：换文件就换 id，旧的记进 earlierFiles。
    /// 设置里存的是它，读取时由 ModelCatalog.currentID 换成新的
    let id: String
    let title: String
    let fileName: String
    let downloadURL: URL
    /// 文件字节数（用于进度与校验）
    let bytes: Int64
    /// 键盘加载这个模型、打过分之后的总内存（MiB，含键盘本身；上限 177）。
    /// iPhone 16 Pro Max / iOS 27.2 上用 UITests/KeyboardMemoryTests 实测，见 README「真机评测」
    let residentMiB: Int
    let note: String
    /// 文件的 SHA-256（十六进制小写）。下载完先核对它再交给键盘；nil 表示不核对
    var sha256: String? = nil
    /// 从没加载到整理完一段语音，一共要用的内存（MiB）。Qwen3 的推理环境每个 token 占 112 KiB，Qwen2.5 只占 12 KiB
    var voicePolishMiB: Int = 76
    /// 可选的语音整理 LoRA 适配器文件名（GGUF；存在时仅在语音整理期间临时挂载，不影响打分）
    var voicePolishLoraFileName: String? = nil
    var earlierFiles: [EarlierFile] = []

    /// 加载前要求的最小剩余可用内存（MiB）：真机 Jetsam 日志实测峰值比稳态高约 20–25 MiB，
    /// 必须预留至少 25 MiB 瞬时余量（Qwen2.5 ≥ 95 MiB、Qwen3 ≥ 118 MiB），避免刚呼出键盘加载模型瞬间触碰内存红线被系统切回自带输入法
    var minimumAvailableMiB: Int { max(95, residentMiB + 25) }

    /// 这一版下载好后放在这里
    var installURL: URL? { AppGroup.modelsDirectory?.appendingPathComponent(fileName) }

    /// 键盘该用的文件：这一版装好了就用它，没有就用以前下载的旧版；都没有时是 installURL
    var localURL: URL? { installedURL() ?? installURL }

    /// 已经装好的文件，优先这一版。大小不对的不算
    func installedURL(in directory: URL? = AppGroup.modelsDirectory) -> URL? {
        guard let directory else { return nil }
        let current = directory.appendingPathComponent(fileName)
        return Self.fileSize(current) == bytes ? current : earlierURL(in: directory)
    }

    /// 以前下载、还留着的旧版
    func earlierURL(in directory: URL) -> URL? {
        earlierFiles.lazy
            .map { (directory.appendingPathComponent($0.fileName), $0.bytes) }
            .first { Self.fileSize($0.0) == $0.1 }?.0
    }

    private static func fileSize(_ url: URL) -> Int64? {
        (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value
    }

    /// 查找本模型对应的语音整理 LoRA 适配器文件（优先 App Group Models 目录，其次应用主包）
    var voicePolishLoraURL: URL? {
        guard let loraName = voicePolishLoraFileName else { return nil }
        let fm = FileManager.default
        if let appGroupURL = AppGroup.modelsDirectory?.appendingPathComponent(loraName),
           fm.fileExists(atPath: appGroupURL.path) {
            return appGroupURL
        }
        if let bundledURL = Bundle.main.url(forResource: loraName, withExtension: nil),
           fm.fileExists(atPath: bundledURL.path) {
            return bundledURL
        }
        return nil
    }

    /// 有能用的文件（这一版或旧版）
    var isDownloaded: Bool { installedURL() != nil }

    /// 这一版已经装好
    var isUpToDate: Bool { installURL.map { Self.fileSize($0) == bytes } ?? false }

    /// 现在用的是以前下载的旧版，这一版还没装
    func hasUpdate(in directory: URL?) -> Bool {
        installedURL(in: directory).map { $0.lastPathComponent != fileName } ?? false
    }
}

enum ModelCatalog {
    /// 默认推荐 Qwen2.5-0.5B。两个模型在手机上（iPhone 16 Pro Max，iOS 27.2，2026-11-11）准确率相当：
    /// 第一次见到的 389 条中文用例 373 对 Qwen3 的 377，习惯词测试 58 对 54（共 63），
    /// 教会的词换个上文仍在首位 29/37 对 25/34、反过来 33/37 对 30/34（只算经过改选的组，Mac 上测），
    /// 会话模拟只差 1–2 条。
    /// 差别在内存：键盘总内存 67 MB 对 93 MB（上限 177 MB，11-12 重测）。多出的 26 MB 基本就是 KV 缓存
    /// （上下文 256 个 token，每个 token 12 KiB 对 112 KiB），Qwen2.5 留给键盘的余量更大。
    ///
    /// Qwen2.5 的文件是用官方权重自己量化的（做法见 scripts/package-local-model.sh）。官方的 q4_k_m 因为层宽 896
    /// 不是 256 的倍数，一半以上的权重存成了手机上算得慢的 Q5_0。换成 Q8_0、Q4_0、Q4_K 混用后，文件小 117 MB，
    /// 打完最后一键等 AI 的时间中位从 258 ms 降到 153 ms，选词用的电少三分之一（iPhone 16 Pro Max，iOS 27.3，2026-12-23），
    /// 准确率不变（3,668 句没见过的 76.1% 对 76.0%）
    static let all: [LocalModel] = [
        LocalModel(
            id: "qwen2.5-0.5b-2026.12.23",
            title: "通义千问 2.5 · 0.5B",
            fileName: "qwen2.5-0.5b-instruct-ime-2026.12.23.gguf",
            downloadURL: URL(string: "https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime/releases/download/model-qwen2.5-0.5b-2026.12.23/qwen2.5-0.5b-instruct-ime-2026.12.23.gguf")!,
            bytes: 374_176_224,
            residentMiB: 67,
            note: "推荐。键盘内存占用最小",
            sha256: "310d270b952cb7a72fb1015d0185757a45a9b879410df6216668a0eeeb399c2e",
            voicePolishMiB: 36,
            voicePolishLoraFileName: "qwen2.5-0.5b-voice-polish-lora.gguf",
            // 1.4.0 及以前从 Hugging Face 下载的官方文件
            earlierFiles: [
                .init(id: "qwen2.5-0.5b-q4km", fileName: "qwen2.5-0.5b-instruct-q4_k_m.gguf", bytes: 491_400_032),
            ]
        ),
        LocalModel(
            id: "qwen3-0.6b-q4km",
            title: "通义千问 3 · 0.6B",
            fileName: "Qwen3-0.6B-Q4_K_M.gguf",
            downloadURL: URL(string: "https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/resolve/main/Qwen3-0.6B-Q4_K_M.gguf")!,
            bytes: 396_705_472,
            residentMiB: 93,
            note: "部分口语新句略强；语音整理无专用优化，键盘内存多约 25 MB",
            sha256: "ac2d97712095a558e31573f62f466a3f9d93990898b0ec79d7c974c1780d524a",
            voicePolishMiB: 76
        ),
    ]

    /// 旧文件的 id 也认
    static func find(_ id: String?) -> LocalModel? {
        all.first { model in model.id == id || model.earlierFiles.contains { $0.id == id } }
    }

    /// 设置里存着旧文件的 id 时换成现在的；目录里没有的原样返回
    static func currentID(_ id: String?) -> String? { find(id)?.id ?? id }

    /// 文件（这一版或旧版）属于哪个模型
    static func model(forFile fileName: String) -> LocalModel? {
        all.first { model in model.fileName == fileName || model.earlierFiles.contains { $0.fileName == fileName } }
    }

    /// 为本地语音整理挑选最合适的已下载模型：
    /// 1) 优先复用用户当前选中（且已下载）的模型，避免与选词模型来回切换；
    /// 2) 否则按目录顺序（Qwen2.5-0.5B 优先，KV 缓存最小）选择第一个已下载模型。
    static func bestVoicePolishModel(preferredID: String?) -> LocalModel? {
        if let preferred = find(preferredID), preferred.isDownloaded {
            return preferred
        }
        return all.first { $0.isDownloaded }
    }
}
