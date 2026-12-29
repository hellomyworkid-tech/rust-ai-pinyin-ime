import Foundation

/// 空闲时滑动空格移光标：把「移几个字」换算成宿主接口要的偏移，保证光标只停在完整的字之间。
///
/// 宿主是异步的：移动以后要过十几毫秒才通知，光标两边的文字这时才更新，而滑动的下一步可能已经到了。
/// 所以不能每一步都现读宿主，而是：
/// - 一段滑动开始时读一次光标两边的文字，之后在这份快照里自己记光标位置。宿主按先后执行相对移动，
///   只要起点对、文字没变，每一步的终点就都在字的边界上，与通知何时到无关；
/// - 宿主的通知到了，拿它报的文字和「走过、还没确认的位置」对：对得上就是自己移动的回音，
///   按它对齐并补上窗口外新露出来的文字；对不上就以它报的为准重新开始；
/// - 偏移的单位因宿主而异：系统的输入框按 UTF-16 单位计，网页按整字计。先按单位发，
///   从第一次跨过表情的回音里认出是哪一种（按字数计的宿主这一次会多走，随即退回来）。
struct HostCursorTracker {
    /// 宿主报的光标两边的文字
    struct Context {
        let before: [UInt16]
        let after: [UInt16]

        init(before: String?, after: String?) {
            self.before = before.map { Array($0.utf16) } ?? []
            self.after = after.map { Array($0.utf16) } ?? []
        }

        var isEmpty: Bool { before.isEmpty && after.isEmpty }
    }

    /// 宿主把偏移当成什么
    private enum Counting {
        case unknown, units, characters
    }

    /// 过了这么久回音还没到，就去问宿主现在的位置（真机实测回音 10～20 毫秒）
    static let reportTimeout: TimeInterval = 0.3
    /// 等宿主回音的时间：走到已知文字的尽头时等它补充文字或回应试探；还认不出它怎么计数时等上一步的回音
    static let edgeWait: TimeInterval = 0.05
    /// 自己移动以后这么久之内，宿主报的光标停在字中间，就算是自己的偏移造成的（宿主卡住时回音会迟到）
    static let settleWindow: TimeInterval = 1

    private var snapshot: Snapshot?
    /// 宿主上次确认的位置，以及之后走过、还没确认的位置；最后一个是现在的光标
    private var trail: [Int] = []
    private var lastMoveAt: TimeInterval = -.infinity
    private var lastDirection = 0
    /// 正在往看不见的地方试探一个单位的方向。有回应之前不知道光标实际在哪
    private var probing: Int?
    /// 试探过、宿主没有动的方向：确实到头了，或者这个宿主给的文字不随光标变
    private var confirmedEdge: Int?
    /// 这个输入框的宿主怎么计数（从回音里认出来的）
    private var counting = Counting.unknown

    /// 键盘自己写了字、删了字：快照作废，下次滑动重读
    mutating func invalidate() {
        forget()
        lastDirection = 0
    }

