import XCTest

@MainActor
final class SettingsStoreTests: XCTestCase {
    private var directory: URL!

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("settings-\(UUID().uuidString)")
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: directory)
    }

    private var fileURL: URL { directory.appendingPathComponent("AIPinyin/settings.json") }

    func testRoundTripThroughTemporaryDirectory() throws {
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "qwen2.5-0.5b-2026.12.26"
        settings.fuzzy.zZh = false
        settings.fuzzy.nL = true
        settings.fuzzy.typoCorrection = false
        settings.keyClickSound = false
        settings.haptics = false
        settings.splitUnfoldedKeyboard = false
        settings.swipeUpSymbols = false
        try settings.save(to: fileURL)   // 目录不存在，要自己建
        XCTAssertEqual(IMESettings.load(from: fileURL), settings)
    }

    func testSplitUnfoldedKeyboardDefaultsToTrueAndResetsIndependentlyWhenMissing() throws {
        XCTAssertTrue(IMESettings().splitUnfoldedKeyboard, "折叠屏展开态默认启用两侧分离键盘")
        let loaded = try loadAfterEditing { $0["splitUnfoldedKeyboard"] = nil }
        XCTAssertTrue(loaded.splitUnfoldedKeyboard)
        XCTAssertEqual(loaded.aiMode, .local)
    }

    func testVoiceInputDefaultsToTrueWhenDecodingEmptyObject() throws {
        let decoded = try JSONDecoder().decode(IMESettings.self, from: Data("{}".utf8))
        XCTAssertTrue(decoded.voiceInput)
        XCTAssertFalse(decoded.voicePolish)
    }

    func testMissingOrBrokenFileGivesDefaults() throws {
        XCTAssertEqual(IMESettings.load(from: fileURL), IMESettings())
        try FileManager.default.createDirectory(at: fileURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("不是 JSON".utf8).write(to: fileURL)
        XCTAssertEqual(IMESettings.load(from: fileURL), IMESettings())
    }

    /// 写进去一份非默认设置，再把 JSON 改坏一处读回来
    private func loadAfterEditing(_ edit: (inout [String: Any]) -> Void) throws -> IMESettings {
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "qwen3-0.6b-q4km"
        settings.fuzzy.nL = true
        settings.fuzzy.zZh = false
        settings.keyClickSound = false
        try settings.save(to: fileURL)
        var object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: fileURL)) as? [String: Any])
        edit(&object)
        try JSONSerialization.data(withJSONObject: object).write(to: fileURL)
        return IMESettings.load(from: fileURL)
    }

    /// 换过文件的模型，设置里存着旧文件的 id：读出来换成现在的，选中的模型不会丢
    func testEarlierModelIDIsTranslated() throws {
        let loaded = try loadAfterEditing { $0["localModelID"] = "qwen2.5-0.5b-q4km" }
        XCTAssertEqual(loaded.localModelID, "qwen2.5-0.5b-2026.12.26")
        XCTAssertEqual(try loadAfterEditing { $0["localModelID"] = "以后才有的模型" }.localModelID, "以后才有的模型")
    }

    /// 缺一个键（以后的版本加了字段、旧文件里没有）只让那一个字段回到默认值（SW-4）
    func testMissingKeyResetsOnlyThatField() throws {
        let loaded = try loadAfterEditing { $0["haptics"] = nil }
        XCTAssertEqual(loaded.aiMode, .local)
        XCTAssertEqual(loaded.localModelID, "qwen3-0.6b-q4km")
        XCTAssertTrue(loaded.fuzzy.nL)
        XCTAssertFalse(loaded.keyClickSound)
        XCTAssertTrue(loaded.haptics, "缺的字段取默认值")
    }

    func testMissingFuzzyKeyResetsOnlyThatSwitch() throws {
        let loaded = try loadAfterEditing { object in
            var fuzzy = object["fuzzy"] as? [String: Any] ?? [:]
            fuzzy["typoCorrection"] = nil
            object["fuzzy"] = fuzzy
        }
        XCTAssertTrue(loaded.fuzzy.nL)
        XCTAssertFalse(loaded.fuzzy.zZh)
        XCTAssertTrue(loaded.fuzzy.typoCorrection)
        XCTAssertEqual(loaded.aiMode, .local)
    }

    func testUnknownEnumValueOrWrongTypeResetsOnlyThatField() throws {
        let loaded = try loadAfterEditing { object in
            object["aiMode"] = "cloud"
            object["keyClickSound"] = "yes"
            object["fuzzy"] = 42
        }
        XCTAssertEqual(loaded.aiMode, IMESettings().aiMode)
        XCTAssertTrue(loaded.keyClickSound)
        XCTAssertEqual(loaded.fuzzy, IMESettings.Fuzzy())
        XCTAssertEqual(loaded.localModelID, "qwen3-0.6b-q4km", "别的字段保留")
    }

    func testExtraKeysAndEmptyObjectAreFine() throws {
        let loaded = try loadAfterEditing { $0["somethingNew"] = [1, 2] }
        XCTAssertEqual(loaded.aiMode, .local)
        try Data("{}".utf8).write(to: fileURL)
        XCTAssertEqual(IMESettings.load(from: fileURL), IMESettings())
    }

    func testJSONUsesFieldNamesTheKeyboardReads() throws {
        var settings = IMESettings()
        settings.aiMode = .off
        try settings.save(to: fileURL)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: fileURL)) as? [String: Any])
        XCTAssertEqual(object["aiMode"] as? String, "off")
        XCTAssertNotNil(object["fuzzy"] as? [String: Any])
        XCTAssertEqual(object["keyClickSound"] as? Bool, true)
    }

    func testEveryChangeIsWrittenImmediately() throws {
        let store = SettingsStore(initial: IMESettings(), persist: { try $0.save(to: self.fileURL) })
        store.update { $0.aiMode = .local }
        XCTAssertEqual(IMESettings.load(from: fileURL).aiMode, .local)
        store.update { $0.fuzzy.inIng = false }
        XCTAssertFalse(IMESettings.load(from: fileURL).fuzzy.inIng)
        store.update { $0.haptics = false }
        let loaded = IMESettings.load(from: fileURL)
        XCTAssertFalse(loaded.haptics)
        XCTAssertEqual(loaded, store.settings)
    }

    /// 开了完全访问时，键盘的快捷面板直接写同一个文件。App 内存里的还是旧的，不能整份盖回去
    func testChangeIsMadeOnTheLatestFile() throws {
        let store = SettingsStore(initial: IMESettings(), read: { .read(from: self.fileURL) }, persist: { try $0.save(to: self.fileURL) })
        store.update { $0.aiMode = .local }
        var keyboard = IMESettings.load(from: fileURL)
        keyboard.inputMode = .nineKey
        try keyboard.save(to: fileURL)

        store.update { $0.haptics = false }
        let saved = IMESettings.load(from: fileURL)
        XCTAssertEqual(saved.inputMode, .nineKey)
        XCTAssertEqual(saved.aiMode, .local)
        XCTAssertFalse(saved.haptics)
        XCTAssertEqual(store.settings, saved)
    }

    /// 改成的值文件里已经是了：不用写，但界面要跟上
    func testChangeAlreadyInTheFileOnlyRefreshes() throws {
        var writes = 0
        var external = IMESettings()
        external.inputMode = .nineKey
        let store = SettingsStore(initial: IMESettings(), read: { external }, persist: { _ in writes += 1 })
        store.update { $0.keyboardLayout = .nineKey }
        XCTAssertEqual(writes, 0)
        XCTAssertEqual(store.settings, external)
    }

    /// 文件读不出来时以内存里的为准，不能当成默认设置存回去
    func testUnreadableFileDoesNotResetTheOtherSettings() throws {
        var initial = IMESettings()
        initial.inputMode = .shuangpin
        initial.fuzzy.nL = true
        let store = SettingsStore(initial: initial, read: { .read(from: self.fileURL) }, persist: { try $0.save(to: self.fileURL) })
        try FileManager.default.createDirectory(at: fileURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("不是 JSON".utf8).write(to: fileURL)
        store.reload()
        XCTAssertEqual(store.settings, initial)
        store.update { $0.haptics = false }
        let saved = IMESettings.load(from: fileURL)
        XCTAssertEqual(saved.inputMode, .shuangpin)
        XCTAssertTrue(saved.fuzzy.nL)
        XCTAssertFalse(saved.haptics)
    }

    /// 每一项都数得到，改成没有值也算；合起来是一个选择的几项一起数
    func testChangedSettingsAreCounted() throws {
        var changed = IMESettings()
        changed.haptics = false
        changed.fuzzy.nL = true
        changed.shuangpin = true
        changed.countEdits(since: IMESettings())
        XCTAssertEqual(changed.edits, ["haptics": 1, "fuzzy.nL": 1, "keyboardLayout": 1, "shuangpin": 1, "shuangpinScheme": 1])
        for (id, count) in [("a", 1), (nil, 2)] as [(String?, Int)] {
            let before = changed
            changed.localModelID = id
            changed.countEdits(since: before)
            XCTAssertEqual(changed.edits["localModelID"], count)
            XCTAssertEqual(changed.edits["aiMode"], count)
            XCTAssertEqual(changed.edits["haptics"], 1)
        }
        try changed.save(to: fileURL)
        XCTAssertEqual(IMESettings.load(from: fileURL), changed)
    }

    func testUnchangedValueDoesNotWrite() {
        var writes = 0
        let store = SettingsStore(initial: IMESettings(), persist: { _ in writes += 1 })
        store.update { $0.aiMode = IMESettings().aiMode }
        XCTAssertEqual(writes, 0)
        store.update { $0.aiMode = .off }
        XCTAssertEqual(writes, 1)
    }

    func testSaveFailureIsReported() {
        let store = SettingsStore(initial: IMESettings(), persist: { _ in throw CocoaError(.fileWriteNoPermission) })
        store.update { $0.keyClickSound = false }
        XCTAssertNotNil(store.saveError)
        // 界面上的值仍然是用户刚改的，不回滚
        XCTAssertFalse(store.settings.keyClickSound)
    }

    func testSuccessfulSaveClearsEarlierError() {
        var fail = true
        let store = SettingsStore(initial: IMESettings(), persist: { _ in if fail { throw CocoaError(.fileWriteNoPermission) } })
        store.update { $0.haptics = false }
        XCTAssertNotNil(store.saveError)
        fail = false
        store.update { $0.haptics = true }
        XCTAssertNil(store.saveError)
    }

    /// 上一次没存进去的改动，下一次存成功时一起存
    func testUnsavedChangeIsSavedWithTheNextOne() {
        var fail = true
        var file = IMESettings()
        let store = SettingsStore(initial: IMESettings(), read: { file }, persist: {
            if fail { throw CocoaError(.fileWriteOutOfSpace) }
            file = $0
        })
        store.update { $0.haptics = false }
        fail = false
        store.update { $0.keyClickSound = false }
        XCTAssertFalse(file.haptics)
        XCTAssertFalse(file.keyClickSound)
        // 存进去以后，又以文件里的为准
        file.inputMode = .nineKey
        store.update { $0.emojiCandidates = false }
        XCTAssertEqual(file.inputMode, .nineKey)
        XCTAssertFalse(file.emojiCandidates)
    }

    func testKeyboardSaveAndLoadPrefersSharedWhenWritableAndCleansOverride() throws {
        let overrideURL = directory.appendingPathComponent("KeyboardContainer/settings_override.json")
        var stale = IMESettings()
        stale.emojiCandidates = false
        try stale.save(to: overrideURL)
        XCTAssertTrue(FileManager.default.fileExists(atPath: overrideURL.path))

        var updated = IMESettings()
        updated.aiMode = .off
        updated.emojiCandidates = true
        updated.saveFromKeyboard(sharedURL: fileURL, overrideURL: overrideURL)

        XCTAssertFalse(FileManager.default.fileExists(atPath: overrideURL.path), "写进共享文件成功后应清理旧覆盖文件")
        XCTAssertEqual(IMESettings.loadForKeyboard(sharedURL: fileURL, overrideURL: overrideURL), updated)
    }

    /// 两边各改各的那些情形见 KeyboardSettingsOverrideTests
    func testKeyboardSaveFallsBackToOverride() throws {
        let fm = FileManager.default
        let roDir = directory.appendingPathComponent("ReadOnlyGroup", isDirectory: true)
        try fm.createDirectory(at: roDir, withIntermediateDirectories: true)
        let roSharedURL = roDir.appendingPathComponent("settings.json")
        let overrideURL = directory.appendingPathComponent("KeyboardContainer/settings_override.json")
        defer { try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: roDir.path) }

        try IMESettings().save(to: roSharedURL)
        // 模拟未开启完全访问：共享目录不可写
        try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: roDir.path)

        var fromKeyboard = IMESettings()
        fromKeyboard.aiMode = .off
        fromKeyboard.emojiCandidates = false
        fromKeyboard.fuzzy.typoCorrection = false
        fromKeyboard.saveFromKeyboard(sharedURL: roSharedURL, overrideURL: overrideURL)

        XCTAssertTrue(fm.fileExists(atPath: overrideURL.path), "共享目录不可写时应回退写入键盘容器")
        XCTAssertEqual(IMESettings.loadForKeyboard(sharedURL: roSharedURL, overrideURL: overrideURL), fromKeyboard)
        XCTAssertEqual(IMESettings.load(from: roSharedURL), IMESettings())
    }

    func testSettingsStoreReloadPicksUpExternalKeyboardChanges() throws {
        let store = SettingsStore(initial: IMESettings(), read: { .read(from: self.fileURL) }, persist: { try $0.save(to: self.fileURL) })
        var external = IMESettings()
        external.aiMode = .off
        external.emojiCandidates = false
        try external.save(to: fileURL)

        store.reload()
        XCTAssertEqual(store.settings, external)
    }

    func testNineKeySettingsRoundTripAndIndependentDefaults() throws {
        XCTAssertEqual(IMESettings().keyboardLayout, .qwerty)
        XCTAssertTrue(IMESettings().nineKeyRightHanded)

        var custom = IMESettings()
        custom.keyboardLayout = .nineKey
        custom.nineKeyRightHanded = false
        try custom.save(to: fileURL)
        XCTAssertEqual(IMESettings.load(from: fileURL), custom)

        // 旧版本配置文件缺少新增字段或遇到未知布局枚举值时，只回退对应字段
        let loaded = try loadAfterEditing { object in
            object["keyboardLayout"] = "unknown_layout"
            object["nineKeyRightHanded"] = nil
            object["portraitIdleNextWordBar"] = nil
        }
        XCTAssertEqual(loaded.keyboardLayout, .qwerty)
        XCTAssertTrue(loaded.nineKeyRightHanded)
        XCTAssertFalse(loaded.portraitIdleNextWordBar)
        XCTAssertEqual(loaded.aiMode, .local)
    }

    func testPortraitIdleNextWordBarDefaultOffAndRoundTrip() throws {
        XCTAssertFalse(IMESettings().portraitIdleNextWordBar, "直板空闲联想默认必须关闭")
        var custom = IMESettings()
        custom.portraitIdleNextWordBar = true
        try custom.save(to: fileURL)
        XCTAssertEqual(IMESettings.load(from: fileURL), custom)
    }

    func testFuzzyEnabledPhoneticCountExcludesTypoCorrection() {
        var fuzzy = IMESettings.Fuzzy()
        // 默认开启平翘舌 3 项 + 前后鼻音 3 项 = 6 项，不含 typoCorrection
        XCTAssertEqual(fuzzy.enabledPhoneticCount, 6)
        fuzzy.typoCorrection = false
        XCTAssertEqual(fuzzy.enabledPhoneticCount, 6)
        fuzzy.nL = true
        fuzzy.fH = true
        XCTAssertEqual(fuzzy.enabledPhoneticCount, 8)
        fuzzy.zZh = false
        fuzzy.cCh = false
        fuzzy.sSh = false
        fuzzy.inIng = false
        fuzzy.enEng = false
        fuzzy.anAng = false
        fuzzy.nL = false
        fuzzy.fH = false
        fuzzy.typoCorrection = true
        XCTAssertEqual(fuzzy.enabledPhoneticCount, 0)
    }
}
