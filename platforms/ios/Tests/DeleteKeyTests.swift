import XCTest

/// 删除键：点按、按住、左右滑、上滑清空、下滑撤销。输入框用 PredictingTextHost，引擎用记录型的假引擎
final class DeleteKeyTests: XCTestCase {
    private var host: PredictingTextHost!
    private var engine: RecordingEngine!
    private var controller: InputController!
    private var notices: [String] = []

    private static let long = (0..<20).map { "第\($0)句：明天下午三点👨‍👩‍👧‍👦在公司开会，记得带电脑。" }.joined()

    private func start(_ text: String, before: String? = nil, traits: FieldTraits = FieldTraits(), window: Int = 30) {
        host = PredictingTextHost(text, before: before, window: window)
        engine = RecordingEngine()
        let engine = self.engine!, host = self.host!
        controller = InputController(makeEngine: { engine })
        controller.output = host
        controller.now = { host.time }
        controller.schedule = { host.schedule($0, $1) }
        controller.onNotice = { [unowned self] in self.notices.append($0) }
        host.onChange = { [unowned self] in
            if self.controller.isLookingBack || !self.controller.isComposing { self.controller.hostTextDidChange() }
        }
        notices = []
        controller.beginField(traits)
    }

    private func type(_ letters: String) {
        letters.forEach { controller.typeLetter($0) }
    }

    /// 按下、做点什么、抬起
    private func press(_ body: () -> Void = {}) {
        controller.backspace()
        body()
        controller.endBackspace()
        host.advance(0.02)
    }

    /// 下滑撤销以后还剩哪些能撤销：再撤销一次，看输入框变成什么
    private func undoAgain() -> String {
        press { if controller.canUndoDeletion { controller.undoDeletion() } }
        host.advance(1)
        return host.text
    }

    private func slide(_ count: Int) {
        _ = controller.slideDelete(by: count)
    }

    private func clear() {
        press { controller.clearBackward() }
        host.advance(30)
    }

    // MARK: - 点按和按住

    func testTapsDeleteOneByOneAndUndoBringsThemAllBack() {
        start("今天天气很好", before: "今天天气")
        press()
        press()
        XCTAssertEqual(host.text, "今天很好")
        XCTAssertNil(controller.undoOffer, "只点了几下，不占工具条")
        // 下滑那次按下时又删了一个，一起放回来
        press {
            XCTAssertTrue(controller.canUndoDeletion)
            controller.undoDeletion()
        }
        // 连着按了三下、只剩一个字，它先看了一眼前面还有没有，回来再写
        host.advance(0.5)
        XCTAssertEqual(host.textBefore, "今天天气")
        XCTAssertEqual(host.textAfter, "很好")
        XCTAssertNil(controller.undoOffer)
        press()
        XCTAssertEqual(host.textBefore, "今天天")
    }

    func testHoldingGetsFasterAndCanBeUndone() {
        start(Self.long)
        controller.backspace()
        host.advance(0.01)
        var lengths = [host.text.count]
        for tick in 0..<36 {
            controller.repeatBackspace(tick: tick)
            host.advance(0.08)
            lengths.append(host.text.count)
        }
        controller.endBackspace()
        let steps = zip(lengths, lengths.dropFirst()).map { $0 - $1 }
        XCTAssertEqual(Array(steps.prefix(12)), Array(repeating: 1, count: 12), "\(steps)")
        XCTAssertLessThanOrEqual(steps.max() ?? 0, 5, "等过宿主以后也不能一口气多删：\(steps)")
        let deleted = Self.long.count - host.text.count
        XCTAssertGreaterThan(deleted, 50, "\(steps)")
        XCTAssertEqual(controller.undoOffer, .deleted(deleted))
        host.advance(1)
        controller.acceptUndoOffer()
        host.advance(1)
        XCTAssertTrue(host.text == Self.long)
        XCTAssertNil(controller.undoOffer)
    }

    func testHoldingStopsAsSoonAsTheFingerIsLifted() {
        start(Self.long)
        controller.backspace()
        for tick in 0..<40 {
            controller.repeatBackspace(tick: tick)
            host.advance(0.08)
        }
        controller.endBackspace()
        let left = host.text.count
        host.advance(3)
        XCTAssertLessThanOrEqual(left - host.text.count, 3)
        XCTAssertEqual(host.textAfter, "")
    }

