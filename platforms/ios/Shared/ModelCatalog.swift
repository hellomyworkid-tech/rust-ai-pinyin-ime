import Foundation

/// 可下载的本地模型。App 下载到 AppGroup.modelsDirectory，键盘用 mmap 只读加载。
struct LocalModel: Identifiable, Equatable {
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
    /// 可选的语音整理 LoRA 适配器文件名（GGUF；存在时仅在语音整理期间临时挂载，不影响打分）
    var voicePolishLoraFileName: String? = nil

    /// 加载前要求的最小剩余可用内存（MiB）：真机 Jetsam 日志实测峰值比稳态高约 20–25 MiB，
    /// 必须预留至少 25 MiB 瞬时余量（Qwen2.5 ≥ 95 MiB、Qwen3 ≥ 118 MiB），避免刚呼出键盘加载模型瞬间触碰内存红线被系统切回自带输入法
    var minimumAvailableMiB: Int { max(95, residentMiB + 25) }

    var localURL: URL? { AppGroup.modelsDirectory?.appendingPathComponent(fileName) }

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

    var isDownloaded: Bool {
        guard let url = localURL,
              let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value else {
            return false
        }
        return size == bytes
    }
}

enum ModelCatalog {
    /// 默认推荐 Qwen2.5-0.5B。两个模型在手机上（iPhone 16 Pro Max，iOS 27.2，2026-11-11）准确率相当：
    /// 第一次见到的 389 条中文用例 373 对 Qwen3 的 377，习惯词测试 58 对 54（共 63），
    /// 教会的词换个上文仍在首位 29/37 对 25/34、反过来 33/37 对 30/34（只算经过改选的组，Mac 上测），
    /// 会话模拟只差 1–2 条；等 AI 的时间也相当（短上文中位约 60–130 ms，长上文约 290 ms）。
    /// 差别在内存：键盘总内存 67 MB 对 93 MB（上限 177 MB，11-12 重测）。多出的 26 MB 基本就是 KV 缓存
    /// （上下文 256 个 token，每个 token 12 KiB 对 112 KiB），Qwen2.5 留给键盘的余量更大。
    /// Qwen3 的文件小 95 MB。
    static let all: [LocalModel] = [
        LocalModel(
            id: "qwen2.5-0.5b-q4km",
            title: "通义千问 2.5 · 0.5B",
            fileName: "qwen2.5-0.5b-instruct-q4_k_m.gguf",
            downloadURL: URL(string: "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf")!,
            bytes: 491_400_032,
            residentMiB: 67,
            note: "推荐。键盘内存占用最小",
            // Hugging Face 公布的文件哈希（x-linked-etag），与本机下载的文件一致（2026-11-11 核对）
            sha256: "74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db",
            voicePolishLoraFileName: "qwen2.5-0.5b-voice-polish-lora.gguf"
        ),
        LocalModel(
            id: "qwen3-0.6b-q4km",
            title: "通义千问 3 · 0.6B",
            fileName: "Qwen3-0.6B-Q4_K_M.gguf",
            downloadURL: URL(string: "https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/resolve/main/Qwen3-0.6B-Q4_K_M.gguf")!,
            bytes: 396_705_472,
            residentMiB: 93,
            note: "文件更小，准确率相当，但键盘内存多约 25 MB",
            sha256: "ac2d97712095a558e31573f62f466a3f9d93990898b0ec79d7c974c1780d524a"
        ),
    ]

    static func find(_ id: String?) -> LocalModel? { all.first { $0.id == id } }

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

/// 星语式进程内 Nova 整句生成模型（逐字 beam，不依赖 llama-server）。
///
/// 与 `LocalModel`（Qwen 整句重排）互斥：两者都是本地 GGUF backend，iOS 内存放不下两个，
/// Rust 层 `ime_engine_load_nova` / `ime_engine_load_llm` 已保证互斥卸载。
///
/// 自签 / 无 App Group 键盘共享权限时，模型和 charmap 直接内置进键盘 bundle：
/// `bundleURL` 会在「当前进程 → 同 App 的 `PlugIns/*.appex` → 上层 `.app`」里找，
/// 不依赖 App Group（见 `resolvedModelURL`），App 设置页因此也能正确判断「已内置」。
struct NovaModel {
    let id: String
    let title: String
    let modelFileName: String
    let charmapFileName: String
    /// 权重只读 mmap 不计入 phys_footprint，这里只作界面说明：Lite 66 MB，12 层 v1 约 112 MB。
    let residentMiB: Int
    /// 加载前要求的最小剩余可用内存（MiB）。tree_lm 后端一次性分配的是前缀树 KV 缓存
    /// （`2 * 层数 * kv_dim * cap * 2B`）、掩码矩阵和计算缓冲；权重只读 mmap 不计入 phys_footprint。
    let minimumAvailableMiB: Int
    let note: String

