import Foundation

/// 被打断、还没上屏的语音文字。只在内存里：不写盘、不进日志。
/// 切走应用或收起键盘后系统会换一个新的键盘控制器，输入框的标识也会换，所以放在进程里，
/// 用和「没打完的拼音」（PendingCompositionStore）同样的办法认回输入框：输入框类型一样、光标前的文字一样
@MainActor
final class HeldDictations {
    static let shared = HeldDictations()
    /// 刚留下一段，object 是它的编号（UUID）。识别在后台收完尾才留下的，那时键盘可能已经又出现了，得知道
    static let didHold = Notification.Name("HeldDictations.didHold")
    /// 和未完成拼音一致
    static let ttl: TimeInterval = 15 * 60
    static let maxEntries = 4
    /// 和未完成拼音一致
    nonisolated static let contextTailLimit = 16

    /// 开始说话时输入框的样子
    struct Anchor: Equatable {
        var documentID: UUID?
        var traits: FieldTraits
        /// 光标前最后 16 个字。语音上屏之前键盘不往输入框里写字，只有用户自己移动光标或改字才会变，那时要更新
        var contextTail: String

        init(documentID: UUID?, traits: FieldTraits, contextBefore: String?) {
            self.documentID = documentID
            self.traits = traits
            contextTail = String((contextBefore ?? "").suffix(HeldDictations.contextTailLimit))
        }

        /// 空输入框之间分不清，也算一样。所以认出来只用来给「恢复语音」按钮，恢复不恢复由用户点；
        /// 不能凭它删文字，也不能凭它把文字并进别的语音里
        func looksLike(_ current: Anchor) -> Bool {
            if let documentID, documentID == current.documentID { return true }
            guard traits == current.traits else { return false }
            return contextTail.isEmpty ? current.contextTail.isEmpty : current.contextTail.hasSuffix(contextTail)
        }

        /// 这段文字现在开在 current 这个位置时，该记在什么位置名下。标识和类型按现在的。
        /// 光标前的文字：现在仍以原来记下的那段结尾的，按原来的记（宿主只是又报了一遍，
        /// 或者这里只是看上去一样的另一个输入框，按原来的记回到原来的输入框才认得出来）；
        /// 不是了（用户移了光标、改了字、换了一种输入框）就按现在的记
        func carried(to current: Anchor) -> Anchor {
            var origin = self
            origin.documentID = nil
            guard origin.looksLike(current) else { return current }
            var kept = current
            kept.contextTail = contextTail
            return kept
        }
    }

    private struct Entry {
        let id: UUID
        var text: String
        var anchor: Anchor
        var savedAt: Date
    }

    /// 旧的在前，新的在后
    private var entries: [Entry] = []

    /// 不清理过期的，只看有没有
    var isEmpty: Bool { entries.isEmpty }

    /// 返回这一条的编号；没有文字就不记，返回 nil
    @discardableResult
    func hold(_ text: String, at anchor: Anchor, now: Date = Date()) -> UUID? {
        guard !text.isEmpty else { return nil }
        pruneExpired(now: now)
        // 看上去是同一个地方的也各记各的：可能其实是两个输入框
        let id = UUID()
        entries.append(Entry(id: id, text: text, anchor: anchor, savedAt: now))
        if entries.count > Self.maxEntries { entries.removeFirst(entries.count - Self.maxEntries) }
        // 下一拍再说：留下文字常常是在换输入框的半路上
        DispatchQueue.main.async { NotificationCenter.default.post(name: Self.didHold, object: id) }
        return id
    }

    /// 现在这个输入框认得出的那一条的编号，有几条时取最新的；没有返回 nil。
    /// declined：用户在这个输入框里已经表示过不要的那些
    func match(_ current: Anchor, excluding declined: Set<UUID> = [], now: Date = Date()) -> UUID? {
        matches(current, now: now).first { !declined.contains($0) }
    }

    /// 现在这个输入框认得出的全部，新的在前
    func matches(_ current: Anchor, now: Date = Date()) -> [UUID] {
        guard !entries.isEmpty else { return [] }
        pruneExpired(now: now)
        return entries.reversed().filter { $0.anchor.looksLike(current) }.map(\.id)
    }

    /// 取走这一条：文字，和它原来记在哪个位置名下
    func take(_ id: UUID, now: Date = Date()) -> (text: String, anchor: Anchor)? {
        pruneExpired(now: now)
        guard let index = entries.firstIndex(where: { $0.id == id }) else { return nil }
        let entry = entries.remove(at: index)
        return (entry.text, entry.anchor)
    }

    private func pruneExpired(now: Date) {
        entries.removeAll { now.timeIntervalSince($0.savedAt) > Self.ttl }
    }
}
