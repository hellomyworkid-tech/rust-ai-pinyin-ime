import XCTest

/// 空闲时滑动空格移光标：对着异步的宿主测，光标只能停在完整的字之间
final class HostCursorTests: XCTestCase {
    private static let sample = "你😀好👨‍👩‍👧啊🇨🇳x👍🏽y"
    private var host: AsyncTextHost!
    private var engine: RecordingEngine!
    private var controller: InputController!

    private func start(_ text: String, cursor: Int? = nil) {
        let host = AsyncTextHost(text, cursor: cursor)
        let engine = RecordingEngine()
        let controller = InputController(makeEngine: { engine })
        controller.output = host
        controller.now = { [unowned host] in host.time }
        host.onChange = { [weak controller] in controller?.hostTextDidChange() }
        self.host = host
        self.engine = engine
        self.controller = controller
    }

    /// 滑 count 格，每格 step 个字，隔 interval 秒
    private func slide(_ step: Int, count: Int, every interval: TimeInterval) {
        for _ in 0..<count {
            controller.moveCursor(byCharacterOffset: step)
            host.advance(interval)
        }
    }

    private func settle() { host.advance(1) }

    /// 光标前有几个完整的字（停在字中间时为 -1）
    private var charactersBeforeCursor: Int { host.boundaries.sorted().firstIndex(of: host.cursor) ?? -1 }

    private func assertRestsOnBoundaries(_ message: String = "", file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(host.rests.filter { !host.boundaries.contains($0) }, [], message, file: file, line: line)
    }

    func testSlidingRestsOnlyOnCharacterBoundaries() {
        // 0.004：好几步都在等回音；0.012：和回音同时；0.38：每步都已经有回音
        for interval in [0.004, 0.008, 0.012, 0.016, 0.38] {
            start(Self.sample)
            slide(-1, count: 14, every: interval)
            settle()
            XCTAssertEqual(host.rests, [23, 22, 18, 17, 13, 12, 4, 3, 1, 0], "间隔 \(interval)")
            slide(1, count: 14, every: interval)
            settle()
            XCTAssertEqual(host.rests, [23, 22, 18, 17, 13, 12, 4, 3, 1, 0, 1, 3, 4, 12, 13, 17, 18, 22, 23],
                           "间隔 \(interval)")
        }
    }

    func testTypingAfterAnyNumberOfStepsKeepsEveryCharacter() {
        for steps in 0...14 {
            for chinese in [false, true] {
                start(Self.sample)
                if !chinese { controller.toggleLanguage() }
                slide(-1, count: steps, every: 0.008)
                controller.typeLetter("z")
                if chinese { controller.space() }
                settle()
                // 第 2 格跨过第一个表情，它的回音到之前来的第 3 格不走（这时还认不出宿主怎么计数），所以少走一个字
                let moved = steps >= 3 ? steps - 1 : steps
                var expected = Array(Self.sample)
                expected.insert(contentsOf: chinese ? "<z>" : "z", at: max(0, 9 - moved))
                XCTAssertEqual(host.text, String(expected), "左移 \(steps) 格")
            }
        }
    }

    func testSeveralStepsInOneCallAreOneMove() {
        start(Self.sample)
        slide(-3, count: 1, every: 0.02)
        XCTAssertEqual(host.offsets, [-6])
        slide(-2, count: 1, every: 0.008)
        slide(4, count: 1, every: 0.008)
        settle()
        XCTAssertEqual(host.offsets, [-6, -5, 10])
        XCTAssertEqual(host.rests, [23, 17, 12, 22])
        // 剩下的字不够这么多步：到头为止
        slide(-20, count: 1, every: 0.4)
        XCTAssertEqual(host.cursor, 0)
        assertRestsOnBoundaries()
    }

    func testReversingAtTheEndDoesNotEnterACharacter() {
        start("😀好👍🏽")
        slide(1, count: 6, every: 0.012)
        slide(-1, count: 6, every: 0.012)
        settle()
        assertRestsOnBoundaries()
        XCTAssertLessThanOrEqual(host.cursor, 2)
    }

