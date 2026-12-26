import Foundation

/// macOS 版 AI 拼音用户配置。逐字段容错解码，增减字段不破坏已有配置。
struct MacSettings: Codable, Equatable {
    enum AIMode: String, Codable, CaseIterable, Identifiable {
        case off
        case local
        case apple
        case remote

        var id: String { rawValue }

        var title: String {
            switch self {
            case .off: return "仅规则引擎（极速零耗电）"
            case .local: return "本地开源模型（进程内 llama.cpp）"
            case .apple: return "Apple 端侧智能（FoundationModels）"
            case .remote: return "Ollama / 云端大模型 API"
            }
        }
    }

    enum RemoteProvider: String, Codable, CaseIterable, Identifiable {
        case ollama
        case deepseek
        case openai
        case anthropic
        case gemini
        case custom

        var id: String { rawValue }

        var displayName: String {
            switch self {
            case .ollama: return "本机 Ollama / LM Studio"
            case .deepseek: return "DeepSeek"
            case .openai: return "OpenAI (ChatGPT)"
            case .anthropic: return "Anthropic (Claude)"
            case .gemini: return "Google (Gemini)"
            case .custom: return "自定义 OpenAI 兼容接口"
            }
        }

        var defaultBaseURL: String {
            switch self {
            case .ollama: return "http://127.0.0.1:11434/v1"
            case .deepseek: return "https://api.deepseek.com/v1"
            case .openai: return "https://api.openai.com/v1"
            case .anthropic: return "https://api.anthropic.com/v1"
            case .gemini: return "https://generativelanguage.googleapis.com/v1beta"
            case .custom: return "https://api.siliconflow.cn/v1"
            }
        }

        var defaultModel: String {
            switch self {
            case .ollama: return "qwen2.5:1.5b"
            case .deepseek: return "deepseek-chat"
            case .openai: return "gpt-4o-mini"
            case .anthropic: return "claude-3-5-haiku-latest"
            case .gemini: return "gemini-2.5-flash"
            case .custom: return "Qwen/Qwen2.5-7B-Instruct"
            }
        }

        var requiresAPIKey: Bool {
            self != .ollama
        }
    }

    struct RemoteProviderProfile: Codable, Equatable {
        var baseURL: String
        var apiKey: String
        var model: String

        static func defaultProfile(for provider: RemoteProvider) -> RemoteProviderProfile {
            RemoteProviderProfile(
                baseURL: provider.defaultBaseURL,
                apiKey: "",
                model: provider.defaultModel
            )
        }
    }

    struct RemoteAIConfig: Codable, Equatable {
        var provider: RemoteProvider = .ollama
        var profiles: [String: RemoteProviderProfile] = RemoteAIConfig.makeDefaultProfiles()
        var timeoutMs: Int = 2200

        static func makeDefaultProfiles() -> [String: RemoteProviderProfile] {
            var dict: [String: RemoteProviderProfile] = [:]
            for p in RemoteProvider.allCases {
                dict[p.rawValue] = .defaultProfile(for: p)
            }
            return dict
        }

        var activeProfile: RemoteProviderProfile {
            get { profiles[provider.rawValue] ?? .defaultProfile(for: provider) }
            set { profiles[provider.rawValue] = newValue }
        }

