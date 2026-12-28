import XCTest

final class PersonalizationTests: XCTestCase {
    func testVoiceTermsPrivacyAndLimit() {
        var imported = Phrase(text: "本机短语")
        imported.localOnly = true
        let words = VoiceTerms.vocabulary(
            personal: ["小鹤", "小鹤", "隐私词"] + (0..<120).map { "自造词\($0)" },
            phrases: [Phrase(text: "星语"), Phrase(text: "隐私词", alias: "别名"), imported, Phrase(text: "一")])
        XCTAssertEqual(words.count, 100)
        XCTAssertEqual(Set(words).count, 100)
        XCTAssertTrue(words.contains("星语"))
        XCTAssertFalse(words.contains("隐私词"))
        XCTAssertFalse(words.contains("本机短语"))
        XCTAssertFalse(words.contains("一"))
        let keep = VoiceTerms.relevant(words, in: "正在使用小鹤双拼")
        XCTAssertEqual(keep, ["小鹤"])
        VoiceTerms.$protectedWords.withValue(keep) {
            XCTAssertTrue(VoiceTerms.instruction.contains("小鹤"))
            XCTAssertFalse(VoiceTerms.instruction.contains("星语"))
        }
        XCTAssertTrue(VoiceTerms.instruction.isEmpty)
    }

    func testForgetManualRemovesOnlyRelatedEntries() {
        var dict = UserDictionary()
        dict.records["ci\t词"] = .init(text: "词", code_key: "ci", dynamic_score: 2, last_updated_secs: 3, commit_count: 4, manual: true)
        dict.custom_words = ["ci": ["词", "辞"]]
        dict.user_bigrams = ["用\t词": 1, "用\t辞": 2]
        dict.context_choices = ["用\tci": .init(text: "词", seq: 1)]
        dict.forgetManual("ci\t词")
        XCTAssertTrue(dict.records.isEmpty)
        XCTAssertEqual(dict.custom_words["ci"], ["辞"])
        XCTAssertEqual(dict.user_bigrams, ["用\t辞": 2])
        XCTAssertEqual(dict.context_choices?.count, 0)
    }

    func testSharedPreferences() throws {
        var settings = IMESettings()
        settings.showsMemoryUsage = true
        settings.novaRestartID = UUID()
        settings.novaTreeCap = .cap1536
        settings.letterSwipeMap["a"] = .init(down: .action(.toggleHaptics))
        settings.spaceArcFanActions[2] = .toggleLanguage
        let decoded = try JSONDecoder().decode(IMESettings.self, from: JSONEncoder().encode(settings))
        XCTAssertEqual(decoded, settings)
    }
}