    /// 按住把拼音删完：停一下再往前删，别一路删进已经打好的文字
    func testHoldingPausesBetweenPinyinAndText() {
        start("你好世界")
        type("nihao")
        controller.backspace()
        for tick in 0..<4 {
            controller.repeatBackspace(tick: tick)
            host.advance(0.08)
        }
        XCTAssertFalse(controller.isComposing)
        for tick in 4..<8 {
            controller.repeatBackspace(tick: tick)
            host.advance(0.08)
        }
        XCTAssertEqual(host.text, "你好世界", "刚删完拼音，先停一停")
        for tick in 8..<14 {
            controller.repeatBackspace(tick: tick)
            host.advance(0.08)
        }
        controller.endBackspace()
        XCTAssertEqual(host.text.count, 0)
        // 一次按下删掉的，一次放回来：文字和拼音都在
        controller.acceptUndoOffer()
        press { controller.undoDeletion() }
        host.advance(1)
        XCTAssertEqual(host.text, "你好世界")
        XCTAssertEqual(engine.buffer, "nihao")
    }

    // MARK: - 左右滑

    func testSlidingDeletesAndSlidingBackRestores() {
        start(Self.long)
        controller.backspace()
        for _ in 0..<40 {
            XCTAssertTrue(controller.slideDelete(by: 1))
            host.advance(0.02)
        }
        host.advance(0.5)
        XCTAssertEqual(host.text, String(Self.long.dropLast(41)))
        for _ in 0..<41 {
            XCTAssertTrue(controller.slideDelete(by: -1))
            host.advance(0.02)
        }
        XCTAssertFalse(controller.slideDelete(by: -1), "都放回来了")
        host.advance(0.5)
        controller.endBackspace()
        XCTAssertTrue(host.text == Self.long)
        XCTAssertNil(controller.undoOffer)
    }

    func testSlidingPastTheStartReportsNothingToDelete() {
        start("一二三后", before: "一二三")
        controller.backspace()
        XCTAssertTrue(controller.slideDelete(by: 5))
        host.advance(1)
        XCTAssertFalse(controller.slideDelete(by: 1), "到头了，不再震动")
        XCTAssertTrue(controller.slideDelete(by: -2))
        host.advance(1)
        controller.endBackspace()
        XCTAssertEqual(host.textBefore, "一二")
        XCTAssertEqual(host.textAfter, "后")
    }

    func testSlidingWhileComposingOnlyTouchesPinyin() {
        start("你好")
        type("shijie")
        controller.backspace()
        XCTAssertEqual(engine.buffer, "shiji")
        XCTAssertTrue(controller.slideDelete(by: 3))
        XCTAssertEqual(engine.buffer, "sh")
        XCTAssertTrue(controller.slideDelete(by: 9))
        XCTAssertFalse(controller.isComposing)
        XCTAssertFalse(controller.slideDelete(by: 1), "拼音删完就停，不碰前面的文字")
        XCTAssertTrue(controller.slideDelete(by: -4))
        XCTAssertEqual(engine.buffer, "shij")
        XCTAssertTrue(controller.slideDelete(by: -9))
        XCTAssertEqual(engine.buffer, "shijie")
        controller.endBackspace()
        XCTAssertEqual(host.text, "你好")
        XCTAssertEqual(host.deletions, 0)
    }

    // MARK: - 清空与撤销

    func testClearingTextAndUndoFromTheToolbar() {
        start(Self.long + "后面的字", before: Self.long)
        clear()
        XCTAssertEqual(host.text, "后面的字")
        XCTAssertEqual(controller.undoOffer, .clearedText)
        controller.acceptUndoOffer()
        host.advance(1)
        XCTAssertTrue(host.textBefore == Self.long)
        XCTAssertEqual(host.textAfter, "后面的字")
        XCTAssertNil(controller.undoOffer)
        XCTAssertTrue(notices.isEmpty)
    }

    /// 光标前已经没有字了：下滑照样能撤销上一次
    func testSlidingDownUndoesTheLastClear() {
        start("一句要紧的话")
        clear()
        XCTAssertEqual(host.text, "")
        press {
            XCTAssertFalse(controller.canClear)
            XCTAssertTrue(controller.canUndoDeletion)
            controller.undoDeletion()
        }
        host.advance(1)
        XCTAssertEqual(host.text, "一句要紧的话")
        XCTAssertEqual(undoAgain(), "一句要紧的话", "撤销过的不会再放一遍")
    }

