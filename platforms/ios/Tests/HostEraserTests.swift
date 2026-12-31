import XCTest

/// 删光标前的文字并记准删掉的是什么。假输入框的规律见 PredictingTextHost
final class HostEraserTests: XCTestCase {
    private final class Session {
        let host: PredictingTextHost
        let eraser: HostEraser
        /// 按原来的先后，删掉的全部文字
        var erased = ""
        var mismatches = 0
        var failedRestores = 0

        init(_ host: PredictingTextHost) {
            self.host = host
            eraser = HostEraser(output: { host }, now: { host.time }, schedule: { host.schedule($0, $1) })
            eraser.onErase = { [unowned self] in self.erased = $0 + self.erased }
            eraser.onMismatch = { [unowned self] in
                self.mismatches += 1
                self.erased = ""
            }
            eraser.onRestoreFailed = { [unowned self] in self.failedRestores += 1 }
            eraser.nextPiece = { [unowned self] in
                guard !self.erased.isEmpty else { return nil }
                return String(self.erased.removeFirst())
            }
            host.onChange = { [unowned self] in self.eraser.hostDidChange() }
        }

        func putAllBack() {
            let text = erased
            erased = ""
            eraser.restore(text)
        }
    }

    /// 长文字不一样时，只报长度和从哪里开始不同
    private func assertSame(_ a: String, _ b: String, _ note: String, line: UInt = #line) {
        guard a != b else { return }
        let common = zip(a, b).prefix { $0 == $1 }.count
        XCTFail("\(note)：\(a.count) 字和 \(b.count) 字，前 \(common) 字相同，之后 \(a.dropFirst(common).prefix(8)) / \(b.dropFirst(common).prefix(8))",
                line: line)
    }

    private static let long = (0..<40).map { "第\($0)句话，今天👨‍👩‍👧‍👦一起去吃火锅🇨🇳好不好？" }.joined()

    private func hosts(_ text: String, before: String? = nil) -> [(name: String, host: PredictingTextHost)] {
        let web = PredictingTextHost(text, before: before, window: 14)
        web.isWeb = true
        let slow = PredictingTextHost(text, before: before)
        slow.operationTime = 0.004
        slow.reportTime = 0.09
        let verySlow = PredictingTextHost(text, before: before)
        verySlow.operationTime = 0.012
        verySlow.reportTime = 0.12
        let silent = PredictingTextHost(text, before: before)
        silent.notifies = false
        let sentences = PredictingTextHost(text, before: before, window: 400)
        sentences.givesSentences = true
        let uneven = PredictingTextHost(text, before: before, window: 400)
        uneven.givesSentences = true
        uneven.hidesEarlierSentences = { $0 % 3 != 0 }
        let single = PredictingTextHost(text, before: before, window: 400)
        single.givesSentences = true
        single.hidesEarlierSentences = { _ in true }
        return [("系统的输入框", PredictingTextHost(text, before: before)), ("只给两句", sentences), ("时多时少", uneven), ("开头只给一句", single),
                ("网页", web), ("慢的宿主", slow), ("很慢的宿主", verySlow), ("不通知的宿主", silent)]
    }

    // MARK: - 清空

    func testClearingRemembersEverythingBeyondTheVisiblePart() {
        for (name, host) in hosts(Self.long + "光标后面的字", before: Self.long) {
            let session = Session(host)
            session.eraser.press()
            session.eraser.erase(5000, reach: .seen)
            host.advance(60)
            assertSame(host.text, "光标后面的字", name)
            assertSame(session.erased, Self.long, name)
            XCTAssertEqual(session.mismatches, 0, name)
            XCTAssertEqual(host.deletions, Self.long.count, "\(name)：不能多删")

            session.putAllBack()
            host.advance(1)
            assertSame(host.textBefore, Self.long, name)
            XCTAssertEqual(host.textAfter, "光标后面的字", "\(name)：光标要回到原处")
            XCTAssertEqual(host.insertions.count, 1, "\(name)：一次写回去")
        }
    }

