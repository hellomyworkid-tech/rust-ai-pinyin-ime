import XCTest

final class VoicePolishEditGuardTests: XCTestCase {
    // MARK: - 合法编辑（应放行）

    func testAcceptsStutterRemoval() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "我我我觉得这个方案可以",
                polished: "我觉得这个方案可以"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "我们我们下周一起去",
                polished: "我们下周一起去"
            )
        )
    }

    func testAcceptsRepairRemoval() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "周二，不对，周三上午开会",
                polished: "周三上午开会"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "把文件发到我的邮箱，哦不对，发到群里吧",
                polished: "把文件发到群里吧"
            )
        )
    }

    func testAcceptsFillerRemoval() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "呃那个明天下午三点到",
                polished: "明天下午三点到"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "怎么说呢，这个版本然后呢整体还行",
                polished: "这个版本整体还行"
            )
        )
    }

    func testAcceptsExactAndFuzzyHomophoneReplace() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "进度有点之后了",
                polished: "进度有点滞后了"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "生产层本又涨了",
                polished: "生产成本又涨了"
            )
        )
    }

    func testAcceptsPunctuationOnlyChange() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "明天下午三点在三楼开会别忘了",
                polished: "明天下午三点在三楼开会，别忘了。"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "把这个 PR merge 一下",
                polished: "把这个 pr merge 一下。"
            )
        )
    }

    // MARK: - 非法编辑（应拒收）

    func testRejectsCrossSoundProperNounSwap() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "我下周去杭州出差",
                polished: "我下周去成都出差"
            )
        )
    }

    func testRejectsRepeatedDigitDeduplication() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "号码是一一零",
                polished: "号码是一零"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "验证码是八八六",
                polished: "验证码是八六"
            )
        )
    }

    func testRejectsPoliteReduplicationDeletion() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "好的好的，马上就来",
                polished: "好的，马上就来"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "谢谢谢谢，帮大忙了",
                polished: "谢谢，帮大忙了"
            )
        )
    }

    func testRejectsPureInsertion() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "我到了",
                polished: "我已经到了"
            )
        )
    }

    func testRejectsUnjustifiedContentDeletion() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "顺路买点水果回来",
                polished: "买点水果回来"
            )
        )
    }

    func testRejectsLengthChangingSynonymRewrite() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "两粒消炎交囊",
                polished: "两粒消炎药"
            )
        )
    }

    func testRejectsEmptyNormalizedText() {
        XCTAssertFalse(VoicePolishEditGuard.accept(source: "你好", polished: "。。。"))
        XCTAssertFalse(VoicePolishEditGuard.accept(source: "   ", polished: "你好"))
    }

    func testRejectsNumericDecimalSignPercentMergeAndUnitCorruptions() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "这里的距离是9.5公分。",
                polished: "这里的距离是95公分。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "实际误差为-3.20%。",
                polished: "实际误差为320。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "距离大概是3。20公分。",
                polished: "距离大概是320公分。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "这里的距离是9公分。",
                polished: "这里的距离是9厘米。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "预计需要3-5天完成。",
                polished: "预计需要35天完成。"
            )
        )
    }

    func testAcceptsNumericPreservationAndExplicitNumericSelfRepair() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "那就是中心点离墙，大概是，320。",
                polished: "那就是中心点离墙，大概是320。"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "一共买了3箱，错了，是5箱矿泉水",
                polished: "一共买了5箱矿泉水"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "距离是3.5米，不对，是4.5米",
                polished: "距离是4.5米"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "距离是3.5米，不对，是4.5米",
                polished: "距离是45米"
            )
        )
    }

    func testRejectsDeletingProtectedMorphemesAndQuotedFillers() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "呃逆持续了多久",
                polished: "逆持续了多久？"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "额度不足请充值",
                polished: "度不足请充值"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "金额一共是320元",
                polished: "金一共是320元"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "他说“呃，我再想想”。",
                polished: "他说“我再想想”。"
            )
        )
    }
}