    func testClearingPinyinKeepsTheTextAndCanBeUndone() {
        start("你好")
        type("shijie")
        clear()
        XCTAssertFalse(controller.isComposing)
        XCTAssertEqual(host.text, "你好")
        XCTAssertEqual(controller.undoOffer, .clearedPinyin)
        controller.acceptUndoOffer()
        XCTAssertEqual(engine.buffer, "shijie", "连按下时删的那个字母一起放回来")
        XCTAssertEqual(host.text, "你好")
        XCTAssertNil(controller.undoOffer)
    }

    func testUndoWorksBackThroughSeparateDeletions() {
        start("甲乙丙丁戊己庚辛壬癸")
        press { slide(2) }
        press { slide(3) }
        host.advance(1)
        XCTAssertEqual(host.text, "甲乙丙")
        press { controller.undoDeletion() }
        host.advance(1)
        XCTAssertEqual(host.text, "甲乙丙丁戊己庚")
        press { controller.undoDeletion() }
        host.advance(1)
        XCTAssertEqual(host.text, "甲乙丙丁戊己庚辛壬癸")
    }

    /// 正在打拼音时下滑只恢复拼音；拼音没了，前面删掉的文字仍然能恢复
    func testUndoWhileComposingOnlyRestoresPinyin() {
        start("一二三四五六七八九十")
        press { slide(4) }
        host.advance(1)
        type("nihao")
        press { slide(2) }
        XCTAssertEqual(engine.buffer, "ni")
        press { controller.undoDeletion() }
        XCTAssertEqual(engine.buffer, "nihao")
        XCTAssertEqual(host.text, "一二三四五")
        clear()
        controller.acceptUndoOffer()
        clear()
        XCTAssertFalse(controller.isComposing)
        // 一次撤销一步：先是刚点掉的那个字，再是清掉的拼音
        press()
        XCTAssertEqual(undoAgain(), "一二三四五")
        XCTAssertFalse(controller.isComposing)
        XCTAssertEqual(undoAgain(), "一二三四五")
        XCTAssertEqual(engine.buffer, "nihao")
    }

    // MARK: - 不再给撤销的时候

    func testWritingSomethingForgetsWhatWasDeleted() {
        start("一二三四五六七八九十甲乙丙丁")
        clear()
        XCTAssertNotNil(controller.undoOffer)
        type("hao")
        XCTAssertNil(controller.undoOffer, "正打着拼音，先不给")
        controller.space()
        XCTAssertNil(controller.undoOffer)
        host.advance(1)
        XCTAssertEqual(undoAgain(), "<hao>")
    }

    func testMovingTheCursorForgetsWhatWasDeleted() {
        start("一二三四五六七八九十甲乙丙丁戊己庚辛后面", before: "一二三四五六七八九十甲乙丙丁戊己庚辛")
        press { slide(12) }
        host.advance(1)
        XCTAssertNotNil(controller.undoOffer)
        controller.moveCursor(byCharacterOffset: 1)
        host.advance(1)
        XCTAssertNil(controller.undoOffer)
    }

    func testTappingElsewhereForgetsWhatWasDeleted() {
        start("一二三四五六七八九十甲乙丙丁戊己庚辛")
        press { slide(11) }
        host.advance(1)
        XCTAssertNotNil(controller.undoOffer)
        host.tap(before: "一二")
        host.advance(0.3)
        XCTAssertNil(controller.undoOffer)
        XCTAssertEqual(undoAgain(), "一二三四五六")
    }

    /// 刚删完就点到上一行的末尾：那里的字正好是原来那段的开头，不能当成宿主多删了几个
    func testTappingTheEndOfAnEarlierLineForgetsWhatWasDeleted() {
        start("牛奶一盒\n鸡蛋十个再加两包盐和一瓶酱油谢谢", window: 400)
        press { slide(12) }
        host.advance(0.3)
        XCTAssertNotNil(controller.undoOffer)
        let text = host.text
        host.tap(before: "牛奶一盒")
        host.advance(1)
        XCTAssertNil(controller.undoOffer)
        press { if controller.canUndoDeletion { controller.undoDeletion() } }
        host.advance(1)
        XCTAssertTrue(host.text == text || host.text == text.replacingOccurrences(of: "盒", with: ""), host.text)
    }

