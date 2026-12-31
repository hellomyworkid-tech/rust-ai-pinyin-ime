import XCTest

/// 没开「允许完全访问」时，App 和键盘快捷面板各改各的设置：App 改 settings.json，键盘只能把改过的几项存在自己那边。
/// 谁也不能把对方改过的改回去，两边改了同一项就听后改的
@MainActor
final class KeyboardSettingsOverrideTests: XCTestCase {
    private var directory: URL!
    private var sharedURL: URL { directory.appendingPathComponent("Group/settings.json") }
    private var overrideURL: URL { directory.appendingPathComponent("Keyboard/settings_override.json") }

    override func setUpWithError() throws {
        try super.setUpWithError()
        directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try IMESettings().save(to: sharedURL)
        try setSharedWritable(false)
    }

    override func tearDownWithError() throws {
        try setSharedWritable(true)
        try FileManager.default.removeItem(at: directory)
        try super.tearDownWithError()
    }

    /// 键盘没有写权限的样子：目录只读，原子替换和直接写都会失败
    private func setSharedWritable(_ writable: Bool) throws {
        try FileManager.default.setAttributes([.posixPermissions: writable ? 0o755 : 0o555],
                                              ofItemAtPath: sharedURL.deletingLastPathComponent().path)
    }

    private func makeStore() -> SettingsStore {
        let url = sharedURL
        return SettingsStore(initial: .load(from: url), read: { .read(from: url) }, persist: { try $0.save(to: url) })
    }

    private func changeInApp(_ change: (inout IMESettings) -> Void) throws {
        try setSharedWritable(true)
        let store = makeStore()
        store.update(change)
        XCTAssertNil(store.saveError)
        try setSharedWritable(false)
    }

    /// 和 KeyboardViewController 里一样：先读最新的，改一项，再存
    private func changeInKeyboard(_ change: (inout IMESettings) -> Void) {
        var settings = keyboard
        change(&settings)
        settings.saveFromKeyboard(sharedURL: sharedURL, overrideURL: overrideURL)
    }

    /// 手机上没有的模型，别的都算下载好了
    private var missingModels: Set<String> = []

    /// 键盘现在用的设置
    private var keyboard: IMESettings {
        .loadForKeyboard(sharedURL: sharedURL, overrideURL: overrideURL, isDownloaded: { !missingModels.contains($0) })
    }

    private var hasOverride: Bool { FileManager.default.fileExists(atPath: overrideURL.path) }

    // MARK: 改的不是同一项

    func testAppChangeKeepsWhatTheKeyboardChanged() throws {
        changeInKeyboard { $0.inputMode = .nineKey }
        try changeInApp { $0.swipeUpSymbols = false }
        XCTAssertEqual(keyboard.inputMode, .nineKey, "在 App 里改别的，不能把键盘切回全键盘")
        XCTAssertFalse(keyboard.swipeUpSymbols)

        changeInKeyboard { $0.inputMode = .shuangpin }
        try changeInApp { $0.aiMode = .local; $0.localModelID = "a" }
        try changeInApp { $0.haptics = false }
        XCTAssertEqual(keyboard.inputMode, .shuangpin)
        XCTAssertEqual(keyboard.aiMode, .local)
        XCTAssertEqual(keyboard.localModelID, "a")
        XCTAssertFalse(keyboard.haptics)
        XCTAssertFalse(keyboard.swipeUpSymbols)
    }

    func testKeyboardChangesAddUp() throws {
        changeInKeyboard { $0.aiMode = .off }
        changeInKeyboard { $0.emojiCandidates = false }
        try changeInApp { $0.keyClickSound = false }
        changeInKeyboard { $0.portraitIdleNextWordBar = true }
        XCTAssertEqual(keyboard.aiMode, .off)
        XCTAssertFalse(keyboard.emojiCandidates)
        XCTAssertTrue(keyboard.portraitIdleNextWordBar)
        XCTAssertFalse(keyboard.keyClickSound)
    }

    /// 模糊音里的各项也是一项一项算：键盘关了纠错，App 里开关平翘舌
    func testFuzzyOptionsCountSeparately() throws {
        changeInKeyboard { $0.fuzzy.typoCorrection = false }
        try changeInApp { $0.fuzzy.nL = true }
        XCTAssertFalse(keyboard.fuzzy.typoCorrection)
        XCTAssertTrue(keyboard.fuzzy.nL)
        try changeInApp { $0.fuzzy.typoCorrection = false }
        try changeInApp { $0.fuzzy.typoCorrection = true }
        XCTAssertTrue(keyboard.fuzzy.typoCorrection)
        XCTAssertTrue(keyboard.fuzzy.nL)
    }

