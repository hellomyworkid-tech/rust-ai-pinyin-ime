import Foundation
import UIKit

/// 一条剪贴板记录
///
/// `pinned`（锁定）的语义只有一条：**「清空」清不掉它**。
/// 删除仍然可用（面板里要连点两次），所以锁定不等于永久，只是挡住批量清理。
struct ClipboardEntry: Codable, Equatable, Identifiable {
    let id: UUID
    var text: String
    var date: Date
    /// 锁定：不被「清空」清掉。默认 false
    var pinned: Bool
    /// 来自哪台设备（Windows / iOS）；本机新增为空，面板不显示本机标识
    var source: String?

    init(id: UUID = UUID(), text: String, date: Date = Date(), pinned: Bool = false,
         source: String? = nil) {
        self.id = id
        self.text = text
        self.date = date
        self.pinned = pinned
        self.source = source
    }

    /// 旧版本存的 JSON 没有 `pinned` 字段：缺了就是没锁定，不能让整份历史解码失败
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(UUID.self, forKey: .id)
        text = try c.decode(String.self, forKey: .text)
        date = try c.decode(Date.self, forKey: .date)
        pinned = try c.decodeIfPresent(Bool.self, forKey: .pinned) ?? false
        source = try c.decodeIfPresent(String.self, forKey: .source)
    }

    private enum CodingKeys: String, CodingKey {
        case id, text, date, pinned, source
    }
}

/// 剪贴板历史。
///
/// 存在**键盘自己的容器**里（`EngineFactory.clipboardURL`），不是 App Group：
/// 写 App Group 需要「允许完全访问」，而剪贴板恰恰是没开完全访问时也该能用的功能。
/// 代价是 App 看不到这份历史，也就没法在 App 里管理 —— 需求本来也只要求键盘里能看能删。
///
/// 系统剪贴板只能由用户动作触发读取（打开面板时读一次），iOS 会弹「允许粘贴」，
/// 这是系统强制的，绕不过去。读到的内容跟历史第一条相同就不重复记。
final class ClipboardStore {
    /// 最多留这么多条：再多键盘面板也翻不动，还会把 JSON 撑大
    static let maxEntries = 60
    /// 单条最长：一条几万字的文本既没法在键盘里看，也会让写盘变慢，直接截断
    static let maxTextLength = 4000

    /// 系统剪贴板的读取入口。抽出来是为了能测「同一个 changeCount 不重复读」这条规则。
    struct Pasteboard {
        var changeCount: () -> Int
        var readText: () -> String?

        static let system = Pasteboard(
            changeCount: { UIPasteboard.general.changeCount },
            readText: { UIPasteboard.general.string })
    }

    /// 读一次剪贴板的结果
    enum IngestResult: Equatable {
        /// 剪贴板自上次读取之后没变过 —— 压根没读（省掉一次「允许粘贴」弹窗）
        case unchanged
        /// 读到了新内容（可能因为和第一条重复而没进历史）
        case read
        /// 读了，但是空的（或者用户点了「不允许粘贴」）
        case empty
    }

    private let url: URL?
    private let pasteboard: Pasteboard
    private let defaults: UserDefaults
    private(set) var entries: [ClipboardEntry] = []

    /// 上一次读剪贴板时的 `changeCount` 存在这里。
    /// 它同时解决两件事：清空 / 删掉之后那条不会又被读回来；每次开面板不再弹一次「允许粘贴」
    private static let changeCountKey = "clipboard.ingestedChangeCount"

    init(
        url: URL? = EngineFactory.clipboardURL,
        pasteboard: Pasteboard = .system,
        defaults: UserDefaults = .standard
    ) {
        self.url = url
        self.pasteboard = pasteboard
        self.defaults = defaults
        entries = Self.load(from: url)
    }

