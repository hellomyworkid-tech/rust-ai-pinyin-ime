import UIKit
import XCTest

@MainActor
final class HeldDictationsTests: XCTestCase {
    private let start = Date(timeIntervalSince1970: 1_000_000)

    private func anchor(_ context: String?, id: UUID? = UUID(), returnKey: UIReturnKeyType = .default) -> HeldDictations.Anchor {
        HeldDictations.Anchor(documentID: id, traits: FieldTraits(returnKeyType: returnKey), contextBefore: context)
    }

    func testSameIdentifierMatchesWhateverTheRest() {
        let store = HeldDictations()
        let id = UUID()
        store.hold("明天开会", at: anchor("你好，", id: id), now: start)
        XCTAssertNotNil(store.match(anchor("别的文字", id: id, returnKey: .send), now: start))
        XCTAssertNil(store.match(anchor("别的文字"), now: start))
    }

    /// 识别在后台收完尾才留下的：键盘可能已经又出现了，要知道
    func testHoldingIsAnnouncedOnTheNextTurn() throws {
        let store = HeldDictations()
        var announced: [UUID] = []
        let observer = NotificationCenter.default.addObserver(forName: HeldDictations.didHold, object: nil, queue: nil) { note in
            if let id = note.object as? UUID { announced.append(id) }
        }
        defer { NotificationCenter.default.removeObserver(observer) }
        XCTAssertNil(store.hold("", at: anchor("甲"), now: start))
        let id = try XCTUnwrap(store.hold("明天开会", at: anchor("甲"), now: start))
        XCTAssertFalse(announced.contains(id), "换输入框的半路上不能叫醒键盘")
        let nextTurn = expectation(description: "下一拍")
        DispatchQueue.main.async { nextTurn.fulfill() }
        wait(for: [nextTurn], timeout: 2)
        XCTAssertEqual(announced.filter { $0 == id }.count, 1)
    }

    func testMissingIdentifiersDoNotCountAsEqual() {
        let store = HeldDictations()
        store.hold("明天开会", at: anchor("你好，", id: nil), now: start)
        XCTAssertNil(store.match(anchor("别的文字", id: nil), now: start))
    }

    func testDifferentTraitsGetNothing() {
        let store = HeldDictations()
        store.hold("明天开会", at: anchor("你好，"), now: start)
        XCTAssertNil(store.match(anchor("你好，", returnKey: .send), now: start))
        XCTAssertNotNil(store.match(anchor("你好，"), now: start))
    }

    func testContextMustEndWithTheSavedTail() {
        let store = HeldDictations()
        store.hold("明天开会", at: anchor("你好，"), now: start)
        XCTAssertNotNil(store.match(anchor("小王你好，"), now: start))
        XCTAssertNil(store.match(anchor("你好，再见"), now: start))
        XCTAssertNil(store.match(anchor(""), now: start))
    }

    /// 只记最后 16 个字，所以更前面的文字被截断或改过也认得出
    func testOnlyTheLastSixteenCharactersCount() {
        let store = HeldDictations()
        let tail = "一二三四五六七八九十甲乙丙丁戊己"
        XCTAssertEqual(tail.count, HeldDictations.contextTailLimit)
        store.hold("明天开会", at: anchor("前面很长的一段" + tail), now: start)
        XCTAssertNotNil(store.match(anchor(tail), now: start))
        XCTAssertNotNil(store.match(anchor("别的开头" + tail), now: start))
        XCTAssertNil(store.match(anchor(String(tail.dropFirst())), now: start))
    }

    func testEmptyTailMatchesOnlyAnEmptyContext() {
        let store = HeldDictations()
        store.hold("明天开会", at: anchor(nil), now: start)
        XCTAssertNil(store.match(anchor("你好"), now: start))
        XCTAssertNotNil(store.match(anchor(""), now: start))
        XCTAssertNotNil(store.match(anchor(nil), now: start.addingTimeInterval(14 * 60)), "不像拼音那样只认两分钟")
    }

    func testNewestOfSeveralMatchesWins() throws {
        let store = HeldDictations()
        store.hold("旧的", at: anchor("好，"), now: start)
        store.hold("新的", at: anchor("你好，"), now: start.addingTimeInterval(1))
        let id = try XCTUnwrap(store.match(anchor("你好，"), now: start.addingTimeInterval(2)))
        XCTAssertEqual(store.take(id, now: start.addingTimeInterval(2))?.text, "新的")
        let next = try XCTUnwrap(store.match(anchor("你好，"), now: start.addingTimeInterval(2)))
        XCTAssertEqual(store.take(next, now: start.addingTimeInterval(2))?.text, "旧的")
    }

