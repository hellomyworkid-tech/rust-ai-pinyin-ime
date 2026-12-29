import XCTest

/// 删除撤销日志：删除键右滑逐步还原、下滑整批撤销都靠它
final class DeletionJournalTests: XCTestCase {
    func testLastDeletedComesBackFirst() {
        // 从 "abc" 连续退格三次：先删 c，再删 b，最后删 a
        var journal = DeletionJournal()
        for ch in "cba" { journal.record(.text(ch)) }
        XCTAssertEqual(journal.undoCharacters(1).text, "a")
        XCTAssertEqual(journal.undoCharacters(2).text, "bc")
        XCTAssertTrue(journal.isEmpty)
        XCTAssertTrue(journal.undoCharacters(1).isEmpty, "没有可还原的内容时返回空")
    }

    func testKeysAndTextAreRestoredSeparately() {
        var journal = DeletionJournal()
        journal.record(.text("好"))
        journal.record(.key("i"))
        let plan = journal.undoCharacters(2)
        XCTAssertEqual(plan.text, "好")
        XCTAssertEqual(plan.keys, "i")
        XCTAssertNil(plan.composition)
        XCTAssertFalse(plan.isEmpty)
    }

    func testEachGestureIsItsOwnBurst() {
        var journal = DeletionJournal()
        for ch in "cba" { journal.record(.text(ch)) }
        journal.sealBurst()
        for ch in "ed" { journal.record(.text(ch)) }
        XCTAssertEqual(journal.undoLastBurst().text, "de")
        XCTAssertEqual(journal.undoLastBurst().text, "abc")
        XCTAssertTrue(journal.undoLastBurst().isEmpty, "批次撤销完就没有了")
    }

    func testCompositionSnapshotBlocksStepUndoButComesBackWithTheBurst() {
        var journal = DeletionJournal()
        journal.record(.text("好"))
        journal.record(.composition("{\"input\":\"ni\"}"))
        XCTAssertTrue(journal.undoCharacters(3).isEmpty, "整批清空的快照没法按字符拆开还原")
        let plan = journal.undoLastBurst()
        XCTAssertEqual(plan.text, "好")
        XCTAssertEqual(plan.composition, "{\"input\":\"ni\"}")
        XCTAssertTrue(journal.isEmpty)
    }

    /// 逐步删除的组合快照：右滑一步回退一步，回退到第几步就恢复第几步之前的状态
    func testCompositionStepsRestoreOneStepAtATime() {
        // 双拼敲 `wom`（组合 `wo'men`）后连删三次，每次删之前拍快照
        var journal = DeletionJournal()
        journal.record(.compositionStep("{\"b\":\"wom\"}"))
        journal.record(.compositionStep("{\"b\":\"wo\"}"))
        journal.record(.compositionStep("{\"b\":\"w\"}"))

        XCTAssertEqual(journal.undoCharacters(1).composition, "{\"b\":\"w\"}", "右滑一步回到删最后一个键之前")
        XCTAssertEqual(journal.undoCharacters(1).composition, "{\"b\":\"wo\"}")
        XCTAssertEqual(journal.undoCharacters(1).composition, "{\"b\":\"wom\"}")
        XCTAssertTrue(journal.undoCharacters(1).isEmpty, "删光了就没有可还原的了")
    }

    /// 一次右滑跨好几步：恢复最旧那条快照，不是最前面弹出的那条
    func testMultiStepUndoKeepsTheOldestSnapshot() {
        var journal = DeletionJournal()
        journal.record(.compositionStep("oldest"))
        journal.record(.compositionStep("middle"))
        journal.record(.compositionStep("newest"))
        XCTAssertEqual(journal.undoCharacters(3).composition, "oldest")
        XCTAssertTrue(journal.isEmpty)
    }