    /// 移动 steps 个字，返回该交给宿主的偏移；0 表示这一步先不动（等宿主的回音）
    mutating func move(steps: Int, at time: TimeInterval, read: () -> Context) -> Int {
        guard steps != 0 else { return 0 }
        let direction = steps.signum()
        if snapshot == nil {
            load(read())
        } else if let probed = probing {
            guard time - lastMoveAt > Self.edgeWait else { return 0 }
            probing = nil
            let fresh = read()
            if align(with: fresh, reported: false) != nil {
                confirmedEdge = probed
            } else {
                load(fresh)
            }
        } else if time - lastMoveAt > Self.reportTimeout {
            // 回音早该到了，问宿主现在在哪。它卡住时报的还是走过的某个位置：接着走，后面的移动它迟早会执行；
            // 对不上就是别处动过，重读
            let fresh = read()
            if align(with: fresh, reported: false) == nil { load(fresh) }
        } else if counting == .unknown, time - lastMoveAt > Self.edgeWait, let rival = characterHypothesis() {
            // 等了这么久回音没来（有的宿主移动光标不通知）：自己读一次。读到的是按单位算的位置，就认它按单位计，
            // 之后不用再等
            let fresh = read()
            let sent = trail
            let rivalFits = rival.dropFirst().contains { snapshot?.match(fresh, at: $0) != nil }
            if let index = align(with: fresh, reported: false, exactOnly: true) {
                if !rival.dropFirst().contains(sent[index]) { noteUnits(sent: sent, rival: rival, upTo: index) }
            } else if !rivalFits, let index = align(with: fresh, reported: false) {
                noteUnits(sent: sent, rival: rival, upTo: index)
            }
        } else if let snapshot, let cursor = trail.last,
                  snapshot.isAtEdge(snapshot.advance(from: cursor, by: steps), toward: direction) {
            // 快照快用完了：宿主可能已经报过更远的文字
            _ = align(with: read(), reported: false)
        }
        // 宿主什么都不给，无从判断，按原来的步数移
        guard let snapshot, let start = trail.last else { return steps }

        let target = snapshot.advance(from: start, by: steps)
        if target != start {
            // 还认不出宿主怎么计数，而上一步按两种算法落点不同：等它的回音，免得叠在一起分不清
            if counting == .unknown, time - lastMoveAt <= Self.edgeWait, characterHypothesis() != nil { return 0 }
            confirmedEdge = nil
            lastMoveAt = time
            lastDirection = direction
            trail.append(target)
            return counting == .characters ? snapshot.characters(from: start, to: target) : target - start
        }

        // 已知文字到头了：多半是文首或文末，也可能是宿主只给了一段
        if confirmedEdge == direction {
            // 试探过，宿主没有动：真的到头了，或者它给的文字不随光标变。照原样交给它，和没有这套换算时一样
            lastMoveAt = time
            lastDirection = direction
            return steps
        }
        // 等前面的移动都有回音，再试探一个单位
        if trail.count > 1, time - lastMoveAt <= Self.edgeWait { return 0 }
        probing = direction
        lastMoveAt = time
        lastDirection = direction
        return direction
    }

    /// 宿主报告文字或光标变了。返回需要补的偏移（通常是 0）
    mutating func hostDidChange(at time: TimeInterval, read: () -> Context) -> Int {
        guard let snapshot else { return 0 }
        let fresh = read()
        // 回音早该到了：这多半是用户点了别处，或者宿主卡住、早先的移动现在才执行
        guard time - lastMoveAt <= Self.reportTimeout else { return settle(on: fresh, at: time) }

        // 文字重复（一串同样的表情）时，只看重叠的部分会对上好几个位置；两边的长度也吻合才能确定是哪一个。
        // 所以先认长度吻合的（按单位、按字数两种算法都试），再退而看重叠的部分
        let sent = trail
        let rival = characterHypothesis()
        let rivalFits = rival?.dropFirst().contains { snapshot.match(fresh, at: $0) != nil } ?? false
        if let index = align(with: fresh, reported: true, exactOnly: true) {
            if let rival, !rival.dropFirst().contains(sent[index]) { noteUnits(sent: sent, rival: rival, upTo: index) }
            return completeCharacter(at: time)
        }
        if let correction = adoptCharacterCounting(fresh, at: time, exactOnly: true) { return correction }
        if let index = align(with: fresh, reported: true) {
            if let rival, !rivalFits { noteUnits(sent: sent, rival: rival, upTo: index) }
            return completeCharacter(at: time)
        }
        if probing != nil {
            // 试探有了回应，现在看得见了
            load(fresh)
            return completeCharacter(at: time)
        }
        if let correction = adoptCharacterCounting(fresh, at: time) { return correction }
        return settle(on: fresh, at: time)
    }

    // MARK: - 内部

    private mutating func forget() {
        snapshot = nil
        trail = []
        probing = nil
        confirmedEdge = nil
    }

    private mutating func load(_ fresh: Context) {
        forget()
        guard !fresh.isEmpty else { return }
        snapshot = Snapshot(units: fresh.before + fresh.after, junction: fresh.before.count)
        trail = [fresh.before.count]
    }