    func testShortWindowIsRefilledDuringASlide() {
        let text = String(repeating: "今天😀很好👨‍👩‍👧去🇨🇳玩", count: 12)
        for interval in [0.008, 0.016, 0.38] {
            start(text)
            host.window = 40
            slide(-1, count: 60, every: interval)
            settle()
            assertRestsOnBoundaries("间隔 \(interval)")
            // 步子比回音快时，跨过第一个表情后的那一格不走（见 testStepsWaitForTheFirstEchoOverAnEmoji）
            XCTAssertEqual(String(decoding: host.units[host.cursor...], as: UTF16.self).count,
                           interval < 0.012 ? 59 : 60, "间隔 \(interval)")
            slide(1, count: 60, every: interval)
            settle()
            assertRestsOnBoundaries("间隔 \(interval)")
            XCTAssertEqual(host.cursor, host.units.count, "间隔 \(interval)")
        }
    }

    func testRepeatedEmojiStaysOnBoundaries() {
        start(String(repeating: "😀", count: 30))
        host.window = 20
        slide(-1, count: 40, every: 0.008)
        settle()
        slide(1, count: 40, every: 0.008)
        settle()
        assertRestsOnBoundaries()
    }

    func testCursorAlreadyInsideACharacterMovesToItsEdge() {
        // 12 = 4 + 一家三口的 8 个单位；7 在 ZWJ 后面，5 在代理对中间
        for (inside, step, expected) in [(7, -1, 4), (7, 1, 12), (5, -1, 4), (15, -1, 13), (15, 1, 17), (2, -1, 1), (2, 1, 3)] {
            start(Self.sample, cursor: inside)
            slide(step, count: 1, every: 0.1)
            XCTAssertEqual(host.cursor, expected, "从 \(inside) 移 \(step)")
        }
    }

    func testCharacterCutByTheWindowIsCompletedAfterTheReport() {
        // 窗口只有几个单位，家庭表情占 8 个：先走到看得见的尽头，新文字露出来后接着走完
        for (window, step) in [(6, -1), (5, -1), (4, -1), (6, 1), (5, 1), (4, 1)] {
            start("好👨‍👩‍👧好", cursor: step < 0 ? 9 : 1)
            host.window = window
            slide(step, count: 1, every: 0)
            settle()
            XCTAssertEqual(host.cursor, step < 0 ? 1 : 9, "窗口 \(window) 方向 \(step)")
        }
    }

    func testProbingIntoHiddenEmojiIsCompletedAfterTheReport() {
        // 宿主在光标左边什么都没给，其实前面是一个表情：试探一个单位后按报上来的文字走完
        var tracker = HostCursorTracker()
        XCTAssertEqual(tracker.move(steps: -1, at: 1) { .init(before: nil, after: "好") }, -1)
        XCTAssertEqual(tracker.move(steps: -1, at: 1.01) { .init(before: nil, after: "好") }, 0, "有回应之前不再动")
        XCTAssertEqual(tracker.hostDidChange(at: 1.02) { .init(before: "\u{FFFD}", after: "\u{FFFD}好") }, -1)
    }

    func testHostWithoutContextMovesAsBefore() {
        start("今天天气")
        host.givesContext = false
        slide(-1, count: 2, every: 0.008)
        slide(-2, count: 1, every: 0.008)
        XCTAssertEqual(host.offsets, [-1, -1, -2])
    }

    func testHostCountingCharactersIsRecognised() {
        start(Self.sample)
        host.countsCharacters = true
        slide(-1, count: 5, every: 0.016)
        settle()
        XCTAssertEqual(host.cursor, 12)
        slide(1, count: 5, every: 0.016)
        settle()
        XCTAssertEqual(host.cursor, 23)
    }

    func testTapDuringASlideRestartsFromTheNewPosition() {
        start(Self.sample)
        slide(-1, count: 2, every: 0.02)
        host.tap(at: 3)
        slide(-1, count: 1, every: 0.02)
        XCTAssertEqual(host.cursor, 1)
        settle()
        host.tap(at: 17)
        slide(-1, count: 1, every: 0.02)
        XCTAssertEqual(host.cursor, 13)
    }

