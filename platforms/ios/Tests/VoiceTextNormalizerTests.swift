import XCTest

final class VoiceTextNormalizerTests: XCTestCase {
    func testNormalizesPunctuationSpacesAndHanGaps() {
        XCTAssertEqual(
            VoiceTextNormalizer.normalize(
                "你把我整糊涂了 ，明天下午 3:00我们在公司开会 ，记得带上落地机柜的报价单。"
            ),
            "你把我整糊涂了，明天下午 3:00我们在公司开会，记得带上落地机柜的报价单。"
        )
        XCTAssertEqual(VoiceTextNormalizer.normalize("你 好"), "你好")
        XCTAssertEqual(VoiceTextNormalizer.normalize("打开 iPhone 设置"), "打开 iPhone 设置")
        XCTAssertEqual(VoiceTextNormalizer.normalize("  hello   world  "), "hello world")
        XCTAssertEqual(VoiceTextNormalizer.normalize("好的 。"), "好的。")
        XCTAssertEqual(VoiceTextNormalizer.normalize("（ 测试 ）"), "（测试）")
    }

    func testEmptyOrWhitespaceBecomesEmpty() {
        XCTAssertEqual(VoiceTextNormalizer.normalize(""), "")
        XCTAssertEqual(VoiceTextNormalizer.normalize("   \n\t  "), "")
    }
}