    /// 宿主报的位置和走过的都对不上：别处改了文字或光标；开始滑动时有选中的文字（宿主不把它算在光标两边）；
    /// 或者宿主卡住，早先的移动这时才执行。都以它报的为准重新开始。
    /// 用户点出来的光标不会在字中间，所以刚移动过而光标停在字中间，就是自己的偏移造成的：顺着方向走完这个字
    private mutating func settle(on fresh: Context, at time: TimeInterval) -> Int {
        guard lastDirection != 0, time - lastMoveAt <= Self.settleWindow else {
            forget()
            return 0
        }
        load(fresh)
        return completeCharacter(at: time)
    }

    /// 发现光标停在字中间（移动时看不见的文字露出来了，或见 settle）：顺着原方向走完这个字。
    /// 按字数计的宿主不会把光标放在字中间，所以这也说明它按单位计（之前认成按字数计的话，是认错了）
    private mutating func completeCharacter(at time: TimeInterval) -> Int {
        guard trail.count == 1, lastDirection != 0,
              let snapshot, let cursor = trail.last, !snapshot.isBoundary(cursor) else { return 0 }
        if counting == .characters { counting = .units }
        let target = snapshot.advance(from: cursor, by: lastDirection)
        trail.append(target)
        lastMoveAt = time
        return target - cursor
    }

    /// 宿主报的是走过的哪个位置（trail 里的第几个）。对得上就以它为准重建快照，后面没确认的移动照旧接上
    /// reported：这是一次新的通知，而不是键盘主动去读
    /// exactOnly：只认两边长度也吻合的位置（这样的位置至多一个）
    private mutating func align(with fresh: Context, reported: Bool, exactOnly: Bool = false) -> Int? {
        guard let snapshot else { return nil }
        // 文字重复时可能对上好几个位置：先选两边长度也吻合的，再按先后选最早的
        func best(in indices: Range<Int>) -> Int? {
            var found: (index: Int, exactSides: Int)?
            for index in indices {
                guard let exactSides = snapshot.match(fresh, at: trail[index]),
                      exactSides > (found?.exactSides ?? -1), !exactOnly || exactSides == 2 else { continue }
                found = (index, exactSides)
            }
            return found?.index
        }
        // 光标动了才会通知：先当成还没确认的位置，都对不上才是第一个（已确认的）又报了一遍
        let index = reported ? best(in: 1..<trail.count) ?? best(in: 0..<1) : best(in: 0..<trail.count)
        guard var index else { return nil }
        // 走出去又走回来时，后面的位置和已确认的位置是同一个：宿主报的可能只是旧的上下文（网页每次移动先报一遍旧的），
        // 不能当成后面的移动都执行完了
        if trail[index] == trail[0] { index = 0 }
        rebase(on: fresh, positions: Array(trail[index...]))
        return index
    }

    /// positions[0] 就是 fresh 所在的位置
    private mutating func rebase(on fresh: Context, positions: [Int]) {
        guard let old = snapshot, let base = positions.first else { return }
        var units = fresh.before + fresh.after
        var shift = fresh.before.count - base
        if positions.contains(where: { $0 + shift < 0 || $0 + shift > units.count }) {
            // 宿主报的是较早的位置，窗口还没盖到现在的光标：两边留着原来知道的文字
            let left = old.units.prefix(max(0, -shift))
            let right = old.units.dropFirst(base + fresh.after.count)
            units = left + units + right
            shift += left.count
        }
        if units != old.units {
            snapshot = Snapshot(units: units, junction: base + shift)
        }
        trail = positions.map { $0 + shift }
    }

    /// 宿主若把偏移当成字数（网页就是这样：一次移 2 个单位会走过两个字），走过的位置会是哪些。
    /// 已经认出它按字数计，或者两种算法落点一样（没跨过表情）时返回 nil。
    /// 认成「按单位计」以后仍然算：宿主慢的时候几步的回音叠在一起，可能认错，之后的回音落在按字数算的位置上就改过来
    private func characterHypothesis() -> [Int]? {
        guard counting != .characters, let snapshot, trail.count > 1, let first = trail.first else { return nil }
        var actual = [first]
        for (from, to) in zip(trail, trail.dropFirst()) {
            actual.append(snapshot.advance(from: actual[actual.count - 1], by: to - from))
        }
        return actual == trail ? nil : actual
    }