    func testOwnEditsRestartTheSnapshot() {
        start(Self.sample)
        controller.toggleLanguage()
        slide(-1, count: 2, every: 0.008)
        host.advance(0.05)
        controller.typeLetter("z")
        host.advance(0.1)
        slide(-1, count: 2, every: 0.02)
        XCTAssertEqual(host.cursor, 17)
        controller.backspace()
        host.advance(0.1)
        slide(-1, count: 1, every: 0.02)
        XCTAssertEqual(host.cursor, 12)
        XCTAssertEqual(host.text, "你😀好👨‍👩‍👧啊xz👍🏽y")
    }

    func testStepsWaitForTheFirstEchoOverAnEmoji() {
        // 4 毫秒一格、回音 12 毫秒：跨过第一个表情以后的两格不走，认出宿主按单位计以后一格不少
        start(Self.sample)
        slide(-1, count: 6, every: 0.004)
        settle()
        XCTAssertEqual(host.rests, [23, 22, 18, 17, 13])
        slide(-1, count: 3, every: 0.004)
        settle()
        XCTAssertEqual(host.rests, [23, 22, 18, 17, 13, 12, 4, 3])
        // 没有表情的文字不用等
        start("好好好好好好好好好好")
        slide(-1, count: 8, every: 0.004)
        settle()
        XCTAssertEqual(host.cursor, 2)
    }

    func testRepeatedEmojiInAHostCountingCharactersMovesOneCharacterPerStep() {
        // 一串同样的表情：只看重叠的文字分不出光标在哪，要靠两边的长度
        for text in ["😂😂😂😂😂😂", "👍🏽👍🏽👍🏽👍🏽👍🏽", "好😂😂😂", "👨‍👩‍👧👨‍👩‍👧👨‍👩‍👧"] {
            for echoesOld in [false, true] {
                for interval in [0.02, 0.38] {
                    for steps in 1...3 {
                        start(text)
                        host.countsCharacters = true
                        host.echoesOldContextFirst = echoesOld
                        slide(-1, count: steps, every: interval)
                        settle()
                        let message = "\(text) 先报旧的 \(echoesOld) 间隔 \(interval) 左 \(steps) 格"
                        XCTAssertEqual(charactersBeforeCursor, text.count - steps, message)
                        slide(1, count: 1, every: 0.38)
                        settle()
                        XCTAssertEqual(charactersBeforeCursor, text.count - steps + 1, message + "，再右 1 格")
                    }
                }
            }
        }
    }

    func testHostCountingCharactersMovesAsManyCharactersAsWereSent() {
        // 连着滑、步子比回音快：有的格子会等回音不发，发出去几格就要正好走几个字
        var seed: UInt64 = 99
        func random(_ range: ClosedRange<Int>) -> Int {
            seed = seed &* 6364136223846793005 &+ 1442695040888963407
            return range.lowerBound + Int((seed >> 33) % UInt64(range.count))
        }
        let pieces = ["你", "a", "😀", "👨‍👩‍👧", "🇨🇳", "👍🏽"]
        for round in 0..<300 {
            let one = pieces[random(2...pieces.count - 1)]
            let text = (0..<random(8...30)).map { _ in round % 2 == 0 ? one : pieces[random(0...pieces.count - 1)] }.joined()
            start(text)
            host.countsCharacters = true
            host.echoesOldContextFirst = round % 3 == 0
            host.latency = Double(random(6...25)) / 1000
            var sent = 0
            for _ in 0..<random(3...10) {
                if controller.moveCursor(byCharacterOffset: -1) { sent += 1 }
                host.advance(Double(random(4...30)) / 1000)
            }
            settle()
            XCTAssertEqual(text.count - charactersBeforeCursor, min(sent, text.count), "第 \(round) 轮：\(text)")
        }
    }

    func testSlowHostEndsOnABoundary() {
        // 宿主卡住，回音比 0.3 秒还晚：早先的移动这时才执行，光标不能留在字中间
        for text in ["a👍🏽😀", Self.sample, "好👨‍👩‍👧😀😀"] {
            for (latency, interval) in [(0.4, 0.35), (0.4, 0.1), (0.35, 0.33), (0.08, 0.06)] {
                start(text)
                host.latency = latency
                slide(-1, count: 4, every: interval)
                host.advance(3)
                XCTAssertTrue(host.boundaries.contains(host.cursor), "\(text) 延迟 \(latency) 间隔 \(interval)：停在 \(host.cursor)")
            }
        }
        // 没有卡到重读的程度时，一路都在边界上
        start(Self.sample)
        host.latency = 0.4
        slide(-1, count: 4, every: 0.35)
        host.advance(3)
        XCTAssertEqual(host.rests, [23, 22, 18, 17, 13])
    }

