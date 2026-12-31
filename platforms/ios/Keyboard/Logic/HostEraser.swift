import Foundation

/// 删掉输入框里光标前的文字，并且记准删掉的是什么，好原样放回去。
///
/// 难处在于键盘只看得到光标前的一小段：自己打的字能看到几百个，点过光标以后只有一两句，网页里十几个字。
/// 2026-12-30 在模拟器的标准输入框和网页里量过：
/// - 这一段由系统替键盘记着，删一个马上少一个，写进去的马上接上，不用等宿主；
/// - 删到空了，宿主不会主动补前面的：要么再删一个（删掉的是什么就不知道了），要么光标动一下，它才重报一遍。
///   标准输入框删一个字要四五毫秒，做完前面交代的才报；网页快得多，每次先把旧的样子报一遍；
/// - 每个位置给多少字没有准：离开头近时，标准输入框常常只给光标所在的那一句，前面还有字也不给；
/// - 光标后只给到这一句的末尾，在一段的末尾什么都不给。所以左移跨过句号以后，光标后就只剩这个句号；
///   光标在句号后面时只给紧跟着的空格、右引号，离开句号以后才给后面的整句；
/// - 网页给的那一段正好从换行处截断时，换行后面会多出一个空格，文字里其实没有；全文本来就以换行开头的不会；
/// - 已经在最前面、左移不动时，宿主照样通知。
///
/// 所以只剩一个字时，先把光标左移一格，等宿主报来前面的文字，再移回原处，接着删。
/// 前面还有这个字，左移一定动得了，移回来也就一定回到原处；左移时、移回来以后都没有看到更多的字，就是到头了。
///
/// 宿主慢的时候，它报来的样子会夹着还没做完的事，看上去和自己记的对不上。这时先停下，等它安静了再下结论。
final class HostEraser {
    typealias Schedule = (TimeInterval, @escaping () -> Void) -> Void

    /// 删到哪里为止
    enum Reach {
        /// 只删看得见、记得下来的（清空）
        case seen
        /// 看不见前面有什么也接着删（滑动）
        case unseen
        /// 到头了也照样让宿主删，和点按一样：列表符号一类由宿主决定怎么删（按住不放）
        case pastStart
    }

    /// 一口气最多删这么多。宿主删一个字要几毫秒，删完一批等它跟上再删下一批，免得它卡住不动
    static let batch = 48
    /// 这么久宿主没有动静，就不等了。刚让它删过字的，每个字多等一会儿，等它删完；一直有动静的，最多等这么久
    static let replyTimeout: TimeInterval = 0.4
    static let eraseAllowance: TimeInterval = 0.01
    static let maxWait: TimeInterval = 3
    /// 不等了以后，这么久之内报来的还算数
    static let lateReplyWindow: TimeInterval = 2
    /// 宿主这么久没有新动静，它报的才算数。反应慢的宿主按它的快慢多等一会儿
    static let settleTime: TimeInterval = 0.06
    static let maxSettleTime: TimeInterval = 0.2
    /// 等宿主回应时，隔这么久自己看一眼（多数宿主会通知，用不着等到这时候）
    static let pollInterval: TimeInterval = 0.016
    /// 键盘删字、写字、移光标以后这么久之内，对不上可能只是宿主还没跟上
    static let ownChangeWindow: TimeInterval = 1
    /// 光标后给的文字，被截断的也至少有这么多个 UTF-16 单位
    private static let minContext = 8
    /// 光标前给的文字从句子或词的开头算起，只有比这还长时才可能从一个字中间切开
    private static let longContext = 200
    /// 隔得不久、连着点了这么多下的，也当成在接着删
    static let pressesInRow = 3
    static let pressGap: TimeInterval = 1

    /// 删掉了这段文字（按原来的先后），它原来在这之前删掉的那些前面
    var onErase: ((String) -> Void)?
    /// 输入框里的文字或光标不是自己改的样子了：以前删掉的不能再往这里放
    var onMismatch: (() -> Void)?
    /// 要放回一整段时，发现对不上了，没有放
    var onRestoreFailed: (() -> Void)?
    /// 等宿主的那些也做完了。没有等过的不通知
    var onSettle: (() -> Void)?
    /// 取下一个要放回去的字（往回滑时）
    var nextPiece: (() -> String?)?

    /// 光标左移一格去看前面的文字
    private struct Look {
        let startedAt: TimeInterval
        /// 左移之前光标后的文字
        let after: String
        /// 左移之前光标前已知的文字。一个字都没有时，不知道动不动得了
        let known: [Character]
        /// 一共左移了几格，移回来时要一样多
        var steps = 1
        /// 左移时宿主通知过，移回来也会通知：通知没来就是还没移到
        var expectsNotice = false
        /// 左移以后光标前、光标后的文字
        var beforeStepping: String?
        var afterStepping = ""
        /// 左移以后前面没有更多的字
        var reachedStart = false
    }

