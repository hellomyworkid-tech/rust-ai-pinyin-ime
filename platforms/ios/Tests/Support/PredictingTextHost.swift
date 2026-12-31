import Foundation

/// 按 2026-12-30 在模拟器里量到的样子做的宿主输入框：
/// - 键盘这边由系统替它记着光标前后的一小段：删、写、移光标马上反映在这一段里，不等宿主；
/// - 宿主过一会儿才真正照做。光标真的动了（或者看不见前面有什么时又删了一个）以后，它才把两边的文字重报一遍并通知键盘，
///   这期间键盘又交代的事，系统会接着算进去。已经在开头、光标左移不动时，它也通知；
/// - 看得见的删完以后它不会主动补，这时读到的是 nil；
/// - 网页通知两遍，先报旧的，再报新的；系统的输入框按 UTF-16 单位移光标，网页按字移；
/// - 网页给前面十来个词，系统的输入框给光标所在的一句和前面一两句；离开头近时，有的位置只给光标所在的那一句；
/// - 光标后都只给到这一句的末尾，在一段的末尾什么都不给。
final class PredictingTextHost: TextOutput {
    private enum Operation {
        case delete(isBlind: Bool)
        case insert(String)
        case move(Int)
    }

    /// 光标两边的文字（UTF-16 单位）
    private struct Sides {
        var before: [UInt16]
        var after: [UInt16]

        mutating func deleteLast() -> Int {
            guard let last = String(decoding: before, as: UTF16.self).last else { return 0 }
            let count = String(last).utf16.count
            before.removeLast(count)
            return count
        }

        mutating func move(by offset: Int, isWeb: Bool) {
            for _ in 0..<abs(offset) {
                if offset < 0 {
                    guard let last = String(decoding: before, as: UTF16.self).last else { return }
                    let count = isWeb ? String(last).utf16.count : 1
                    after.insert(contentsOf: before.suffix(count), at: 0)
                    before.removeLast(count)
                } else {
                    guard let first = String(decoding: after, as: UTF16.self).first else { return }
                    let count = isWeb ? String(first).utf16.count : 1
                    before += after.prefix(count)
                    after.removeFirst(count)
                }
            }
        }
    }

    /// 宿主那边的全文
    private var document: Sides
    /// 系统替键盘记着的那一段
    private var visible = Sides(before: [], after: [])
    /// 键盘交代过、还没有算进重报里的事
    private var sent: [(id: Int, operation: Operation)] = []
    private var lastID = 0
    private var events: [(due: TimeInterval, work: () -> Void)] = []
    private var hostFreeAt: TimeInterval = 0
    private var lastReportAt: TimeInterval = 0

    private(set) var time: TimeInterval = 1000
    private(set) var insertions: [String] = []
    private(set) var deletions = 0
    private(set) var moves = 0

    /// 宿主做一件事要多久，做完以后再过多久报给键盘
    var operationTime: TimeInterval = 0.002
    var reportTime: TimeInterval = 0.004
    /// 光标两边最多各给这么多单位
    var window: Int
    /// 光标前只给这一句和上一句（点过光标以后，系统的输入框是这样）
    var givesSentences = false {
        didSet { report(document, upTo: lastID) }
    }
    /// 离开头近时，这些位置（光标前有几个单位）只给光标所在的那一句
    var hidesEarlierSentences: (Int) -> Bool = { _ in false } {
        didSet { report(document, upTo: lastID) }
    }
    var isWeb = false
    var notifies = true
    /// 光标没有动也通知。量到的输入框都是这样
    var notifiesUnmoved = true
    /// 不理会移光标
    var ignoresMoves = false
    var givesContext = true
    /// 一下删掉一整个的词（比如 @某人）
    var tokens: [String] = []
    var selectedText: String?
    var onChange: (() -> Void)?

    init(_ text: String, before: String? = nil, window: Int = 30) {
        let head = before ?? text
        precondition(text.hasPrefix(head))
        document = Sides(before: Array(head.utf16), after: Array(text.utf16.dropFirst(head.utf16.count)))
        self.window = window
        report(document, upTo: 0)
    }

    var text: String { textBefore + textAfter }
    var textBefore: String { String(decoding: document.before, as: UTF16.self) }
    var textAfter: String { String(decoding: document.after, as: UTF16.self) }

    var documentContextBeforeInput: String? {
        givesContext && !visible.before.isEmpty ? String(decoding: visible.before, as: UTF16.self) : nil
    }

    var documentContextAfterInput: String? {
        givesContext && !visible.after.isEmpty ? String(decoding: visible.after, as: UTF16.self) : nil
    }

    func insertText(_ text: String) {
        insertions.append(text)
        send(.insert(text))
    }

    func deleteBackward() {
        deletions += 1
        guard selectedText == nil else {
            selectedText = nil
            return
        }
        send(.delete(isBlind: visible.before.isEmpty))
    }

    func adjustTextPosition(byCharacterOffset offset: Int) {
        moves += 1
        send(.move(offset))
    }