    /// 把系统剪贴板并进历史。
    ///
    /// 只在 `changeCount` 变过时才真的去读：剪贴板没变的情况下，重复读既没意义
    /// （内容早就在历史里了），又会再弹一次「允许粘贴」。用户「清空」或删掉某一条之后，
    /// 剪贴板里的内容其实还在 —— 以前每次开面板都重新读，于是最后那一条又回来了。
    @discardableResult
    func ingestPasteboard() -> IngestResult {
        let count = pasteboard.changeCount()
        // 用 `object(forKey:)` 而不是 `integer(forKey:)`：从没读过时是 nil，而
        // `integer` 会把「没存过」和「存过 0」混成同一个值，剪贴板 changeCount 恰好为 0 时就不读了
        let stored = defaults.object(forKey: Self.changeCountKey) as? Int
        guard stored != count else { return .unchanged }
        defaults.set(count, forKey: Self.changeCountKey)
        guard let text = pasteboard.readText(), !text.isEmpty else { return .empty }
        add(text)
        return .read
    }

    private static func load(from url: URL?) -> [ClipboardEntry] {
        guard let url, let data = try? Data(contentsOf: url) else { return [] }
        guard let entries = try? JSONDecoder().decode([ClipboardEntry].self, from: data) else { return [] }
        return entries.filter { !$0.text.isEmpty }
    }

    private func persist() {
        guard let url else { return }
        do {
            try FileManager.default.createDirectory(
                at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(entries).write(to: url, options: .atomic)
        } catch {
            // 写盘失败不影响这一次使用：内存里的列表仍然可用，下次再写
        }
    }

    /// 把一段文字记进历史。返回是否有变化（没有变化时调用方可以跳过重画）。
    ///
    /// 相同内容只留一条：已经在历史里就提到最前面并更新时间，不再多存一份。
    /// **重新复制同一条不会把锁定弄丢** —— 用户锁住它就是因为内容重要，
    /// 再复制一遍反而解锁是最莫名其妙的行为。
    @discardableResult
    func add(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        let capped = trimmed.count > Self.maxTextLength
            ? String(trimmed.prefix(Self.maxTextLength))
            : trimmed
        if entries.first?.text == capped { return false }
        let wasPinned = entries.first { $0.text == capped }?.pinned ?? false
        entries.removeAll { $0.text == capped }
        entries.insert(ClipboardEntry(text: capped, pinned: wasPinned), at: 0)
        evictOverflow()
        persist()
        return true
    }

    /// 超过上限时挤掉最旧的记录，**跳过锁定项**。
    ///
    /// 锁定语义是「不被清空」，被条数上限挤掉本质上也是一次静默清空，所以一并保护。
    /// 兜底：万一锁定的条目本身就超过了上限，那就退化成「谁最旧挤谁」，
    /// 否则列表会无限增长。
    private func evictOverflow() {
        guard entries.count > Self.maxEntries else { return }
        var overflow = entries.count - Self.maxEntries
        // 从尾部（最旧）往前找可挤掉的
        var index = entries.count - 1
        while overflow > 0, index >= 0 {
            if !entries[index].pinned {
                entries.remove(at: index)
                overflow -= 1
            }
            index -= 1
        }
        // 全是锁定项：只能按最旧硬挤
        while overflow > 0, entries.count > Self.maxEntries {
            entries.removeLast()
            overflow -= 1
        }
    }

    @discardableResult
    func remove(id: UUID) -> Bool {
        let before = entries.count
        entries.removeAll { $0.id == id }
        guard entries.count != before else { return false }
        persist()
        return true
    }

    /// 切换一条的锁定状态。返回新的状态；这条已经不在了就返回 false。
    @discardableResult
    func togglePin(id: UUID) -> Bool {
        guard let index = entries.firstIndex(where: { $0.id == id }) else { return false }
        entries[index].pinned.toggle()
        persist()
        return entries[index].pinned
    }

    /// 清空：**只清没锁定的**。全被锁定时什么也不做，返回 false。
    @discardableResult
    func removeAll() -> Bool {
        let before = entries.count
        entries.removeAll { !$0.pinned }
        guard entries.count != before else { return false }
        persist()
        return true
    }

    /// 同步后整表替换（传入顺序即显示顺序，超出上限按规则挤出）并落盘
    func replaceEntries(_ newEntries: [ClipboardEntry]) {
        entries = newEntries.filter { !$0.text.isEmpty }
        evictOverflow()
        persist()
    }

    /// 这次「清空」会留下几条锁定项。面板拿它决定按钮文案
    var pinnedCount: Int { entries.filter(\.pinned).count }

    var isEmpty: Bool { entries.isEmpty }
}