    private enum State {
        case idle
        /// 已经左移，等宿主报来前面的文字
        case steppedBack(Look)
        /// 已经移回来，等宿主报的位置跟上
        case returned(Look)
        /// 宿主报的对不上，等它安静下来再看
        case puzzled
    }

    private let output: () -> TextOutput?
    private let now: () -> TimeInterval
    private let schedule: Schedule

    private var state = State.idle
    /// 从什么时候开始等、这期间宿主最近一次通知（也可能是为之前的事来的）
    private var waitingSince: TimeInterval = 0
    private var noticedAt: TimeInterval?
    private var pollGeneration = 0

    /// 还要删几个字；负数是还要放回几个
    private var backlog = 0
    private var reach = Reach.seen
    /// 正等着宿主时要放回去的一整段
    private var pendingRestore: String?
    /// 按下了删除键，还没让宿主删的有几下
    private var owedPresses = 0
    /// 在接着删（按住、滑动、清空，或者连着点），不只是点了一两下
    private var isErasingMore = false
    private var pressCount = 0
    private var pressedAt: TimeInterval = -.infinity

    /// 光标前的文字，自己删过的已经去掉；nil 表示用之前要重新读
    private var known: [Character]?
    /// known 就是光标前的全部文字
    private var knowsStart = false
    /// known 的第一个字可能只是一个字的后半截
    private var mayBeCut = false
    /// 系统那一段的开头有几个字不算数（见 wholeCharacters），删到只剩它们就等于用完了
    private var uncounted = ""
    /// 光标后的文字（这一句剩下的），用来看出光标被移走了
    private var after = ""
    /// 系统替键盘记着的那一段还剩几个字。它可以比 known 短；删到没有了它不会马上补，这时读到空的，不等于前面没有字
    private var shown = 0
    /// 这个输入框给过光标前的文字。从来不给的，左移了也看不出来，不能试
    private var hasSeenText = false
    /// 左移了没有动静，或者看了也没有看到更多的，这次按着的时候不再试
    private var answersMoves = true
    /// 看了一眼回来，宿主报的对不上，或者还是没有补上前面的，接连有几次了
    private var fruitlessLooks = 0
    /// 慢的宿主也该把前面让它删的都删完了的时候
    private var busyUntil: TimeInterval = -.infinity
    /// 看不见字时删过，或者左移右移到一半放下过：再来的通知可能是为那些事的
    private var mayHaveStaleNotices = false
    /// 左移右移到一半放下了，结果还没报来：光标两边的文字现在说不准
    private var isUnsettled = false
    /// 这个输入框最近几次左移以后，最久等了多久才报来前面的文字
    private var replyTime: TimeInterval = 0
    /// 键盘上次删字、写字、移光标
    private var erasedAt: TimeInterval = -.infinity
    private var wroteAt: TimeInterval = -.infinity
    private var movedAt: TimeInterval = -.infinity
    /// 前面看不见字时左移，没等到宿主的动静就放下了的那一次：不久以后它报来的话，再移回去
    private var unanswered: Look?

    init(output: @escaping () -> TextOutput?, now: @escaping () -> TimeInterval, schedule: @escaping Schedule) {
        self.output = output
        self.now = now
        self.schedule = schedule
    }

    /// 在等宿主回应，光标可能不在原处
    var isLooking: Bool {
        if case .idle = state { return false }
        return true
    }

    /// 光标前确实没有字了
    var isAtStart: Bool { !isLooking && knowsStart && known?.isEmpty == true }

    /// 光标前有字，或者可能还有看不见的字
    var mayHaveText: Bool { isLooking || known?.isEmpty == false || (!knowsStart && hasSeenText) }

    /// 有交代了还没删的
    var hasBacklog: Bool { backlog > 0 }

    /// 手头的都做完以后，光标前会是什么。等宿主的时候读到的不准，用这个
    var expectedText: String { hasBacklog ? "" : String(known ?? []) }

    private var canLook: Bool { hasSeenText && answersMoves }

    /// 在接着删，看得见的只剩一个字：先去看前面还有没有，才知道删的是什么。只是点了一下的不看，免得光标无故动一下
    private var isRunningOut: Bool { isErasingMore && known?.count == 1 && !knowsStart && canLook }

    // MARK: - 要它做的

    /// 按下删除键的那一下：不管看不看得见，都让宿主删一次。选中的文字、列表符号、@ 一类也靠这一下
    func press() {
        pressCount = now() - pressedAt < Self.pressGap ? pressCount + 1 : 1
        pressedAt = now()
        answersMoves = true
        fruitlessLooks = 0
        isErasingMore = pressCount >= Self.pressesInRow
        backlog = 0
        owedPresses += 1
        work()
    }