    /// 可能装着内置资源的 bundle：当前进程 → 同 App 里的键盘扩展 → 上层 App。
    ///
    /// Nova 的 gguf 只打进 `AIPinyinKeyboard.appex`（`project.yml` 的 AIPinyinKeyboard sources），
    /// 所以「App 设置页」和「键盘扩展」两个进程里 `Bundle.main` 都只看到自己那一份：
    /// 设置页看 App 的 Resource（没有 gguf，于是永远显示「未内置」并把模型行置灰），
    /// 键盘扩展看 appex 的 Resource（有）。按目录把兄弟 bundle 都找一遍，两个进程才都判断得对。
    /// 做法与 `AuxBridgeLoader.loadFrameworkIfNeeded` 的多路径探测一致。
    private static let searchableBundles: [Bundle] = {
        var bundles: [Bundle] = [Bundle.main]
        let mainURL = Bundle.main.bundleURL
        // App 进程：.app/PlugIns/*.appex；扩展进程：.appex，其容器 .app 在上两层，
        // 扩展自己的 PlugIns 不存在（列目录失败即跳过）
        let roots = [
            Bundle.main.builtInPlugInsURL,
            mainURL.appendingPathComponent("PlugIns", isDirectory: true),
            mainURL.deletingLastPathComponent().deletingLastPathComponent()
                .appendingPathComponent("PlugIns", isDirectory: true),
        ].compactMap { $0 }
        for root in roots {
            guard let items = try? FileManager.default.contentsOfDirectory(
                at: root, includingPropertiesForKeys: nil) else { continue }
            for item in items where item.pathExtension == "appex" {
                guard let bundle = Bundle(url: item),
                      !bundles.contains(where: { $0.bundleURL == bundle.bundleURL }) else { continue }
                bundles.append(bundle)
            }
        }
        return bundles
    }()

    /// 内置资源的 URL：按 `searchableBundles` 顺序找，只认真的在磁盘上的文件。
    func bundleURL(for fileName: String) -> URL? {
        let fm = FileManager.default
        for bundle in Self.searchableBundles {
            if let url = bundle.url(forResource: fileName, withExtension: nil),
               fm.fileExists(atPath: url.path) {
                return url
            }
            if let resources = bundle.resourceURL {
                let direct = resources.appendingPathComponent(fileName)
                if fm.fileExists(atPath: direct.path) { return direct }
            }
        }
        return nil
    }

    /// 优先用内置文件（键盘 bundle / 上层的 App bundle）；没有则从 App Group 下载目录取（有共享权限时）。
    func resolvedModelURL() -> URL? {
        bundleURL(for: modelFileName) ?? existingInGroup(groupFileURL(for: modelFileName))
    }

    func resolvedCharmapURL() -> URL? {
        bundleURL(for: charmapFileName) ?? existingInGroup(groupFileURL(for: charmapFileName))
    }

    private func existingInGroup(_ url: URL?) -> URL? {
        guard let url, FileManager.default.fileExists(atPath: url.path) else { return nil }
        return url
    }

    private func groupFileURL(for fileName: String) -> URL? {
        AppGroup.modelsDirectory?.appendingPathComponent(fileName)
    }

    var isReady: Bool {
        guard let model = resolvedModelURL(), let charmap = resolvedCharmapURL() else { return false }
        return FileManager.default.fileExists(atPath: model.path)
            && FileManager.default.fileExists(atPath: charmap.path)
    }

    static let lite = NovaModel(
        id: "nova-1-lite",
        title: "星语 · Nova Lite",
        modelFileName: "nova-1-lite.gguf",
        charmapFileName: "nova-gpt2-v1-charmap.tsv",
        residentMiB: 66,
        minimumAvailableMiB: 20,
        note: "6 层 GPT-2，逐字 beam，整句准确率高于 Qwen，66 MB，可内置进键盘 bundle"
    )

    /// 键盘状态栏等窄位置用的短名
    var shortTitle: String {
        self.id == NovaModel.gpt2V1.id ? "星语 Nova-1（12 层）" : "星语 Nova Lite"
    }

    /// 快捷设置磁贴（一行字）用的更短名字
    var tileTitle: String {
        self.id == NovaModel.gpt2V1.id ? "Nova-1 12层" : "Nova Lite"
    }

    /// 空格键左上角角标用的最短名（对应本地模型 Qwen）
    var badgeShortName: String {
        self.id == NovaModel.gpt2V1.id ? "GPT-2" : "Lite"
    }

    /// 快捷设置模式磁贴用的名字（一行字放得下）
    var modeTileTitle: String {
        self.id == NovaModel.gpt2V1.id ? "Nova GPT-2" : "GPT-2 Lite"
    }

    /// 星语 v1 原始 `gpt2.gguf`：12 层 GPT-2（Q8_0）。
    static let gpt2V1 = NovaModel(
        id: "nova-1-gpt2",
        title: "星语 · Nova-1 GPT-2（12 层）",
        modelFileName: "nova-1-gpt2.gguf",
        charmapFileName: "nova-gpt2-v1-charmap.tsv",
        residentMiB: 112,
        minimumAvailableMiB: 32,
        note: "12 层 GPT-2（完整 156 张量，tree_lm 前缀树），更占内存、更慢，仅用于真机对比测试；需构建时内置 nova-1-gpt2.gguf"
    )

    static let all: [NovaModel] = [lite, gpt2V1]

    static func find(_ id: String?) -> NovaModel? {
        all.first { $0.id == id }
    }

    /// 设置里选中的模型。没选、或选中的模型文件没随包内置时回退 Lite
    static func resolved(preferenceID: String?) -> NovaModel {
        guard let preferred = find(preferenceID), preferred.isReady else { return lite }
        return preferred
    }

    /// Nova 模式按顺序尝试加载的模型链：选中的模型 → 回退用的 Lite。
    static func loadChain(preferenceID: String?) -> [NovaModel] {
        let preferred = resolved(preferenceID: preferenceID)
        guard preferred.id != lite.id else { return [lite] }
        return lite.isReady ? [preferred, lite] : [preferred]
    }
}