    // MARK: 改的是同一项

    func testLaterChangeOfTheSameSettingWins() throws {
        changeInKeyboard { $0.aiMode = .off }
        try changeInApp { $0.aiMode = .local }
        XCTAssertEqual(keyboard.aiMode, .local)
        changeInKeyboard { $0.aiMode = .off }
        XCTAssertEqual(keyboard.aiMode, .off)
        try changeInApp { $0.haptics = false }
        XCTAssertEqual(keyboard.aiMode, .off)
    }

    /// App 看不到键盘切成了九宫格，还显示全键盘。用户在 App 里点九宫格再点回全键盘，要的就是全键盘
    func testAppCanChangeBackToTheValueItAlreadyShows() throws {
        changeInKeyboard { $0.inputMode = .nineKey }
        try changeInApp { $0.keyboardLayout = .nineKey }
        try changeInApp { $0.keyboardLayout = .qwerty }
        XCTAssertEqual(keyboard.inputMode, .full)
    }

    /// 改成没有值也是改：不再选任何模型
    func testClearingTheModelCounts() throws {
        try changeInApp { $0.aiMode = .local }
        changeInKeyboard { $0.localModelID = "a" }
        try changeInApp { $0.localModelID = "a" }
        try changeInApp { $0.localModelID = nil }
        XCTAssertNil(keyboard.localModelID)

        try changeInApp { $0.localModelID = "a" }
        changeInKeyboard { $0.localModelID = nil }
        XCTAssertNil(keyboard.localModelID)
        XCTAssertEqual(keyboard.aiMode, .local)
    }

    // MARK: 几项合起来是一个选择

    /// App 显示的是全键盘、全拼，用户选双拼，要的是全键盘上的双拼
    func testChoosingAnInputSchemeInTheAppLeavesNineKey() throws {
        changeInKeyboard { $0.inputMode = .nineKey }
        try changeInApp { $0.pinyinScheme = .xiaohe }
        XCTAssertEqual(keyboard.inputMode, .shuangpin)
    }

    /// 键盘里换回了全拼，App 看不到，还显示双拼。用户在 App 里切到九宫格再切回来，键盘要和 App 显示的一样
    func testChoosingALayoutInTheAppBringsItsSchemeAlong() throws {
        try changeInApp { $0.pinyinScheme = .xiaohe }
        changeInKeyboard { $0.inputMode = .full }
        XCTAssertEqual(keyboard.inputMode, .full)
        try changeInApp { $0.keyboardLayout = .nineKey }
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        try changeInApp { $0.keyboardLayout = .qwerty }
        XCTAssertEqual(keyboard.inputMode, .shuangpin)
    }

    /// 键盘里关了 AI 选词，用户又在 App 里换了个模型用
    func testChoosingAModelInTheAppTurnsTheLocalModelBackOn() throws {
        try changeInApp { $0.aiMode = .local; $0.localModelID = "a" }
        changeInKeyboard { $0.aiMode = .off }
        try changeInApp { $0.localModelID = "b" }
        XCTAssertEqual(keyboard.aiMode, .local)
        XCTAssertEqual(keyboard.localModelID, "b")
    }

    // MARK: 模型下载完、删掉以后，App 自己换用哪个

    /// 接上模型下载的 App
    private func makeApp() -> AppModel {
        let network = NetworkMonitor(forceOffline: true)
        let downloads = ModelDownloadManager(
            catalog: [], transport: FakeDownloadTransport(), directory: directory.appendingPathComponent("Models"),
            stagingDirectory: directory.appendingPathComponent("ModelStaging"), network: network, freeSpace: { 0 })
        let lexicon = LexiconDownloadManager(
            catalog: [], transport: FakeDownloadTransport(), directory: directory.appendingPathComponent("Lexicon"),
            stagingDirectory: directory.appendingPathComponent("LexiconStaging"), network: network, freeSpace: { 0 })
        return AppModel(settings: makeStore(), downloads: downloads, lexicon: lexicon,
                        apple: .live(), keyboard: KeyboardInstallMonitor(), network: network)
    }