    /// 接着删 count 个字。看得见的当场删，不够就等宿主报来前面的再删
    func erase(_ count: Int, reach: Reach) {
        guard count > 0 else { return }
        self.reach = reach
        isErasingMore = true
        backlog += count
        work()
    }

    /// 把刚删掉的放回去 count 个；还没来得及删的先抵掉
    func putBack(_ count: Int) {
        guard count > 0 else { return }
        backlog -= count
        work()
    }

    /// 把一整段放回光标前。正等着宿主时，等光标回到原处再放；按下时还没来得及删的，也不用删了
    func restore(_ text: String) {
        backlog = 0
        owedPresses = 0
        pendingRestore = (pendingRestore ?? "") + text
        work()
    }

    /// 还没轮到删的不删了
    func dropBacklog() {
        backlog = min(backlog, 0)
    }

    /// 键盘要写别的字、移光标了：马上停下，光标回到原处，光标前的文字下次重新读
    func forget() {
        backlog = 0
        unanswered = nil
        let stopped = state
        state = .idle
        defer {
            known = nil
            knowsStart = false
        }
        guard let output = output() else { return }
        switch stopped {
        case .idle, .puzzled:
            break
        case .returned:
            isUnsettled = true
        case .steppedBack(let look):
            isUnsettled = true
            // 看不见字时说不准动没动：动了宿主会通知，过了一会儿还没有动静，多半是到头了没动。
            // 刚移的还来不及通知，光标后没有字的话，多往右移一格一般也不要紧
            let isTooSoon = noticedAt == nil && now() - waitingSince < quietTime
            if !look.known.isEmpty || hasMoved(look, output) || look.after.isEmpty && isTooSoon {
                move(look.steps, output)
            } else {
                // 说不准光标动没动，别的就都不做了
                unanswered = look
                owedPresses = 0
                if pendingRestore != nil { onRestoreFailed?() }
                pendingRestore = nil
            }
        }
        if isUnsettled { mayHaveStaleNotices = true }
        repeat { finishOwed(output) } while owedPresses > 0
    }

    /// 换了输入框：手头的事作罢，不能动到新的输入框
    func reset() {
        state = .idle
        backlog = 0
        pendingRestore = nil
        owedPresses = 0
        unanswered = nil
        known = nil
        after = ""
        shown = 0
        hasSeenText = false
        busyUntil = -.infinity
        mayHaveStaleNotices = false
        isUnsettled = false
        replyTime = 0
        pressedAt = -.infinity
        erasedAt = -.infinity
        wroteAt = -.infinity
        movedAt = -.infinity
    }

    /// 宿主报告文字或光标变了
    func hostDidChange() {
        guard let output = output() else { return }
        if isLooking {
            noticedAt = now()
            return check(isNotice: true)
        }
        if let look = unanswered, let after = output.documentContextAfterInput, let crossed = after.first, after != look.after,
           now() - look.startedAt < Self.lateReplyWindow, Self.unitsCrossed(crossed, from: look.after, to: after) != nil {
            // 光标后多了一个字：刚才它只是卡住了，前面还有字。等它安静下来再移回去
            wait(.steppedBack(look))
            noticedAt = now()
            return
        }
        if known != nil, !sync(output, isNotice: true), isLooking { noticedAt = now() }
    }

    // MARK: - 做

    private func work() {
        guard !isLooking, let output = output() else { return }
        while owedPresses > 0 || pendingRestore != nil || backlog != 0 {
            guard sync(output) else {
                if isLooking { return }
                continue // 对不上，要多删的、要放回的都已经作罢
            }
            if owedPresses > 0 || pendingRestore != nil {
                if pendingRestore == nil, isRunningOut { return lookBack(output) }
                finishOwed(output)
            } else if backlog < 0 {
                writeBack(output)
            } else {
                let visible = known?.count ?? 0
                // 前面还可能有字：留一个，好左移去看。系统那一段用完了也先去看，让它补上，宿主的通知才对得上是为哪件事来的
                let count = min(backlog, knowsStart || !canLook ? visible : min(visible - 1, shown), Self.batch)
                if count > 0 {
                    backlog -= count
                    erase(count, from: output)
                    // 还有很多：等宿主跟上再接着删
                    if backlog > 0, visible > count, canLook { return lookBack(output) }
                } else if !knowsStart, canLook {
                    return lookBack(output)
                } else {
                    eraseUnseen(from: output)
                }
            }
        }
        if isRunningOut { lookBack(output) }
    }

    /// 要放回的放回去，欠着的按下补删一下。整段放回会取消在它之前按下的，所以还欠着的都是后来才按的
    private func finishOwed(_ output: TextOutput) {
        if let text = pendingRestore {
            pendingRestore = nil
            write(text, to: output)
        }
        guard owedPresses > 0 else { return }
        owedPresses -= 1
        if output.selectedText?.isEmpty == false {
            // 选中的长了，系统只给头尾两句，中间略去也不标明，放回去会缺一截：删掉的选区不提供恢复
            output.deleteBackward()
            erasedAt = now()
            known = nil
            onMismatch?()
        } else {
            erase(1, from: output)
        }
    }

