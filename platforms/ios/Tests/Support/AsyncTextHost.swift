import Foundation

/// 异步的宿主输入框：写入和移动要过 latency 才生效，生效之前读到的都是旧的上下文；移动生效后通知键盘
/// （和真机一样：键盘自己写字不通知）。光标可以停在表情中间，这时写字会把表情拆坏
final class AsyncTextHost: TextOutput {
    private enum Operation {
        case move(Int)
        case insert(String)
        case delete
    }

    private(set) var units: [UInt16]
    private(set) var cursor: Int
    /// 光标停过的位置（UTF-16 单位）
    private(set) var rests: [Int]
    private(set) var offsets: [Int] = []
    private(set) var time: TimeInterval = 1000
    var latency: TimeInterval = 0.012
    /// 光标两边各给这么多单位
    var window = 500
    var givesContext = true
    /// 网页那样按字数移动，而不是按 UTF-16 单位
    var countsCharacters = false
    /// 网页那样每次移动通知两遍：先一遍还是旧的上下文，再一遍才是新的
    var echoesOldContextFirst = false
    /// 光标动了也不通知键盘
    var notifies = true
    /// 不管光标在哪，光标前总是报这段文字，光标后不给（终端一类的自绘输入框）
    var constantContext: String?
    /// 选中的范围（UTF-16 单位）。选中的文字不算在光标两边；移动时先收成光标：
    /// selectionCollapsesToEnd 为真从选区末尾起算，否则从开头起算
    var selection: Range<Int>?
    var selectionCollapsesToEnd = true
    var onChange: (() -> Void)?
    private var queue: [(due: TimeInterval, operation: Operation)] = []

    init(_ text: String, cursor: Int? = nil) {
        units = Array(text.utf16)
        self.cursor = cursor ?? units.count
        rests = [self.cursor]
    }

    var text: String { String(decoding: units, as: UTF16.self) }

    var boundaries: Set<Int> {
        var offset = 0
        return Set(text.map { offset += $0.utf16.count; return offset } + [0])
    }

    var documentContextBeforeInput: String? {
        if let constantContext { return constantContext }
        let end = selection?.lowerBound ?? cursor
        guard givesContext, end > 0 else { return nil }
        return String(decoding: units[max(0, end - window)..<end], as: UTF16.self)
    }

    var documentContextAfterInput: String? {
        let start = selection?.upperBound ?? cursor
        guard constantContext == nil, givesContext, start < units.count else { return nil }
        return String(decoding: units[start..<min(units.count, start + window)], as: UTF16.self)
    }

    func insertText(_ text: String) { queue.append((time + latency, .insert(text))) }
    func deleteBackward() { queue.append((time + latency, .delete)) }
    func adjustTextPosition(byCharacterOffset offset: Int) {
        offsets.append(offset)
        queue.append((time + latency, .move(offset)))
    }

    func advance(_ seconds: TimeInterval) {
        let end = time + seconds
        while let next = queue.first, next.due <= end {
            queue.removeFirst()
            time = next.due
            perform(next.operation)
        }
        time = end
    }

    /// 用户点了别处
    func tap(at position: Int) {
        cursor = position
        selection = nil
        if notifies { onChange?() }
    }

    private func perform(_ operation: Operation) {
        switch operation {
        case .insert(let text):
            units.insert(contentsOf: Array(text.utf16), at: cursor)
            cursor += text.utf16.count
        case .delete:
            guard let start = boundaries.filter({ $0 < cursor }).max() else { return }
            units.removeSubrange(start..<cursor)
            cursor = start
        case .move(let offset):
            if echoesOldContextFirst, notifies { onChange?() }
            if let selection {
                cursor = selectionCollapsesToEnd ? selection.upperBound : selection.lowerBound
                self.selection = nil
            }
            var target = min(max(cursor + offset, 0), units.count)
            if countsCharacters {
                let stops = boundaries.sorted()
                let index = stops.firstIndex(of: cursor)! + offset
                target = stops[min(max(index, 0), stops.count - 1)]
            }
            guard target != cursor else { return }
            cursor = target
            rests.append(target)
            if notifies { onChange?() }
        }
    }
}