    func testLateAnswerToAProbeEndsOnABoundary() {
        let text = String(repeating: "好👨‍👩‍👧好😀👍🏽好", count: 6)
        for window in [3, 7, 12, 20] {
            for (latency, interval) in [(0.08, 0.06), (0.12, 0.07), (0.2, 0.06), (0.012, 0.016)] {
                for step in [-1, 1] {
                    start(text, cursor: step < 0 ? text.utf16.count : 0)
                    host.window = window
                    host.latency = latency
                    slide(step, count: 30, every: interval)
                    host.advance(3)
                    XCTAssertTrue(host.boundaries.contains(host.cursor),
                                  "窗口 \(window) 延迟 \(latency) 间隔 \(interval) 方向 \(step)：停在 \(host.cursor)")
                }
            }
        }
    }

    func testSlideStartingWithASelectionEndsOnABoundary() {
        // 选中的文字不在光标两边的文字里，宿主从选区哪一头起算也不一定
        for (text, selection) in [("好啊😀", 1..<2), ("😀啊好", 2..<3), ("好👍🏽啊😀x", 1..<6), ("😀😀啊😀😀", 4..<5)] {
            for collapsesToEnd in [true, false] {
                for step in [-1, 1, -2, 2] {
                    start(text, cursor: selection.upperBound)
                    host.selection = selection
                    host.selectionCollapsesToEnd = collapsesToEnd
                    slide(step, count: 1, every: 0.38)
                    settle()
                    XCTAssertTrue(host.boundaries.contains(host.cursor),
                                  "\(text) 选中 \(selection) 从末尾起算 \(collapsesToEnd) 移 \(step)：停在 \(host.cursor)")
                }
            }
        }
    }

    func testHostWithConstantContextGetsTheStepsUnchanged() {
        // 上下文不随光标变、也不通知：试探一次没有回应以后，照原样交给宿主
        start(String(repeating: "x", count: 60), cursor: 50)
        host.constantContext = " "
        host.notifies = false
        slide(-1, count: 40, every: 0.016)
        XCTAssertLessThanOrEqual(host.offsets.reduce(0, +), -30)
        let sent = host.offsets.count
        slide(-3, count: 1, every: 0.016)
        XCTAssertEqual(Array(host.offsets[sent...]), [-3])
    }

    func testEndOfTextThenBackMovesByCharacters() {
        start(Self.sample)
        slide(1, count: 8, every: 0.03)
        settle()
        slide(-1, count: 3, every: 0.03)
        settle()
        XCTAssertEqual(host.cursor, 17)
        slide(-1, count: 20, every: 0.03)
        settle()
        slide(1, count: 2, every: 0.03)
        settle()
        XCTAssertEqual(host.cursor, 3)
        assertRestsOnBoundaries()
    }

    /// 随机的文字、窗口、延迟、步长和间隔（固定种子）
    func testSlowWebHostDoesNotStayMistakenForAUnitHost() {
        // 网页慢到几步的回音叠在一起时，可能一时认成按单位计。认错不能留到以后：宿主恢复正常后每一格仍然只走一个字
        for latency in [0.04, 0.06, 0.08, 0.1] {
            for interval in [0.016, 0.027, 0.04] {
                start("哈哈哈❤️哈❤️好好😀好好👨‍👩‍👧好好好好好好好好好好", cursor: 2)
                host.countsCharacters = true
                host.echoesOldContextFirst = true
                host.latency = latency
                slide(1, count: 8, every: interval)
                settle()
                host.latency = 0.01
                for direction in [-1, 1] {
                    for step in 1...6 {
                        let before = charactersBeforeCursor
                        slide(direction, count: 1, every: 0.5)
                        XCTAssertEqual(charactersBeforeCursor, before + direction,
                                       "延迟 \(latency) 间隔 \(interval) 方向 \(direction) 第 \(step) 格")
                    }
                }
            }
        }
    }

