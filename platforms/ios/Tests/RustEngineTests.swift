import XCTest

/// 真引擎（Rust，经 C 接口）的测试。词库直接从源码目录读（模拟器看得到 Mac 的文件系统），
/// 所以要先跑过 scripts/build-rust.sh；找不到词库时这些测试跳过。
final class RustEngineTests: XCTestCase {
    private var engine: RustEngine!

    /// platforms/ios/Resources/merged_lexicon.bin
    static let lexiconURL: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent()
        .appendingPathComponent("Resources/merged_lexicon.bin")

    static func makeEngine(userDictionary: URL? = nil) throws -> RustEngine {
        guard FileManager.default.fileExists(atPath: lexiconURL.path) else {
            throw XCTSkip("没有词库 \(lexiconURL.path)，先运行 scripts/build-rust.sh")
        }
        return try RustEngine(lexiconURL: lexiconURL, userDictionaryURL: userDictionary)
    }

    /// 没学过任何词的新引擎打这串字母的首选
    private static func firstCandidate(_ letters: String) throws -> String? {
        let fresh = try makeEngine()
        for letter in letters { _ = fresh.handle(.character(letter)) }
        return fresh.currentView().visibleCandidates.first?.text
    }

    override func setUpWithError() throws {
        try super.setUpWithError()
        engine = try Self.makeEngine()
    }

    override func tearDown() {
        engine = nil
        super.tearDown()
    }

    @discardableResult
    private func type(_ letters: String, file: StaticString = #filePath, line: UInt = #line) -> IMEView {
        var last = IMEView.idle
        for letter in letters {
            guard case .update(let view) = engine.handle(.character(letter)) else {
                XCTFail("打 \(letter) 应当得到 update", file: file, line: line)
                return last
            }
            last = view
        }
        return last
    }

    // MARK: - 与 Rust 状态机原始输出一致

    func testNihaoViewEqualsFixture() throws {
        let view = type("nihao")
        // fixture 是同一份词库、默认设置、无上文时状态机的完整输出；精简后的视图解码出来应当一模一样
        XCTAssertEqual(view, try Fixtures.view("update_nihao"))
        XCTAssertEqual(engine.currentView(), view)
    }

    func testLongSentenceViewEqualsFixture() throws {
        let expected = try Fixtures.view("update_long_sentence")
        let letters = expected.syllableSpans.map(\.codeKey).joined()
        XCTAssertEqual(type(letters), expected)
    }

    // MARK: - 按键

    func testTypeAndCommitWithSpace() {
        XCTAssertFalse(engine.isComposing)
        let view = type("nihao")
        XCTAssertTrue(engine.isComposing)
        XCTAssertEqual(view.visibleCandidates.first?.text, "你好")
        XCTAssertEqual(view.preeditText, "ni'hao")
        XCTAssertEqual(view.syllableSpans.map(\.codeKey), ["ni", "hao"])
        XCTAssertEqual(view.pageSize, 30)

        guard case .commit(let text, let after) = engine.handle(.space) else {
            return XCTFail("空格应当上屏首选")
        }
        XCTAssertEqual(text, "你好")
        XCTAssertEqual(after, .idle)
        XCTAssertFalse(engine.isComposing)
        XCTAssertEqual(engine.currentView(), .idle)
    }

    func testIdleKeysPassThrough() {
        for key in [IMEKey.space, .enter, .backspace, .escape, .pageUp, .pageDown, .cursorLeft, .cursorRight,
                    .character("A"), .character(","), .character("1"), .character("你")] {
            guard case .passThrough = engine.handle(key) else {
                return XCTFail("空闲时 \(key) 应当放行")
            }
        }
        guard case .passThrough = engine.selectCandidate(at: 0) else { return XCTFail("空闲时点候选应当放行") }
        guard case .passThrough = engine.commitFullSentence() else { return XCTFail("空闲时整句上屏应当放行") }
    }

    func testEnterCommitsRawLettersAndBackspaceEdits() {
        type("nihao")
        guard case .commit(let raw, _) = engine.handle(.enter) else { return XCTFail("回车应当上屏原样字母") }
        XCTAssertEqual(raw, "nihao")

        type("ni")
        guard case .update(let shorter) = engine.handle(.backspace) else { return XCTFail() }
        XCTAssertEqual(shorter.preeditText, "n")
        guard case .update(let empty) = engine.handle(.backspace) else { return XCTFail() }
        XCTAssertEqual(empty, .idle)
        XCTAssertFalse(engine.isComposing)

        type("ni")
        engine.reset()
        XCTAssertFalse(engine.isComposing)
    }

    func testToggleEnglish() {
        XCTAssertFalse(engine.isEnglishMode)
        guard case .update(let view) = engine.handle(.toggleChineseEnglish) else { return XCTFail("切换应当返回 update") }
        XCTAssertEqual(view, .idle)
        XCTAssertTrue(engine.isEnglishMode)
        guard case .passThrough = engine.handle(.character("n")) else { return XCTFail("英文模式字母应当放行") }
        _ = engine.handle(.toggleChineseEnglish)
        XCTAssertFalse(engine.isEnglishMode)

        type("nihao")
        guard case .commit(let raw, _) = engine.handle(.toggleChineseEnglish) else {
            return XCTFail("输入中途切换应当上屏原样字母")
        }
        XCTAssertEqual(raw, "nihao")
        XCTAssertTrue(engine.isEnglishMode)
    }

    func testSelectingPrefixCandidatePinsIt() throws {
        let view = type("jintiantianqihenhao")
        XCTAssertEqual(view.composedFullSentence, "今天天气很好")
        let index = try XCTUnwrap(view.visibleCandidates.firstIndex { $0.text == "今天" })
        guard case .update(let pinned) = engine.selectCandidate(at: index) else {
            return XCTFail("选前缀词应当锁定并继续")
        }
        XCTAssertEqual(pinned.fullSentenceParts.first, IMESentencePart(text: "今天", pinned: true))
        XCTAssertNotNil(pinned.activeSyllableIndex)
        guard case .commit(let text, _) = engine.commitFullSentence() else { return XCTFail() }
        XCTAssertEqual(text, "今天天气很好")
    }