    /// 光标停在前面某一句的末尾：光标在那里时，系统只给后面紧跟着的空格、引号；移开一格就给后面整整一句。
    /// 不能当成用户点了别处，也不能把光标留在别处
    func testClearingFromASentenceEndRemembersEverything() {
        let head = "We met at the station this morning. The weather was fine, so nobody took a taxi. Anna brought coffee and we talked for an hour."
        let chinese = Self.long + "她说：“改天再来吧。"
        for (before, tail) in [(head, " Then we all went home. See you soon."), (head, " "), (chinese, "”他点点头。后来呢"), (chinese, "”"),
                               (Self.long, "）的事"), (Self.long, " 然后\n下一段")] {
            for (name, host) in hosts(before + tail, before: before) {
                let session = Session(host)
                session.eraser.press()
                session.eraser.erase(5000, reach: .seen)
                host.advance(60)
                XCTAssertFalse(session.eraser.isLooking, name)
                assertSame(host.textBefore, "", name)
                XCTAssertEqual(host.textAfter, tail, name)
                guard host.notifies else { continue }
                XCTAssertEqual(session.mismatches, 0, "\(name) \(tail)")
                assertSame(session.erased, before, name)
                session.putAllBack()
                host.advance(5)
                assertSame(host.textBefore, before, "\(name) 撤销")
                XCTAssertEqual(host.textAfter, tail, name)
            }
        }
    }

    /// 有的行以空格开头，有的是空行：左移跨过它们时光标两边常常看不出变化，也要删得到、记得准
    func testLinesThatStartWithASpaceAndEmptyLinesAreCleared() {
        for text in ["要买的东西。\n 牛奶两盒鸡蛋十个", "\n 牛奶两盒鸡蛋十个", "第一行\n\n 第三行\n\n\n第六行。", "\n牛奶两盒", "\n\n\n尾巴"] {
            for (name, host) in hosts(text) where host.notifies {
                let session = Session(host)
                session.eraser.press()
                session.eraser.erase(1000, reach: .seen)
                host.advance(20)
                XCTAssertFalse(session.eraser.isLooking, name)
                assertSame(host.text, "", "\(name) \(text)")
                XCTAssertEqual(session.mismatches, 0, "\(name) \(text)")
                session.putAllBack()
                host.advance(5)
                assertSame(host.text, text, "\(name) 撤销")
            }
        }
    }

    /// 清空到一半，应用自己把输入框清空或者换掉了（点了搜索框的叉、消息发出去了）：停下来，光标不能一直左右动
    func testClearingStopsWhenTheAppReplacesTheText() {
        let sentences = (0..<30).map { "第\($0)句话，今天下午三点在公司开会。" }.joined()
        let lines = (0..<30).map { "第\($0)行，买牛奶\n" }.joined()
        for text in [sentences, lines] {
            for replacement in ["", "应用换上的一段文字。后面还有一句"] {
                for index in hosts(text).indices {
                    for wait in stride(from: 0.02, through: 1.2, by: 0.05) {
                        let (name, host) = hosts(text)[index], session = Session(host)
                        session.eraser.press()
                        session.eraser.erase(1000, reach: .seen)
                        host.advance(wait)
                        host.replaceAll(with: replacement)
                        host.advance(10)
                        let moves = host.moves
                        host.advance(20)
                        XCTAssertFalse(session.eraser.isLooking, "\(name) \(wait)")
                        XCTAssertEqual(host.moves, moves, "\(name) \(wait)：还在一直左右移")
                    }
                }
            }
        }
    }

    /// 一句话比一批还长：删过一批以后看得见的开头没有变，不等于到头了
    func testLongSentencesDoNotLookLikeTheStart() {
        let text = "第一句。第二句。" + String(repeating: "这是很长的一句话", count: 15) + "，还没有完"
        for (name, host) in hosts(text) {
            let session = Session(host)
            session.eraser.press()
            session.eraser.erase(1000, reach: .seen)
            host.advance(30)
            assertSame(host.text, "", name)
            assertSame(session.erased, text, name)
            XCTAssertEqual(host.deletions, text.count, name)
            XCTAssertTrue(session.eraser.isAtStart, name)
        }
    }

    /// 短短几句，每句都在开头附近：系统常常只给光标所在的那一句
    func testShortSentencesNearTheStartAreAllCleared() {
        for text in ["第一句。第二句。第三句，还没写完", "没有标点的第一段\n第二段", "好。好。好。", "\n\n三", "👨‍👩‍👧‍👦。🇨🇳！👍🏽"] {
            for (name, host) in hosts(text + "后", before: text) {
                let session = Session(host)
                session.eraser.press()
                session.eraser.erase(1000, reach: .seen)
                host.advance(5)
                assertSame(host.text, "后", "\(name) \(text)")
                assertSame(session.erased, text, "\(name) \(text)")
                XCTAssertEqual(session.mismatches, 0, "\(name) \(text)")
                session.putAllBack()
                host.advance(1)
                assertSame(host.textBefore, text, "\(name) \(text)")
                XCTAssertEqual(host.textAfter, "后", "\(name) \(text)")
            }
        }
    }

