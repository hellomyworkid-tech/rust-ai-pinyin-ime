import XCTest

final class VoicePolishUnitsTests: XCTestCase {
    private func contentCount(_ text: String) -> Int {
        text.count { $0.isLetter || $0.isNumber }
    }

    private let dictation = """
    我先说一下这周的安排。嗯，周一上午呢我们要把上个月的报表对一下，主要是差旅那一块，财务说有几笔对不上。\
    好的。周二下午三点，不对，是周二下午四点，客户会过来看样品，你记得提前把会议室订好，投影仪也试一下。\
    版本号先定3.5，预算大概1,200块。呃，说错了，是2,100块。然后小王那边的进度有点慢我昨天问了他他说还差两个接口没有联调\
    估计要到下周才能提测所以测试的同学这周可以先看别的需求等他那边好了再说我觉得这样安排比较合理大家看看有没有别的意见\
    没有的话就先这样定下来后面有变化再说我会在群里发一份会议纪要你们看完以后有问题直接在下面回复就行。对了，记得带身份证！
    """

    func testPiecesJoinBackToTheOriginal() {
        for text in [dictation, "", "好", "，。！", "Hello world, this is fine. 然后我们再看下一个问题，好吧？", "👨‍👩‍👧 一家三口今天下午去公园玩了一圈，晚上回来吃饭。好开心！😀"] {
            XCTAssertEqual(VoicePolishUnits.split(text).joined(), text)
        }
    }

    func testPiecesAreShortEnoughToPolishWhileWaiting() {
        let units = VoicePolishUnits.split(dictation)
        XCTAssertGreaterThan(units.count, 5)
        for unit in units.dropLast() {
            XCTAssertGreaterThanOrEqual(contentCount(unit), VoicePolishUnits.minLength, unit)
            XCTAssertLessThanOrEqual(contentCount(unit), VoicePolishUnits.hardLimit, unit)
        }
    }

    func testShortSentencesStayTogetherAndLongOnesSplitAtCommas() {
        XCTAssertEqual(
            VoicePolishUnits.split("好的。没问题。我明天上午九点到你们公司楼下。到了给你打电话。"),
            ["好的。没问题。我明天上午九点到你们公司楼下。", "到了给你打电话。"]
        )
        XCTAssertEqual(
            VoicePolishUnits.split("周一上午我们要把上个月的报表对一下，主要是差旅和招待费那一块，财务说有几笔对不上，让我们自己先查一遍。"),
            ["周一上午我们要把上个月的报表对一下，主要是差旅和招待费那一块，财务说有几笔对不上，", "让我们自己先查一遍。"]
        )
    }

    func testNumbersAreNotCutInTheMiddle() {
        for number in ["3.5", "1,200", "10.0.1"] {
            let units = VoicePolishUnits.split("我们这一次发布的新版本号先暂时定成\(number)后面有变化我再通知大家。")
            XCTAssertEqual(units.count, 1, number)
        }
    }

    /// 改口的前后两半要在同一段里，模型才改得了
    func testCorrectionStaysWithWhatItCorrects() {
        for correction in ["不对，下周四下午两点", "呃，不对，下周四下午两点", "说错了，是下周四下午两点", "不是不是，下周四下午两点"] {
            let text = "我们约在下周三下午两点见面。\(correction)见面。到时候我提前给你打电话确认地点。"
            XCTAssertEqual(VoicePolishUnits.split(text), ["我们约在下周三下午两点见面。\(correction)见面。", "到时候我提前给你打电话确认地点。"])
        }
        XCTAssertEqual(
            VoicePolishUnits.split("我们约在下周三下午两点见面，不对。下周四下午两点见面。"),
            ["我们约在下周三下午两点见面，不对。下周四下午两点见面。"]
        )
    }

    /// 没有标点时在词的开头断开
    func testTextWithoutPunctuationIsCutBetweenWords() {
        let text = String(repeating: "我们昨天讨论了会议室预订系统的问题", count: 12)
        let units = VoicePolishUnits.split(text)
        XCTAssertEqual(units.joined(), text)
        XCTAssertGreaterThan(units.count, 1)
        for unit in units { XCTAssertLessThanOrEqual(unit.count, VoicePolishUnits.hardLimit) }
        for unit in units.dropFirst() {
            XCTAssertTrue(["我们", "昨天", "讨论", "了", "会议室", "会议", "预订", "系统", "的", "问题"].contains { unit.hasPrefix($0) }, unit)
        }
    }

    /// 边说边整理的前提：已经可以整理的段，后面不管再说什么都不会变
    func testReadyPiecesNeverChange() {
        let final = VoicePolishUnits.split(dictation)
        var most = 0
        for count in 1...dictation.count {
            let spoken = String(dictation.prefix(count))
            let ready = VoicePolishUnits.ready(in: spoken, settledCount: spoken.count)
            XCTAssertEqual(ready, Array(final.prefix(ready.count)), spoken)
            XCTAssertGreaterThanOrEqual(ready.count, most, "说得越多，能整理的只会更多")
            most = ready.count
        }
        XCTAssertEqual(most, final.count - 1, "最后一段要等说完")
    }

    func testOnlySettledPiecesFollowedByMoreSpeechAreReady() {
        let first = "我们下周三下午两点在公司开会。"
        XCTAssertEqual(VoicePolishUnits.ready(in: first, settledCount: first.count), [])
        XCTAssertEqual(VoicePolishUnits.ready(in: first + "地点不", settledCount: first.count), [], "再多听几个字，免得是「不对，……」")
        XCTAssertEqual(VoicePolishUnits.ready(in: first + "地点不变", settledCount: first.count), [first])
        XCTAssertEqual(VoicePolishUnits.ready(in: first + "地点不变", settledCount: first.count - 1), [first], "只差段末的标点没定，也先整理")
        XCTAssertEqual(VoicePolishUnits.ready(in: first + "地点不变", settledCount: first.count - 2), [], "还没定稿")
    }

    /// 断在逗号处时，模型常把前半句收成一句；接回去以原文的标点为准
    func testJoinKeepsPunctuationWhereASentenceWasCut() {
        XCTAssertEqual(
            VoicePolishUnits.join([("嗯，报表对一下，", "报表对一下。"), ("让我们先查一遍。", "让我们先查一遍。")]),
            "报表对一下，让我们先查一遍。"
        )
        XCTAssertEqual(
            VoicePolishUnits.join([("你明天有空吗。", "你明天有空吗？"), ("我来找你", "我来找你。")]),
            "你明天有空吗？我来找你。"
        )
        XCTAssertEqual(VoicePolishUnits.join([("没有标点的前半段", "没有标点的前半段。"), ("后半段", "后半段")]), "没有标点的前半段后半段")
        XCTAssertEqual(VoicePolishUnits.join([]), "")
    }
}
