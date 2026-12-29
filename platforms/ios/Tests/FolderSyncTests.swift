import XCTest

final class FolderSyncTests: XCTestCase {
    func testDictionaryMerge() throws {
        let left = #"{"records":{"ni\t你":{"text":"你","code_key":"ni","commit_count":8,"last_updated_secs":1,"dynamic_score":2,"manual":true}},"custom_words":{"ni":["你"]},"user_bigrams":{"a":2},"decay_lambda":0.0000011,"next_seq":2}"#
        let right = #"{"records":{"ni\t你":{"text":"你","code_key":"ni","commit_count":3,"last_updated_secs":9,"dynamic_score":5},"hao\t好":{"text":"好","code_key":"hao","commit_count":1,"last_updated_secs":3,"dynamic_score":1}},"custom_words":{"ni":["你","拟"]},"user_bigrams":{"a":1,"b":2},"decay_lambda":0.0000011,"next_seq":11,"context_choices":{"ctx":{"text":"好","seq":10}}}"#
        var dict = try JSONDecoder().decode(UserDictionary.self, from: Data(left.utf8))
        let other = try JSONDecoder().decode(UserDictionary.self, from: Data(right.utf8))
        dict.merge(other)
        XCTAssertEqual(dict.records.count, 2)
        XCTAssertEqual(dict.records["ni\t你"]?.commit_count, 8)
        XCTAssertEqual(dict.records["ni\t你"]?.last_updated_secs, 9)
        XCTAssertEqual(dict.records["ni\t你"]?.manual, true)
        XCTAssertEqual(dict.custom_words["ni"]?.count, 2)
        XCTAssertEqual(dict.user_bigrams, ["a": 2, "b": 2])
        XCTAssertEqual(dict.context_choices?["ctx"]?.seq, 10)
        XCTAssertEqual(dict.next_seq, 11)
        let merged = dict
        dict.merge(other)
        XCTAssertEqual(dict, merged)
    }

    func testPhraseUnion() {
        var privatePhrase = Phrase(text: "仅本机")
        privatePhrase.localOnly = true
        let a = Phrase(text: "你好", alias: "问候")
        let result = FolderMerge.phrases([a, privatePhrase], [Phrase(text: " 你好 "), Phrase(id: a.id, text: "再见")])
        XCTAssertEqual(result.count, 3)
        XCTAssertEqual(result.first?.alias, "问候")
        XCTAssertEqual(Set(result.map(\.id)).count, 3)
        XCTAssertEqual(result.filter { $0.localOnly != true }.count, 2)
    }

    func testMigrationAndFiles() throws {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? fm.removeItem(at: base) }
        let local = base.appendingPathComponent("group")
        let folder = base.appendingPathComponent("drive")
        try fm.createDirectory(at: folder, withIntermediateDirectories: true)
        let legacy = base.appendingPathComponent("user_dict.json")
        var dict = UserDictionary()
        dict.custom_words = ["ni": ["你"]]
        try JSONEncoder().encode(dict).write(to: legacy)
        XCTAssertEqual(UserDictionary.keyboardURL(privateURL: legacy, sharedDirectory: nil), legacy)
        let migrated = UserDictionary.keyboardURL(privateURL: legacy, sharedDirectory: local)
        XCTAssertEqual(migrated, local.appendingPathComponent("user_dict.json"))
        let phraseURL = local.appendingPathComponent("phrases.json")
        var item = Phrase(text: "仅本机")
        item.localOnly = true
        try PhraseStore.save([item, Phrase(text: "你好")], to: phraseURL)
        var settings = IMESettings()
        settings.cloudAPIKey = "demo"
        let remote = FolderMerge.SettingsFile(settings: settings, updatedAt: 1234)
        try JSONEncoder().encode(remote).write(to: folder.appendingPathComponent("settings.json"))
        _ = try FolderMerge.run(local: local, folder: folder)
        XCTAssertEqual(IMESettings.load(from: local.appendingPathComponent("settings.json")), settings)
        XCTAssertEqual(PhraseStore.load(from: folder.appendingPathComponent("phrases.json")).map(\.text), ["你好"])
        XCTAssertEqual(PhraseStore.load(from: phraseURL).count, 2)
        let result = try JSONDecoder().decode(UserDictionary.self, from: Data(contentsOf: folder.appendingPathComponent("user_dict.json")))
        XCTAssertEqual(result, dict)
        settings.cloudAPIKey = "updated"
        try settings.save(to: local.appendingPathComponent("settings.json"))
        _ = try FolderMerge.run(local: local, folder: folder)
        let file = try Data(contentsOf: folder.appendingPathComponent("settings.json"))
        let uploaded = try JSONDecoder().decode(FolderMerge.SettingsFile.self, from: file)
        XCTAssertEqual(uploaded.settings, settings)

        // 合并两端常用语后，下一次编辑保存不能静默丢掉第 201 条及以后内容。
        let extra = (0..<PhraseStore.maxCount).map { Phrase(text: "短语-\($0)") }
        try PhraseStore.save(extra, to: folder.appendingPathComponent("phrases.json"))
        _ = try FolderMerge.run(local: local, folder: folder)
        var all = PhraseStore.load(from: phraseURL)
        all[0].alias = "更新"
        try PhraseStore.save(all, to: phraseURL)
        XCTAssertEqual(PhraseStore.load(from: phraseURL).count, PhraseStore.maxCount + 2)
    }
}