    /// 停在系统那一段用完的地方：之后隔多久再删、放回，都接得上
    func testStoppingWhereTheSystemShowsNothingKeepsTheRecord() {
        let text = "第一句话有一点长。第二句"
        for pause in [0.0, 0.01, 0.3, 5] {
            for count in 1...11 {
                let host = PredictingTextHost(text, window: 400)
                host.givesSentences = true
                host.hidesEarlierSentences = { _ in true }
                let session = Session(host)
                session.eraser.press()
                session.eraser.erase(count, reach: .unseen)
                host.advance(1)
                host.advance(pause)
                session.eraser.press()
                host.advance(pause)
                assertSame(session.erased, String(text.suffix(min(text.count, count + 2))), "\(pause) \(count)")
                session.putAllBack()
                host.advance(1)
                assertSame(host.text, text, "\(pause) \(count)")
                XCTAssertEqual(session.mismatches, 0, "\(pause) \(count)")
            }
        }
    }

    func testClearingStopsAtTheLimit() {
        let host = PredictingTextHost(Self.long)
        let session = Session(host)
        session.eraser.press()
        session.eraser.erase(200, reach: .seen)
        host.advance(10)
        assertSame(session.erased, String(Self.long.suffix(201)), "删掉的")
        assertSame(host.text, String(Self.long.dropLast(201)), "剩下的")
    }

    func testClearingAShortTextNeverMovesTheCursorAway() {
        for text in ["一", "一二", "👨‍👩‍👧‍👦", "你好，世界"] {
            for (name, host) in hosts(text + "后", before: text) {
                let session = Session(host)
                session.eraser.press()
                session.eraser.erase(1000, reach: .seen)
                host.advance(3)
                assertSame(host.text, "后", "\(name) \(text)")
                XCTAssertEqual(host.textAfter, "后", "\(name) \(text)")
                assertSame(session.erased, text, "\(name) \(text)")
                XCTAssertFalse(session.eraser.isLooking, name)
                // 放回去照样在原处
                session.putAllBack()
                host.advance(1)
                assertSame(host.textBefore, text, "\(name) \(text)")
            }
        }
    }

    // MARK: - 逐字

    /// 一步一步滑，间隔和真手指差不多：每一步删的都记得住，往回滑一个个放回来
    func testSlidingBackAndForthIsExact() {
        for (name, host) in hosts(Self.long) {
            let session = Session(host)
            session.eraser.press()
            for _ in 0..<119 {
                session.eraser.erase(1, reach: .unseen)
                host.advance(0.02)
            }
            host.advance(2)
            assertSame(session.erased, String(Self.long.suffix(120)), name)
            assertSame(host.text, String(Self.long.dropLast(120)), name)
            for _ in 0..<70 {
                session.eraser.putBack(1)
                host.advance(0.02)
            }
            for _ in 0..<30 {
                session.eraser.erase(1, reach: .unseen)
                host.advance(0.02)
            }
            host.advance(2)
            assertSame(host.text, String(Self.long.dropLast(80)), name)
            assertSame(session.erased, String(Self.long.suffix(80)), name)
            XCTAssertEqual(session.mismatches, 0, name)
        }
    }

    func testGivingBackWhileWaitingForTheHostFirstCancelsWhatIsNotDeletedYet() {
        let text = String(repeating: "字", count: 20) + "abcde"
        let host = PredictingTextHost(text, window: 5)
        host.reportTime = 0.1
        let session = Session(host)
        session.eraser.press()
        session.eraser.erase(6, reach: .unseen)
        XCTAssertTrue(session.eraser.isLooking)
        session.eraser.putBack(4)
        host.advance(2)
        XCTAssertEqual(host.text, String(text.dropLast(3)))
        XCTAssertEqual(session.erased, "cde")
    }

    func testLiftingTheFingerDropsWhatIsNotDeletedYet() {
        let text = String(repeating: "字", count: 40)
        let host = PredictingTextHost(text, window: 5)
        host.reportTime = 0.1
        let session = Session(host)
        session.eraser.press()
        session.eraser.erase(20, reach: .unseen)
        session.eraser.dropBacklog()
        host.advance(2)
        XCTAssertEqual(host.text.count, text.count - 4, "看得见的删掉了，等着的不删了")
        XCTAssertEqual(session.erased.count, 4)
        XCTAssertEqual(host.textAfter, "")
    }

