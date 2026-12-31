import XCTest

final class VoicePolishGuardTests: XCTestCase {
    func testAcceptsMinimalCleanupAndSelfCorrection() {
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "嗯那个我明天，不对，后天下午三点到",
                polished: "我后天下午三点到。"
            ),
            "我后天下午三点到。"
        )
    }

    func testRejectsAnsweringOrAddingNewInformation() {
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "明天天气怎么样",
                polished: "明天天气晴，气温十五度。"
            )
        )
    }

    func testStripsLeadingPolishPrefixAndQuotes() {
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "嗯那个我后天到",
                polished: "整理后：我后天到。"
            ),
            "我后天到。"
        )
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "嗯那个我后天到",
                polished: "「我后天到。」"
            ),
            "我后天到。"
        )
    }

    func testRejectsEmptyOrMultilineOutput() {
        XCTAssertNil(VoicePolishGuard.accept(original: "明天下午三点开会", polished: "   "))
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "明天下午三点开会",
                polished: "明天下午三点\n开会"
            )
        )
    }

    func testRejectsHeavyRewrite() {
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "我明天下午三点到公司开会",
                polished: "本人将于明日午后抵达办公地点参加例会。"
            )
        )
    }

    func testAcceptsLongFillerAndSelfRepairPureDeletion() {
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "嗯那个明天下午，不对不对，改成周五开会",
                polished: "改成周五开会。"
            ),
            "改成周五开会。"
        )
    }

    func testAcceptsTwoCharHomophoneFixWhileStillBlockingHallucinatedAnswer() {
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "你把罗迪机柜发过来",
                polished: "你把落地机柜发过来。"
            ),
            "你把落地机柜发过来。"
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "明天天气怎么样",
                polished: "明天天气晴朗。"
            )
        )
    }

    func testRejectsNumericDecimalSignPercentMergeAndUnitCorruptions() {
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "这里的距离是9.5公分。",
                polished: "这里的距离是95公分。"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "实际误差为-3.20%。",
                polished: "实际误差为320。"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "距离大概是3。20公分。",
                polished: "距离大概是320公分。"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "这里的距离是9公分。",
                polished: "这里的距离是9厘米。"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "这里的距离是9公分。",
                polished: "这里的距离是9。"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "那就是中心点离墙，大概是320。",
                polished: "那就是中心点离墙，大概是320毫米。"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "预计需要3-5天完成。",
                polished: "预计需要35天完成。"
            )
        )
    }

    func testAcceptsNumericPreservationAndExplicitSelfRepair() {
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "那就是中心点离墙。大概是。320。",
                polished: "那就是中心点离墙，大概是320。"
            ),
            "那就是中心点离墙，大概是320。"
        )
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "呃，9公分。",
                polished: "9公分。"
            ),
            "9公分。"
        )
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "一共买了3箱，错了，是5箱矿泉水",
                polished: "一共买了5箱矿泉水"
            ),
            "一共买了5箱矿泉水"
        )
        XCTAssertEqual(
            VoicePolishGuard.accept(
                original: "距离是3.5米，不对，是4.5米",
                polished: "距离是4.5米"
            ),
            "距离是4.5米"
        )
        // 含改口词但仍破坏小数点时必须拒收
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "距离是3.5米，不对，是4.5米",
                polished: "距离是45米"
            )
        )
    }

    /// 数字只有真的在改口时才能少：「不是」作对比时，留下的那个正好是错的
    func testNumbersInAContrastAreNotDropped() {
        for (original, polished) in [
            ("一共12个人不是20个人", "一共20个人"),
            ("转账50000，不是5000，你看清楚", "转账5000，你看清楚"),
            ("我做了20道，错了3道", "我做了3道"),
            ("这是不是3号楼，5号楼在后面", "5号楼在后面"),
        ] {
            XCTAssertNil(VoicePolishGuard.accept(original: original, polished: polished), original)
        }
        for (original, polished) in [
            ("一共320，不是，350", "一共350"),
            ("水费87，哦不是，78", "水费78"),
        ] {
            XCTAssertEqual(VoicePolishGuard.accept(original: original, polished: polished), polished)
        }
    }

    func testRejectsDeletingProtectedRealWordsOrQuotedSpans() {
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "呃逆持续了多久",
                polished: "逆持续了多久？"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "额度不足请充值",
                polished: "度不足请充值"
            )
        )
        XCTAssertNil(
            VoicePolishGuard.accept(
                original: "他说“呃，我再想想”。",
                polished: "他说“我再想想”。"
            )
        )
    }
}
