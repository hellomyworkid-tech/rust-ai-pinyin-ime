import Foundation

/// 一条常用语。
///
/// `alias` 是**隐私别名**：设置之后键盘里只显示别名，正文一个字节都不上屏，
/// 也不进无障碍标签（VoiceOver 会把正文读出来，那就白设了）。
struct Phrase: Codable, Identifiable, Equatable {
    var id: UUID
    var text: String
    /// 别名；为空或只有空白时按没设处理
    var alias: String?
    /// 系统导入项不得参与网盘同步。旧 JSON 缺省视为可同步。
    var localOnly: Bool?

    init(id: UUID = UUID(), text: String, alias: String? = nil) {
        self.id = id
        self.text = text
        self.alias = alias
    }

    /// 去掉首尾空白后的别名（空串视为没设）
    var trimmedAlias: String? {
        guard let alias else { return nil }
        let trimmed = alias.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    var hasAlias: Bool { trimmedAlias != nil }

    /// 键盘里显示什么：有别名只显示别名，没有才显示正文。
    ///
    /// 除它之外，键盘里任何地方（包括无障碍标签、插入预览）都不许读 `text` ——
    /// 别名存在的意义就是「别人看到屏幕也读不出正文」。
    var displayTitle: String { trimmedAlias ?? text }

    /// 去掉首尾空白后的正文（存盘前清洗，避免存进一堆空格）
    var trimmedText: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    var isValid: Bool { !trimmedText.isEmpty }
}

/// 常用语的读写。
///
/// 主存是 App Group 的 `phrases.json`：App 与键盘共用。
/// 但键盘在未开启「允许完全访问」时对 App Group **只读**（见 `AppGroup`），
/// 而键盘里也要能增删改，所以键盘写不进去时退回自己容器里的 `phrases_override.json`，
/// 读的时候两份取较新的一份 —— 和 `settings_override.json` 是同一套规则。
///
/// 已知代价：没开完全访问时键盘里的修改只存在键盘容器里，App 看不到（App 读不到扩展的容器）。
/// 开启完全访问后键盘直接写共享文件，两边就一致了。
enum PhraseStore {
    /// 最多存这么多条：键盘面板一屏放不下更多，也没有人真的会翻两百条常用语
    static let maxCount = 200

    static var url: URL? { AppGroup.sharedDirectory?.appendingPathComponent("phrases.json") }

    /// 键盘与 App 用同一份解析逻辑：坏文件当空表处理，不让一条坏 JSON 把整个功能弄崩
    static func load(from url: URL? = PhraseStore.url) -> [Phrase] {
        guard let url, let data = try? Data(contentsOf: url) else { return [] }
        guard let phrases = try? JSONDecoder().decode([Phrase].self, from: data) else { return [] }
        // 正文为空的记录（手工改坏了文件）直接滤掉，键盘里点了也没东西可上屏
        return phrases.filter(\.isValid)
    }

    static func save(_ phrases: [Phrase], to url: URL? = PhraseStore.url) throws {
        guard let url else { throw CocoaError(.fileNoSuchFile) }
        let cleaned = phrases
            .filter(\.isValid)
            .prefix(maxCount)
            .map { phrase in
                var cleaned = phrase
                cleaned.text = phrase.trimmedText
                cleaned.alias = phrase.trimmedAlias
                return cleaned
            }
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode(Array(cleaned)).write(to: url, options: .atomic)
    }

    // MARK: - 键盘侧

    /// 键盘读：App Group 与键盘自己的副本取较新的一份
    static func loadForKeyboard(overrideURL: URL?) -> [Phrase] {
        let appDate = modificationDate(url)
        let overrideDate = modificationDate(overrideURL)
        if let overrideDate, appDate == nil || overrideDate > appDate! {
            return load(from: overrideURL)
        }
        return load(from: url)
    }

    /// 键盘写：优先写 App Group（App 立刻能看到）；没开「允许完全访问」时写不进去，
    /// 退回键盘自己的容器。返回是否落盘成功（都失败时界面仍要更新，只是下次启动会丢）
    @discardableResult
    static func saveFromKeyboard(_ phrases: [Phrase], overrideURL: URL?) -> Bool {
        if (try? save(phrases, to: url)) != nil { return true }
        guard let overrideURL else { return false }
        return (try? save(phrases, to: overrideURL)) != nil
    }

    private static func modificationDate(_ url: URL?) -> Date? {
        guard let url else { return nil }
        return (try? url.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
    }
}