    // MARK: - 到头了

    func testHoldingAtTheStartStillAsksTheHost() {
        let host = PredictingTextHost("• 甲", before: "• 甲")
        let session = Session(host)
        session.eraser.press()
        for _ in 0..<10 {
            session.eraser.erase(1, reach: .pastStart)
            host.advance(0.08)
        }
        XCTAssertEqual(host.text, "")
        XCTAssertGreaterThan(host.deletions, 5, "到头以后照样让宿主删，列表符号由它决定")
        XCTAssertEqual(session.erased, "• 甲")
        XCTAssertEqual(session.mismatches, 0)
        XCTAssertTrue(session.eraser.isAtStart)
    }

    func testSlidingAtTheStartDoesNothing() {
        let host = PredictingTextHost("甲乙", before: "甲乙")
        let session = Session(host)
        session.eraser.press()
        session.eraser.erase(5, reach: .unseen)
        host.advance(1)
        let deletions = host.deletions
        session.eraser.erase(5, reach: .unseen)
        host.advance(1)
        XCTAssertEqual(host.deletions, deletions)
        XCTAssertEqual(session.erased, "甲乙")
    }

    // MARK: - 看不见、不理会的宿主

    func testAFieldThatNeverShowsItsTextIsDeletedWithoutARecord() {
        let host = PredictingTextHost("看不见的文字")
        host.givesContext = false
        let session = Session(host)
        session.eraser.press()
        session.eraser.erase(2, reach: .unseen)
        host.advance(1)
        XCTAssertEqual(host.text, "看不见")
        XCTAssertEqual(host.moves, 0, "看不见文字时光标不能乱动")
        XCTAssertEqual(session.erased, "")
        XCTAssertFalse(session.eraser.mayHaveText, "不知道有没有字，不提供清空")
    }

    func testAFieldThatIgnoresCursorMovesIsStillDeleted() {
        let text = String(repeating: "字", count: 20)
        let host = PredictingTextHost(text, window: 6)
        host.ignoresMoves = true
        let session = Session(host)
        session.eraser.press()
        for _ in 0..<12 {
            session.eraser.erase(1, reach: .pastStart)
            host.advance(0.5)
        }
        XCTAssertLessThan(host.text.count, text.count - 8)
        // 中间有几个没看见就删掉了：之前删的不能再放回来
        XCTAssertGreaterThan(session.mismatches, 0)
        XCTAssertTrue(text.hasSuffix(session.erased))
    }

    // MARK: - 对不上

    func testMovingTheCursorElsewhereForgetsTheRecord() {
        let host = PredictingTextHost("前面的话。后面的话。", before: "前面的话。后面的话。")
        let session = Session(host)
        session.eraser.press()
        host.advance(0.1)
        XCTAssertEqual(session.erased, "。")
        host.tap(before: "前面的")
        host.advance(0.2)
        XCTAssertEqual(session.mismatches, 1)
        session.eraser.press()
        host.advance(0.1)
        XCTAssertEqual(session.erased, "的")
        XCTAssertEqual(host.text, "前面话。后面的话")
    }

    func testSentMessageIsNotPutBack() {
        let host = PredictingTextHost("一句话")
        let session = Session(host)
        session.eraser.press()
        host.advance(0.1)
        host.notifies = false
        host.replaceAll(with: "")
        session.putAllBack()
        host.advance(1)
        XCTAssertEqual(host.text, "")
        XCTAssertEqual(session.failedRestores, 1)
        XCTAssertEqual(session.mismatches, 1)
    }

    /// 正看着前面时用户点了别处：不再删。已经让它移回来的那一格收不回来，光标最多差一格
    func testTappingElsewhereWhileLookingStopsDeleting() {
        let text = String(repeating: "前", count: 30) + String(repeating: "后", count: 30)
        for wait in stride(from: 0.012, through: 0.2, by: 0.004) {
            let host = PredictingTextHost(text, window: 5)
            host.reportTime = 0.05
            let session = Session(host)
            session.eraser.press()
            session.eraser.erase(20, reach: .seen)
            XCTAssertTrue(session.eraser.isLooking)
            host.advance(wait)
            let deletions = host.deletions
            host.tap(before: String(repeating: "前", count: 10))
            host.advance(3)
            // 点的那一下，宿主可能还有已经交代的几个没删完
            XCTAssertLessThanOrEqual(abs(host.textBefore.count - 10), 6, "\(wait)")
            XCTAssertLessThanOrEqual(host.deletions - deletions, 5, "\(wait)：最多删掉它报来之前看得见的几个")
            XCTAssertEqual(host.text.count + session.erased.count, session.mismatches == 0 ? 60 : host.text.count, "\(wait)")
            XCTAssertFalse(session.eraser.isLooking, "\(wait)")
        }
    }