    /// 下载期间在键盘里改用了 Apple 的模型：下载完 App 自己选上下好的，AI 方式还是用户选的
    func testFinishedDownloadDoesNotUndoTheKeyboardsChoice() throws {
        try changeInApp { $0.aiMode = .local }
        changeInKeyboard { $0.aiMode = .apple }

        let app = makeApp()
        let model = try XCTUnwrap(ModelCatalog.all.first)
        try setSharedWritable(true)
        app.downloads.onCompleted?(model)
        XCTAssertEqual(app.settings.settings.localModelID, model.id)
        XCTAssertEqual(keyboard.localModelID, model.id)
        XCTAssertEqual(keyboard.aiMode, .apple)

        app.downloads.onRemoved?(model)
        XCTAssertNil(app.settings.settings.localModelID)
        XCTAssertNil(keyboard.localModelID)
        XCTAssertEqual(keyboard.aiMode, .apple)
    }

    /// 键盘里换用了第二个模型，App 看不到，还显示第一个。第二个没有了（在 App 里删了，或者换了手机），键盘要改用第一个
    func testModelPickedInTheKeyboardIsGone() throws {
        try changeInApp { $0.aiMode = .local; $0.localModelID = "a" }
        changeInKeyboard { $0.localModelID = "b"; $0.haptics = false }
        XCTAssertEqual(keyboard.localModelID, "b")

        missingModels = ["b"]
        XCTAssertEqual(keyboard.localModelID, "a")
        XCTAssertEqual(keyboard.aiMode, .local)
        XCTAssertFalse(keyboard.haptics)
    }

    // MARK: 键盘自己那边的文件

    func testNothingIsKeptOnceTheKeyboardAgreesWithTheApp() throws {
        changeInKeyboard { $0.inputMode = .nineKey }
        XCTAssertTrue(hasOverride)
        changeInKeyboard { $0.inputMode = .full }
        XCTAssertFalse(hasOverride)
        try changeInApp { $0.keyboardLayout = .nineKey }
        XCTAssertEqual(keyboard.inputMode, .nineKey)
    }

    /// 后来开了完全访问：键盘能写 settings.json 了，之前存在自己那边的几项一起写过去，App 也看得到
    func testChangesMoveToTheSharedFileOnceItIsWritable() throws {
        changeInKeyboard { $0.inputMode = .nineKey }
        try changeInApp { $0.swipeUpSymbols = false }
        try setSharedWritable(true)
        changeInKeyboard { $0.aiMode = .off }
        XCTAssertFalse(hasOverride)
        let shared = IMESettings.load(from: sharedURL)
        XCTAssertEqual(shared.inputMode, .nineKey)
        XCTAssertEqual(shared.aiMode, .off)
        XCTAssertFalse(shared.swipeUpSymbols)
        XCTAssertEqual(keyboard, shared)
    }

    /// 开了完全访问，不用等下一次在快捷面板里改，键盘一出现 App 就看得到
    func testChangesMoveToTheSharedFileWhenTheKeyboardAppearsWithFullAccess() throws {
        changeInKeyboard { $0.inputMode = .nineKey }
        // 系统说有完全访问，实际上还写不了：存着的不能丢
        XCTAssertEqual(IMESettings.loadForKeyboard(sharedURL: sharedURL, overrideURL: overrideURL, hasFullAccess: true).inputMode, .nineKey)
        XCTAssertTrue(hasOverride)
        XCTAssertEqual(keyboard.inputMode, .nineKey)

        try setSharedWritable(true)
        XCTAssertEqual(IMESettings.loadForKeyboard(sharedURL: sharedURL, overrideURL: overrideURL, hasFullAccess: true).inputMode, .nineKey)
        XCTAssertFalse(hasOverride)
        XCTAssertEqual(IMESettings.load(from: sharedURL).inputMode, .nineKey)
    }

    func testUnreadableOverrideIsIgnored() throws {
        try changeInApp { $0.aiMode = .off }
        try FileManager.default.createDirectory(at: overrideURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        for text in ["", "不是 JSON", "[1]"] {
            try Data(text.utf8).write(to: overrideURL)
            XCTAssertEqual(keyboard.aiMode, .off)
        }
        changeInKeyboard { $0.inputMode = .nineKey }
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        XCTAssertEqual(keyboard.aiMode, .off)
    }

    /// 键盘自己那边的文件里有读不懂的项时，别的项照样生效
    func testUnknownItemsDoNotSpoilTheRest() throws {
        try FileManager.default.createDirectory(at: overrideURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(#"{"changes":{"keyboardLayout":"nineKey","aiMode":"以后才有的","以后才有的项":1,"fuzzy.以后":true},"seen":{}}"#.utf8)
            .write(to: overrideURL)
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        XCTAssertEqual(keyboard.aiMode, IMESettings().aiMode)
    }

    // MARK: 1.6.0 和更早的版本留下的：存的是整份设置，按修改时间取较新的一份

    /// 旧版本 App 存的 settings.json 里没有次数
    private func saveAsOldApp(_ settings: IMESettings, secondsAgo: TimeInterval) throws {
        try setSharedWritable(true)
        try saveAsOldVersion(settings, to: sharedURL, secondsAgo: secondsAgo)
        try setSharedWritable(false)
    }

    private func saveAsOldVersion(_ settings: IMESettings, to url: URL, secondsAgo: TimeInterval) throws {
        try settings.save(to: url)
        var object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        object["edits"] = nil
        object["swipeUpSymbols"] = nil
        try JSONSerialization.data(withJSONObject: object).write(to: url)
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -secondsAgo)], ofItemAtPath: url.path)
    }

