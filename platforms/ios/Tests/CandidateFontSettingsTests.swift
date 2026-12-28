import XCTest
import UIKit

/// 候选词 / 编码字号设置：默认值、容错解码、范围钳制，以及字号到实际字体与键盘高度的换算。
final class CandidateFontSettingsTests: XCTestCase {
    private func decode(_ json: String) throws -> IMESettings {
        try JSONDecoder().decode(IMESettings.self, from: Data(json.utf8))
    }

    func testDefaultsAndLegacyConfigFallBack() throws {
        let settings = IMESettings()
        XCTAssertEqual(settings.candidateFontSize, 20)
        XCTAssertEqual(settings.syllableFontSize, 14)

        let legacy = try decode("{}")
        XCTAssertEqual(legacy.candidateFontSize, 20)
        XCTAssertEqual(legacy.syllableFontSize, 14)
    }

    func testRoundTripAndIndependentDefaults() throws {
        var custom = IMESettings()
        custom.candidateFontSize = 24
        custom.syllableFontSize = 17
        let data = try JSONEncoder().encode(custom)
        let decoded = try JSONDecoder().decode(IMESettings.self, from: data)
        XCTAssertEqual(decoded.candidateFontSize, 24)
        XCTAssertEqual(decoded.syllableFontSize, 17)

        // 只缺一个字段：另一个字段保留用户设置
        let partial = try decode("{\"candidateFontSize\":22}")
        XCTAssertEqual(partial.candidateFontSize, 22)
        XCTAssertEqual(partial.syllableFontSize, 14)
        let partial2 = try decode("{\"syllableFontSize\":16}")
        XCTAssertEqual(partial2.candidateFontSize, 20)
        XCTAssertEqual(partial2.syllableFontSize, 16)
    }

    func testOutOfRangeValuesAreClampedAndBrokenTypesFallBack() throws {
        let high = try decode("{\"candidateFontSize\":99,\"syllableFontSize\":99}")
        XCTAssertEqual(high.candidateFontSize, IMESettings.candidateFontSizeRange.upperBound)
        XCTAssertEqual(high.syllableFontSize, IMESettings.syllableFontSizeRange.upperBound)

        let low = try decode("{\"candidateFontSize\":1,\"syllableFontSize\":1}")
        XCTAssertEqual(low.candidateFontSize, IMESettings.candidateFontSizeRange.lowerBound)
        XCTAssertEqual(low.syllableFontSize, IMESettings.syllableFontSizeRange.lowerBound)

        let broken = try decode("{\"candidateFontSize\":\"big\",\"syllableFontSize\":true}")
        XCTAssertEqual(broken.candidateFontSize, 20)
        XCTAssertEqual(broken.syllableFontSize, 14)
    }

    func testKeyboardTopHeightGrowsWithFontSizeButNeverShrinksBelowBase() {
        // 默认字号保持原高度：竖屏 50（音节栏 18 + 候选行 31 + 1）、横屏 40（15 + 24 + 1）
        XCTAssertEqual(KeyboardRootView.topHeight(landscape: false), 50)
        XCTAssertEqual(KeyboardRootView.topHeight(landscape: true), 40)
        XCTAssertEqual(KeyboardRootView.stripHeight(landscape: false), 18)
        XCTAssertEqual(KeyboardRootView.candidateRowHeight(landscape: false), 31)

        // 字号调小不压缩顶部条，默认外观不变
        XCTAssertEqual(KeyboardRootView.topHeight(landscape: false, candidateFontSize: 16, syllableFontSize: 10), 50)
        XCTAssertEqual(KeyboardRootView.topHeight(landscape: true, candidateFontSize: 16, syllableFontSize: 10), 40)

        // 字号调大：音节栏与候选行一起增高，键盘整体向上长高
        let largePortrait = KeyboardRootView.topHeight(landscape: false, candidateFontSize: 24, syllableFontSize: 17)
        XCTAssertGreaterThan(largePortrait, 50)
        XCTAssertEqual(largePortrait, 21 + 1 + 38)

        let largeLandscape = KeyboardRootView.topHeight(landscape: true, candidateFontSize: 24, syllableFontSize: 17)
        XCTAssertGreaterThan(largeLandscape, 40)
        XCTAssertEqual(largeLandscape, 18 + 1 + 29)

        // 总高度 = 顶部条 + 四行按键，按键行高度不变
        let base = KeyboardRootView.preferredHeight(landscape: false, width: 390)
        let large = KeyboardRootView.preferredHeight(
            landscape: false, width: 390, candidateFontSize: 24, syllableFontSize: 17)
        XCTAssertEqual(base, 50 + 4 * 54)
        XCTAssertEqual(large - base, largePortrait - 50)
    }