    /// 正看着前面时用户点到了最前面：看完就停，不能等一个不会来的回应
    func testTappingTheVeryFrontWhileLookingEndsTheLook() {
        let text = "👨‍👩‍👧‍👦今天开会。" + String(repeating: "明天下午三点在公司，", count: 12)
        func check(_ name: String, _ host: PredictingTextHost, tapping front: String, after wait: TimeInterval) {
            let session = Session(host)
            session.eraser.press()
            session.eraser.erase(1000, reach: .seen)
            host.advance(wait)
            host.tap(before: front)
            host.advance(15)
            let moves = host.moves
            host.advance(20)
            XCTAssertFalse(session.eraser.isLooking, "\(name) \(wait)")
            XCTAssertEqual(host.moves, moves, "\(name) \(wait)")
        }
        for front in ["", "👨‍👩‍👧‍👦"] {
            for index in hosts(text).indices {
                for wait in stride(from: 0.002, through: 0.2, by: 0.009) {
                    let (name, host) = hosts(text)[index]
                    check(name, host, tapping: front, after: wait)
                }
            }
            // 做得快、报得慢的，要紧的只有左移以后那十几毫秒
            for wait in stride(from: 0.002, through: 0.2, by: 0.003) {
                let host = PredictingTextHost(text, window: 400)
                host.givesSentences = true
                host.operationTime = 0.0005
                host.reportTime = 0.02
                check("做得快报得慢", host, tapping: front, after: wait)
            }
        }
    }

    /// 前面已经没有字了还按着：宿主这时给光标后面更长的一段，不是光标动了，不能跟着多移一格
    func testMoreTextAfterTheCursorIsNotAMove() {
        for before in ["改天。", "今天开会，他说：“改日期。", "We met at the station."] {
            for tail in ["”他点点头，走了。", " Then we all went home.", "\n下一段"] {
                let silentWeb = PredictingTextHost(before + tail, before: before, window: 18)
                silentWeb.isWeb = true
                silentWeb.notifies = false
                silentWeb.operationTime = 0.006
                silentWeb.reportTime = 0.08
                for (name, host) in hosts(before + tail, before: before) + [("不通知的网页", silentWeb)] {
                    let session = Session(host), gap = name == "不通知的网页" ? 0.05 : 0.3
                    for _ in 0..<30 {
                        session.eraser.press()
                        session.eraser.erase(1, reach: .pastStart)
                        host.advance(gap)
                    }
                    host.advance(6)
                    session.eraser.forget()
                    host.insertText("新")
                    host.advance(1)
                    XCTAssertEqual(host.text, "新" + tail, name)
                }
            }
        }
    }

    /// 前面一个字都看不见、刚左移就打字：宿主还来不及说动没动。光标后没有字时，移回去总是对的
    func testTypingRightAfterAnUnseenMoveLandsInPlace() {
        for wait in stride(from: 0, through: 0.4, by: 0.004) {
            let host = PredictingTextHost("今天开会。好", window: 400)
            host.givesSentences = true
            host.hidesEarlierSentences = { _ in true }
            let session = Session(host)
            session.eraser.press()
            session.eraser.erase(1, reach: .pastStart)
            host.advance(wait)
            session.eraser.forget()
            host.insertText("新")
            host.advance(3)
            XCTAssertEqual(host.text.last, "新", "\(wait)")
            XCTAssertTrue("今天开会。好".hasPrefix(host.text.dropLast()), "\(wait)：\(host.text)")
        }
    }

    /// 已经在最前面、左移不动，宿主也不吭声：过一会儿就知道没动，不能多往右移一格跑到下一行去
    func testSilenceAfterAnUnseenMoveMeansTheStart() {
        for wait in stride(from: 0.16, through: 0.5, by: 0.01) {
            let host = PredictingTextHost("好\n下一段", before: "好", window: 400)
            host.givesSentences = true
            host.notifiesUnmoved = false
            let session = Session(host)
            for _ in 0..<2 {
                session.eraser.press()
                session.eraser.erase(1, reach: .pastStart)
                host.advance(0.05)
            }
            host.advance(wait)
            session.eraser.forget()
            host.insertText("新")
            host.advance(3)
            XCTAssertEqual(host.text, "新\n下一段", "\(wait)")
        }
    }