    /// 看得见的都删完了：到头了，或者看不到前面还有没有
    private func eraseUnseen(from output: TextOutput) {
        let count: Int
        switch reach {
        case .seen: count = 0
        case .unseen: count = knowsStart ? 0 : backlog
        case .pastStart: count = knowsStart ? 1 : backlog
        }
        backlog = 0
        for _ in 0..<count { erase(1, from: output) }
    }

    /// 让宿主删 count 个字，看得见的记下来
    private func erase(_ count: Int, from output: TextOutput) {
        dropStaleNotices()
        if count > shown { mayHaveStaleNotices = true }
        erasedAt = now()
        busyUntil = max(busyUntil, erasedAt) + Self.eraseAllowance * Double(count)
        shown = max(0, shown - count)
        guard let visible = known, !visible.isEmpty else {
            output.deleteBackward()
            // 删掉的是什么不知道，以前记下的接不上了
            if !knowsStart { onMismatch?() }
            return
        }
        let count = min(count, visible.count)
        // 看得见的第一个字是表情时，前面可能还有看不见的一部分（一家人、国旗），合起来才是一个字
        let isUncertain = count == visible.count && !knowsStart && mayBeCut
            && visible[0].unicodeScalars.contains { $0.properties.isEmoji && !$0.isASCII }
        known = Array(visible.dropLast(count))
        for _ in 0..<count { output.deleteBackward() }
        // 只看得见半个的，不知道原来是什么
        if isUncertain { onMismatch?() } else { onErase?(String(visible.suffix(count))) }
    }

    private func writeBack(_ output: TextOutput) {
        var text = ""
        while backlog < 0, let piece = nextPiece?() {
            text += piece
            backlog += 1
        }
        backlog = max(backlog, 0)
        if !text.isEmpty { write(text, to: output) }
    }

    private func write(_ text: String, to output: TextOutput) {
        output.restoreText(text)
        wroteAt = now()
        if known?.isEmpty == true { mayBeCut = false }
        known?.append(contentsOf: text)
        shown += text.count
    }

    private func move(_ offset: Int, _ output: TextOutput) {
        output.adjustTextPosition(byCharacterOffset: offset)
        movedAt = now()
    }

    // MARK: - 看前面还有什么

    private func lookBack(_ output: TextOutput) {
        // 一个字都看不见时，动没动只能听宿主的：等它把前面交代的都做完再移，免得认错
        if known?.isEmpty != false, now() - max(movedAt, busyUntil) < quietTime { return wait(.puzzled) }
        let look = Look(startedAt: now(), after: after, known: known ?? [])
        unanswered = nil
        move(-1, output)
        wait(.steppedBack(look))
    }

    /// 宿主这么久没有动静，它报的才算数
    private var quietTime: TimeInterval { max(Self.settleTime, min(2 * replyTime, Self.maxSettleTime)) }

    private func wait(_ newState: State) {
        dropStaleNotices()
        state = newState
        unanswered = nil
        waitingSince = now()
        noticedAt = nil
        poll()
    }

    private func poll() {
        pollGeneration += 1
        let generation = pollGeneration
        schedule(Self.pollInterval) { [weak self] in
            guard let self, self.pollGeneration == generation, self.isLooking else { return }
            self.check(isNotice: false)
            if self.isLooking, self.pollGeneration == generation { self.poll() }
        }
    }

    private enum Step {
        /// 还在原处
        case still
        /// 跨过了几个 UTF-16 单位
        case moved(Int)
        /// 动没动，看上去都是这样
        case unclear
        /// 两种都不像
        case elsewhere
    }

    /// 跨过的字 crossed 知道时，从光标两边的文字看，左移动了没有
    private func step(_ look: Look, over crossed: Character, _ output: TextOutput) -> Step {
        let before = textBefore(output), after = output.documentContextAfterInput ?? ""
        let isStill = Self.isSamePlace(after, look.after)
        // 「回车加换行」算一个字，系统的输入框会停在它中间
        if crossed == "\r\n", before.unicodeScalars.last == "\r" { return .moved(1) }
        guard let units = Self.unitsCrossed(crossed, from: look.after, to: after) else {
            // 跨过的是句末的标点，后面就只剩它自己；也可能是宿主还没跟上时的样子
            if after == String(crossed), crossed.isPunctuation || crossed.isWhitespace { return .unclear }
            return isStill ? .still : .elsewhere
        }
        // 在一段的末尾跨过换行，后面看不出来，要看前面；一串一样的字，前后都看不出来
        return isStill && (!crossed.isNewline || before.isEmpty || before.last?.isNewline == true) ? .unclear : .moved(units)
    }