    /// 上下两行开头一样，删完过了一阵再点到上一行末尾：光标前的字碰巧对得上，也不能往那里放
    func testTappingTheSameTextOnAnotherLineForgetsWhatWasDeleted() {
        start("收到\n收到谢谢大家的支持和帮助啊", window: 400)
        press { slide(10) }
        host.advance(3)
        XCTAssertNotNil(controller.undoOffer)
        host.tap(before: "收到")
        host.advance(1)
        XCTAssertNil(controller.undoOffer)
        XCTAssertFalse(controller.canUndoDeletion)
    }

    /// 清空以后又选中了别的文字：这时放回去会把选中的换掉，先不给撤销；取消选中以后还能撤销
    func testUndoNeverReplacesASelection() {
        start("第一段的文字写在这里\n第二段很重要", before: "第一段的文字写在这里")
        clear()
        XCTAssertEqual(host.text, "\n第二段很重要")
        XCTAssertEqual(controller.undoOffer, .clearedText)
        host.selectedText = "第二段很重要"
        controller.hostTextDidChange()
        XCTAssertNil(controller.undoOffer)
        XCTAssertFalse(controller.canUndoDeletion)
        controller.acceptUndoOffer()
        controller.undoDeletion()
        host.advance(1)
        XCTAssertTrue(host.insertions.isEmpty)

        host.selectedText = nil
        controller.hostTextDidChange()
        XCTAssertEqual(controller.undoOffer, .clearedText)
        controller.acceptUndoOffer()
        host.advance(1)
        XCTAssertEqual(host.text, "第一段的文字写在这里\n第二段很重要")
    }

    /// 英文字母和标点直接写进输入框，不经过别的刷新：写完要通知界面把按钮收掉
    func testWritingPunctuationTakesTheOfferAway() {
        for write in [{ $0.typeSymbol("！") }, { $0.typeLiteral("7") },
                      { $0.toggleLanguage(); $0.typeLetter("a") }] as [(InputController) -> Void] {
            start("一二三四五六七八九十甲乙丙丁")
            clear()
            XCTAssertNotNil(controller.undoOffer)
            var shown: InputController.UndoOffer? = controller.undoOffer
            controller.onChange = { [unowned self] in shown = self.controller.undoOffer }
            write(controller)
            host.advance(0.1)
            XCTAssertEqual(host.text.count, 1)
            XCTAssertNil(shown)
        }
    }

    /// 旁白的「撤销删除」没有按下这一步：放回最近一次删的，自己不多删
    func testUndoWithoutPressingTheKey() {
        start("一二三四五六七八九十")
        XCTAssertFalse(controller.canUndoDeletion)
        press { slide(4) }
        host.advance(0.2)
        press()
        host.advance(1)
        XCTAssertEqual(host.text, "一二三四")
        XCTAssertTrue(controller.canUndoDeletion)
        controller.undoDeletion()
        host.advance(1)
        XCTAssertEqual(host.text, "一二三四五", "只放回刚点掉的那个")
        controller.undoDeletion()
        host.advance(1)
        XCTAssertEqual(host.text, "一二三四五六七八九十")
        XCTAssertFalse(controller.canUndoDeletion)

        // 正打着拼音：只动拼音
        press()
        type("nihao")
        press()
        XCTAssertEqual(engine.buffer, "niha")
        controller.undoDeletion()
        XCTAssertEqual(engine.buffer, "nihao")
        XCTAssertFalse(controller.canUndoDeletion)
        XCTAssertEqual(host.text, "一二三四五六七八九")
    }

    func testAnotherFieldStartsWithoutHistory() {
        start("一二三四五六七八九十甲乙丙丁戊己庚辛")
        clear()
        controller.beginField(FieldTraits())
        XCTAssertNil(controller.undoOffer)
        press { XCTAssertFalse(controller.canUndoDeletion) }
    }

    /// 清空以后应用自己把输入框换掉了（没有通知键盘）：不乱放，告诉用户
    func testUndoIsRefusedWhenTheAppChangedTheText() {
        start("要发的消息要发的消息")
        clear()
        host.notifies = false
        host.replaceAll(with: "应用填的字")
        controller.acceptUndoOffer()
        host.advance(1)
        XCTAssertEqual(host.text, "应用填的字")
        XCTAssertEqual(notices, ["内容已变化，无法撤销"])
        XCTAssertNil(controller.undoOffer)
    }