    /// 连着点，这一下要删的是看得见的最后一个字：先看清它前面还有什么再删，记录才接得上
    func testQuickTapsAreRecordedAcrossTheVisibleStart() {
        for (name, host) in hosts("今天开会。明天见") where host.notifies {
            let session = Session(host)
            for _ in 0..<6 {
                session.eraser.press()
                host.advance(0.25)
            }
            host.advance(3)
            XCTAssertEqual(host.text, "今天", name)
            XCTAssertEqual(session.mismatches, 0, name)
            XCTAssertEqual(session.erased, "开会。明天见", name)
        }
    }

    func testDeletedSelectionIsNotRecorded() {
        let host = PredictingTextHost("一二三四")
        let session = Session(host)
        session.eraser.press()
        host.advance(0.1)
        host.selectedText = "二三"
        session.eraser.press()
        host.advance(0.1)
        XCTAssertEqual(host.deletions, 2)
        XCTAssertEqual(session.erased, "", "选区删掉以后，之前的也接不上了")
        XCTAssertEqual(host.moves, 0)
    }

    func testMentionDeletedAsAWholeIsRecordedAsAWhole() {
        let host = PredictingTextHost("告诉@小明 ")
        host.tokens = ["@小明 "]
        let session = Session(host)
        session.eraser.press()
        host.advance(0.3)
        XCTAssertEqual(host.text, "告诉")
        XCTAssertEqual(session.erased, "@小明 ")
        session.eraser.press()
        host.advance(0.1)
        XCTAssertEqual(host.text, "告")
        session.putAllBack()
        host.advance(0.1)
        XCTAssertEqual(host.text, "告诉@小明 ")
        XCTAssertEqual(session.mismatches, 0)
    }

    // MARK: - 打断

    /// 光标正停在左边一格时打了字：先回到原处再写，写进去的字、放回去的字都不错位
    func testTypingWhileLookingReturnsTheCursorFirst() {
        for (name, host) in hosts(String(repeating: "字", count: 60) + "尾", before: String(repeating: "字", count: 60)) {
            for wait in stride(from: 0, through: 0.12, by: 0.003) {
                let copy = PredictingTextHost(host.text, before: host.textBefore, window: 8)
                copy.isWeb = host.isWeb
                copy.operationTime = host.operationTime
                copy.reportTime = host.reportTime
                copy.notifies = host.notifies
                let session = Session(copy)
                session.eraser.press()
                session.eraser.erase(20, reach: .seen)
                copy.advance(wait)
                session.eraser.forget()
                copy.insertText("新")
                copy.advance(2)
                XCTAssertTrue(copy.textBefore.hasSuffix("新"), "\(name) \(wait)")
                XCTAssertEqual(copy.textAfter, "尾", "\(name) \(wait)")
                XCTAssertEqual(copy.textBefore.count + session.erased.count, 61, "\(name) \(wait)")
            }
        }
    }

    /// 前面一个字都看不见时左移去看，宿主已经照做、还没安静下来，就打了一个字：光标要先回到原处
    func testTypingRightAfterTheHostMovedTheCursorReturnsItFirst() {
        for (name, host) in hosts(Self.long + "光标后面的字", before: Self.long) where host.notifies {
            let session = Session(host)
            // 一下一下慢慢点，看得见的删完了，系统不会自己补
            while host.documentContextBeforeInput != nil {
                session.eraser.press()
                host.advance(1.5)
                guard host.deletions < 200 else { break }
            }
            guard host.documentContextBeforeInput == nil else { continue }
            let rest = host.textBefore
            session.eraser.erase(1, reach: .unseen)
            while host.documentContextBeforeInput == nil { host.advance(0.001) }
            XCTAssertTrue(session.eraser.isLooking, name)
            session.eraser.forget()
            host.insertText("字")
            host.advance(5)
            assertSame(host.textBefore, rest + "字", name)
            XCTAssertEqual(host.textAfter, "光标后面的字", name)
        }
    }