    func testOldContextReportIsNotTakenForTheEchoOfAReturnMove() {
        // 表情旁边很快地走出去又走回来：网页先报的那一遍旧上下文，和「走回来以后」的位置是同一个，不能当成回音
        start("😀好好😀好😀好😀好", cursor: 2)
        host.countsCharacters = true
        host.echoesOldContextFirst = true
        host.latency = 0.01
        controller.moveCursor(byCharacterOffset: -1)
        host.advance(0.008)
        controller.moveCursor(byCharacterOffset: 1)
        settle()
        XCTAssertEqual(charactersBeforeCursor, 1)
        for expected in 2...6 {
            slide(1, count: 1, every: 0.5)
            XCTAssertEqual(charactersBeforeCursor, expected)
        }
    }

    func testVerySlowUnitHostIsNotLeftInsideACharacter() {
        // 系统输入框慢到每次移动 0.3 秒以后才生效：早先的移动这时才落地，落点可能碰巧像「按字数计」。
        // 光标一旦报在字中间，就说明它按单位计：走完这个字，之后按单位算
        start("😀😀好")
        host.latency = 0.377
        controller.moveCursor(byCharacterOffset: -1)
        host.advance(0.06)
        controller.moveCursor(byCharacterOffset: -2)
        host.advance(0.33)
        controller.moveCursor(byCharacterOffset: -1)
        settle()
        settle()
        XCTAssertEqual(host.cursor, 0)
        host.latency = 0.012
        for expected in [2, 4, 5] {
            slide(1, count: 1, every: 0.5)
            XCTAssertEqual(host.cursor, expected)
        }
        // 途中那一下认错时光标会经过字中间（下一次回音就走完），所以这里只看最后停在哪，不看经过的位置
    }

    func testHostThatNeverNotifiesStillGetsMostSteps() {
        // 光标动了不通知键盘、但读得到新位置的宿主：等不到回音，就自己读一次，不能一直等下去
        for interval in [0.016, 0.03, 0.06] {
            start(String(repeating: "好", count: 34) + "😀好")
            host.notifies = false
            slide(-1, count: 30, every: interval)
            settle()
            XCTAssertGreaterThanOrEqual(36 - charactersBeforeCursor, 25, "间隔 \(interval)")
            assertRestsOnBoundaries("间隔 \(interval)")
        }
    }

    func testRandomSlidesStayOnBoundaries() {
        var seed: UInt64 = 20261228
        func random(_ range: ClosedRange<Int>) -> Int {
            seed = seed &* 6364136223846793005 &+ 1442695040888963407
            return range.lowerBound + Int((seed >> 33) % UInt64(range.count))
        }
        let pieces = ["你", "好", "a", "\n", "😀", "👨‍👩‍👧", "🇨🇳", "👍🏽", "❤️", "e\u{301}", "1️⃣"]
        for round in 0..<1000 {
            let text = (0..<random(1...80)).map { _ in pieces[random(0...pieces.count - 1)] }.joined()
            start(text)
            host.countsCharacters = round % 5 == 4
            host.window = random(0...1) == 0 ? 500 : random(60...120)
            host.latency = Double(random(2...25)) / 1000
            for _ in 0..<random(1...6) {
                let step = [-3, -2, -1, -1, 1, 1, 2, 3][random(0...7)]
                slide(step, count: random(1...20), every: Double(random(2...40)) / 1000)
                if random(0...2) == 0 { settle() }
            }
            settle()
            XCTAssertTrue(host.boundaries.contains(host.cursor), "第 \(round) 轮：\(text)")
            // 窗口很小、宿主又慢时，途中可能经过窗口边上切开的字，但停下来时一定走完
            if host.window == 500 { assertRestsOnBoundaries("第 \(round) 轮：\(text)") }
        }
    }

    func testUnusualTextDoesNotCrash() {
        let texts = ["שלום👋🏽 עולם", "مرحبا‏ 🇸🇦 بك", "e\u{301}\u{302}\u{200D}\u{FE0F}", "a\r\nb\r\n", "नमस्ते", "\u{FFFD}\u{FFFD}😀", "", "🇨🇳🇯🇵🇫", "한국어\u{1112}\u{1161}\u{11AB}"]
        for text in texts {
            start(text)
            slide(-1, count: 20, every: 0.008)
            settle()
            slide(2, count: 20, every: 0.008)
            settle()
            assertRestsOnBoundaries(text)
        }
    }
}