    // MARK: - 换行

    /// 回车键是「发送」的输入框：单独写进一个换行可能就发出去了，总是和旁边的字一起放回
    func testNewlinesAreNeverRestoredAloneWhereReturnSends() {
        for sends in [true, false] {
            start("一\n二\n\n三", traits: FieldTraits(returnKeyType: sends ? .send : .default))
            controller.backspace()
            slide(9)
            host.advance(1)
            XCTAssertEqual(host.text, "")
            let before = host.insertions.count
            for _ in 0..<9 {
                slide(-1)
                host.advance(0.1)
            }
            controller.endBackspace()
            XCTAssertEqual(host.text, "一\n二\n\n三")
            let written = host.insertions[before...]
            XCTAssertEqual(written.contains { $0.allSatisfy(\.isNewline) }, !sends, "\(written)")
        }
        // 只删掉了一个换行：没有别的字可以一起放，不给撤销
        start("一\n", traits: FieldTraits(returnKeyType: .send))
        press()
        press { XCTAssertTrue(controller.canUndoDeletion, "连同「一」一起放回来") }
        start("\n", traits: FieldTraits(returnKeyType: .send))
        press { XCTAssertFalse(controller.canUndoDeletion) }
    }

    // MARK: - 夹在别的键中间

    /// 键盘正移开光标看前面的文字，用户接着打字：先回到原处，上文也要读对
    func testTypingWhileClearingPutsTheCursorBackFirst() {
        for wait in stride(from: 0, through: 0.3, by: 0.01) {
            start(Self.long + "尾", before: Self.long, window: 20)
            press { controller.clearBackward() }
            host.advance(wait)
            type("hao")
            controller.space()
            host.advance(3)
            XCTAssertTrue(host.textBefore.hasSuffix("<hao>"), "\(wait)")
            XCTAssertEqual(host.textAfter, "尾", "\(wait)")
            XCTAssertNil(controller.undoOffer, "\(wait)")
        }
    }

    /// 删除键还没抬起，另一只手已经打起拼音：按着的不能再动前面的文字
    func testLettersTypedWhileHoldingLeaveTheTextAlone() {
        start("今天天气很好我们去公园玩吧")
        controller.backspace()
        type("ni")
        for tick in 0..<5 {
            controller.repeatBackspace(tick: tick)
            host.advance(0.08)
        }
        slide(3)
        XCTAssertFalse(controller.canClear)
        controller.clearBackward()
        controller.endBackspace()
        host.advance(1)
        XCTAssertEqual(host.text, "今天天气很好我们去公园玩")
        XCTAssertEqual(engine.buffer, "ni")
    }

    func testUndoTappedWhileClearingPutsEverythingBack() {
        for wait in stride(from: 0, through: 0.6, by: 0.01) {
            start(Self.long + "尾", before: Self.long, window: 20)
            press { controller.clearBackward() }
            host.advance(wait)
            controller.acceptUndoOffer()
            host.advance(3)
            XCTAssertTrue(host.textBefore == Self.long, "\(wait)：\(host.textBefore.count) 字")
            XCTAssertEqual(host.textAfter, "尾", "\(wait)")
        }
    }

    /// 删着删着换了输入框：不能动到新的输入框
    func testSwitchingFieldsWhileClearingTouchesNothingInTheNewOne() {
        for wait in stride(from: 0, through: 0.1, by: 0.005) {
            start(Self.long, window: 20)
            press { controller.clearBackward() }
            host.advance(wait)
            let next = PredictingTextHost("别的输入框后", before: "别的输入框")
            let old = host!
            controller.output = next
            controller.beginField(FieldTraits())
            old.advance(3)
            next.advance(3)
            XCTAssertEqual(next.textBefore, "别的输入框", "\(wait)")
            XCTAssertEqual(next.moves + next.deletions + next.insertions.count, 0, "\(wait)")
        }
    }

    func testEnglishModeWorksTheSame() {
        start("Hello world, this is a long line of text.")
        controller.toggleLanguage()
        clear()
        XCTAssertEqual(host.text, "")
        controller.acceptUndoOffer()
        host.advance(1)
        XCTAssertEqual(host.text, "Hello world, this is a long line of text.")
    }
}