    /// 正等着宿主时又按了一下，还没来得及删就撤销：放回去的一个字都不能少
    func testRestoringCancelsAPressThatHasNotDeletedYet() {
        for (name, host) in hosts(Self.long + "光标后面的字", before: Self.long) {
            let session = Session(host)
            session.eraser.press()
            session.eraser.erase(300, reach: .seen)
            while host.deletions < 100 { host.advance(0.001) }
            while !session.eraser.isLooking { host.advance(0.001) }
            session.eraser.dropBacklog()
            session.eraser.press()
            session.putAllBack()
            host.advance(5)
            assertSame(host.textBefore, Self.long, name)
            XCTAssertEqual(host.textAfter, "光标后面的字", name)
        }
    }

    func testRestoreAskedForWhileLookingIsWrittenInTheRightPlace() {
        let text = String(repeating: "甲乙丙丁", count: 20)
        for wait in stride(from: 0, through: 0.2, by: 0.004) {
            for typesOn in [false, true] {
                let host = PredictingTextHost(text + "尾", before: text, window: 9)
                host.reportTime = 0.03
                let session = Session(host)
                session.eraser.press()
                session.eraser.erase(1000, reach: .seen)
                host.advance(wait)
                session.putAllBack()
                if typesOn {
                    session.eraser.forget()
                    host.insertText("新")
                }
                host.advance(3)
                assertSame(host.textBefore, typesOn ? text + "新" : text, "\(wait) \(typesOn)")
                XCTAssertEqual(host.textAfter, "尾", "\(wait) \(typesOn)")
            }
        }
    }

    // MARK: - 随机

    private struct Generator: RandomNumberGenerator {
        var state: UInt64
        mutating func next() -> UInt64 {
            state ^= state << 13
            state ^= state >> 7
            state ^= state << 17
            return state
        }
    }

    /// 随机的文字、宿主和动作：记录没有作废时，剩下的加上删掉的正好是原文；光标后的文字永远不变；清空以后撤销，一字不差
    func testRandomTextsHostsAndGesturesNeverDamageTheText() {
        let pieces = ["今天", "开会", "，", "。", "！", "？", "\n", "👨‍👩‍👧‍👦", "🇨🇳字", "👍🏽", "❤️", "😀", "a", "Hello ", "world. ", "的", "一二三四五六七八", "、", "\n ", "。\n ", "\n\n"]
        // 后面几个是六万个里挑出来的：光标后的文字变长变短也当成动过，只有它们会错
        for seed in Array(UInt64(1)...300) + [8058, 8763, 16386, 21297] {
            var random = Generator(state: seed &* 0x9E37_79B9_7F4A_7C15 | 1)
            for _ in 0..<8 { _ = random.next() }
            func text(_ count: Int) -> String { (0..<count).map { _ in pieces.randomElement(using: &random)! }.joined() }
            // 不以换行开头：前面只有一个换行时，左移过它，光标两边都看不出来
            var before = String(text(.random(in: 1...60, using: &random)).drop(while: \.isNewline))
            var tail = Bool.random(using: &random) ? text(.random(in: 1...5, using: &random)) : ""
            // 三次里有一次停在句末，后面紧跟着空格、引号
            if seed % 3 == 0 {
                before += ["今天。", "met at the station.", "他说：“改天！"].randomElement(using: &random)!
                tail = ["”她点点头", " Then we all went home. ", " ", "”"].randomElement(using: &random)! + tail
            }
            guard !before.isEmpty, (before + tail).count == before.count + tail.count else { continue }

            let kind = Int.random(in: 0..<4, using: &random), phase = Int.random(in: 0..<5, using: &random), every = Int.random(in: 1...4, using: &random)
            let host = PredictingTextHost(before + tail, before: before, window: [18, 24, 240, 400][kind])
            host.isWeb = kind < 2
            host.givesSentences = kind == 3
            host.hidesEarlierSentences = { ($0 + phase) % every == 0 }
            host.operationTime = [0.0005, 0.003, 0.006].randomElement(using: &random)!
            host.reportTime = [0.003, 0.006, 0.02, 0.08].randomElement(using: &random)!
            let session = Session(host)
            var expected = before
            func settle() {
                host.advance(6)
                for _ in 0..<20 where session.eraser.isLooking { host.advance(2) }
            }
            func check(_ note: String) {
                settle()
                XCTAssertFalse(session.eraser.isLooking, "\(seed) \(note)：光标还没有回来")
                assertSame(host.textAfter, tail, "\(seed) \(note) 光标后")
                if session.mismatches + session.failedRestores == 0 { assertSame(host.textBefore + session.erased, expected, "\(seed) \(note)") }
            }
            for _ in 0..<Int.random(in: 1...4, using: &random) {
                session.eraser.press()
                switch Int.random(in: 0..<4, using: &random) {
                case 0:
                    session.eraser.erase(1000, reach: .seen)
                    host.advance(.random(in: 0...0.3, using: &random))
                case 1:
                    for _ in 0..<Int.random(in: 1...40, using: &random) {
                        let count = Int.random(in: -3...4, using: &random)
                        if count > 0 { session.eraser.erase(count, reach: .unseen) } else { session.eraser.putBack(-count) }
                        host.advance(.random(in: 0...0.04, using: &random))
                    }
                    session.eraser.dropBacklog()
                case 2:
                    for _ in 0..<Int.random(in: 1...30, using: &random) {
                        session.eraser.erase(.random(in: 1...3, using: &random), reach: .pastStart)
                        host.advance(0.08)
                    }
                    session.eraser.dropBacklog()
                default:
                    host.advance(.random(in: 0...0.2, using: &random))
                }
                switch Int.random(in: 0..<6, using: &random) {
                case 0, 1:
                    session.putAllBack()
                // 前面一个字都看不见、又正等着宿主时，说不准光标动没动，写在哪里都可能错开一格
                case 2 where !session.eraser.isLooking || host.documentContextBeforeInput != nil:
                    session.eraser.forget()
                    expected = String(expected.unicodeScalars.dropLast(session.erased.unicodeScalars.count)) + "新"
                    session.erased = ""
                    host.insertText("新")
                case 3:
                    check("中途")
                default:
                    break
                }
            }
            check("最后")
            guard session.mismatches + session.failedRestores == 0 else { continue }
            session.eraser.press()
            session.eraser.erase(1000, reach: .seen)
            settle()
            guard session.mismatches == 0 else { continue }
            assertSame(host.textBefore, "", "\(seed) 清空")
            session.putAllBack()
            check("清空再撤销")
        }
    }