    /// 旧版本里 App 关了 AI 选词、选着模型 a，随后在键盘面板里切成了九宫格
    private func leaveOldFiles(appSecondsAgo: TimeInterval, keyboardSecondsAgo: TimeInterval) throws {
        var settings = IMESettings()
        settings.aiMode = .off
        settings.localModelID = "a"
        try saveAsOldApp(settings, secondsAgo: appSecondsAgo)
        settings.inputMode = .nineKey
        try saveAsOldVersion(settings, to: overrideURL, secondsAgo: keyboardSecondsAgo)
    }

    func testOldOverrideSurvivesLaterAppChanges() throws {
        try leaveOldFiles(appSecondsAgo: 200, keyboardSecondsAgo: 100)
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        XCTAssertEqual(keyboard.aiMode, .off)
        try changeInApp { $0.swipeUpSymbols = false }
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        XCTAssertFalse(keyboard.swipeUpSymbols)
        try setSharedWritable(true)
        makeStore().update(automatic: true) { $0.localModelID = "b" }
        XCTAssertEqual(keyboard.localModelID, "b", "App 更新以后换过的项，以 App 为准")
        XCTAssertEqual(keyboard.inputMode, .nineKey)
    }

    /// 更新以后先打开 App 改了设置，键盘才第一次出现
    func testOldOverrideSurvivesWhenTheAppChangesFirst() throws {
        try leaveOldFiles(appSecondsAgo: 200, keyboardSecondsAgo: 100)
        try changeInApp { $0.swipeUpSymbols = false }
        try changeInApp { $0.aiMode = .local }
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        XCTAssertFalse(keyboard.swipeUpSymbols)
        XCTAssertEqual(keyboard.aiMode, .local)
    }

    /// 更新以后先是模型下载完，App 自己存了一次设置
    func testOldOverrideSurvivesWhenADownloadFinishesFirst() throws {
        try leaveOldFiles(appSecondsAgo: 200, keyboardSecondsAgo: 100)
        try setSharedWritable(true)
        makeStore().update(automatic: true) { $0.localModelID = "b" }
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        XCTAssertEqual(keyboard.localModelID, "b")
    }

    /// 更新以后在键盘里改了一项：以前改过的还在，文件换成新的样子
    func testKeyboardChangeReplacesTheOldOverride() throws {
        try leaveOldFiles(appSecondsAgo: 200, keyboardSecondsAgo: 100)
        changeInKeyboard { $0.haptics = false }
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: overrideURL)) as? [String: Any])
        XCTAssertEqual(object["changes"] as? NSDictionary, ["keyboardLayout": "nineKey", "haptics": false])
        XCTAssertEqual(keyboard.inputMode, .nineKey)
        XCTAssertFalse(keyboard.haptics)
    }

    func testOldOverrideOlderThanTheOldAppIsDropped() throws {
        try leaveOldFiles(appSecondsAgo: 100, keyboardSecondsAgo: 200)
        XCTAssertEqual(keyboard.inputMode, .full)
        XCTAssertFalse(hasOverride)
    }

    /// 早就作废了，键盘却一直没有机会删掉它：更新以后先在 App 里改几次设置，也不能让它活过来
    func testDroppedOldOverrideStaysDroppedWhenTheAppChangesFirst() throws {
        try leaveOldFiles(appSecondsAgo: 100, keyboardSecondsAgo: 200)
        try changeInApp { $0.haptics = false }
        try changeInApp { $0.emojiCandidates = false }
        XCTAssertEqual(keyboard.inputMode, .full)
        XCTAssertFalse(keyboard.haptics)
        XCTAssertFalse(keyboard.emojiCandidates)
        XCTAssertFalse(hasOverride)
    }
}
