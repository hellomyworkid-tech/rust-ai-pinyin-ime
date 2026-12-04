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
}