    /// 连着点得很快、宿主又慢：点几下就删几个，等宿主的时候点的也要补上
    func testEveryQuickTapDeletesOneCharacter() {
        let text = (0..<12).map { "第\($0)件事情已经说好了。" }.joined()
        for (name, host) in hosts(text) {
            host.reportTime = 0.2
            let session = Session(host)
            for _ in 0..<40 {
                session.eraser.press()
                host.advance(0.1)
            }
            host.advance(6)
            XCTAssertFalse(session.eraser.isLooking, name)
            assertSame(host.text, String(text.dropLast(40)), name)
            guard host.notifies else { continue }
            XCTAssertEqual(session.mismatches, 0, name)
            assertSame(session.erased, String(text.suffix(40)), name)
        }
    }

    /// 别的宿主：没有系统替键盘记着，删了、写了以后要过一会儿才读得到
    func testHostsThatShowChangesLateAreRecordedExactly() {
        let text = String(repeating: "一二三四五六七八九十", count: 12)
        for latency in [0.005, 0.012, 0.03] {
            let host = AsyncTextHost(text)
            host.latency = latency
            host.window = 20
            var erased = "", mismatches = 0
            var timers: [(due: TimeInterval, work: () -> Void)] = []
            let eraser = HostEraser(output: { host }, now: { host.time }, schedule: { timers.append((host.time + $0, $1)) })
            eraser.onErase = { erased = $0 + erased }
            eraser.onMismatch = { mismatches += 1; erased = "" }
            eraser.nextPiece = { erased.isEmpty ? nil : String(erased.removeFirst()) }
            host.onChange = { eraser.hostDidChange() }
            func advance(_ seconds: TimeInterval) {
                let end = host.time + seconds
                while host.time < end {
                    host.advance(0.001)
                    let ready = timers.filter { $0.due <= host.time }
                    timers.removeAll { $0.due <= host.time }
                    ready.forEach { $0.work() }
                }
            }
            eraser.press()
            for _ in 0..<49 {
                eraser.erase(1, reach: .unseen)
                advance(0.02)
            }
            advance(1)
            for _ in 0..<20 {
                eraser.putBack(1)
                advance(0.02)
            }
            advance(1)
            assertSame(host.text, String(text.dropLast(30)), "\(latency)")
            assertSame(erased, String(text.suffix(30)), "\(latency)")
            XCTAssertEqual(mismatches, 0, "\(latency)")
        }
    }
}