    func schedule(_ delay: TimeInterval, _ work: @escaping () -> Void) {
        events.append((time + delay, work))
    }

    /// 时间往前走，到点的事一件件做
    func advance(_ seconds: TimeInterval) {
        let end = time + seconds
        while let next = events.indices.min(by: { events[$0].due < events[$1].due }), events[next].due <= end {
            let event = events.remove(at: next)
            time = max(time, event.due)
            event.work()
        }
        time = end
    }

    /// 用户点了别处
    func tap(before text: String) {
        let whole = document.before + document.after
        let position = text.utf16.count
        document = Sides(before: Array(whole[..<position]), after: Array(whole[position...]))
        reportLater(document, upTo: lastID, in: reportTime)
    }

    /// 应用自己换掉了全部文字（比如消息发出去了）
    func replaceAll(with text: String) {
        document = Sides(before: Array(text.utf16), after: [])
        report(document, upTo: lastID)
        if notifies { onChange?() }
    }

    private func send(_ operation: Operation) {
        lastID += 1
        let id = lastID
        sent.append((id, operation))
        predict(operation)
        hostFreeAt = max(hostFreeAt, time) + operationTime
        schedule(hostFreeAt - time) { [unowned self] in self.perform(operation, id: id) }
    }

    private func predict(_ operation: Operation) {
        switch operation {
        case .delete: _ = visible.deleteLast()
        case .insert(let text): visible.before += Array(text.utf16)
        case .move(let offset): if !ignoresMoves { visible.move(by: offset, isWeb: isWeb) }
        }
    }

    private func report(_ sides: Sides, upTo id: Int) {
        var before = Array(sides.before.suffix(window))
        if isWeb, before.count < sides.before.count {
            // 网页按词给，不会从一个字中间切开
            var whole = "", rest = String(decoding: sides.before, as: UTF16.self)
            while let last = rest.popLast(), whole.utf16.count + String(last).utf16.count <= window { whole = String(last) + whole }
            before = Array(whole.utf16)
            // 正好从换行开始时，它后面会多出一个空格
            if before.first == 0x0A { before.insert(0x20, at: before.firstIndex { $0 != 0x0A } ?? before.count) }
        }
        if givesSentences {
            // 「。」紧跟着换行，算在同一句里
            let ends = before.indices.dropLast().filter { before[$0] == 0x0A || "。！？".utf16.contains(before[$0]) && before[$0 + 1] != 0x0A }
            if ends.count >= 2 {
                before.removeFirst(ends[ends.count - 2] + 1)
            } else if let last = ends.last, hidesEarlierSentences(sides.before.count) {
                before.removeFirst(last + 1)
            }
        }
        visible = Sides(before: before, after: Array(restOfSentence(after: sides).prefix(window)))
        sent.removeAll { $0.id <= id }
        for (_, operation) in sent { predict(operation) }
    }

    /// 光标后只给到这一句的末尾，连着后面的引号、空格；换行前就停
    private func restOfSentence(after sides: Sides) -> [UInt16] {
        let ends = "。！？".utf16, trailing = "。！？”’」）\" ".utf16
        func isEnd(_ i: Int) -> Bool {
            ends.contains(sides.after[i]) || sides.after[i] == 0x2E && (i + 1 == sides.after.count || sides.after[i + 1] == 0x20)
        }
        var i = 0
        let last = sides.before.last { !"”’」）\" ".utf16.contains($0) }
        let isAtEnd = last.map { ends.contains($0) || $0 == 0x2E && (sides.before.last == 0x20 || sides.after.first == 0x20) } ?? false
        if !(isAtEnd && sides.after.first.map(trailing.contains) == true) {
            while i < sides.after.count, sides.after[i] != 0x0A, !isEnd(i) { i += 1 }
        }
        while i < sides.after.count, trailing.contains(sides.after[i]) || sides.after[i] == 0x2E && isEnd(i) { i += 1 }
        return Array(sides.after.prefix(i))
    }

    /// 先做的先报，不会插队
    private func reportLater(_ sides: Sides, upTo id: Int, in delay: TimeInterval) {
        lastReportAt = max(lastReportAt, time + delay)
        schedule(lastReportAt - time) { [unowned self] in
            self.report(sides, upTo: id)
            if self.notifies { self.onChange?() }
        }
    }

    private func perform(_ operation: Operation, id: Int) {
        let old = document
        switch operation {
        case .insert(let text):
            document.before += Array(text.utf16)
        case .delete(let isBlind):
            if let token = tokens.first(where: textBefore.hasSuffix) {
                document.before.removeLast(token.utf16.count)
                reportLater(document, upTo: id, in: reportTime)
            } else if document.deleteLast() == 0 || isBlind {
                reportLater(document, upTo: id, in: reportTime)
            }
        case .move(let offset):
            guard !ignoresMoves else { return }
            document.move(by: offset, isWeb: isWeb)
            guard notifiesUnmoved || document.before != old.before else { return }
            if isWeb { reportLater(old, upTo: id, in: reportTime / 2) }
            reportLater(document, upTo: id, in: reportTime)
        }
    }
}