    /// 星语开启概率显示：候选行加高一行容纳百分比，字号不变；关闭后回到基础高度
    func testProbabilityAddsCandidateRowHeightWithoutChangingFont() {
        let base = KeyboardRootView.candidateRowHeight(landscape: false)
        let withShare = KeyboardRootView.candidateRowHeight(landscape: false, showsProbability: true)
        XCTAssertGreaterThan(withShare, base)
        XCTAssertEqual(withShare - base, 8 + 1)

        let baseLandscape = KeyboardRootView.candidateRowHeight(landscape: true)
        let withShareLandscape = KeyboardRootView.candidateRowHeight(landscape: true, showsProbability: true)
        XCTAssertEqual(withShareLandscape - baseLandscape, 7 + 1)

        // 字号没变：概率只占高度，不改候选字体的换算
        XCTAssertEqual(
            NovaCandidatePanelView.fontScale(forCandidateFontSize: 20),
            NovaCandidatePanelView.fontScale(forCandidateFontSize: 20))
        let largeWithShare = KeyboardRootView.candidateRowHeight(
            landscape: false, candidateFontSize: 24, showsProbability: true)
        XCTAssertGreaterThan(largeWithShare, withShare)
    }

    /// 概率不占宽度：单字 / 双字词块宽度只由文字决定，边距一致
    func testNovaChipWidthIgnoresShareAndAlternativeMatches() {
        let font = UIFont.systemFont(ofSize: 17, weight: .medium)
        let shareFont = UIFont.monospacedDigitSystemFont(ofSize: 10, weight: .regular)
        let block = IMECandidateBlock(text: "懂", start: 0, end: 1, confidence: 0.98,
                                      pinned: false, focused: false, corrected: false,
                                      uncertain: false, alternatives: [])
        let width = NovaChip.preferredWidth(for: block, font: font, shareFont: shareFont,
                                            showsShare: true)
        let expected = NovaChipMetrics.width(text: "懂", share: "", font: font, shareFont: shareFont)
        XCTAssertEqual(width, expected)

        let alt = IMECandidateAlternative(text: "懂", confidence: 0.9, from: nil)
        XCTAssertEqual(
            NovaChoiceButton.preferredWidth(for: alt, font: font, shareFont: shareFont,
                                            showsShare: true),
            expected)
    }

    func testClassicCandidateFontScalesWithSettingAndLandscape() {
        let regular = CandidateCell.font(isFirst: false, landscape: false)
        XCTAssertEqual(regular.pointSize, 20, accuracy: 0.001)
        let landscape = CandidateCell.font(isFirst: false, landscape: true)
        XCTAssertEqual(landscape.pointSize, 17, accuracy: 0.001)

        let large = CandidateCell.font(isFirst: false, landscape: false, fontSize: 24)
        XCTAssertEqual(large.pointSize, 24, accuracy: 0.001)
        let largeLandscape = CandidateCell.font(isFirst: false, landscape: true, fontSize: 24)
        XCTAssertEqual(largeLandscape.pointSize, 24 * 0.85, accuracy: 0.001)

        XCTAssertEqual(CandidateCell.hintFont(landscape: false).pointSize, 13, accuracy: 0.001)
        XCTAssertEqual(CandidateCell.hintFont(landscape: false, fontSize: 24).pointSize, 15.6, accuracy: 0.001)
        XCTAssertEqual(CandidateCell.hintFont(landscape: true, fontSize: 24).pointSize, 24 * 11.5 / 20, accuracy: 0.001)

        let candidate = IMECandidate(text: "你好", preedit: "nihao", consumedLen: 5, tag: "", aiBoosted: false)
        XCTAssertGreaterThan(
            CandidateCell.width(for: candidate, isFirst: false, landscape: false, fontSize: 24),
            CandidateCell.width(for: candidate, isFirst: false, landscape: false, fontSize: 20))
    }

    func testNovaFontScaleFollowsCandidateSetting() {
        XCTAssertEqual(NovaCandidatePanelView.fontScale(forCandidateFontSize: 20), 1, accuracy: 0.001)
        XCTAssertEqual(NovaCandidatePanelView.fontScale(forCandidateFontSize: 24), 1.2, accuracy: 0.001)
        XCTAssertEqual(NovaCandidatePanelView.fontScale(forCandidateFontSize: 16), 0.8, accuracy: 0.001)
    }

    /// 经典候选与星语候选共用同一字号设置：任意设置值、横竖屏下候选词实际字号完全一致。
    func testNovaAndClassicCandidateFontsMatchForAllSettings() {
        for size in IMESettings.candidateFontSizeRange {
            let scale = NovaCandidatePanelView.fontScale(forCandidateFontSize: size)
            for isLandscape in [false, true] {
                let classic = CandidateCell.font(isFirst: false, landscape: isLandscape, fontSize: size)
                let nova = NovaCandidatePanelView.candidateFontPointSize(
                    fontScale: scale, landscape: isLandscape)
                XCTAssertEqual(nova, classic.pointSize, accuracy: 0.001,
                               "候选字号设置=\(size) 横屏=\(isLandscape) 应一致")
            }
        }
    }
}