    /// 左移之前光标后是 origin，跨过 crossed（或者它的后半截）以后该是什么样子。after 是这个样子的话，返回跨过几个单位
    private static func unitsCrossed(_ crossed: Character, from origin: String, to after: String) -> Int? {
        let whole = Array(String(crossed).utf16)
        if crossed.isNewline, after.isEmpty { return whole.count }
        var parts = (1...whole.count).reversed().map { count in
            // 从表情中间断开的，头一个单位读到的是 U+FFFD
            Array(whole.suffix(count).enumerated().map { $0.offset == 0 && UTF16.isTrailSurrogate($0.element) ? 0xFFFD : $0.element })
        }
        let seen = Self.whole(crossed, in: after)
        if seen != crossed { parts.insert(Array(String(seen).utf16), at: 0) }
        return parts.first { part in
            let expected = String(decoding: part, as: UTF16.self) + origin
            // 一边可能只给到句末，另一边给出整句：除了跨过的字还有别的，开头对得上就算
            return isSamePlace(after, expected, isQuiet: after.utf16.count > part.count)
        }?.count
    }

    /// 跨过的字本来可能只看得见后半个（一家人的表情从中间切开）。网页里跨过去的是一整个，在光标后就看得全了
    private static func whole(_ crossed: Character, in after: String) -> Character {
        guard let first = after.first, first.unicodeScalars.reversed().starts(with: crossed.unicodeScalars.reversed()) else { return crossed }
        return first
    }

    /// 光标后的文字和左移之前比，只差一两个字。这一句、这一段到头了也会变得很短
    private static func isNear(_ after: String, _ origin: String) -> Bool {
        after.count <= 1 || (0...2).contains {
            isSamePlace(String(after.dropFirst($0)), origin, isQuiet: true) || isSamePlace(after, String(origin.dropFirst($0)), isQuiet: true)
        }
    }

    /// 前面一个字都看不见时左移，动了没有：看见前面有字，光标后多了一个字，或者后面完全不一样了，就是动了。
    /// 后面只是给得比原来长或者短，不算
    private func hasMoved(_ look: Look, _ output: TextOutput) -> Bool {
        let after = output.documentContextAfterInput ?? ""
        if !textBefore(output).isEmpty { return true }
        if after == look.after { return false }
        return Self.isSamePlace(String(after.dropFirst()), look.after, isQuiet: true) || !Self.isSamePlace(after, look.after, isQuiet: true)
    }

    /// 左移以后报来的光标前的文字，没有比本来就知道的多。
    /// 系统的输入框按 UTF-16 单位移，最后那个字是表情的话，光标停在它中间，报来的末尾是半个；网页按字移
    private static func isBare(_ before: String, _ look: Look) -> Bool {
        let text = before.unicodeScalars.last == "\u{FFFD}" ? String(before.unicodeScalars.dropLast()) : before
        let units = Array(String(wholeCharacters(text)).utf16)
        var half = Array(String(look.known).utf16).dropLast()
        if let last = half.last, UTF16.isLeadSurrogate(last) { half.removeLast() }
        return half.suffix(units.count).elementsEqual(units)
            || String(look.known.dropLast()).utf16.suffix(units.count).elementsEqual(units)
    }