    /// 先删组合里的键、组合空了再删输入框的字：一次全还原时，文字和组合都要回来
    func testStepSnapshotsAndTextInTheSameBurst() {
        var journal = DeletionJournal()
        journal.record(.compositionStep("{\"b\":\"wo\"}"))
        journal.record(.compositionStep("{\"b\":\"w\"}"))
        journal.record(.text("好"))

        // 右滑一步：只把输入框那个字还回来，组合还没到
        let one = journal.undoCharacters(1)
        XCTAssertEqual(one.text, "好")
        XCTAssertNil(one.composition)

        // 再右滑两步：跨过两次退格，组合回到 `wo`
        let two = journal.undoCharacters(2)
        XCTAssertEqual(two.text, "")
        XCTAssertEqual(two.composition, "{\"b\":\"wo\"}")
        XCTAssertTrue(journal.isEmpty)
    }

    /// 下滑撤销整批时同样取最旧那条快照
    func testBurstUndoTakesTheOldestSnapshot() {
        var journal = DeletionJournal()
        journal.record(.compositionStep("oldest"))
        journal.record(.compositionStep("newest"))
        journal.record(.text("好"))
        let plan = journal.undoLastBurst()
        XCTAssertEqual(plan.text, "好")
        XCTAssertEqual(plan.composition, "oldest")
    }

    func testOverflowDropsOldestEntries() {
        var journal = DeletionJournal()
        for _ in 0..<(DeletionJournal.maxEntries + 25) { journal.record(.text("x")) }
        XCTAssertEqual(journal.count, DeletionJournal.maxEntries)
        XCTAssertEqual(journal.undoCharacters(DeletionJournal.maxEntries).text.count, DeletionJournal.maxEntries)
        XCTAssertTrue(journal.isEmpty)
    }

    func testSealWithoutRecordsKeepsJournalEmpty() {
        var journal = DeletionJournal()
        journal.sealBurst()
        journal.sealBurst()
        XCTAssertTrue(journal.isEmpty)
        journal.record(.text("a"))
        XCTAssertEqual(journal.undoLastBurst().text, "a")
    }

    // MARK: - 右滑不跨批次

    /// 抬手之后又按下列删键、还什么都没删：右滑不该去捞上一次删掉的内容
    func testRightSwipeDoesNothingBeforeAnythingIsDeletedInThisGesture() {
        var journal = DeletionJournal()
        for ch in "cba" { journal.record(.text(ch)) }
        journal.sealBurst()

        XCTAssertTrue(journal.undoCharacters(1).isEmpty, "本次按住还没删过东西，右滑不该动")
        XCTAssertTrue(journal.undoCharacters(3).isEmpty)
        XCTAssertEqual(journal.count, 3, "日志没被弹走，下滑撤销整批仍然可用")
        XCTAssertEqual(journal.undoLastBurst().text, "abc")
    }

    /// 本次按住删了两个字：右滑最多只还原这两个，不会继续往前弹
    func testRightSwipeStopsAtTheCurrentGesture() {
        var journal = DeletionJournal()
        for ch in "edc" { journal.record(.text(ch)) }
        journal.sealBurst()
        for ch in "ba" { journal.record(.text(ch)) }

        XCTAssertEqual(journal.undoCharacters(5).text, "ab", "只还原本次按住删的两个字")
        XCTAssertTrue(journal.undoCharacters(1).isEmpty, "本批次弹完就停，不跨到上一个批次")
        XCTAssertEqual(journal.count, 3, "上一个批次的记录还在，留给下滑撤销")
    }

    /// 新内容上屏会作废日志（`InputController` 里做的），日志本身只负责批次边界；
    /// 这里验证 `removeAll` 之后批次号归零、不会把旧批次当成当前批次
    func testRemoveAllResetsBurstBoundary() {
        var journal = DeletionJournal()
        for ch in "ba" { journal.record(.text(ch)) }
        journal.sealBurst()
        journal.removeAll()

        XCTAssertTrue(journal.undoCharacters(1).isEmpty)
        journal.record(.text("x"))
        XCTAssertEqual(journal.undoCharacters(1).text, "x", "作废之后新删的内容照常可还原")
    }
}