    func testTapSyllableTogglesSingleSyllableMode() {
        type("nihao")
        guard case .update(let tapped) = engine.tapSyllable(at: 1) else { return XCTFail() }
        XCTAssertEqual(tapped.activeSyllableIndex, 1)
        XCTAssertEqual(tapped.visibleCandidates.first?.text, "好")
        guard case .update(let back) = engine.tapSyllable(at: 1) else { return XCTFail() }
        XCTAssertNil(back.activeSyllableIndex)
        XCTAssertEqual(back.visibleCandidates.first?.text, "你好")
    }

    func testTapSyllableThenTypeReplacesThatSyllable() {
        type("zhongguoneiyoueuv")
        guard case .update(let tapped) = engine.tapSyllable(at: 2) else { return XCTFail() }
        XCTAssertEqual(tapped.activeSyllableIndex, 2)
        XCTAssertEqual(tapped.syllableSpans[2].codeKey, "nei")

        let edited = type("mei")
        XCTAssertNil(edited.activeSyllableIndex)
        XCTAssertEqual(edited.editedByteRange, IMEByteRange(start: 8, end: 11))
        XCTAssertEqual(edited.syllableSpans.prefix(4).map(\.codeKey), ["zhong", "guo", "mei", "you"])
        XCTAssertTrue(edited.visibleCandidates.first?.text.hasPrefix("中国没有") == true,
                      "首选应以『中国没有』开头，实际：\(edited.visibleCandidates.first?.text ?? "")")

        // 单音节改写为双音节（wo -> tamen）：左右两侧均同步高亮 ta men 与「他们」
        engine.reset()
        type("nihaowozaizheli")
        guard case .update(let tappedWo) = engine.tapSyllable(at: 2) else { return XCTFail() }
        let tappedModel = CompositionModel(view: tappedWo)
        XCTAssertEqual(tappedModel.syllables.map(\.isActive), [false, false, true, false, false, false])
        XCTAssertEqual(tappedModel.sentence, [
            IMESentencePart(text: "你好", pinned: false),
            IMESentencePart(text: "我", pinned: true),
            IMESentencePart(text: "在这里", pinned: false),
        ])

        let multi = type("tamen")
        XCTAssertEqual(multi.editedByteRange, IMEByteRange(start: 5, end: 10))
        let multiModel = CompositionModel(view: multi)
        XCTAssertEqual(multiModel.syllables.map(\.code), ["ni", "hao", "ta", "men", "zai", "zhe", "li"])
        XCTAssertEqual(multiModel.syllables.map(\.isActive), [false, false, true, true, false, false, false])
        XCTAssertFalse(multiModel.syllables.contains { $0.isPinned })
        XCTAssertEqual(multiModel.sentence, [
            IMESentencePart(text: "你好", pinned: false),
            IMESentencePart(text: "他们", pinned: true),
            IMESentencePart(text: "在这里", pinned: false),
        ])
    }

    func testPagingThroughCandidates() {
        let first = type("shi")
        XCTAssertEqual(first.pageIndex, 0)
        XCTAssertEqual(first.visibleCandidates.count, 30)
        XCTAssertGreaterThan(first.totalCandidates, 30)
        guard case .update(let second) = engine.handle(.pageDown) else { return XCTFail() }
        XCTAssertEqual(second.pageIndex, 1)
        XCTAssertNotEqual(second.visibleCandidates.first, first.visibleCandidates.first)
        // 跨页下标
        guard case .commit(let text, _) = engine.selectCandidate(at: 30) else { return XCTFail() }
        XCTAssertEqual(text, second.visibleCandidates.first?.text)
    }

    func testCandidateRangeDoesNotMoveTheEngine() {
        let first = type("shi")
        let more = engine.candidates(from: 30, count: 30)
        XCTAssertEqual(more.count, min(30, first.totalCandidates - 30))
        XCTAssertNotEqual(more.first, first.visibleCandidates.first)
        XCTAssertEqual(engine.currentView().pageIndex, 0, "取后面的候选不翻页")
        XCTAssertEqual(engine.candidates(from: 0, count: 30), first.visibleCandidates)
        XCTAssertTrue(engine.candidates(from: first.totalCandidates, count: 30).isEmpty)
        // 与翻页看到的是同一批候选，下标就是 selectCandidate 的全局下标
        guard case .update(let second) = engine.handle(.pageDown) else { return XCTFail() }
        XCTAssertEqual(more.prefix(second.visibleCandidates.count), second.visibleCandidates[...])
        engine.reset()
        XCTAssertTrue(engine.candidates(from: 0, count: 30).isEmpty, "空闲时没有候选")
    }

    /// SW-1：候选栏往后加载了更多候选，空格上屏的仍是用户看到的第一个，引擎也不会把别的词当成用户的选择记住
    func testLoadMoreThenSpaceCommitsTheTopCandidate() {
        let output = RecordingTextOutput()
        let engine = self.engine!
        let controller = InputController(makeEngine: { engine })
        controller.output = output

        "shi".forEach { controller.typeLetter($0) }
        let top = controller.pager.candidates.first?.text
        XCTAssertEqual(top, "是")
        XCTAssertTrue(controller.loadMoreCandidates())
        XCTAssertTrue(controller.loadMoreCandidates())
        XCTAssertEqual(controller.pager.fetchedCount, min(90, engine.currentView().totalCandidates))
        // 系统字体显示不出来的生僻字（方框）不进列表
        XCTAssertTrue(controller.pager.candidates.allSatisfy { CandidateRenderability.isRenderable($0.text) })
        XCTAssertEqual(controller.pager.candidates.first?.text, top, "加载更多只往后接")
        XCTAssertEqual(engine.currentView().pageIndex, 0, "引擎没有翻页")

        controller.space()
        XCTAssertEqual(output.hostText, top)
        "shi".forEach { controller.typeLetter($0) }
        XCTAssertEqual(controller.pager.candidates.first?.text, top, "没有学到别的词")
        controller.resetComposition()
    }