    /// 回音落在按单位算的位置上，而按字数算到不了这里：这个宿主按单位计
    private mutating func noteUnits(sent: [Int], rival: [Int], upTo index: Int) {
        guard index > 0, (1...index).contains(where: { rival[$0] != sent[$0] }) else { return }
        counting = .units
    }

    /// 回音落在按字数算的位置上：改用字数，并把多走的退回来
    private mutating func adoptCharacterCounting(_ fresh: Context, at time: TimeInterval, exactOnly: Bool = false) -> Int? {
        guard let actual = characterHypothesis(), let snapshot, let intended = trail.last,
              let index = actual.indices.dropFirst().first(where: {
                  guard let exactSides = snapshot.match(fresh, at: actual[$0]) else { return false }
                  return !exactOnly || exactSides == 2
              }) else { return nil }
        counting = .characters
        lastMoveAt = time
        let correction = snapshot.characters(from: actual[actual.count - 1], to: intended)
        rebase(on: fresh, positions: Array(actual[index...]) + (correction == 0 ? [] : [intended]))
        return correction
    }
}

/// 一段连续的文字和其中每个完整的字（扩展字形簇）的边界，都按 UTF-16 单位计
private struct Snapshot {
    let units: [UInt16]
    private let boundaries: [Int]

    private static let replacement: UInt16 = 0xFFFD

    /// 窗口切开一个字时，剩下的半个会变成替换符：和原来的那半个算一样
    private static func same(_ a: UInt16, _ b: UInt16) -> Bool {
        a == b || (a == replacement && UTF16.isSurrogate(b)) || (b == replacement && UTF16.isSurrogate(a))
    }

    /// junction：宿主把文字分成前后两段的地方
    init(units: [UInt16], junction: Int) {
        self.units = units
        var readable = units
        // 光标已经在一个字的两个单位之间时，两段各剩半个，可能都变成了替换符：当成一个表情来分
        if junction > 0, junction < units.count,
           units[junction - 1] == Self.replacement, units[junction] == Self.replacement {
            readable[junction - 1] = 0xD83D
            readable[junction] = 0xDE00
        }
        var offset = 0
        var found = [0]
        for character in String(decoding: readable, as: UTF16.self) {
            offset += character.utf16.count
            found.append(offset)
        }
        boundaries = found
    }

    func isBoundary(_ position: Int) -> Bool { boundaries.contains(position) }

    /// 走 steps 个字，到头为止。起点在字中间时，第一步走到这个字的边上
    func advance(from position: Int, by steps: Int) -> Int {
        var position = position
        for _ in 0..<abs(steps) {
            let next = steps < 0 ? boundaries.last { $0 < position } : boundaries.first { $0 > position }
            guard let next else { break }
            position = next
        }
        return position
    }

    /// 两个边界之间隔几个字，往左为负
    func characters(from start: Int, to end: Int) -> Int {
        let count = boundaries.filter { $0 > min(start, end) && $0 <= max(start, end) }.count
        return end < start ? -count : count
    }

    func isAtEdge(_ position: Int, toward direction: Int) -> Bool {
        position == (direction < 0 ? 0 : units.count)
    }

    /// 宿主报的文字能不能是光标在 position 时的样子：两边重叠的部分要一致。
    /// 返回长度也吻合的边数，对不上返回 nil
    func match(_ context: HostCursorTracker.Context, at position: Int) -> Int? {
        let before = min(context.before.count, position)
        let after = min(context.after.count, units.count - position)
        guard before + after > 0,
              units[(position - before)..<position].elementsEqual(context.before.suffix(before), by: Self.same),
              units[position..<(position + after)].elementsEqual(context.after.prefix(after), by: Self.same)
        else { return nil }
        return (context.before.count == position ? 1 : 0)
            + (context.after.count == units.count - position ? 1 : 0)
    }
}
