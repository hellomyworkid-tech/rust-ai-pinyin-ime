import Foundation

/// 删除键删掉了什么。一次操作（连着点几下、按住、滑动、清空）记一条，恢复时从最近的一条开始。
/// 只放在内存里：写了别的字、动了光标、换了输入框、收起键盘就清掉
struct DeletionHistory {
    /// 这一条是怎么删的。连着点的几下并成一条，其余一次按下一条
    enum Action {
        case tap, hold, slide, clear
    }

    enum Content: Equatable {
        /// 输入框里光标前的文字，按原来的先后排
        case text(String)
        /// 每删一次之前的拼音快照，早的在前
        case pinyin([String])
    }

    struct Entry: Equatable {
        fileprivate(set) var content: Content
        fileprivate(set) var action: Action
        /// 最后一次是哪次按下删的
        fileprivate(set) var touch: Int

        /// 删了几下
        var count: Int {
            switch content {
            case .text(let text): return text.count
            case .pinyin(let snapshots): return snapshots.count
            }
        }

        var isPinyin: Bool {
            if case .pinyin = content { return true }
            return false
        }
    }

    static let maxEntries = 12
    static let maxCharacters = 5000

    private(set) var entries: [Entry] = []
    private var touch = 0
    private var action = Action.tap

    /// 最近一次按下删掉的，近的在前。按住时可以先删完拼音再删文字，那就有两条
    var lastOperation: [Entry] {
        guard let last = entries.last else { return [] }
        return entries.reversed().prefix { $0.touch == last.touch }
    }

    /// 现在按着（或者刚抬起）的这一次删掉过东西，还没有全放回去
    var hasOwnEntry: Bool { entries.last?.touch == touch }

    // MARK: - 记

    /// 按下删除键
    mutating func begin() {
        touch += 1
        action = .tap
    }

    /// 这次按下变成了按住、滑动或清空
    mutating func become(_ newAction: Action) {
        action = newAction
        for index in entries.indices where entries[index].touch == touch { entries[index].action = newAction }
    }

    /// 又删掉了光标前的一段文字，它原来在这次已经删掉的那些前面
    mutating func add(text: String) {
        guard !text.isEmpty else { return }
        if let last = entries.last, last.touch == touch, case .text(let later) = last.content {
            entries[entries.count - 1].content = .text(text + later)
        } else {
            entries.append(Entry(content: .text(text), action: action, touch: touch))
        }
        trim()
    }

    /// 又要从拼音里删一次，snapshot 是删之前的样子
    mutating func add(snapshot: String) {
        if let last = entries.last, last.touch == touch, case .pinyin(let snapshots) = last.content {
            entries[entries.count - 1].content = .pinyin(snapshots + [snapshot])
        } else {
            entries.append(Entry(content: .pinyin([snapshot]), action: action, touch: touch))
        }
        trim()
    }

    /// 手指抬起。只是点了一下的，和上一次点的并成一条
    mutating func end() {
        guard entries.count >= 2, let last = entries.last, last.touch == touch, last.action == .tap else { return }
        let previous = entries[entries.count - 2]
        guard previous.action == .tap else { return }
        switch (previous.content, last.content) {
        case (.text(let later), .text(let earlier)):
            entries[entries.count - 2].content = .text(earlier + later)
        case (.pinyin(let earlier), .pinyin(let later)):
            entries[entries.count - 2].content = .pinyin(earlier + later)
        default:
            return
        }
        entries[entries.count - 2].touch = touch
        entries.removeLast()
    }

    // MARK: - 取

    /// 按着删除键下滑时撤销哪几条，近的在前：这次按下删了不止一下，就撤销这次的；
    /// 只有按下时删的那一下，就连同上一次一起（那一下是下滑之前免不了的）。
    /// 正在打拼音时（onlyPinyin）不动输入框里的文字
    func undoable(onlyPinyin: Bool) -> [Entry] {
        var undone = lastOperation
        if hasOwnEntry, undone.count == 1, undone[0].count == 1 {
            var earlier = self
            earlier.entries.removeLast()
            undone += earlier.lastOperation
        }
        return onlyPinyin ? Array(undone.prefix(while: \.isPinyin)) : undone
    }

    mutating func removeLast(_ count: Int) {
        entries.removeLast(min(count, entries.count))
    }

    /// 这次按下删的文字，取回最近删的一个字
    mutating func takeText(joiningNewlines: Bool) -> String? {
        guard let last = entries.last, last.touch == touch, case .text(let text) = last.content,
              let piece = Self.firstPiece(of: text, joiningNewlines: joiningNewlines) else { return nil }
        let rest = String(text.dropFirst(piece.count))
        if rest.isEmpty { entries.removeLast() } else { entries[entries.count - 1].content = .text(rest) }
        return piece
    }

    /// 这次按下删的拼音，取回最近一次删之前的样子
    mutating func takeSnapshot() -> String? {
        guard let last = entries.last, last.touch == touch, case .pinyin(var snapshots) = last.content else { return nil }
        let snapshot = snapshots.removeLast()
        if snapshots.isEmpty { entries.removeLast() } else { entries[entries.count - 1].content = .pinyin(snapshots) }
        return snapshot
    }

    /// 单独写进一个换行，在聊天软件里等于按了「发送」。joiningNewlines 为真时换行总和旁边的字一起放，
    /// 旁边没有字就不放
    static func firstPiece(of text: String, joiningNewlines: Bool) -> String? {
        guard let first = text.first else { return nil }
        guard joiningNewlines else { return String(first) }
        let end = first.isNewline
            ? text.firstIndex { !$0.isNewline }.map { text.index(after: $0) }
            : text.index(after: text.startIndex)
        guard let end else { return nil }
        // 后面只剩换行了：一起放，不留到最后单独放
        return text[end...].allSatisfy(\.isNewline) ? text : String(text[..<end])
    }

    // MARK: - 清

    /// 又打了拼音：之前删掉的拼音放不回去了，输入框里的不受影响
    mutating func dropPinyin() {
        entries.removeAll(where: \.isPinyin)
    }

    mutating func dropText() {
        entries.removeAll { !$0.isPinyin }
    }

    mutating func removeAll() {
        entries.removeAll()
    }

    private mutating func trim() {
        var characters = entries.reduce(0) { $0 + ($1.isPinyin ? 0 : $1.count) }
        while entries.count > 1, entries.count > Self.maxEntries || characters > Self.maxCharacters {
            let removed = entries.removeFirst()
            if !removed.isPinyin { characters -= removed.count }
        }
    }
}
