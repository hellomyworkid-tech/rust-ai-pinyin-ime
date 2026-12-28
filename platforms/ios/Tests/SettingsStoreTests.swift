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
        settings.localModelID = "qwen2.5-0.5b-q4km"
        settings.fuzzy.zZh = false
        settings.fuzzy.nL = true
        settings.fuzzy.typoCorrection = false
        settings.keyClickSound = false
        settings.haptics = false
        settings.splitUnfoldedKeyboard = false
        try settings.save(to: fileURL)   // 目录不存在，要自己建
        XCTAssertEqual(IMESettings.load(from: fileURL), settings)
    }

    func testSplitUnfoldedKeyboardDefaultsToTrueAndResetsIndependentlyWhenMissing() throws {
        XCTAssertTrue(IMESettings().splitUnfoldedKeyboard, "折叠屏展开态默认启用两侧分离键盘")
        let loaded = try loadAfterEditing { $0["splitUnfoldedKeyboard"] = nil }
        XCTAssertTrue(loaded.splitUnfoldedKeyboard)
        XCTAssertEqual(loaded.aiMode, .local)
    }

    func testSplitLandscapeKeyboardDefaultsToFalseAndResetsIndependentlyWhenMissing() throws {
        XCTAssertFalse(IMESettings().splitLandscapeKeyboard, "直板机横屏默认整排键盘，点工具栏分离按钮再切")
        let loaded = try loadAfterEditing { $0["splitLandscapeKeyboard"] = nil }
        XCTAssertFalse(loaded.splitLandscapeKeyboard)
        XCTAssertEqual(loaded.aiMode, .local)

        // 只有展开内屏或横屏才启用分离键盘；竖屏永远整排
        var settings = IMESettings()
        XCTAssertTrue(settings.splitKeyboardActive(unfolded: true, landscape: false))
        XCTAssertFalse(settings.splitKeyboardActive(unfolded: false, landscape: true))
        XCTAssertFalse(settings.splitKeyboardActive(unfolded: false, landscape: false))
        settings.splitLandscapeKeyboard = true
        XCTAssertTrue(settings.splitKeyboardActive(unfolded: false, landscape: true))
        XCTAssertFalse(settings.splitKeyboardActive(unfolded: false, landscape: false))
        settings.splitUnfoldedKeyboard = false
        XCTAssertFalse(settings.splitKeyboardActive(unfolded: true, landscape: false))
    }

    func testVoiceInputDefaultsToTrueWhenDecodingEmptyObject() throws {
        let decoded = try JSONDecoder().decode(IMESettings.self, from: Data("{}".utf8))
        XCTAssertTrue(decoded.voiceInput)
        XCTAssertFalse(decoded.voicePolish)
    }

    func testLetterSwipeMapRoundTrip() throws {
        var settings = IMESettings()
        settings.letterSwipeMap = [
            "q": IMESettings.LetterSwipe(up: .character("1"), down: .action(.copy)),
            "a": IMESettings.LetterSwipe(up: .action(.backspace)),
        ]
        try settings.save(to: fileURL)
        let loaded = IMESettings.load(from: fileURL)
        XCTAssertEqual(loaded.letterSwipeMap["q"]?.up, .character("1"))
        XCTAssertEqual(loaded.letterSwipeMap["q"]?.down, .action(.copy))
        XCTAssertEqual(loaded.letterSwipeMap["a"]?.up, .action(.backspace))
        XCTAssertNil(loaded.letterSwipeMap["a"]?.down)
    }

    func testLetterSwipeMapDefaultsEmptyWhenMissing() throws {
        let decoded = try JSONDecoder().decode(IMESettings.self, from: Data("{}".utf8))
        XCTAssertTrue(decoded.letterSwipeMap.isEmpty)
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

    func testHapticMigrationAndRoundTrip() throws {
        var settings = try JSONDecoder().decode(IMESettings.self, from: Data(#"{"haptics":false}"#.utf8))
        XCTAssertFalse(settings.haptics)
        XCTAssertEqual(settings.hapticStyle, .system)
        settings.hapticStyle = .heavy
        let restored = try JSONDecoder().decode(IMESettings.self, from: JSONEncoder().encode(settings))
        XCTAssertFalse(restored.haptics)
        XCTAssertEqual(restored.hapticStyle, .heavy)
    }

    func testCloudMixedText() {
        XCTAssertEqual(CloudReranker.clean("“升级 iOS 26！”", pinyin: "shengjiios"), "升级 iOS 26！")
        XCTAssertEqual(CloudReranker.clean("5G", pinyin: "wuji"), "5G")
        XCTAssertNil(CloudReranker.clean("✨你好", pinyin: "nihao"))
        XCTAssertNil(CloudReranker.clean("你好\n解释", pinyin: "nihao"))
    }

    func testCloudSettingsMigration() throws {
        let legacy = try JSONDecoder().decode(IMESettings.self, from: Data(#"{"aiMode":"local"}"#.utf8))
        XCTAssertEqual([legacy.cloudBaseURL, legacy.cloudAPIKey, legacy.cloudModel], ["", "", ""])
        XCTAssertEqual(legacy.cloudTimeoutMs, 1500)
        var cloud = legacy
        cloud.cloudTimeoutMs = 2000
        XCTAssertFalse(legacy.cloudRerankEnabled)
        let migrated = try JSONDecoder().decode(IMESettings.self, from: Data(#"{"aiMode":"cloud","lastAIChoiceMode":"cloud"}"#.utf8))
        XCTAssertTrue(migrated.cloudRerankEnabled)
        XCTAssertEqual(migrated.aiMode, .off)
        cloud.cloudRerankEnabled = true
        cloud.cloudBaseURL = "https://example.org/v1/chat/completions/"
        cloud.cloudAPIKey = "test"
        cloud.cloudModel = "model"
        let decoded = try JSONDecoder().decode(IMESettings.self, from: JSONEncoder().encode(cloud))
        XCTAssertEqual(decoded, cloud)
        XCTAssertNotNil(CloudChat(decoded))
    }

    func testUnknownEnumValueOrWrongTypeResetsOnlyThatField() throws {
        let loaded = try loadAfterEditing { object in
            object["aiMode"] = "future_mode"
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

    func testKeyboardSaveFallsBackToOverrideAndNewerSharedWins() throws {
        let fm = FileManager.default
        let roDir = directory.appendingPathComponent("ReadOnlyGroup", isDirectory: true)
        try fm.createDirectory(at: roDir, withIntermediateDirectories: true)
        let roSharedURL = roDir.appendingPathComponent("settings.json")
        let overrideURL = directory.appendingPathComponent("KeyboardContainer/settings_override.json")
        defer { try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: roDir.path) }

        let initial = IMESettings()
        try initial.save(to: roSharedURL)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -20)], ofItemAtPath: roSharedURL.path)
        // 模拟未开启完全访问：共享目录不可写
        try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: roDir.path)

        var fromKeyboard = IMESettings()
        fromKeyboard.aiMode = .off
        fromKeyboard.emojiCandidates = false
        fromKeyboard.fuzzy.typoCorrection = false
        fromKeyboard.saveFromKeyboard(sharedURL: roSharedURL, overrideURL: overrideURL)

        XCTAssertTrue(fm.fileExists(atPath: overrideURL.path), "共享目录不可写时应回退写入键盘容器")
        XCTAssertEqual(IMESettings.loadForKeyboard(sharedURL: roSharedURL, overrideURL: overrideURL), fromKeyboard)

        // 随后用户在宿主 App 里修改了设置：共享文件更新时间更晚，应以共享文件为准并清理旧覆盖文件
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: roDir.path)
        var fromApp = IMESettings()
        fromApp.aiMode = .local
        fromApp.localModelID = "qwen2.5-0.5b-q4km"
        fromApp.emojiCandidates = true
        try fromApp.save(to: roSharedURL)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: 20)], ofItemAtPath: roSharedURL.path)

        XCTAssertEqual(IMESettings.loadForKeyboard(sharedURL: roSharedURL, overrideURL: overrideURL), fromApp)
        XCTAssertFalse(fm.fileExists(atPath: overrideURL.path), "共享文件更新后应清理过期的本地覆盖文件")
    }

    func testSettingsStoreReloadPicksUpExternalKeyboardChanges() throws {
        let store = SettingsStore(initial: IMESettings(), persist: { try $0.save(to: self.fileURL) })
        var external = IMESettings()
        external.aiMode = .off
        external.emojiCandidates = false
        try external.save(to: fileURL)

        store.reload(using: { IMESettings.load(from: self.fileURL) })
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
    private final class MemoryKVS: SettingsKVS {
        var data: Data?
        var writes = 0
        func data(forKey key: String) -> Data? { data }
        func set(_ value: Any?, forKey key: String) { data = value as? Data; writes += 1 }
        func synchronize() -> Bool { true }
    }

    func testICloudRemoteFirstAndLocalSave() throws {
        let name = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let kvs = MemoryKVS()
        let sync = ICloudSyncManager(defaults: defaults, provider: { kvs })
        let store = SettingsStore(initial: IMESettings(), iCloud: sync, persist: { try $0.save(to: self.fileURL) })
        sync.start(store)
        var remote = IMESettings()
        remote.cloudAPIKey = "test-key"
        remote.cloudASRAPIKey = "test-voice"
        remote.cloudTimeoutMs = 2000
        remote.hapticStyle = .heavy
        kvs.data = try JSONEncoder().encode(ICloudSyncManager.Snapshot(updatedAt: 123, settings: remote))
        sync.setEnabled(true)
        XCTAssertEqual(kvs.writes, 0)
        XCTAssertEqual(IMESettings.load(from: fileURL), remote)
        store.update { $0.cloudAPIKey = "changed" }
        let saved = try JSONDecoder().decode(ICloudSyncManager.Snapshot.self, from: XCTUnwrap(kvs.data))
        XCTAssertEqual(saved.settings, store.settings)
        XCTAssertEqual(saved.settings.cloudAPIKey, "changed")
        XCTAssertEqual(kvs.writes, 1)
        kvs.data = try JSONEncoder().encode(ICloudSyncManager.Snapshot(updatedAt: 124, settings: remote))
        sync.externalChange(NSUbiquitousKeyValueStoreServerChange)
        XCTAssertEqual(store.settings.cloudAPIKey, "changed")
        kvs.data = try JSONEncoder().encode(ICloudSyncManager.Snapshot(updatedAt: saved.updatedAt + 1, settings: remote))
        sync.externalChange(NSUbiquitousKeyValueStoreServerChange)
        XCTAssertEqual(store.settings, remote)
        XCTAssertEqual(kvs.writes, 1)
        sync.setEnabled(false)
        store.update { $0.cloudAPIKey = "local" }
        XCTAssertEqual(kvs.writes, 1)
        sync.download()
        XCTAssertEqual(store.settings, remote)
    }

    func testICloudColdCacheAndMissingPermission() throws {
        let name = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let kvs = MemoryKVS()
        let sync = ICloudSyncManager(defaults: defaults, provider: { kvs })
        let store = SettingsStore(initial: IMESettings(), iCloud: sync, persist: { _ in })
        let denied = ICloudSyncManager(defaults: defaults, provider: { nil })
        denied.start(store)
        denied.setEnabled(true)
        XCTAssertFalse(denied.iCloudSyncEnabled)
        XCTAssertFalse(denied.available)
        sync.start(store)
        sync.setEnabled(true)
        store.update { $0.cloudRerankEnabled = true }
        XCTAssertEqual(kvs.writes, 0)
        sync.externalChange(NSUbiquitousKeyValueStoreInitialSyncChange)
        XCTAssertEqual(kvs.writes, 1)
        sync.externalChange(NSUbiquitousKeyValueStoreAccountChange)
        XCTAssertFalse(sync.iCloudSyncEnabled)
    }
}
