import XCTest

final class DeletionHistoryTests: XCTestCase {
    private var history = DeletionHistory()

    override func setUp() {
        super.setUp()
        history = DeletionHistory()
    }

    private func texts(_ entries: [DeletionHistory.Entry]) -> [String] {
        entries.map {
            switch $0.content {
            case .text(let text): return text
            case .pinyin(let snapshots): return snapshots.joined(separator: "|")
            }
        }
    }

    private func operate(_ action: DeletionHistory.Action, _ body: (inout DeletionHistory) -> Void) {
        history.begin()
        history.become(action)
        body(&history)
        history.end()
    }

    func testTapsAreJoinedAndOtherOperationsAreNot() {
        for text in ["丙", "乙", "甲"] { operate(.tap) { $0.add(text: text) } }
        operate(.slide) { $0.add(text: "子") }
        operate(.slide) { $0.add(text: "丑") }
        operate(.tap) { $0.add(text: "寅") }
        XCTAssertEqual(texts(history.entries), ["甲乙丙", "子", "丑", "寅"])
    }

    func testPiecesOfOneOperationKeepTheirOrder() {
        operate(.clear) {
            $0.add(text: "四五六")
            $0.add(text: "一二三")
        }
        XCTAssertEqual(texts(history.entries), ["一二三四五六"])
        XCTAssertEqual(history.entries.first?.count, 6)
    }

    func testPinyinAndTextOfOneHoldAreUndoneTogether() {
        operate(.tap) { $0.add(text: "旧") }
        operate(.hold) {
            $0.add(snapshot: "ni")
            $0.add(snapshot: "n")
            $0.add(text: "好")
        }
        XCTAssertEqual(texts(history.lastOperation), ["好", "ni|n"])
        XCTAssertEqual(texts(history.undoable(onlyPinyin: false)), ["好", "ni|n"])
        XCTAssertEqual(texts(history.undoable(onlyPinyin: true)), [], "正打着拼音，不动文字")
    }

    /// 下滑之前按下的那一下免不了删一个，撤销时连同上一次的一起
    func testThePressThatStartsTheUndoIsUndoneToo() {
        operate(.clear) { $0.add(text: "一整段") }
        history.begin()
        history.add(text: "前")
        XCTAssertEqual(texts(history.undoable(onlyPinyin: false)), ["前", "一整段"])
        history.removeLast(2)
        XCTAssertTrue(history.undoable(onlyPinyin: false).isEmpty)
        // 这次按下已经删了不少，就只撤销这次的
        operate(.clear) { $0.add(text: "一整段") }
        history.begin()
        history.become(.slide)
        history.add(text: "前面")
        XCTAssertEqual(texts(history.undoable(onlyPinyin: false)), ["前面"])
    }

    func testTakingBackOneAtATime() {
        history.begin()
        history.add(text: "甲👨‍👩‍👧‍👦乙")
        XCTAssertEqual(history.takeText(joiningNewlines: false), "甲")
        XCTAssertEqual(history.takeText(joiningNewlines: false), "👨‍👩‍👧‍👦")
        XCTAssertEqual(history.takeText(joiningNewlines: false), "乙")
        XCTAssertNil(history.takeText(joiningNewlines: false))
        XCTAssertFalse(history.hasOwnEntry)
        // 以前按下删的不归这次放回
        history.add(text: "旧")
        history.end()
        history.begin()
        XCTAssertNil(history.takeText(joiningNewlines: false))
        XCTAssertNil(history.takeSnapshot())
    }

    func testNewlinesTravelWithTheirNeighbours() {
        let pieces = { (text: String) -> [String] in
            var rest = text, pieces: [String] = []
            while let piece = DeletionHistory.firstPiece(of: rest, joiningNewlines: true) {
                pieces.append(piece)
                rest.removeFirst(piece.count)
            }
            return pieces + (rest.isEmpty ? [] : ["剩：" + rest])
        }
        XCTAssertEqual(pieces("一\n二"), ["一", "\n二"])
        XCTAssertEqual(pieces("\n\n二三"), ["\n\n二", "三"])
        XCTAssertEqual(pieces("一二\n\n"), ["一", "二\n\n"])
        XCTAssertEqual(pieces("\n"), ["剩：\n"])
        XCTAssertEqual(DeletionHistory.firstPiece(of: "\n二", joiningNewlines: false), "\n")
    }

    func testOldEntriesMakeRoom() {
        for i in 0..<20 { operate(.slide) { $0.add(text: "\(i)") } }
        XCTAssertEqual(history.entries.count, DeletionHistory.maxEntries)
        XCTAssertEqual(texts(history.entries).last, "19")
        operate(.clear) { $0.add(text: String(repeating: "长", count: DeletionHistory.maxCharacters)) }
        XCTAssertEqual(history.entries.count, 1, "最近的一次总留着")
        operate(.clear) { $0.add(text: String(repeating: "更", count: DeletionHistory.maxCharacters + 1)) }
        XCTAssertEqual(history.entries.count, 1)
        XCTAssertEqual(history.entries.first?.count, DeletionHistory.maxCharacters + 1)
    }
}