    // MARK: - 设置与上文

    func testFuzzySettingsReachTheEngine() {
        func candidates(_ letters: String) -> [String] {
            defer { engine.reset() }
            return type(letters).visibleCandidates.map(\.text)
        }
        var settings = IMESettings()
        settings.fuzzy.sSh = false
        engine.apply(settings)
        XCTAssertFalse(candidates("si").contains("是"))
        settings.fuzzy.sSh = true
        engine.apply(settings)
        XCTAssertTrue(candidates("si").contains("是"))
    }

    func testDefaultSettingsMatchTheEngineDefaults() throws {
        // 应用默认设置不应改变引擎的行为：fixture 是在引擎自己的默认值下生成的
        engine.apply(IMESettings())
        XCTAssertEqual(type("nihao"), try Fixtures.view("update_nihao"))
    }

    func testContextChangesTheTopCandidate() {
        engine.setContext("坚决防止国家机关滥用")
        XCTAssertEqual(type("quanli").visibleCandidates.first?.text, "权力")
        engine.reset()
        engine.setContext("宪法保障公民的合法")
        XCTAssertEqual(type("quanli").visibleCandidates.first?.text, "权利")
        engine.reset()
        engine.setContext(nil)
    }

    // MARK: - 接到按键规则上

    func testInputControllerDrivesTheRealEngine() {
        let output = RecordingTextOutput()
        let engine = self.engine!
        let controller = InputController(makeEngine: { engine })
        controller.output = output

        "nihao".forEach { controller.typeLetter($0) }
        XCTAssertTrue(controller.isComposing)
        XCTAssertEqual(controller.pager.candidates.first?.text, "你好")
        controller.space()
        XCTAssertEqual(output.hostText, "你好")

        // 输入中途按逗号：先整句上屏，再插中文逗号
        "shijie".forEach { controller.typeLetter($0) }
        controller.typeSymbol(",")
        XCTAssertEqual(output.hostText, "你好世界，")
        XCTAssertFalse(controller.isComposing)

        // 点选候选、退格
        "ni".forEach { controller.typeLetter($0) }
        controller.selectCandidate(at: 0)
        XCTAssertEqual(output.hostText, "你好世界，你")
        controller.backspace()
        XCTAssertEqual(output.hostText, "你好世界，")

        // 往后翻页，候选接在后面
        "shi".forEach { controller.typeLetter($0) }
        let firstPage = controller.pager.candidates.count
        XCTAssertTrue(controller.loadMoreCandidates())
        XCTAssertGreaterThan(controller.pager.candidates.count, firstPage)
        controller.resetComposition()
        XCTAssertFalse(engine.isComposing)

        // 切英文：字母直接上屏
        controller.toggleLanguage()
        XCTAssertFalse(controller.isChineseMode)
        "ok".forEach { controller.typeLetter($0) }
        XCTAssertEqual(output.hostText, "你好世界，ok")
    }

    // MARK: - 个人词频、错误、性能

    func testUserDictionaryIsSavedAndReloaded() throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("RustEngineTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let file = directory.appendingPathComponent("nested/user_dict.json")

        var learner: RustEngine? = try Self.makeEngine(userDictionary: file)
        engine = learner
        // 首选之后的第一个词（表情候选选中后不进个人词库，跳过）
        let second = try XCTUnwrap(type("shiyan").visibleCandidates.dropFirst().first { $0.tag != "[表情]" }?.text)
        // 连选两次这个词，引擎会记住
        for _ in 0..<2 {
            if !engine.isComposing { type("shiyan") }
            let index = try XCTUnwrap(engine.currentView().visibleCandidates.firstIndex { $0.text == second })
            guard case .commit = engine.selectCandidate(at: index) else { return XCTFail("应当上屏") }
        }
        // 写盘在引擎的后台线程
        let saved = expectation(for: NSPredicate { _, _ in FileManager.default.fileExists(atPath: file.path) },
                                evaluatedWith: nil)
        wait(for: [saved], timeout: 5)
        learner = nil

        engine = try Self.makeEngine(userDictionary: file)
        XCTAssertEqual(type("shiyan").visibleCandidates.first?.text, second, "重新打开后应当记得上次的选择")
    }

    /// 打全的英文词排在猜的长词前面；主动选过一次的英文词也记得住，存盘重开还在
    func testPickedEnglishWordIsSavedAndReloaded() throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("RustEngineTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let file = directory.appendingPathComponent("user_dict.json")

        var learner: RustEngine? = try Self.makeEngine(userDictionary: file)
        engine = learner
        XCTAssertEqual(type("apple").visibleCandidates.prefix(3).map(\.text), ["apple", "Apple", "AppleWatch"])
        guard case .commit = engine.selectCandidate(at: 1) else { return XCTFail("应当上屏") }
        let like = type("like").visibleCandidates.map(\.text)
        XCTAssertEqual(like.first, "立刻")
        guard case .commit = engine.selectCandidate(at: try XCTUnwrap(like.firstIndex(of: "like"))) else {
            return XCTFail("应当上屏")
        }
        // 释放时等写盘完成
        engine = nil
        learner = nil

        engine = try Self.makeEngine(userDictionary: file)
        XCTAssertEqual(type("apple").visibleCandidates.prefix(2).map(\.text), ["Apple", "apple"])
        engine.reset()
        XCTAssertEqual(type("like").visibleCandidates.first?.text, "like")
        engine.reset()
        XCTAssertEqual(type("liken").visibleCandidates.first?.text, try Self.firstCandidate("liken"), "只管打全的这串字母")
    }

