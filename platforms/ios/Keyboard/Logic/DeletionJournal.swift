import Foundation

/// 删除撤销日志：记录「刚才删掉 / 清掉了什么」，供删除键右滑逐步还原、下滑整批撤销。
///
/// 只记能还原的动作：
/// - `.text`：从宿主输入框里删掉的一个字符。`deleteBackward()` 不告诉调用方删了什么，
///   只能在删之前从本地上文（或代理）里取最后一个字符记下来；
/// - `.key`：从拼音串里删掉的一个按键，还原时重新键入即可回到原来的组合；
/// - `.compositionStep`：一次退格前的完整组合快照。**双拼下必须用它**，见下面的说明；
/// - `.composition`：被一键清空的拼音组合快照（引擎 `compositionSnapshot()`），撤销时交回引擎恢复。
///
/// 为什么双拼不能靠 `.key`：`IMEView.preeditText` 是「已按音节加分隔」的**全拼显示串**
/// （敲 `wom` 显示 `wo'men`），不是按键串。删掉一个按键会让显示串少好几个字符，
/// 按字符差集反推就会记下 `m`/`e`/`n` 三个「按键」，右滑恢复时重新键入这三个键，
/// 按键串变成 `women` —— 双拼下这是一串完全不同的编码，候选自然全变，而且删到哪个位置、
/// 删了几步不同，错乱结果也不同（用户看到的就是「每次都不一样」）。
/// 记快照则与显示串无关：还原时把整串组合状态交回引擎，编码一个字节都不会错。
///
/// 从按下列删键到抬手算一个批次：右滑按字符逐个还原（`undoCharacters`），
/// 下滑撤销整批（`undoLastBurst`）。纯值类型，不依赖 UIKit，方便直接单测。
///
/// **右滑还原不跨批次。** 日志是个只进不出的滚动缓冲（最多 `maxEntries` 条），
/// 上一轮这里没有批次边界，右滑会从日志尾部一路往回弹 —— 于是「按一下删除键、
/// 什么都不删、直接往右滑」也会把**上一次甚至上上一次**删掉的字符捞回来，
/// 插到光标处。用户看到的就是「恢复了之前删除的 1~2 次的内容」。
/// 右滑的语义应该是「我这次删多了，往回带一点」，所以只在本批次内还原；
/// 想撤销上一次删除用下滑（`undoLastBurst` 本来就是干这个的）。
struct DeletionJournal {
    enum Entry: Equatable {
        /// 从宿主输入框删掉的一个字符
        case text(Character)
        /// 从拼音串里删掉的一个按键
        case key(Character)
        /// 一次退格前的完整组合快照（`engine.compositionSnapshot()`）
        case compositionStep(String)
        /// 被清空的拼音组合快照
        case composition(String)
    }

    /// 一次还原要做的事：三类目标各自独立，正常情况下只会有一类非空
    struct Restore: Equatable {
        /// 写回宿主输入框的文字（正序）
        var text: String
        /// 重新键入引擎的按键（正序）
        var keys: String
        /// 交回引擎恢复的拼音组合快照
        var composition: String?

        init(text: String = "", keys: String = "", composition: String? = nil) {
            self.text = text
            self.keys = keys
            self.composition = composition
        }

        var isEmpty: Bool { text.isEmpty && keys.isEmpty && composition == nil }
    }

    /// 最多记这么多条，超了从最旧的丢：长时间按住删除不会把内存吃满，也撤销不到很久以前去
    static let maxEntries = 400

    private struct Item: Equatable {
        let entry: Entry
        let burst: Int
    }

    private var items: [Item] = []
    /// 当前批次编号，`sealBurst()` 递增；同一编号的记录属于同一次删除手势
    private var burst = 0

    var isEmpty: Bool { items.isEmpty }
    var count: Int { items.count }

    mutating func record(_ entry: Entry) {
        items.append(Item(entry: entry, burst: burst))
        if items.count > Self.maxEntries {
            items.removeFirst(items.count - Self.maxEntries)
        }
    }

    /// 手势结束（抬手）：下一次记录归入新批次，下滑撤销只回退新批次
    mutating func sealBurst() {
        burst += 1
    }

    /// 还原最后 `count` 个字符：最后删的最先回来（记录顺序 = 删除顺序，所以按弹出顺序拼接即可）。
    /// 碰到 `.composition` 就停住——整批清空的快照没法拆开还原，留给下滑撤销。
    ///
    /// 一批里可能同时有文字和组合：弹出过程中收集到的最旧那条组合快照就是「这几步删除之前」的状态，
    /// 恢复它即可，不需要（也不能）按字符逐个反推。
    ///
    /// **只在本批次内还原**：日志尾部那条记录的批次号和当前批次不一致，说明上一次删除已经抬手
    /// 封批（`sealBurst`），本次按住删除键还没删过任何东西 —— 此时右滑不该动，
    /// 更不该去捞更早以前删掉的内容。
    mutating func undoCharacters(_ count: Int) -> Restore {
        guard count > 0, let current = items.last?.burst, current == burst else { return Restore() }
        var text = ""
        var keys = ""
        var composition: String?
        var popped = 0
        while popped < count, let item = items.last, item.burst == current {
            if case .composition = item.entry { break }
            items.removeLast()
            switch item.entry {
            case .text(let ch): text.append(ch)
            case .key(let ch): keys.append(ch)
            // 越往后弹越早，后弹的覆盖先弹的 —— 留下最旧那条
            case .compositionStep(let snapshot): composition = snapshot
            case .composition: break
            }
            popped += 1
        }
        return Restore(text: text, keys: keys, composition: composition)
    }

    /// 撤销最后一个批次（下滑）：本次手势里删掉 / 清空的全部还原
    mutating func undoLastBurst() -> Restore {
        guard let lastBurst = items.last?.burst else { return Restore() }
        var text = ""
        var keys = ""
        var composition: String?
        while let item = items.last, item.burst == lastBurst {
            items.removeLast()
            switch item.entry {
            case .text(let ch): text.append(ch)
            case .key(let ch): keys.append(ch)
            case .compositionStep(let snapshot): composition = snapshot
            case .composition(let snapshot): composition = snapshot
            }
        }
        return Restore(text: text, keys: keys, composition: composition)
    }

    mutating func removeAll() {
        items.removeAll()
        burst = 0
    }
}