    private func check(isNotice: Bool) {
        guard let output = output() else { return }
        // 宿主最近一次有动静；一直没有通知的，从它该把前面的都做完的时候算
        let waited = now() - waitingSince, idle = now() - (noticedAt ?? max(waitingSince, busyUntil))
        let isQuiet = idle >= quietTime, isLate = idle >= Self.replyTimeout || waited >= Self.maxWait
        // 来的通知一定是为刚才的事，或者早该做完了、也安静下来了：前面交代的都做完了
        let isCaughtUp = noticedAt != nil && (!mayHaveStaleNotices || isQuiet && now() >= busyUntil)
        if isCaughtUp { hostIsCaughtUp() }
        if isCaughtUp || isLate { isUnsettled = false }
        switch state {
        case .idle:
            return
        case .steppedBack(let look):
            let isSettled = isCaughtUp && isQuiet
            // 宿主重新报过了：开头的换行和空格还在，就是真的。网页多给空格时，左移以后会从更前面给起
            if isSettled { uncounted = "" }
            guard let last = look.known.last else {
                // 前面看不见字，动没动、有没有字都要等宿主安静下来才知道
                guard isSettled || isLate else { return }
                if hasMoved(look, output) { return stepForward(look, reachedStart: false, output) }
                finishLooking(look, reachedStart: true, output)
                if !isLooking { unanswered = look }
                return
            }
            // 前面有字，左移就一定动得了，所以下面不管看到什么，都要移回去
            switch step(look, over: last, output) {
            case .still:
                // 宿主可能先把没动之前的位置报了一遍，接着等。一直没有动静的，不理会移光标，或者卡住了：按着的时候不再试
                guard isLate else { return }
                answersMoves = false
                mayHaveStaleNotices = true
                move(look.steps, output)
                finishLooking(look, reachedStart: false, output)
            case .elsewhere:
                // 宿主还没跟上时的样子；光标后面完全不一样了，就是用户正好点了别处，不能动它
                guard isQuiet || isLate else { return }
                mayHaveStaleNotices = true
                if Self.isNear(output.documentContextAfterInput ?? "", look.after) { move(look.steps, output) }
                finishLooking(look, reachedStart: false, output)
            case .moved(let units):
                // 看得见字时，系统不等宿主就先按动过的样子报了：要等宿主自己报过才算数。比那多出来的，一定是宿主报的。
                // 只剩一个字又没有多出来的，就是到头了；通知也可能是为之前的事来的，所以要等它安静下来
                let isBare = Self.isBare(textBefore(output), look), mayBeStart = isBare && look.known.count == 1
                guard !isBare || noticedAt != nil && !mayBeStart || isSettled || isLate else { return }
                // 系统的输入框按 UTF-16 单位移，跨的是表情时停在它中间，那里常常看不到前一句：再移过剩下的几个单位
                let left = String(last).utf16.count - units
                if mayBeStart, left > 0, look.steps == 1 { return stepFurther(look, by: left, output) }
                if !isBare {
                    // 只有左移过了才会是这个样子
                    hostIsCaughtUp()
                    replyTime = max((noticedAt ?? now()) - waitingSince, replyTime / 2)
                }
                stepForward(look, reachedStart: mayBeStart && (isSettled || noticedAt == nil), output)
            case .unclear:
                guard isSettled || isLate || noticedAt != nil && look.known.count > 1 else { return }
                stepForward(look, reachedStart: look.known.count == 1 && Self.isBare(textBefore(output), look), output)
            }
        case .returned(let look):
            let before = textBefore(output), after = output.documentContextAfterInput ?? ""
            // 移到了的话，光标前是移回来之前的那些，再加上跨过去又跨回来的那个字
            let stepped = look.beforeStepping ?? ""
            let isBack = Self.isSamePlace(after, look.after, isQuiet: true) && (look.known.last.map {
                let whole = Self.join(stepped, Self.whole($0, in: look.afterStepping))
                return Self.fit(charactersBefore(output, knowing: whole), to: whole) != nil
            } ?? !before.isEmpty)
            // 网页会把移回来之前的位置再报一遍；移没移回来看上去一样的，等它安静下来。
            // 左移那会儿没等到它报，跨过的又是换行：这一次报的可能还是左边一格的，和原处分不出来
            let isLeft = stepped.isEmpty && !before.isEmpty && look.after.isEmpty && look.known.last?.isNewline == true
            if isLeft { replyTime = max(replyTime, (noticedAt ?? now()) - look.startedAt) }
            let hasChanged = !isLeft && (before != look.beforeStepping || after != look.afterStepping)
            let isSettled = isQuiet && (noticedAt != nil || !look.expectsNotice) || hasChanged && noticedAt != nil
            if !isBack, noticedAt != nil, !before.isEmpty, look.beforeStepping?.isEmpty == true, let last = look.known.last,
               Self.unitsCrossed(last, from: look.after, to: after) != nil {
                // 刚要移回来，才报来左边一格前面的文字：前面还有
                var look = look
                look.beforeStepping = before
                look.afterStepping = after
                look.reachedStart = false
                state = .returned(look)
                return
            }
            guard isBack && isSettled || isLate else { return }
            // 光标后给到哪里可能和左移之前不同，既然回到了原处，以后按现在这样比
            if isBack { self.after = after }
            finishLooking(look, reachedStart: look.reachedStart, output)
        case .puzzled:
            guard !isUnsettled else { return }
            if case .different = compare(output, isNotice: isNotice) {
                guard isQuiet || isLate else { return }
                if case .different(let seen) = compare(output, isNotice: isNotice, isQuiet: true) { settle(for: seen, output) }
            }
            state = .idle
            work()
            if !isLooking { onSettle?() }
        }
    }

    /// 宿主早就把前面的都做完了，再来的通知只会是为以后的事
    private func dropStaleNotices() {
        if now() - max(movedAt, busyUntil) > Self.replyTimeout { mayHaveStaleNotices = false }
    }

    /// 前面交代宿主的都做完了
    private func hostIsCaughtUp() {
        busyUntil = now()
        mayHaveStaleNotices = false
    }

    private func stepFurther(_ look: Look, by units: Int, _ output: TextOutput) {
        var look = look
        look.steps += units
        move(-units, output)
        wait(.steppedBack(look))
    }

    private func stepForward(_ look: Look, reachedStart: Bool, _ output: TextOutput) {
        var look = look
        look.beforeStepping = textBefore(output)
        look.afterStepping = output.documentContextAfterInput ?? ""
        look.reachedStart = reachedStart
        look.expectsNotice = noticedAt != nil
        move(look.steps, output)
        wait(.returned(look))
    }