    /// SW-5：另一个引擎（另一个键盘进程）写过个人词库后，reloadUserDictionaryIfChanged 读入它学到的词，
    /// 之后本引擎写盘就不会把那些词盖掉
    func testReloadPicksUpAnotherEnginesLearning() throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("RustEngineTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let file = directory.appendingPathComponent("user_dict.json")

        let other = try Self.makeEngine(userDictionary: file)
        XCTAssertFalse(other.reloadUserDictionaryIfChanged(), "文件没变")

        var learner: RustEngine? = try Self.makeEngine(userDictionary: file)
        engine = learner
        let second = try XCTUnwrap(type("shiyan").visibleCandidates.dropFirst().first { $0.tag != "[表情]" }?.text)
        for _ in 0..<2 {
            if !engine.isComposing { type("shiyan") }
            let index = try XCTUnwrap(engine.currentView().visibleCandidates.firstIndex { $0.text == second })
            guard case .commit = engine.selectCandidate(at: index) else { return XCTFail("应当上屏") }
        }
        // 释放时等写盘完成
        engine = nil
        learner = nil
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))

        engine = other
        XCTAssertTrue(other.reloadUserDictionaryIfChanged(), "别的引擎写过，应当重新读入")
        XCTAssertFalse(other.reloadUserDictionaryIfChanged(), "读过之后没有再变")
        XCTAssertEqual(type("shiyan").visibleCandidates.first?.text, second)
        engine.reset()

        let memoryOnly = try Self.makeEngine()
        XCTAssertFalse(memoryOnly.reloadUserDictionaryIfChanged(), "没有启用持久化")
    }

    func testMissingLexiconThrows() {
        let missing = URL(fileURLWithPath: "/no/such/lexicon.bin")
        XCTAssertThrowsError(try RustEngine(lexiconURL: missing, userDictionaryURL: nil)) { error in
            XCTAssertTrue(error.localizedDescription.contains("lexicon.bin"), "\(error)")
        }
    }

    func testFootprintIsReported() {
        XCTAssertGreaterThan(RustEngine.memoryFootprint, 1_000_000)
    }

    func testTouchBackspaceOnTappedSyllableAndSnapshotRestore() throws {
        XCTAssertNil(engine.compositionSnapshot(), "空闲时不应有快照")

        // 输入 nihaotamenzaizheli，点选 men（下标 3）按退格：从 men 末尾删起，不误删 ta 的 a
        let initial = type("nihaotamenzaizheli")
        XCTAssertEqual(initial.syllableSpans[3].codeKey, "men")
        guard case .update = engine.tapSyllable(at: 3) else { return XCTFail("应当更新") }
        guard case .update(let bs1) = engine.handle(.backspace) else { return XCTFail("应当更新") }
        XCTAssertEqual(bs1.editedByteRange, IMEByteRange(start: 7, end: 9))
        guard case .update(let bs2) = engine.handle(.backspace) else { return XCTFail("应当更新") }
        XCTAssertEqual(bs2.preeditText, "ni'hao'ta'm'zai'zhe'li")
        XCTAssertEqual(bs2.editedByteRange, IMEByteRange(start: 7, end: 8))

        // 导出快照并在全新 RustEngine 实例上恢复（模拟切换应用或截图后回到输入框）
        let snapshot = try XCTUnwrap(engine.compositionSnapshot())
        let fresh = try Self.makeEngine()
        guard case .update(let restored) = fresh.restoreComposition(snapshot) else {
            return XCTFail("快照应当恢复成功")
        }
        XCTAssertTrue(fresh.isComposing)
        XCTAssertEqual(restored.preeditText, "ni'hao'ta'm'zai'zhe'li")
        XCTAssertEqual(restored.editedByteRange, IMEByteRange(start: 7, end: 8))

        // 恢复后继续补打 ei 得到 mei，改写区间依然保持蓝色高亮
        _ = fresh.handle(.character("e"))
        guard case .update(let afterMei) = fresh.handle(.character("i")) else { return XCTFail("应当更新") }
        XCTAssertEqual(afterMei.preeditText, "ni'hao'ta'mei'zai'zhe'li")
        XCTAssertEqual(afterMei.editedByteRange, IMEByteRange(start: 7, end: 10))
    }

    func testPrefixSelectionKeepsTrailingJieAndYueIntact() throws {
        // 1) sijie：首选保持「四届」，展开网格内包含跨音节联想「司机」「司机饿」；
        //    选前缀「司」后音节保持 si + jie，前排为 jie 单字 +「饥饿」，后部完整补齐全部 ji 单字（含「饥」）
        _ = type("sijie")
        let allSijie = engine.candidates(from: 0, count: 60)
        XCTAssertEqual(allSijie.first?.text, "四届")
        let sijieTop25 = allSijie.prefix(25).map(\.text)
        XCTAssertTrue(sijieTop25.contains("司机") && sijieTop25.contains("司机饿"), "\(sijieTop25)")
        let siIndex = try XCTUnwrap(allSijie.firstIndex { $0.text == "司" })
        guard case .update(let afterSi) = engine.selectCandidate(at: siIndex) else {
            return XCTFail("选前缀『司』应当留在组合态")
        }
        XCTAssertEqual(afterSi.syllableSpans.map(\.codeKey), ["si", "jie"])
        XCTAssertEqual(afterSi.activeSyllableIndex, 1)
        XCTAssertFalse(afterSi.composedFullSentence.contains("饥饿"))
        XCTAssertGreaterThan(afterSi.totalCandidates, 180)
        let jieTexts = engine.candidates(from: 0, count: 20).map(\.text)
        XCTAssertEqual(jieTexts.first?.count, 1)
        XCTAssertTrue(jieTexts.contains("借") && jieTexts.contains("饥饿"), "\(jieTexts)")
        XCTAssertFalse(jieTexts.contains("级") || jieTexts.contains("几"), "\(jieTexts)")
        let fullAfterSi = engine.candidates(from: 0, count: 200).map(\.text)
            + engine.candidates(from: 200, count: 100).map(\.text)
        XCTAssertTrue(fullAfterSi.contains("饥"), "后部 ji 备选字应完整包含『饥』")
        engine.reset()

        // 2) dongyue 选前缀「东」：音节保持 dong + yue（不拆成 dong + yu + e），「余额」保留在前 10 个候选中
        _ = type("dongyue")
        let allDongyue = engine.candidates(from: 0, count: 60)
        let dongIndex = try XCTUnwrap(allDongyue.firstIndex { $0.text == "东" })
        guard case .update(let afterDong) = engine.selectCandidate(at: dongIndex) else {
            return XCTFail("选前缀『东』应当留在组合态")
        }
        XCTAssertEqual(afterDong.syllableSpans.map(\.codeKey), ["dong", "yue"])
        XCTAssertEqual(afterDong.activeSyllableIndex, 1)
        XCTAssertFalse(afterDong.composedFullSentence.contains("余额"))
        let yueTexts = engine.candidates(from: 0, count: 10).map(\.text)
        XCTAssertEqual(yueTexts.first?.count, 1)
        XCTAssertTrue(yueTexts.contains("月") && yueTexts.contains("越") && yueTexts.contains("余额"), "\(yueTexts)")
        XCTAssertFalse(yueTexts.contains("于") || yueTexts.contains("与"), "\(yueTexts)")
        engine.reset()

        // 3) 单独输入 jie / yue，以及多段整句 chaxunyue / nayue：单音节优先且保留「饥饿」「余额」联想
        _ = type("jie")
        let standaloneJie = engine.candidates(from: 0, count: 20).map(\.text)
        XCTAssertEqual(standaloneJie.first, "接")
        XCTAssertTrue(standaloneJie.contains("饥饿"), "\(standaloneJie)")
        engine.reset()

        _ = type("yue")
        let standaloneYue = engine.candidates(from: 0, count: 10).map(\.text)
        XCTAssertEqual(standaloneYue.first, "越")
        XCTAssertTrue(standaloneYue.contains("余额"), "\(standaloneYue)")
        engine.reset()

        XCTAssertEqual(type("chaxunyue").composedFullSentence, "查询余额")
        engine.reset()

        _ = type("nayue")
        let nayueAll = engine.candidates(from: 0, count: 40).map(\.text)
        XCTAssertEqual(nayueAll.first, "那月")
        XCTAssertTrue(nayueAll.contains("那余额"), "\(nayueAll)")
    }

    func testModernVocabularyAndMisreadPronunciationHints() throws {
        // 1) 高频现代词汇与短剧搭配
        for (py, expected) in [
            ("shouzhongrenqun", "受众人群"),
            ("renshe", "人设"),
            ("nvpinduanju", "女频短剧"),
            ("fuhenvpinduanju", "符合女频短剧"),
        ] {
            let view = type(py)
            XCTAssertEqual(view.visibleCandidates.first?.text, expected, py)
            engine.reset()
        }

        // 2) hundun：#0 混沌（无提示），#1 馄饨（带正确拼音提示）；点选「馄饨」仅上屏「馄饨」
        let hundun = type("hundun")
        XCTAssertGreaterThanOrEqual(hundun.visibleCandidates.count, 2)
        XCTAssertEqual(hundun.visibleCandidates[0].text, "混沌")
        XCTAssertNil(hundun.visibleCandidates[0].pronunciationHint)
        XCTAssertEqual(hundun.visibleCandidates[1].text, "馄饨")
        XCTAssertEqual(hundun.visibleCandidates[1].pronunciationHint, "馄 (hun) 饨 (tun)")

        guard case .commit(let committed, _) = engine.selectCandidate(at: 1) else {
            return XCTFail("点选『馄饨』应当直接上屏")
        }
        XCTAssertEqual(committed, "馄饨")

        // 3) 输入正确拼音 huntun 时不展示错音提示
        let huntun = type("huntun")
        XCTAssertEqual(huntun.visibleCandidates.first?.text, "馄饨")
        XCTAssertNil(huntun.visibleCandidates.first?.pronunciationHint)
        engine.reset()

        // 4) 个人习惯词半音节联想（敲过 xionghan -> 凶悍 后，打 xiongh 首选即「凶悍」）与日常构词/热梗长句
        XCTAssertEqual(type("xionghan").visibleCandidates.first?.text, "凶悍")
        guard case .commit(let xhCommitted, _) = engine.handle(.space) else {
            return XCTFail("空格应上屏凶悍")
        }
        XCTAssertEqual(xhCommitted, "凶悍")
        XCTAssertEqual(type("xiongh").visibleCandidates.first?.text, "凶悍")
        engine.reset()

        for (py, expected) in [
            ("furenqu", "富人区"),
            ("zaya", "咋呀"),
            ("chigongjiafande", "吃公家饭的"),
            ("chenxianzaiai", "趁现在 AI"),
            ("chuntangping", "纯躺平"),
            ("gonghu", "公户"),
            ("sihangkehu", "私行客户"),
            ("jiewa", "接娃"),
            ("baixindeqian", "百姓的钱"),
            ("baixindeqiansanqifenzhang", "百姓的钱三七分账"),
            // 百万级统计 Bigram + 通用汉语语法泛化回归（无硬编码领域词表）
            ("fangdaihuanlema", "房贷还了吗"),
            ("zuoyejiaoleba", "作业交了吧"),
            ("daiweijin", "戴围巾"),
            ("daierding", "戴耳钉"),
            ("qinglesantianjia", "请了三天假"),
            ("zhezhimaohaokeai", "这只猫好可爱"),
            // 长句句首/句中简拼混输 + 雾凇全量（ext + 腾讯词向量）词汇回归
            ("xzdiannaohaogui", "现在电脑好贵"),
            ("womenxzqu", "我们现在去"),
            ("ewenji", "额温计"),
            ("erwenji", "耳温计"),
            // 双音节完整组合（ARPA 单字异常校准 + 强 Bigram 双单字结构税对齐 + 2 音节尾补全止劫持）与动宾离合词泛化回归
            ("dabianxi", "大便稀"),
            ("wowa", "我娃"),
            ("niwa", "你娃"),
            ("nashishayingqide", "那是啥引起的"),
            ("jinxiawugeitaqinggejia", "今下午给他请个假"),
            ("qingyigejia", "请一个假"),
            ("xiuliangtianjia", "休两天假"),
            ("shuiyigejiao", "睡一个觉"),
            // QWERTY 邻键纠错（d/f、a/s、e/r、i/o、g/h 等误触捞回 + 零误伤保护）
            ("renfuomeishi", "人多没事"),
            ("fiannao", "电脑"),
            ("nihso", "你好"),
            ("xirxie", "谢谢"),
            ("zhingguo", "中国"),
            ("weishrnme", "为什么"),
            ("womenfoushizhongguoren", "我们都是中国人"),
            ("meihuanxi", "没关系"),
            ("zhonghuo", "中火"),
            ("woxiguan", "我习惯"),
            ("gsdiannaohaogui", "公司电脑好贵"),
            ("ksdiannaohaogui", "开始电脑好贵"),
            ("womenhsqu", "我们很少去"),
        ] {
            XCTAssertEqual(type(py).visibleCandidates.first?.text, expected, py)
            engine.reset()
        }

        // 「豪绅出了钱百姓才会出」不再依赖单句硬编码：纯 L1 规则依靠句首严格单位词抑制排除「毫升」，
        // 并将「豪绅」留在前排，整句语义消歧交由端侧大模型完成（见 crates/ime-ffi/tests/engine.rs）
        let haoshen = type("haoshenchuleqianbaixingcaihuichu")
        XCTAssertFalse(haoshen.composedFullSentence.hasPrefix("毫升"), haoshen.composedFullSentence)
        XCTAssertTrue(haoshen.visibleCandidates.contains { $0.text == "豪绅" })
        engine.reset()
    }

    /// 端到端集成测试：真实 Rust 引擎 + InputController 验证 `localhost:8080` 智能半角与组合态触控板移动拼音光标
    func testSmartPunctuationAndTrackpadCursorWithRealRustEngine() {
        let output = RecordingTextOutput()
        let controller = InputController(makeEngine: { [engine = self.engine!] in engine })
        controller.output = output

        // 1) 中文模式下敲 localhost 后直接按冒号与 8080 → 自动输出半角 localhost:8080
        for ch in "localhost" { controller.typeLetter(ch) }
        controller.typeSymbol(":")
        for d in "8080" { controller.typeSymbol(String(d)) }
        XCTAssertEqual(output.hostText, "localhost:8080")

        // 2) 中文模式下敲 12:00 与 3.14
        output.hostText = "时间"
        controller.hostTextDidChange()
        for s in ["1", "2", ":", "0", "0", ",", "3", ".", "1", "4"] {
            controller.typeSymbol(s)
        }
        XCTAssertEqual(output.hostText, "时间12:00，3.14")

        // 3) 组合态长按空格拖动：向左移动定位到音节，撞到首尾边界后返回 false 不再重复刷新
        for ch in "nihao" { controller.typeLetter(ch) }
        XCTAssertTrue(controller.isComposing)
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: -1))
        XCTAssertEqual(controller.view.activeSyllableIndex, 1)
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: -1))
        XCTAssertEqual(controller.view.activeSyllableIndex, 0)
        XCTAssertFalse(controller.moveCursor(byCharacterOffset: -3), "已在首音节时继续左滑应停止并返回 false")
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: 2))
        XCTAssertNil(controller.view.activeSyllableIndex)
        XCTAssertFalse(controller.moveCursor(byCharacterOffset: 2), "已在句尾时继续右滑应停止并返回 false")
        controller.resetComposition()

        // 4) 触屏点选音节原处改写后直接长按空格左右滑动：不会跳过紧邻音节，也不会原地卡在刚改写的音节上
        for ch in "zaojiazaoshang" { controller.typeLetter(ch) }
        controller.tapSyllable(at: 0)
        for ch in "zai" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.view.editedByteRange, IMEByteRange(start: 0, end: 3))
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: 1))
        XCTAssertEqual(controller.view.activeSyllableIndex, 1, "改写首音节后右滑一步应聚焦第 2 个音节 jia")
        XCTAssertNil(controller.view.editedByteRange)

        for ch in "jiao" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.view.editedByteRange, IMEByteRange(start: 3, end: 7))
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: -1))
        XCTAssertEqual(controller.view.activeSyllableIndex, 0, "改写第 2 音节后左滑一步应退到首音节 zai")
        XCTAssertNil(controller.view.editedByteRange)
        controller.resetComposition()

        // 5) 跨状语副词二元穿透与句末同音对比：weibuouerbushi 直接首选「胃部偶尔不适」，点选第 5 音节 bu 首选也是「不适」
        for ch in "weibuouerbushi" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "胃部偶尔不适")
        controller.tapSyllable(at: 4)
        XCTAssertEqual(controller.pager.candidates.first?.text, "不适")
        controller.resetComposition()

        // 6) 范围副词「也/都」跨粒度桥接与上文末尾黏着语素防护：shayexing 在无上文与「随便」上文下均稳定首选「啥也行」
        for ch in "shayexing" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "啥也行")
        controller.resetComposition()
        output.hostText = "随便"
        controller.hostTextDidChange()
        for ch in "shayexing" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "啥也行")
        controller.resetComposition()

        // 7) 右向中心语复合词缩合验证（落地+[机]柜 ← 落地柜）：luodijigui 在无上文与「买个」上文下均稳定首选「落地机柜」
        output.hostText = ""
        controller.hostTextDidChange()
        for ch in "luodijigui" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "落地机柜")
        controller.resetComposition()
        output.hostText = "买个"
        controller.hostTextDidChange()
        for ch in "luodijigui" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "落地机柜")
        controller.resetComposition()

        // 8) 把字句处置/致使构式句法约束与轻动词分布同义桥接：nibawozhenghutule 直接首选「你把我整糊涂了」
        output.hostText = ""
        controller.hostTextDidChange()
        for ch in "nibawozhenghutule" { controller.typeLetter(ch) }
        XCTAssertEqual(controller.pager.candidates.first?.text, "你把我整糊涂了")
        controller.resetComposition()
    }

    func testVoiceVocabularyAndSyllableAlignedHomophoneCorrection() throws {
        // 模拟用户首次逐字组词输入词库外三字人名「武增吉」（explicit_count = 1）
        _ = type("wuzengji")
        for targetChar in ["武", "增", "吉"] {
            let all = engine.candidates(from: 0, count: 150)
            let idx = try XCTUnwrap(all.firstIndex { $0.text == targetChar }, "未找到候选字 \(targetChar)")
            _ = engine.selectCandidate(at: idx)
        }
        XCTAssertFalse(engine.isComposing)

        // 模拟用户选词输入「王方」与「晓彤」
        _ = type("wangfang")
        for targetChar in ["王", "方"] {
            let all = engine.candidates(from: 0, count: 120)
            let idx = try XCTUnwrap(all.firstIndex { $0.text == targetChar }, "未找到候选字 \(targetChar)")
            _ = engine.selectCandidate(at: idx)
        }
        _ = type("xiaotong")
        for targetChar in ["晓", "彤"] {
            let all = engine.candidates(from: 0, count: 120)
            let idx = try XCTUnwrap(all.firstIndex { $0.text == targetChar }, "未找到候选字 \(targetChar)")
            _ = engine.selectCandidate(at: idx)
        }

        let vocab = engine.voiceVocabulary(limit: 50)
        XCTAssertTrue(vocab.contains("武增吉"), "首次显式自造词应立即进入第 1 层语音偏置词表：\(vocab)")
        XCTAssertTrue(vocab.contains("王方") && vocab.contains("晓彤"), "\(vocab)")

        // 仅上屏 1 次时第 2 层文本纠错保持保守（防单次误选污染）
        XCTAssertEqual(engine.correctVoiceTranscript("我跟王芳说了"), "我跟王芳说了")

        // 再正常空格上屏 2 次（累计 3 次）确认为稳定个人用词后，第 2 层激活逐字对齐同音纠错
        for py in ["wuzengji", "wuzengji", "wangfang", "wangfang", "xiaotong", "xiaotong"] {
            _ = type(py)
            _ = engine.handle(.space)
        }

        // 单字散落同音与三字人名纠错命中。测试包里没有三元模型（词库还没下载完时也是这样），看不出前后文通不通：
        // 词库里本来就有的写法（王芳）不动，有三元模型时怎么换见 crates/ime-core/src/voice.rs 的测试
        XCTAssertEqual(
            engine.correctVoiceTranscript("我刚给王芳、小彤和伍增及发了消息"),
            "我刚给王芳、晓彤和武增吉发了消息"
        )
        // 跨词边界零误伤保护
        XCTAssertEqual(engine.correctVoiceTranscript("希望方法可行"), "希望方法可行")
        XCTAssertEqual(engine.correctVoiceTranscript("学校通知明天放假"), "学校通知明天放假")
        XCTAssertEqual(engine.correctVoiceTranscript("老王方才来过"), "老王方才来过")
    }

    func testParadigmCompletionFromLexicon() throws {
        // 1) 输入 zhedan：首选「这单」，前 6 候选中包含 ARPA 数据驱动的「这单生意」搭配补全
        let zhedanView = type("zhedan")
        XCTAssertEqual(zhedanView.visibleCandidates.first?.text, "这单")
        let top6 = engine.candidates(from: 0, count: 6)
        let collocIdx = try XCTUnwrap(
            top6.firstIndex { $0.text == "这单生意" && $0.tag == "[联想补全]" },
            "未找到 [联想补全]『这单生意』：\(top6.map { "\($0.text)\($0.tag)" })"
        )
        XCTAssertLessThanOrEqual(collocIdx, 3)
        XCTAssertFalse(top6[collocIdx].aiBoosted)

        // 点选「这单生意」直接完整上屏，且不污染后续 zhedan 的默认首选
        guard case .commit(let committedColloc, let afterColloc) = engine.selectCandidate(at: collocIdx) else {
            return XCTFail("点选『这单生意』应当直接上屏")
        }
        XCTAssertEqual(committedColloc, "这单生意")
        XCTAssertEqual(afterColloc, .idle)

        let zhedanAgain = type("zhedan")
        XCTAssertEqual(zhedanAgain.visibleCandidates.first?.text, "这单")
        guard case .commit(let committedShort, _) = engine.handle(.space) else {
            return XCTFail("空格应上屏『这单』")
        }
        XCTAssertEqual(committedShort, "这单")

        // 2) 词库范式补齐与回归守卫验证（以空串取代前面上屏历史「这单」，避免 `单->拿` 跨句 bigram 干扰）
        engine.setContext("")
        for (py, expected) in [
            ("zhedanshengyi", "这单生意"),
            ("nadan", "那单"),
            ("nadanshengyi", "那单生意"),
            ("zhezhuo", "这桌"),
            ("zhece", "这册"),
            ("meitang", "没糖"),
            ("naruguo", "那如果"),
        ] {
            let v = type(py)
            XCTAssertEqual(v.visibleCandidates.first?.text, expected, py)
            engine.reset()
        }

        // 3) 泛化量词 zhege 不得误触发 `[联想补全]`
        _ = type("zhege")
        let zhegeTop = engine.candidates(from: 0, count: 6)
        XCTAssertFalse(
            zhegeTop.contains { $0.tag == "[联想补全]" },
            "zhege 不应出现 [联想补全]：\(zhegeTop.map { "\($0.text)\($0.tag)" })"
        )
        engine.reset()
    }

    /// 一次按键（解码 + JSON + Swift 解码）的耗时。打一句 19 个字母的话再取消，算每键平均
    func testKeystrokeLatency() {
        let letters = Array("jintiantianqihenhao")
        type("nihao")
        engine.reset()
        var worst = 0.0
        var total = 0.0
        var count = 0
        for _ in 0..<20 {
            for letter in letters {
                let start = CFAbsoluteTimeGetCurrent()
                _ = engine.handle(.character(letter))
                let elapsed = CFAbsoluteTimeGetCurrent() - start
                worst = max(worst, elapsed)
                total += elapsed
                count += 1
            }
            engine.reset()
        }
        let mean = total / Double(count)
        print(String(format: "RustEngine keystroke: mean %.2f ms, worst %.2f ms over %d keys", mean * 1000, worst * 1000, count))
        // 模拟器上通常 1–3 毫秒；这里只防明显的退化
        XCTAssertLessThan(mean, 0.02)
    }

    /// 九宫格（T9）解码、音节筛选锁定与空闲态 Bigram 下一词联想
    func testNineKeyDecodingSyllableLockAndIdlePrediction() {
        var s = IMESettings()
        s.keyboardLayout = .nineKey
        engine.apply(s)

        // 1) 输入 64426 -> 你好，音节筛选包含 ni / mi
        var last = IMEView.idle
        for digit in "64426" {
            guard case .update(let v) = engine.handle(.character(digit)) else {
                return XCTFail("T9 输入 \(digit) 应返回 update")
            }
            last = v
        }
        XCTAssertEqual(last.visibleCandidates.first?.text, "你好")
        XCTAssertEqual(last.preeditText, "ni'hao")
        XCTAssertTrue(last.effectiveT9Syllables.contains { $0.syllable == "ni" && $0.start == 0 && $0.end == 2 })
        XCTAssertTrue(last.effectiveT9Syllables.contains { $0.syllable == "mi" && $0.start == 0 && $0.end == 2 })

        // 2) 点选筛选栏锁定 mi，首选不再以「你」开头；再次点选解锁恢复「你好」
        guard case .update(let locked) = engine.selectT9Syllable("mi", start: 0, end: 2) else {
            return XCTFail("锁定音节应返回 update")
        }
        XCTAssertFalse(locked.visibleCandidates.first?.text.hasPrefix("你") == true)
        guard case .update(let unlocked) = engine.selectT9Syllable("mi", start: 0, end: 2) else {
            return XCTFail("解锁音节应返回 update")
        }
        XCTAssertEqual(unlocked.visibleCandidates.first?.text, "你好")

        // 3) T9 回车直接提交当前中文整句（而非数字 "64426"）
        guard case .commit(let committed, _) = engine.handle(.enter) else {
            return XCTFail("T9 回车应直接提交中文整句")
        }
        XCTAssertEqual(committed, "你好")

        // 4) 空闲上下文联想
        engine.setContext("")
        let starters = engine.predictNextWords(limit: 12)
        XCTAssertEqual(starters.count, 12)
        XCTAssertEqual(starters.first, "我")

        engine.setContext("今天")
        let nextAfterToday = engine.predictNextWords(limit: 12)
        XCTAssertEqual(nextAfterToday.count, 12)
        XCTAssertNotEqual(nextAfterToday.first, "我")

        // 5) P1 · 01：单键声母锁（9 -> w -> 6 -> 我，7 -> s 不输出数字）
        _ = engine.handle(.character("9"))
        _ = engine.selectT9Syllable("w", start: 0, end: 1)
        _ = engine.handle(.character("6"))
        if case .commit(let text, _) = engine.handle(.enter) {
            XCTAssertEqual(text, "我")
        } else {
            XCTFail("9 -> w -> 6 应正常上屏「我」")
        }

        // 6) P1 · 03：跨布局快照拒绝恢复，防止字母与数字混排
        for ch in "64426" { _ = engine.handle(.character(ch)) }
        _ = engine.selectT9Syllable("mi", start: 0, end: 2)
        let t9Snapshot = try? XCTUnwrap(engine.compositionSnapshot())
        var qwerty = IMESettings()
        qwerty.keyboardLayout = .qwerty
        engine.apply(qwerty)
        if let t9Snapshot {
            if case .passThrough = engine.restoreComposition(t9Snapshot) {
                // expected
            } else {
                XCTFail("全键盘模式绝不应恢复九宫格快照")
            }
        }
        XCTAssertFalse(engine.isComposing)

        _ = type("nihao")
        let qwertySnapshot = try? XCTUnwrap(engine.compositionSnapshot())
        engine.apply(s)
        if let qwertySnapshot {
            if case .passThrough = engine.restoreComposition(qwertySnapshot) {
                // expected
            } else {
                XCTFail("九宫格模式绝不应恢复全键盘快照")
            }
        }
        XCTAssertFalse(engine.isComposing)

        // 回到原九宫格布局恢复原快照：锁定状态完整保留
        if let t9Snapshot {
            guard case .update(let restored) = engine.restoreComposition(t9Snapshot) else {
                return XCTFail("同布局应正常恢复九宫格快照")
            }
            XCTAssertFalse(restored.visibleCandidates.first?.text.hasPrefix("你") == true)
        }
        engine.reset()
    }
}
