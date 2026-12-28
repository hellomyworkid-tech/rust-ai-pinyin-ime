import Foundation

/// WebDAV 同步配置（网址、账号、密码、要同步的数据类型、上次同步结果）。
///
/// 主存是 App Group 里的 `sync_config.json`（App 与键盘共用），键盘没有完全访问写不进去时
/// 退回键盘自己的容器（`Self.fallbackURL`），读的时候两份取较新的一份 ——
/// 与 `IMESettings` / `PhraseStore` 的覆盖文件规则一致。
struct SyncConfig: Codable, Equatable {
    var url: String = ""
    var username: String = ""
    var password: String = ""
    /// 同步加密口令：只在两端本机保存，不上传 WebDAV；两端必须一致才能解密。
    var encryptionPassphrase: String = ""
    var syncSettings: Bool = true
    var syncPhrases: Bool = true
    var syncClipboard: Bool = true
    var syncUserWords: Bool = true
    /// 自动同步：键盘显示期间后台静默同步（数据变化后延迟触发，并按间隔检查远端）
    var autoSync: Bool = true
    /// 上次成功同步的时间（Unix 秒）
    var lastSyncAt: Double = 0
    /// 上次同步结果 / 失败原因
    var lastResult: String = ""

    init() {}

    /// 逐字段容错解码：旧文件缺字段或类型不对只回退那一项
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = SyncConfig()
        url = (try? c.decode(String.self, forKey: .url)) ?? d.url
        username = (try? c.decode(String.self, forKey: .username)) ?? d.username
        password = (try? c.decode(String.self, forKey: .password)) ?? d.password
        encryptionPassphrase = (try? c.decode(String.self, forKey: .encryptionPassphrase)) ?? d.encryptionPassphrase
        syncSettings = (try? c.decode(Bool.self, forKey: .syncSettings)) ?? d.syncSettings
        syncPhrases = (try? c.decode(Bool.self, forKey: .syncPhrases)) ?? d.syncPhrases
        syncClipboard = (try? c.decode(Bool.self, forKey: .syncClipboard)) ?? d.syncClipboard
        syncUserWords = (try? c.decode(Bool.self, forKey: .syncUserWords)) ?? d.syncUserWords
        autoSync = (try? c.decode(Bool.self, forKey: .autoSync)) ?? d.autoSync
        lastSyncAt = (try? c.decode(Double.self, forKey: .lastSyncAt)) ?? d.lastSyncAt
        lastResult = (try? c.decode(String.self, forKey: .lastResult)) ?? d.lastResult
    }

    /// 去掉首尾空白和末尾斜杠后的地址
    var normalizedURL: String {
        var value = url.trimmingCharacters(in: .whitespacesAndNewlines)
        while value.hasSuffix("/") { value.removeLast() }
        return value
    }

    /// 必须是 https（避免 Basic 账号密码明文传输），且已设置同步加密口令。
    /// WebDAV 密码可以为空，由网盘决定是否接受。
    var isValid: Bool {
        let base = normalizedURL
        guard !base.isEmpty, !username.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              !encryptionPassphrase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              let parsed = URL(string: base), let scheme = parsed.scheme?.lowercased(),
              scheme == "https", parsed.host != nil else { return false }
        return true
    }

    var hasAnyCategorySelected: Bool {
        syncSettings || syncPhrases || syncClipboard || syncUserWords
    }

    // MARK: - 存取

    /// App Group 里的主配置文件
    private static var fallbackURL: URL? {
        AppGroup.localSupportDirectory.appendingPathComponent("AIPinyin/sync_config.json")
    }
    static var sharedURL: URL? { AppGroup.sharedDirectory?.appendingPathComponent("sync_config.json") }

    static func load() -> SyncConfig {
        let fm = FileManager.default
        let shared = sharedURL
        let fallback = Self.fallbackURL
        let hasShared = shared.map { fm.fileExists(atPath: $0.path) } ?? false
        let hasFallback = fallback.map { fm.fileExists(atPath: $0.path) } ?? false
        if hasShared, hasFallback, let s = shared, let f = fallback {
            let sDate = ((try? fm.attributesOfItem(atPath: s.path))?[.modificationDate] as? Date) ?? .distantPast
            let fDate = ((try? fm.attributesOfItem(atPath: f.path))?[.modificationDate] as? Date) ?? .distantPast
            return load(from: fDate > sDate ? f : s)
        }
        if hasShared, let s = shared { return load(from: s) }
        if hasFallback, let f = fallback { return load(from: f) }
        return SyncConfig()
    }

    static func load(from url: URL) -> SyncConfig {
        guard let data = try? Data(contentsOf: url),
              let config = try? JSONDecoder().decode(SyncConfig.self, from: data) else {
            return SyncConfig()
        }
        return config
    }

    /// 键盘侧保存：优先写 App Group，失败退回键盘自己的容器
    func save() {
        if let shared = Self.sharedURL, (try? save(to: shared)) != nil {
            if let fallback = Self.fallbackURL {
                try? FileManager.default.removeItem(at: fallback)
            }
            return
        }
        if let fallback = Self.fallbackURL {
            try? save(to: fallback)
        }
    }

    func save(to url: URL) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode(self).write(to: url, options: .atomic)
    }
}