        init() {}

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            let d = RemoteAIConfig()
            provider = c.safeValue(.provider) ?? d.provider
            var merged = RemoteAIConfig.makeDefaultProfiles()
            if let decoded = c.safeValue(.profiles) as [String: RemoteProviderProfile]? {
                for (k, v) in decoded {
                    merged[k] = v
                }
            }
            profiles = merged
            timeoutMs = min(max(c.safeValue(.timeoutMs) ?? d.timeoutMs, 400), 8000)
        }
    }

    enum CandidateOrientation: String, Codable, CaseIterable, Identifiable {
        case horizontal
        case vertical

        var id: String { rawValue }
        var title: String { self == .horizontal ? "横排" : "竖排" }
    }

    enum ThemeMode: String, Codable, CaseIterable, Identifiable {
        case system
        case light
        case dark

        var id: String { rawValue }
        var title: String {
            switch self {
            case .system: return "跟随系统"
            case .light: return "浅色"
            case .dark: return "深色"
            }
        }
    }

    struct Appearance: Codable, Equatable {
        var orientation: CandidateOrientation = .horizontal
        var pageSize: Int = 6
        var fontSize: Double = 15.0
        var theme: ThemeMode = .system
        var showPinyinInPanel: Bool = true
        var showModeHUD: Bool = true

        init() {}

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            let d = Appearance()
            orientation = c.safeValue(.orientation) ?? d.orientation
            pageSize = min(max(c.safeValue(.pageSize) ?? d.pageSize, 5), 9)
            fontSize = min(max(c.safeValue(.fontSize) ?? d.fontSize, 12.0), 22.0)
            theme = c.safeValue(.theme) ?? d.theme
            showPinyinInPanel = c.safeValue(.showPinyinInPanel) ?? d.showPinyinInPanel
            showModeHUD = c.safeValue(.showModeHUD) ?? d.showModeHUD
        }
    }

    struct InputBehavior: Codable, Equatable {
        static let defaultAutoEnglishBundleIDs: [String] = [
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "dev.warp.Warp-Stable",
            "com.mitchellh.ghostty",
            "net.kovidgoyal.kitty",
            "com.github.wez.wezterm",
            "com.apple.Spotlight",
            "com.raycast.macos",
            "com.runningwithcrayons.Alfred",
        ]

        /// 双拼方案：引擎里方案的 id（`MacRustEngine.shuangpinSchemes`），空串是全拼
        var pinyinScheme: String = ""
        var shiftTogglesEnglish: Bool = true
        var smartPunctuation: Bool = true
        var commaPeriodPaging: Bool = false
        var minusEqualPaging: Bool = true
        var emojiCandidates: Bool = true
        var contextMemory: Bool = true
        var perAppEnglishMemory: Bool = true
        var autoEnglishBundleIDs: [String] = InputBehavior.defaultAutoEnglishBundleIDs

        init() {}

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            let d = InputBehavior()
            pinyinScheme = c.safeValue(.pinyinScheme) ?? d.pinyinScheme
            shiftTogglesEnglish = c.safeValue(.shiftTogglesEnglish) ?? d.shiftTogglesEnglish
            smartPunctuation = c.safeValue(.smartPunctuation) ?? d.smartPunctuation
            commaPeriodPaging = c.safeValue(.commaPeriodPaging) ?? d.commaPeriodPaging
            minusEqualPaging = c.safeValue(.minusEqualPaging) ?? d.minusEqualPaging
            emojiCandidates = c.safeValue(.emojiCandidates) ?? d.emojiCandidates
            contextMemory = c.safeValue(.contextMemory) ?? d.contextMemory
            perAppEnglishMemory = c.safeValue(.perAppEnglishMemory) ?? d.perAppEnglishMemory
            autoEnglishBundleIDs = c.safeValue(.autoEnglishBundleIDs) ?? d.autoEnglishBundleIDs
        }
    }

    struct Fuzzy: Codable, Equatable {
        var zZh: Bool = true
        var cCh: Bool = true
        var sSh: Bool = true
        var nL: Bool = false
        var fH: Bool = false
        var inIng: Bool = true
        var enEng: Bool = true
        var anAng: Bool = true
        var typoCorrection: Bool = true

        init() {}

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            let d = Fuzzy()
            zZh = c.safeValue(.zZh) ?? d.zZh
            cCh = c.safeValue(.cCh) ?? d.cCh
            sSh = c.safeValue(.sSh) ?? d.sSh
            nL = c.safeValue(.nL) ?? d.nL
            fH = c.safeValue(.fH) ?? d.fH
            inIng = c.safeValue(.inIng) ?? d.inIng
            enEng = c.safeValue(.enEng) ?? d.enEng
            anAng = c.safeValue(.anAng) ?? d.anAng
            typoCorrection = c.safeValue(.typoCorrection) ?? d.typoCorrection
        }
    }

    var aiMode: AIMode = .off
    var localModelID: String? = MacModelCatalog.defaultModelID
    var remoteAI: RemoteAIConfig = RemoteAIConfig()
    var appearance: Appearance = Appearance()
    var input: InputBehavior = InputBehavior()
    var fuzzy: Fuzzy = Fuzzy()
    /// 词库和本地模型从哪里下载
    var downloadSource: DownloadSource = .original

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = MacSettings()
        aiMode = c.safeValue(.aiMode) ?? d.aiMode
        localModelID = c.safeValue(.localModelID) ?? d.localModelID
        remoteAI = c.safeValue(.remoteAI) ?? d.remoteAI
        appearance = c.safeValue(.appearance) ?? d.appearance
        input = c.safeValue(.input) ?? d.input
        fuzzy = c.safeValue(.fuzzy) ?? d.fuzzy
        downloadSource = c.safeValue(.downloadSource) ?? d.downloadSource
    }

    static func load(from url: URL = AppPaths.shared.settingsURL) -> MacSettings {
        guard let data = try? Data(contentsOf: url),
              let settings = try? JSONDecoder().decode(MacSettings.self, from: data) else {
            return MacSettings()
        }
        return settings
    }

    func save(to url: URL = AppPaths.shared.settingsURL) throws {
        let fm = FileManager.default
        try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(self)
        try data.write(to: url, options: .atomic)
        // 配置中可能包含云端 API Key，限制仅当前用户可读可写 (0600)
        try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    }
}

private extension KeyedDecodingContainer {
    func safeValue<T: Decodable>(_ key: Key) -> T? {
        (try? decodeIfPresent(T.self, forKey: key)) ?? nil
    }
}

@MainActor
final class MacSettingsStore: ObservableObject {
    @Published var settings: MacSettings {
        didSet {
            guard settings != oldValue else { return }
            persist()
            onChange?(settings)
        }
    }

    var onChange: ((MacSettings) -> Void)?
    private let url: URL

    init(url: URL = AppPaths.shared.settingsURL) {
        self.url = url
        self.settings = MacSettings.load(from: url)
    }

    private func persist() {
        try? settings.save(to: url)
    }

    func reloadFromDiskIfNeeded() {
        let disk = MacSettings.load(from: url)
        if disk != settings {
            settings = disk
        }
    }
}