    func testTakeForgetsTheText() throws {
        let store = HeldDictations()
        XCTAssertTrue(store.isEmpty)
        store.hold("第一段", at: anchor("甲"), now: start)
        XCTAssertFalse(store.isEmpty)
        let first = try XCTUnwrap(store.match(anchor("甲"), now: start))
        XCTAssertEqual(store.take(first, now: start)?.text, "第一段")
        XCTAssertNil(store.take(first, now: start))
        XCTAssertTrue(store.isEmpty)
    }

    /// 用户在这个输入框里表示过不要的不再给，文字还留着（这里未必是说话的那个输入框）
    func testDeclinedEntriesAreNotOfferedButStay() throws {
        let store = HeldDictations()
        store.hold("给甲的话", at: anchor(nil), now: start)
        let first = try XCTUnwrap(store.match(anchor(nil), now: start))
        XCTAssertNil(store.match(anchor(nil), excluding: [first], now: start))
        XCTAssertFalse(store.isEmpty)
        // 后来又留了一段：给新的，旧的还是不给
        store.hold("新的一段", at: anchor(nil), now: start.addingTimeInterval(1))
        let second = try XCTUnwrap(store.match(anchor(nil), excluding: [first], now: start.addingTimeInterval(1)))
        XCTAssertNotEqual(second, first)
        XCTAssertEqual(store.take(second, now: start.addingTimeInterval(1))?.text, "新的一段")
        // 换一个输入框（不再排除）还认得出原来那段
        XCTAssertEqual(store.match(anchor(nil), now: start.addingTimeInterval(2)), first)
        XCTAssertEqual(store.take(first, now: start.addingTimeInterval(2))?.text, "给甲的话")
    }

    func testExpiresAfterFifteenMinutes() throws {
        let store = HeldDictations()
        store.hold("明天开会", at: anchor("甲"), now: start)
        let id = try XCTUnwrap(store.match(anchor("甲"), now: start.addingTimeInterval(HeldDictations.ttl)))
        let late = start.addingTimeInterval(HeldDictations.ttl + 1)
        XCTAssertFalse(store.isEmpty, "只看有没有，不清理")
        XCTAssertNil(store.take(id, now: late))
        XCTAssertTrue(store.isEmpty)

        store.hold("明天开会", at: anchor("甲"), now: start)
        XCTAssertNil(store.match(anchor("甲"), now: late))
        XCTAssertTrue(store.isEmpty)
    }

    func testFifthEntryDropsTheOldest() {
        let store = HeldDictations()
        let places = ["甲", "乙", "丙", "丁", "戊"]
        for (i, place) in places.enumerated() {
            store.hold("第\(i)段", at: anchor(place), now: start.addingTimeInterval(Double(i)))
        }
        let now = start.addingTimeInterval(10)
        XCTAssertNil(store.match(anchor("甲"), now: now))
        for place in places.dropFirst() { XCTAssertNotNil(store.match(anchor(place), now: now), place) }
    }

    /// 看上去是同一个地方的两段也各记各的（空输入框之间分不清，可能其实是两个输入框），先给新的
    func testSecondTextAtTheSamePlaceIsKeptApart() throws {
        let store = HeldDictations()
        store.hold("明天下午", at: anchor("你好，"), now: start)
        let later = start.addingTimeInterval(60)
        store.hold("三点开会", at: anchor("你好，"), now: later)
        let newest = try XCTUnwrap(store.match(anchor("你好，"), now: later))
        XCTAssertEqual(store.take(newest, now: later)?.text, "三点开会")
        let older = try XCTUnwrap(store.match(anchor("你好，"), now: later))
        XCTAssertEqual(store.take(older, now: later)?.text, "明天下午")
        XCTAssertTrue(store.isEmpty)
    }

    func testExpiredTextIsGoneWhenANewOneArrives() throws {
        let store = HeldDictations()
        store.hold("明天下午", at: anchor("甲"), now: start)
        let late = start.addingTimeInterval(HeldDictations.ttl + 1)
        store.hold("三点开会", at: anchor("甲"), now: late)
        let id = try XCTUnwrap(store.match(anchor("甲"), now: late))
        XCTAssertEqual(store.take(id, now: late)?.text, "三点开会")
    }

    func testEmptyTextLeavesTheStoreAlone() throws {
        let store = HeldDictations()
        store.hold("", at: anchor("甲"), now: start)
        XCTAssertTrue(store.isEmpty)
        store.hold("明天开会", at: anchor("甲"), now: start)
        store.hold("", at: anchor("甲"), now: start)
        let id = try XCTUnwrap(store.match(anchor("甲"), now: start))
        XCTAssertEqual(store.take(id, now: start)?.text, "明天开会")
    }