    private func finishLooking(_ look: Look, reachedStart: Bool, _ output: TextOutput) {
        state = .idle
        knowsStart = false
        if !sync(output) {
            fruitlessLooks += 1
        } else {
            // 左移那会儿看到的，加上跨过的那个字。移回来以后看到的可能反而少
            if let known, let before = look.beforeStepping, let last = look.known.last ?? known.last {
                let whole = Self.join(before, Self.whole(last, in: look.afterStepping))
                if String(whole).unicodeScalars.count > String(known).unicodeScalars.count,
                   let fitted = Self.fit(charactersBefore(output, knowing: whole), to: whole) {
                    self.known = fitted
                    mayBeCut = Self.mayBeCut(before)
                    // 开头的换行和空格也看清了的，算进系统那一段里
                    _ = compare(output, isNotice: false, isQuiet: true)
                }
            }
            let count = known?.count ?? 0
            fruitlessLooks = shown == 0 && count > 0 ? fruitlessLooks + 1 : 0
            if reachedStart, count <= max(1, look.known.count), uncounted.isEmpty {
                // 移回来以后也没有看到更多的字
                knowsStart = true
            } else if count <= 1 {
                answersMoves = false
            }
        }
        if fruitlessLooks > 1 { answersMoves = false }
        work()
        if !isLooking { onSettle?() }
    }

    // MARK: - 核对

    /// 光标前看得见的文字。只剩开头不算数的那几个，就是用完了
    private func textBefore(_ output: TextOutput) -> String {
        let before = output.documentContextBeforeInput ?? ""
        return uncounted.hasPrefix(before) ? "" : before
    }

    /// 光标前看得见的字。正好是已知的 text 末尾那一截的，开头的换行和空格也是真的，照算
    private func charactersBefore(_ output: TextOutput, knowing text: [Character]) -> [Character] {
        let before = output.documentContextBeforeInput ?? ""
        return String(text).hasSuffix(before) ? Array(before) : Self.wholeCharacters(textBefore(output))
    }

    private enum Comparison {
        case same
        case different([Character])
    }

    /// 和宿主现在报的对一遍，对得上返回 true。对不上时：刚改过的先等它安静下来；不然就以它报的为准
    private func sync(_ output: TextOutput, isNotice: Bool = false) -> Bool {
        if isUnsettled, now() - movedAt < Self.replyTimeout {
            wait(.puzzled)
            return false
        }
        isUnsettled = false
        guard case .different(let seen) = compare(output, isNotice: isNotice) else { return true }
        if now() - max(erasedAt, wroteAt, movedAt) < Self.ownChangeWindow {
            wait(.puzzled)
        } else if case .same = compare(output, isNotice: isNotice, isQuiet: true) {
            return true
        } else {
            settle(for: seen, output)
        }
        return false
    }

    /// 宿主安静下来以后，光标后的文字对得上开头就行：删掉句号以后，光标后面给的会变长
    private func compare(_ output: TextOutput, isNotice: Bool, isQuiet: Bool = false) -> Comparison {
        if output.documentContextBeforeInput?.isEmpty == false { hasSeenText = true }
        let seen = charactersBefore(output, knowing: known ?? []), seenAfter = output.documentContextAfterInput ?? "", time = now()
        guard let known else {
            // 刚在半路停下的，光标虽然移回去了，系统先算出来的样子却可能不对
            if time - movedAt < Self.replyTimeout, !Self.isSamePlace(after, seenAfter) { return .different(seen) }
            accept(seen, seen: seen, after: seenAfter)
            return .same
        }
        guard Self.isSamePlace(after, seenAfter, isQuiet: isQuiet) else { return .different(seen) }
        // 系统记着的那一段用完了，还没有补上
        if seen.isEmpty, !known.isEmpty, shown == 0, !isNotice || time - erasedAt < Self.ownChangeWindow { return .same }
        // 键盘没有动过，宿主报来的却比原来少：光标点到别处了，只是那里的末尾碰巧一样（上下两行文字相同）
        if isNotice, seen.count < shown, time - max(erasedAt, wroteAt, movedAt) >= Self.ownChangeWindow { return .different(seen) }
        // 已经到头了，不会再有更多的
        guard let fitted = Self.fit(seen, to: known), fitted.count == known.count || !knowsStart else {
            return .different(seen)
        }
        accept(fitted, seen: seen, after: seenAfter)
        return .same
    }

    private func accept(_ text: [Character], seen: [Character], after: String) {
        if known == nil { knowsStart = false }
        let before = output()?.documentContextBeforeInput ?? ""
        if text.count > known?.count ?? -1 { mayBeCut = Self.mayBeCut(before) }
        if !seen.isEmpty || before.isEmpty { uncounted = before.hasPrefix("\n") ? String(before.dropLast(seen.count)) : "" }
        known = text
        shown = seen.count
        self.after = after
    }

    /// 真的变了：以宿主报的为准，以前删掉的、手头要做的都作废（按下的那一下除外）
    private func settle(for seen: [Character], _ output: TextOutput) {
        let seenAfter = output.documentContextAfterInput ?? ""
        if let known, !seen.isEmpty, seen.count < known.count, known.starts(with: seen), Self.isSamePlace(after, seenAfter),
           erasedAt > wroteAt, now() - erasedAt < Self.ownChangeWindow, !known.dropFirst(seen.count).contains(where: \.isNewline) {
            // 宿主一次删掉的比要它删的多（比如整个 @某人）：多删的也记上。隔着换行的不是，是光标点到了上面一行的末尾
            accept(seen, seen: seen, after: seenAfter)
            onErase?(String(known.dropFirst(seen.count)))
            return
        }
        known = nil
        accept(seen, seen: seen, after: seenAfter)
        backlog = 0
        isErasingMore = false
        let wasRestoring = pendingRestore != nil
        pendingRestore = nil
        onMismatch?()
        if wasRestoring { onRestoreFailed?() }
    }

    /// 宿主报的 seen 和 known 是不是同一段的末尾，每次给的长短可以不同。是就返回两者中长的，不是返回 nil。
    /// 按码位比，不按字：给的那一段可能从组合表情的两个部分之间切开，前面露出来以后字就变了
    private static func fit(_ seen: [Character], to known: [Character]) -> [Character]? {
        let shown = seen.flatMap { Array($0.unicodeScalars) }, have = known.flatMap { Array($0.unicodeScalars) }
        if shown.isEmpty { return have.isEmpty ? known : nil }
        if shown.count <= have.count { return have.suffix(shown.count).elementsEqual(shown) ? known : nil }
        return shown.suffix(have.count).elementsEqual(have) ? seen : nil
    }

    /// 左移一格以后看到的 before，接上跨过的那个字。系统的输入框按 UTF-16 单位移，跨的是表情时停在它中间，
    /// before 的末尾就是它的前半截；网页按字移，不会有
    private static func join(_ before: String, _ crossed: Character) -> [Character] {
        var units = Array(before.utf16)
        let whole = Array(String(crossed).utf16)
        var half = Array(whole.dropLast())
        if let last = half.last, UTF16.isLeadSurrogate(last) { half[half.count - 1] = 0xFFFD }
        if !half.isEmpty, units.suffix(half.count).elementsEqual(half) { units.removeLast(half.count) }
        let text = String(decoding: units, as: UTF16.self)
        // 左边那一格前面就只有换行和空格的，是真的
        return text == "\n " ? Array(text + String(crossed)) : wholeCharacters(text + String(crossed))
    }

    /// 这样长的一段，开头可能是从一个字中间切开的；以连接符、肤色一类开头的，一定是
    private static func mayBeCut(_ before: String) -> Bool {
        before.utf16.count >= longContext || before.unicodeScalars.count != String(wholeCharacters(before)).unicodeScalars.count
    }

    /// 看得见的字。给的那一段可以从一个表情中间切开：最前面接在别的字后面的零头（半个字、连接符、肤色、半面旗）不算。
    /// 开头是换行加空格的，空格可能是网页多给的，也不算
    private static func wholeCharacters(_ text: String) -> [Character] {
        var scalars = text.unicodeScalars[...]
        let lines = scalars.prefix { $0 == "\n" }
        if !lines.isEmpty, scalars.dropFirst(lines.count).first == " ", scalars.count > lines.count + 1 {
            scalars = scalars.dropFirst(lines.count + 1)
        }
        while let first = scalars.first, first == "\u{FFFD}" || first == "\u{200D}" || first.properties.isGraphemeExtend
            || first.properties.isEmojiModifier || first.properties.generalCategory == .spacingMark {
            scalars.removeFirst()
        }
        // 国旗是两个一组
        if scalars.prefix(while: { (0x1F1E6...0x1F1FF).contains($0.value) }).count % 2 == 1 { scalars.removeFirst() }
        return Array(String(scalars))
    }

    /// 光标后的文字是不是同一个地方的。宿主给到这一句的末尾，短的要一模一样，免得把挨着的两个感叹号认成一个；
    /// 句子长时在哪里断开没有准，可能断在一个表情中间，所以不按字比
    private static func isSamePlace(_ a: String, _ b: String, isQuiet: Bool = false) -> Bool {
        let (short, long) = a.utf16.count < b.utf16.count ? (a, b) : (b, a)
        let units = short.utf16
        if units.count == long.utf16.count || units.count < (isQuiet ? 1 : minContext) { return a == b }
        // 末尾断开的半个字读到的是 U+FFFD
        return long.utf16.starts(with: units.last == 0xFFFD ? units.dropLast() : units[...])
    }
}