    func testHoldGivesTheIdOfTheNewText() throws {
        let store = HeldDictations()
        // 更早留下、用户没要的一段，记在空的普通输入框名下
        let older = try XCTUnwrap(store.hold("更早的一段", at: anchor(nil), now: start))
        // 刚被打断的一段，记在空的搜索框名下
        let fresh = try XCTUnwrap(store.hold("刚说的一段", at: anchor(nil, returnKey: .search), now: start.addingTimeInterval(1)))
        XCTAssertNotEqual(older, fresh)
        // 换到另一个空的普通输入框：认出来的是更早的那段，不是刚留下的这段（调用方据此提示「语音已保留」）
        XCTAssertEqual(store.match(anchor(nil), now: start.addingTimeInterval(2)), older)
        XCTAssertEqual(store.match(anchor(nil, returnKey: .search), now: start.addingTimeInterval(2)), fresh)
    }

    func testMatchesListsEveryLookAlikeNewestFirst() throws {
        let store = HeldDictations()
        let first = try XCTUnwrap(store.hold("第一段", at: anchor(nil), now: start))
        let other = try XCTUnwrap(store.hold("别处的", at: anchor("甲"), now: start.addingTimeInterval(1)))
        let second = try XCTUnwrap(store.hold("第二段", at: anchor(nil), now: start.addingTimeInterval(2)))
        let now = start.addingTimeInterval(3)
        XCTAssertEqual(store.matches(anchor(nil), now: now), [second, first])
        XCTAssertEqual(store.matches(anchor("甲"), now: now), [other])
        XCTAssertEqual(store.matches(anchor("乙"), now: now), [])
        // 在这个输入框里写了字：认得出的几段都记成不要，一段也不再给
        XCTAssertNil(store.match(anchor(nil), excluding: Set(store.matches(anchor(nil), now: now)), now: now))
    }

    func testTextOpenedElsewhereIsStillFoundInItsOwnField() throws {
        let store = HeldDictations()
        // 甲输入框里是「好，」，乙输入框里是「你好，」：乙的末尾和甲一样，所以乙里也给按钮
        let id = try XCTUnwrap(store.hold("明天开会", at: anchor("好，"), now: start))
        let inB = anchor("你好，")
        XCTAssertEqual(store.match(inB, now: start), id)
        let held = try XCTUnwrap(store.take(id, now: start))
        XCTAssertEqual(held.text, "明天开会")
        XCTAssertEqual(held.anchor.contextTail, "好，")
        // 在乙里打开看了一眼，没点完成就走了：仍按原来那段「好，」记，回到甲还认得出来，在乙里也认得出来
        let kept = held.anchor.carried(to: inB)
        XCTAssertEqual(kept.documentID, inB.documentID)
        XCTAssertEqual(kept.contextTail, "好，")
        let again = try XCTUnwrap(store.hold(held.text, at: kept, now: start.addingTimeInterval(1)))
        XCTAssertEqual(store.match(anchor("好，"), now: start.addingTimeInterval(2)), again)
        XCTAssertEqual(store.match(anchor("你好，"), now: start.addingTimeInterval(2)), again)
    }

    // MARK: - 文字开在某个位置时记在哪里名下（恢复语音时，和说话途中宿主报告变化时，用同一条规则）

    func testHostReportWithTheSameContextKeepsThePlace() {
        // 在乙里恢复以后宿主又报了一遍、上文没变：不能因此改记成乙的「你好，」，否则回到甲就认不出来了
        let id = UUID()
        let open = anchor("好，").carried(to: anchor("你好，", id: id))
        XCTAssertEqual(open.contextTail, "好，")
        let after = open.carried(to: anchor("你好，", id: id))
        XCTAssertEqual(after, open)
        XCTAssertTrue(after.looksLike(anchor("好，")))
    }

    func testMovedCursorTakesTheNewPlace() {
        let id = UUID()
        let spoken = anchor("你好世界", id: id)
        let moved = anchor("", id: id)
        // 同一个标识不算数：光标前的文字变了就按新的位置记
        XCTAssertEqual(spoken.carried(to: moved), moved)
        let typed = anchor("你好世界啊", id: id)
        XCTAssertEqual(spoken.carried(to: typed), typed)
    }

    func testEmptyPlaceDoesNotStayOnceThereIsText() {
        let id = UUID()
        let filled = anchor("abc", id: id)
        XCTAssertEqual(anchor("", id: id).carried(to: filled), filled)
        XCTAssertEqual(anchor(nil, id: id).carried(to: anchor("", id: id)), anchor("", id: id))
    }

    func testOtherKindOfFieldTakesTheNewPlace() {
        // 末尾一样，但回车键是「搜索」：不是同一种输入框，光标前的文字按现在的记
        let search = anchor("你好，", returnKey: .search)
        XCTAssertEqual(anchor("好，").carried(to: search), search)
    }

    func testCarriedPlaceTakesIdentifierAndKindFromNow() {
        let now = anchor("一二三四五六七八九十一二三四五六好，")
        let kept = anchor("好，").carried(to: now)
        XCTAssertEqual(kept.documentID, now.documentID)
        XCTAssertEqual(kept.traits, now.traits)
        XCTAssertEqual(kept.contextTail, "好，")
    }
}
