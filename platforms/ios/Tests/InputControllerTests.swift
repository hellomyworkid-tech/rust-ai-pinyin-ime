import XCTest

/// 键盘按键规则，对着记录型的假引擎和假输入框测
final class InputControllerTests: XCTestCase {
    private var engine: RecordingEngine!
    private var output: RecordingTextOutput!
    private var controller: InputController!
    private var changes = 0

    override func setUp() {
        super.setUp()
        engine = RecordingEngine()
        output = RecordingTextOutput()
        let engine = self.engine!
        controller = InputController(makeEngine: { engine })
        controller.output = output
        controller.onChange = { [weak self] in self?.changes += 1 }
    }

    private func type(_ letters: String) {
        letters.forEach { controller.typeLetter($0) }
    }

    // MARK: - 中文模式

    func testLettersGoToEngineAndCommitIsInserted() {
        type("ni")
        XCTAssertEqual(engine.handledKeys, [.character("n"), .character("i")])
        XCTAssertTrue(output.operations.isEmpty, "输入中途不应写入宿主")
        XCTAssertTrue(controller.isComposing)
        XCTAssertEqual(controller.pager.candidates.map(\.text), ["c0", "c1", "c2"])

        controller.space()
        XCTAssertEqual(output.operations, [.insert("<ni>")])
        XCTAssertFalse(controller.isComposing)
        XCTAssertEqual(controller.view, .idle)
        XCTAssertTrue(controller.pager.candidates.isEmpty)
    }

    func testEngineIsCreatedLazilyOnFirstLetter() {
        var created = 0
        controller.onEngineCreated = { _ in created += 1 }
        XCTAssertNil(controller.engine)
        type("a")
        XCTAssertNotNil(controller.engine)
        XCTAssertEqual(created, 1)
        type("b")
        XCTAssertEqual(created, 1)
    }

    func testIdleKeysPassThroughToDefaultAction() {
        controller.ensureEngine()
        controller.space()
        controller.returnKey()
        controller.backspace()
        XCTAssertEqual(engine.handledKeys, [.space, .enter, .backspace])
        XCTAssertEqual(output.operations, [.insert(" "), .insert("\n"), .delete])
    }

    func testIdleKeysWorkBeforeEngineExists() {
        controller.space()
        controller.backspace()
        XCTAssertNil(controller.engine)
        XCTAssertEqual(output.operations, [.insert(" "), .delete])
    }

    func testBackspaceWhileComposingGoesToEngine() {
        type("ni")
        controller.backspace()
        XCTAssertEqual(engine.handledKeys.last, .backspace)
        XCTAssertTrue(output.operations.isEmpty)
        XCTAssertEqual(controller.view.preeditText, "n")
    }

    func testReturnWhileComposingCommitsRawPinyin() {
        type("ni")
        controller.returnKey()
        XCTAssertEqual(output.operations, [.insert("ni")])
    }

    func testSelectCandidateCommits() {
        type("ni")
        controller.selectCandidate(at: 2)
        XCTAssertEqual(engine.calls.last, .select(2))
        XCTAssertEqual(output.inserted, ["c2"])
    }

    func testTapSyllableGoesToEngine() {
        type("nihao")
        controller.tapSyllable(at: 1)
        XCTAssertEqual(engine.calls.last, .tapSyllable(1))
        XCTAssertEqual(controller.view.activeSyllableIndex, 1)
    }

    // MARK: - 标点与数字

    func testPunctuationWhileComposingCommitsSentenceFirst() {
        type("ni")
        controller.typeSymbol(",")
        XCTAssertEqual(output.inserted, ["[ni]", "，"])
        XCTAssertEqual(engine.count(.commitFullSentence), 1)
        XCTAssertFalse(engine.handledKeys.contains(.character(",")), "标点不能送进引擎")
        XCTAssertFalse(controller.isComposing)
    }

    func testDigitWhileComposingCommitsSentenceFirst() {
        type("hao")
        controller.typeSymbol("1")
        XCTAssertEqual(output.inserted, ["[hao]", "1"])
    }

    func testIdlePunctuationIsChineseInChineseModeAndAsciiInEnglishMode() {
        controller.typeSymbol(".")
        controller.toggleLanguage()
        XCTAssertFalse(controller.isChineseMode)
        controller.typeSymbol(".")
        XCTAssertEqual(output.inserted, ["。", "."])
        XCTAssertEqual(engine.count(.commitFullSentence), 0, "空闲时不必调用 commitFullSentence")
    }

    func testLiteralKeepsHalfWidthDotEvenInChineseMode() {
        type("ni")
        controller.typeLiteral(".")
        XCTAssertEqual(output.inserted, ["[ni]", "."])
        XCTAssertEqual(engine.count(.commitFullSentence), 1)
    }

    func testChineseQuotesPairUsingLocalContext() {
        output.hostText = "他说"
        controller.typeSymbol("\"")
        type("ni")
        controller.space()
        controller.typeSymbol("\"")
        XCTAssertEqual(output.inserted, ["“", "<ni>", "”"])
    }

    func testSmartPunctuationForTimeDecimalAndHostPortInChineseMode() {
        // 1. 12:00（空闲直接敲数字与冒号，首次读宿主上文后自动输出半角 :）
        controller.typeSymbol("1")
        controller.typeSymbol("2")
        controller.typeSymbol(":")
        controller.typeSymbol("0")
        controller.typeSymbol("0")
        XCTAssertEqual(output.hostText, "12:00")

        // 2. 3.14
        output.hostText = "价格"
        controller.hostTextDidChange()
        controller.typeSymbol("3")
        controller.typeSymbol(".")
        controller.typeSymbol("1")
        controller.typeSymbol("4")
        XCTAssertEqual(output.hostText, "价格3.14")

        // 3. localhost:8080（组合态输入英文词后直接按冒号，提交后立即看到 localhost 并输出半角 :）
        output.hostText = "访问"
        controller.hostTextDidChange()
        type("localhost")
        controller.returnKey() // 提交原文 localhost
        controller.typeSymbol(":")
        for d in "8080" { controller.typeSymbol(String(d)) }
        XCTAssertEqual(output.hostText, "访问localhost:8080")

        // 4. 中文句中英文词后打句号再接纯小写域名后缀：后置将「。」自动升级为「.」
        output.hostText = "打开GitHub"
        controller.hostTextDidChange()
        controller.typeSymbol(".")
        XCTAssertEqual(output.hostText, "打开GitHub。")
        type("com")
        controller.returnKey()
        XCTAssertEqual(output.hostText, "打开GitHub.com")

        // 5. 中文句中英文词后打句号再接中文句子：保持中文句号「。」
        output.hostText = "我买了iPhone"
        controller.hostTextDidChange()
        controller.typeSymbol(".")
        XCTAssertEqual(output.hostText, "我买了iPhone。")
        type("hao")
        controller.space() // RecordingEngine 提交 "<hao>"（非纯小写英文后缀）
        XCTAssertEqual(output.hostText, "我买了iPhone。<hao>")

        // 6. 英文词后打中文句号「。」，随后用语音上屏纯小写英文（如 ok / com）：绝不把上一句的「。」回溯改成「.」
        output.hostText = "打开GitHub"
        controller.hostTextDidChange()
        controller.typeSymbol(".")
        XCTAssertEqual(output.hostText, "打开GitHub。")
        controller.commitVoiceTranscript("ok")
        XCTAssertEqual(output.hostText, "打开GitHub。ok")
    }

    // MARK: - 上文

    func testContextIsReadOncePerCompositionAndTrackedLocally() {
        output.hostText = "今天天气"
        type("ni")
        XCTAssertEqual(engine.contexts, ["今天天气"])
        XCTAssertEqual(output.contextReads, 1, "只在输入开始时读一次")
        controller.space()
        type("h")
        XCTAssertEqual(output.contextReads, 1, "上屏之后用本地副本，不再问宿主")
        XCTAssertEqual(engine.contexts, ["今天天气", "今天天气<ni>"])
    }

    func testHostChangeInvalidatesLocalContext() {
        output.hostText = "甲"
        type("a")
        controller.space()
        output.hostText = "乙"
        controller.hostTextDidChange()
        type("b")
        XCTAssertEqual(output.contextReads, 2)
        XCTAssertEqual(engine.contexts.last, "乙")
    }

    func testContextIsTrimmedTo64Characters() {
        output.hostText = String(repeating: "一二三四五", count: 30)
        type("a")
        let context = engine.contexts.first ?? nil
        XCTAssertEqual(context?.count, 64)
        XCTAssertEqual(context, String(output.hostText.suffix(64)))
    }

    /// 宿主给 nil（空输入框）就是没有上文：传 ""，不能传 nil 让引擎沿用之前输入框里的上屏历史（SW-3）
    func testNilHostContextIsPassedAsEmptyText() {
        output.contextUnavailable = true
        type("a")
        XCTAssertEqual(engine.contexts, [""])
        controller.space()
        type("b")
        XCTAssertEqual(engine.contexts, ["", "<a>"], "之后用本地副本")
    }

    func testBackspaceUpdatesLocalContext() {
        output.hostText = "你好吗"
        type("a")
        controller.space()  // 上文：你好吗<a>
        controller.backspace()
        let reads = output.contextReads
        type("b")
        XCTAssertEqual(engine.contexts.last, "你好吗<a")
        XCTAssertEqual(output.contextReads, reads, "点按删除以后本地副本照样能用")
    }

    func testMoveCursorWhenIdleAdjustsHostPositionAndInvalidatesContext() {
        output.hostText = "今天天气很好"
        type("a")
        controller.space()
        XCTAssertEqual(output.contextReads, 1)
        XCTAssertTrue(controller.context.isFresh)

        controller.moveCursor(byCharacterOffset: -2)
        controller.moveCursor(byCharacterOffset: 1)
        XCTAssertEqual(output.operations.suffix(2), [.moveCursor(-2), .moveCursor(1)])
        XCTAssertFalse(controller.context.isFresh, "移动光标后必须作废本地上文缓存")

        output.hostText = "今天天"
        let readsBeforeTyping = output.contextReads
        type("b")
        XCTAssertEqual(output.contextReads, readsBeforeTyping + 1, "光标移动后下次输入应重新读取宿主上文")
        XCTAssertEqual(engine.contexts.last, "今天天")
    }

    func testMoveCursorWhileComposingMovesSyllableCursorInsteadOfHostText() {
        type("nihao")
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: -2))
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: 1))
        XCTAssertEqual(engine.handledKeys.suffix(3), [.cursorLeft, .cursorLeft, .cursorRight])
        XCTAssertTrue(output.operations.isEmpty, "组合态移动光标不应移动宿主输入框光标")

        // 撞到左/右边界后立即停止，不再向引擎重复发送冗余光标键且返回 false
        XCTAssertTrue(controller.moveCursor(byCharacterOffset: -10))
        XCTAssertEqual(controller.view.cursorBytePos, 0)
        let callCountAtLeftWall = engine.handledKeys.count
        XCTAssertFalse(controller.moveCursor(byCharacterOffset: -3))
        XCTAssertEqual(engine.handledKeys.count, callCountAtLeftWall)

        XCTAssertTrue(controller.moveCursor(byCharacterOffset: 10))
        XCTAssertEqual(controller.view.cursorBytePos, 5)
        XCTAssertFalse(controller.moveCursor(byCharacterOffset: 1))
        XCTAssertFalse(controller.moveCursor(byCharacterOffset: 2))
    }

    // MARK: - 中英文与输入框

    func testEnglishModeInsertsLettersDirectly() {
        controller.toggleLanguage()
        type("Hi")
        controller.space()
        XCTAssertEqual(output.inserted, ["H", "i", " "])
        XCTAssertFalse(engine.handledKeys.contains(.character("H")))
    }

    func testToggleWhileComposingCommitsRawLetters() {
        type("ni")
        controller.toggleLanguage()
        XCTAssertEqual(output.inserted, ["ni"])
        XCTAssertFalse(controller.isChineseMode)
    }

    func testAsciiFieldStartsInEnglishAndNormalFieldRestoresChinese() {
        controller.beginField(FieldTraits(keyboardType: .URL))
        XCTAssertFalse(controller.isChineseMode)
        type("a")
        XCTAssertEqual(output.inserted, ["a"])
        // 引擎此时才建，也应是英文
        controller.ensureEngine()
        XCTAssertTrue(engine.isEnglishMode)

        controller.beginField(FieldTraits(keyboardType: .default))
        XCTAssertTrue(controller.isChineseMode)
    }

    func testUserChoiceOfEnglishSurvivesFieldChange() {
        controller.ensureEngine()
        controller.toggleLanguage()
        controller.beginField(FieldTraits(keyboardType: .default))
        XCTAssertFalse(controller.isChineseMode)
    }

    func testTemporaryToggleInAsciiFieldDoesNotChangePreference() {
        controller.ensureEngine()
        controller.beginField(FieldTraits(keyboardType: .emailAddress))
        controller.toggleLanguage()
        XCTAssertTrue(controller.isChineseMode)
        controller.beginField(FieldTraits(keyboardType: .emailAddress))
        XCTAssertFalse(controller.isChineseMode)
        controller.beginField(FieldTraits(keyboardType: .default))
        XCTAssertTrue(controller.isChineseMode)
    }

    func testFieldChangeResetsComposition() {
        type("ni")
        controller.beginField(FieldTraits())
        XCTAssertTrue(engine.calls.contains(.reset))
        XCTAssertFalse(controller.isComposing)
        XCTAssertEqual(controller.view, .idle)
        XCTAssertTrue(output.operations.isEmpty, "换输入框时丢弃拼音，不上屏")
    }

    func testResetComposition() {
        type("ni")
        controller.resetComposition()
        XCTAssertFalse(controller.isComposing)
        XCTAssertTrue(controller.pager.candidates.isEmpty)
    }

    // MARK: - 候选翻页

    func testLoadMoreCandidatesAppendsPagesWithoutPagingTheEngine() {
        engine.candidateCount = 25
        engine.pageSize = 10
        type("a")
        XCTAssertEqual(controller.pager.candidates.count, 10)
        let before = changes
        XCTAssertTrue(controller.loadMoreCandidates())
        XCTAssertEqual(controller.pager.candidates.count, 20)
        XCTAssertGreaterThan(changes, before, "加载了更多要重画")
        XCTAssertTrue(controller.loadMoreCandidates())
        XCTAssertEqual(controller.pager.candidates.map(\.text), (0..<25).map { "c\($0)" })
        XCTAssertFalse(controller.loadMoreCandidates())
        XCTAssertEqual(engine.calls.filter { if case .candidates = $0 { return true } else { return false } },
                       [.candidates(10, 10), .candidates(20, 10)])
        XCTAssertFalse(engine.handledKeys.contains(.pageDown), "不翻引擎的页（SW-1）")
        XCTAssertEqual(controller.view.pageIndex, 0)
    }

    /// 候选列表靠它知道什么时候该回到开头：按键、点音节、撤销删掉的拼音都是新的一批，往后加载和 AI 重排不是
    func testEachChangeOfThePinyinIsANewBatchOfCandidates() {
        engine.candidateCount = 25
        engine.pageSize = 10
        var last = controller.candidateBatch
        func assertBatch(isNew: Bool, _ note: String, _ body: () -> Void, line: UInt = #line) {
            body()
            XCTAssertEqual(controller.candidateBatch != last, isNew, note, line: line)
            last = controller.candidateBatch
        }
        assertBatch(isNew: true, "打字母") { type("n") }
        assertBatch(isNew: true, "再打一个，候选一模一样") { type("i") }
        assertBatch(isNew: false, "往后加载") { controller.loadMoreCandidates() }
        assertBatch(isNew: true, "退格") { controller.backspace() }
        assertBatch(isNew: false, "AI 结果到了") { engine.fireAsyncUpdate() }
        XCTAssertEqual(engine.count(.refreshAfterAI), 1)
        assertBatch(isNew: true, "点音节") { controller.tapSyllable(at: 0) }
        assertBatch(isNew: true, "点九键左边的音节") {
            controller.selectT9Syllable(IMET9Syllable(syllable: "ni", start: 0, end: 2, isLocked: false))
        }
        type("ihao")
        last = controller.candidateBatch
        assertBatch(isNew: true, "清掉拼音") {
            controller.backspace()
            controller.clearBackward()
            controller.endBackspace()
        }
        assertBatch(isNew: true, "撤销，拼音回来了") { controller.acceptUndoOffer() }
        XCTAssertTrue(controller.isComposing)
    }

    func testSpaceAfterLoadingMoreGoesToTheEngineOnPageZero() {
        engine.candidateCount = 25
        engine.pageSize = 10
        type("a")
        controller.loadMoreCandidates()
        controller.space()
        XCTAssertEqual(engine.handledKeys.last, .space)
        XCTAssertEqual(output.inserted, ["<a>"])
    }

    // MARK: - AI 异步结果

    func testAsyncUpdateRefreshesImmediately() {
        type("ni")
        engine.fireAsyncUpdate()
        XCTAssertEqual(engine.count(.refreshAfterAI), 1)
    }

    func testAsyncUpdateWaitsWhileTouchingCandidate() {
        type("ni")
        controller.isTouchingCandidate = true
        engine.fireAsyncUpdate()
        XCTAssertEqual(engine.count(.refreshAfterAI), 0, "手指按着候选时不能刷新")
        controller.isTouchingCandidate = false
        XCTAssertEqual(engine.count(.refreshAfterAI), 1)
        controller.isTouchingCandidate = true
        controller.isTouchingCandidate = false
        XCTAssertEqual(engine.count(.refreshAfterAI), 1, "没有新结果就不刷新")
    }

    func testAsyncUpdateWhenIdleIsIgnored() {
        controller.ensureEngine()
        engine.fireAsyncUpdate()
        XCTAssertEqual(engine.count(.refreshAfterAI), 0)
    }

    /// 已经往后加载了候选：AI 结果先压着，不把用户正在看的列表抽走；下一次视图变化时补上（SW-2）
    func testAsyncUpdateWaitsWhileBrowsingMoreCandidates() {
        engine.candidateCount = 25
        engine.pageSize = 10
        type("ab")
        controller.loadMoreCandidates()
        engine.fireAsyncUpdate()
        XCTAssertEqual(engine.count(.refreshAfterAI), 0, "浏览中不刷新")
        XCTAssertEqual(controller.pager.candidates.count, 20, "加载的候选还在")

        // 下一次视图变化（这里是退格）回到第一页，压着的结果随即补上
        controller.backspace()
        XCTAssertEqual(engine.count(.refreshAfterAI), 1)
        XCTAssertEqual(controller.pager.candidates.count, 10)
        XCTAssertEqual(controller.view.pageIndex, 0)
        controller.backspace()
        XCTAssertEqual(engine.count(.refreshAfterAI), 1, "补过一次就不再刷新")
    }

    func testAsyncUpdateWaitsWhileGridIsExpanded() {
        type("ni")
        controller.isGridExpanded = true
        engine.fireAsyncUpdate()
        XCTAssertEqual(engine.count(.refreshAfterAI), 0, "网格开着不刷新")
        controller.isGridExpanded = false
        XCTAssertEqual(engine.count(.refreshAfterAI), 1, "收起后补上")
    }

    func testHeldAsyncUpdateIsDroppedWhenCompositionEnds() {
        type("ni")
        controller.isGridExpanded = true
        engine.fireAsyncUpdate()
        controller.selectCandidate(at: 0)
        controller.isGridExpanded = false
        XCTAssertEqual(engine.count(.refreshAfterAI), 0, "输入结束了，压着的结果没用了")
        type("a")
        XCTAssertEqual(engine.count(.refreshAfterAI), 0)
    }

    /// SW-5：键盘再次出现时让已有的引擎检查个人词库；还没有引擎时什么都不做（也不为此建引擎）
    func testKeyboardAppearanceReloadsTheUserDictionary() {
        controller.keyboardWillAppear()
        XCTAssertNil(controller.engine)
        controller.ensureEngine()
        controller.keyboardWillAppear()
        XCTAssertEqual(engine.count(.reloadUserDictionary), 1)
    }

    func testSettingsAreAppliedToEngine() {
        controller.apply(IMESettings())
        controller.ensureEngine()
        controller.apply(IMESettings())
        XCTAssertEqual(engine.count(.apply), 2)
    }

    func testBeginFieldRestoresSavedCompositionOnlyForChineseCapableFields() {
        type("nihao")
        let snapshot = controller.compositionSnapshot()
        XCTAssertEqual(snapshot, "nihao")

        // 切到网址框（强制英文）：即使传入快照也不恢复，从英文空闲态开始
        controller.beginField(FieldTraits(keyboardType: .URL, returnKeyType: .go), restoring: snapshot)
        XCTAssertFalse(controller.isComposing)
        XCTAssertFalse(controller.isChineseMode)

        // 回到原输入框：恢复之前的未完成组合，继续选字并上屏
        controller.beginField(FieldTraits(), restoring: snapshot)
        XCTAssertTrue(controller.isComposing)
        XCTAssertTrue(controller.isChineseMode)
        XCTAssertEqual(controller.view.preeditText, "nihao")
        controller.space()
        XCTAssertEqual(output.hostText, "<nihao>")
    }

    func testPendingCompositionStorePersistsExpiresAndCapsEntries() {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("PendingCompositionStoreTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let file = dir.appendingPathComponent("pending.json")

        let t0 = Date(timeIntervalSince1970: 1_700_000_000)
        let id1 = UUID()
        let id2 = UUID()
        let id3 = UUID()

        let writer = PendingCompositionStore(fileURL: file, ttl: 60, maxEntries: 2)
        writer.save("snap-1", for: id1, contextBefore: "上文一", now: t0)
        writer.save("snap-2", for: id2, contextBefore: "上文二", now: t0.addingTimeInterval(5))
        // 超出 maxEntries = 2 时淘汰最早的 id1
        writer.save("snap-3", for: id3, contextBefore: "上文三", now: t0.addingTimeInterval(10))

        // 模拟键盘扩展进程重启：新建实例从磁盘读取
        let reader = PendingCompositionStore(fileURL: file, ttl: 60, maxEntries: 2)
        XCTAssertNil(reader.take(for: id1, contextBefore: "上文一", now: t0.addingTimeInterval(15)), "最早的记录应已被淘汰")
        XCTAssertEqual(reader.take(for: id2, contextBefore: "上文二", now: t0.addingTimeInterval(15)), "snap-2")
        XCTAssertNil(reader.take(for: id2, contextBefore: "上文二", now: t0.addingTimeInterval(15)), "取出一次后即移除")
        // 超过 TTL 后自动失效
        XCTAssertNil(reader.take(for: id3, contextBefore: "上文三", now: t0.addingTimeInterval(100)), "超时记录不应恢复")
    }

    func testPendingCompositionStoreFallbackMatchesRotatedDocumentIDWithoutLeakingToSiblingField() {
        let store = PendingCompositionStore()
        let fieldA1 = UUID()
        let fieldB = UUID()
        let fieldA2 = UUID() // SwiftUI 输入框重新聚焦后分配的新 UUID
        let chatTraits = FieldTraits(keyboardType: .default, returnKeyType: .send)

        store.save("snap-a", for: fieldA1, traits: chatTraits, contextBefore: "今天天气")

        // 1. 直接点同屏幕另一个同类型但上文不同的输入框 B：上文不匹配且排除刚离开的 fieldA1，不串入
        XCTAssertNil(store.take(for: fieldB, traits: chatTraits, contextBefore: "", excludingFallbackID: fieldA1))

        // 2. 点回原输入框（即使系统换成了新 UUID fieldA2）：traits 与上文后缀一致，恢复成功
        XCTAssertEqual(store.take(for: fieldA2, traits: chatTraits, contextBefore: "今天天气"), "snap-a")
    }

    /// 空白输入框之间无法区分：没有上文的快照只在很短时间内回退匹配，免得被带进别的 App 的空白输入框
    func testPendingCompositionStoreEmptyContextFallbackIsShortLived() {
        let store = PendingCompositionStore()
        let t0 = Date(timeIntervalSince1970: 1_700_000_000)
        store.save("snap-empty", for: UUID(), contextBefore: "", now: t0)
        XCTAssertNil(store.take(for: UUID(), contextBefore: "", now: t0.addingTimeInterval(5 * 60)),
                     "空上文的快照过了短窗口不再回退匹配")

        store.save("snap-empty-2", for: UUID(), contextBefore: "", now: t0.addingTimeInterval(1))
        XCTAssertEqual(store.take(for: UUID(), contextBefore: "", now: t0.addingTimeInterval(30)), "snap-empty-2")
    }

    /// 多个宿主进程共用一个文件：remove 每次重读，不会用旧副本把别的进程已经取走的记录写回来
    func testPendingCompositionStoreRemoveDoesNotResurrectEntriesTakenElsewhere() {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("PendingCompositionStoreTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let file = dir.appendingPathComponent("pending.json")
        let a = UUID(), b = UUID()
        let processA = PendingCompositionStore(fileURL: file)
        let processB = PendingCompositionStore(fileURL: file)
        processA.save("snap-a", for: a, contextBefore: "上文甲")
        processA.save("snap-b", for: b, contextBefore: "上文乙")
        processB.remove(for: UUID()) // B 读入一次
        XCTAssertEqual(processA.take(for: a, contextBefore: "上文甲"), "snap-a")
        processB.remove(for: b)
        let reader = PendingCompositionStore(fileURL: file)
        XCTAssertNil(reader.take(for: a, contextBefore: "上文甲"), "A 已经取走的记录不能被 B 写回")
        XCTAssertNil(reader.take(for: b, contextBefore: "上文乙"))
    }

    // MARK: - 九宫格（T9 拼音）与自动回退全键盘

    func testNineKeyModeAutoFallsBackToQwertyInEnglishAndAsciiFields() {
        var settings = IMESettings()
        settings.keyboardLayout = .nineKey
        controller.apply(settings)
        controller.beginField(FieldTraits(keyboardType: .default))
        XCTAssertTrue(controller.isT9ModeActive)

        // 手动切英文：自动回退 26 键英文全键盘
        controller.toggleLanguage()
        XCTAssertFalse(controller.isChineseMode)
        XCTAssertFalse(controller.isT9ModeActive)

        // 切回中文：恢复九宫格
        controller.toggleLanguage()
        XCTAssertTrue(controller.isChineseMode)
        XCTAssertTrue(controller.isT9ModeActive)

        // 进入网址、邮箱、ASCII 输入框：自动切英文 26 键全键盘
        for traits in [
            FieldTraits(keyboardType: .URL),
            FieldTraits(keyboardType: .emailAddress),
            FieldTraits(keyboardType: .asciiCapable),
        ] {
            controller.beginField(traits)
            XCTAssertFalse(controller.isChineseMode)
            XCTAssertFalse(controller.isT9ModeActive)
        }

        // 回到普通中文输入框：自动恢复九宫格
        controller.beginField(FieldTraits(keyboardType: .default))
        XCTAssertTrue(controller.isChineseMode)
        XCTAssertTrue(controller.isT9ModeActive)
    }

    func testNineKeyTypingSyllableLockClearAndIdlePredictions() {
        var settings = IMESettings()
        settings.keyboardLayout = .nineKey
        controller.apply(settings)
        controller.beginField(FieldTraits())

        controller.typeT9Key("6")
        controller.typeT9Key("4")
        XCTAssertTrue(engine.t9Mode)
        XCTAssertEqual(engine.handledKeys, [.character("6"), .character("4")])
        XCTAssertTrue(controller.isComposing)

        let opt = IMET9Syllable(syllable: "ni", start: 0, end: 2, isLocked: false)
        controller.selectT9Syllable(opt)
        XCTAssertEqual(engine.calls.last, .selectT9Syllable("ni", 0, 2))

        controller.clearComposition()
        XCTAssertFalse(controller.isComposing)
        XCTAssertTrue(output.operations.isEmpty, "重输应清空组合不上屏")

        // 空闲联想与连续点选上屏
        output.hostText = "今天"
        controller.hostTextDidChange()
        controller.refreshIdlePredictions(limit: 4)
        XCTAssertEqual(controller.idlePredictions, ["天气", "晚上", "我", "你"])

        engine.predictedNextWords = ["不错", "真好", "很冷"]
        controller.commitIdlePrediction("天气")
        XCTAssertEqual(output.hostText, "今天天气")
        XCTAssertEqual(engine.contexts.last, "今天天气")
        XCTAssertEqual(controller.idlePredictions, ["不错", "真好", "很冷"])
    }

    func testSwitchingKeyboardLayoutResetsActiveComposition() {
        type("nihao")
        XCTAssertTrue(controller.isComposing)

        var settings = IMESettings()
        settings.keyboardLayout = .nineKey
        controller.apply(settings)
        XCTAssertFalse(controller.isComposing, "切换全键盘/九宫格时应先重置未完成组合")
        XCTAssertTrue(controller.isT9ModeActive)
    }

    func testPendingCompositionStoreIsolatesLayoutsAndPreservesOtherLayoutSnapshot() {
        let store = PendingCompositionStore()
        let fieldA = UUID()
        let t9Snap = #"{"input_buffer":"64426","t9_mode":true}"#
        let qwertySnap = #"{"input_buffer":"nihao","t9_mode":false}"#

        // 1) 九宫格下暂存 A 框 -> 切全键盘回到 A 框不取回也不误删 -> 切回九宫格仍可取回
        store.save(t9Snap, for: fieldA, isT9: true, contextBefore: "上文")
        XCTAssertFalse(store.hasExactEntry(for: fieldA, isT9: false))
        XCTAssertNil(store.take(for: fieldA, isT9: false, contextBefore: "上文"))
        // 在全键盘离开空闲 A 框时带 matchingIsT9: false 清理，不应删掉保留中的九宫格快照
        store.remove(for: fieldA, matchingIsT9: false)
        XCTAssertTrue(store.hasExactEntry(for: fieldA, isT9: true))
        XCTAssertEqual(store.take(for: fieldA, isT9: true, contextBefore: "上文"), t9Snap)

        // 2) 同框双布局共存（E 回归）：九宫格暂存后切全键盘再暂存另一草稿，绝不互相覆盖
        store.save(t9Snap, for: fieldA, isT9: true, contextBefore: "上文")
        store.save(qwertySnap, for: fieldA, isT9: false, contextBefore: "上文")
        XCTAssertTrue(store.hasExactEntry(for: fieldA, isT9: true))
        XCTAssertTrue(store.hasExactEntry(for: fieldA, isT9: false))
        // 全键盘清理仅删全键盘槽位，九宫格草稿完整保留
        store.remove(for: fieldA, matchingIsT9: false)
        XCTAssertFalse(store.hasExactEntry(for: fieldA, isT9: false))
        XCTAssertTrue(store.hasExactEntry(for: fieldA, isT9: true))
        // 再存回全键盘草稿并依次取回，两条草稿互不干扰
        store.save(qwertySnap, for: fieldA, isT9: false, contextBefore: "上文")
        XCTAssertEqual(store.take(for: fieldA, isT9: false, contextBefore: "上文"), qwertySnap)
        XCTAssertTrue(store.hasExactEntry(for: fieldA, isT9: true))
        XCTAssertEqual(store.take(for: fieldA, isT9: true, contextBefore: "上文"), t9Snap)

        // 3) 跨重启磁盘持久化与旧版裸 UUID 迁移兼容
        let tmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("pending-dual-\(UUID().uuidString)")
        try? FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }
        let fileURL = tmpDir.appendingPathComponent("pending.json")

        let diskStore1 = PendingCompositionStore(fileURL: fileURL)
        diskStore1.save(t9Snap, for: fieldA, isT9: true, contextBefore: "上文")
        diskStore1.save(qwertySnap, for: fieldA, isT9: false, contextBefore: "上文")

        let diskStore2 = PendingCompositionStore(fileURL: fileURL)
        XCTAssertTrue(diskStore2.hasExactEntry(for: fieldA, isT9: true))
        XCTAssertTrue(diskStore2.hasExactEntry(for: fieldA, isT9: false))
        XCTAssertEqual(diskStore2.take(for: fieldA, isT9: true, contextBefore: "上文"), t9Snap)
        XCTAssertEqual(diskStore2.take(for: fieldA, isT9: false, contextBefore: "上文"), qwertySnap)

        // 4) 旧版无 isT9 标记的快照按内容自动推断
        let legacyT9 = #"{"input_buffer":"64426"}"#
        let legacyQwerty = #"{"input_buffer":"nihao"}"#
        XCTAssertTrue(PendingCompositionStore.inferIsT9(from: legacyT9))
        XCTAssertFalse(PendingCompositionStore.inferIsT9(from: legacyQwerty))
    }

    func testBeginFieldClearsStaleIdlePredictions() {
        var settings = IMESettings()
        settings.keyboardLayout = .nineKey
        controller.apply(settings)
        controller.beginField(FieldTraits())
        controller.ensureEngine()
        controller.refreshIdlePredictions(limit: 4)
        XCTAssertFalse(controller.idlePredictions.isEmpty)

        // 切换新输入框后立即清空旧输入框残留的联想列表
        controller.beginField(FieldTraits())
        XCTAssertTrue(controller.idlePredictions.isEmpty)
    }

    func testAsyncUpdateRefreshesVisibleIdlePredictionsWithoutPollutingComposingStats() {
        controller.beginField(FieldTraits())
        controller.ensureEngine()
        output.hostText = "这台电脑的"
        controller.hostTextDidChange()
        engine.predictedNextWords = ["显卡", "维修", "配置", "屏幕"]
        controller.refreshIdlePredictions(limit: 4)
        XCTAssertEqual(controller.idlePredictions, ["显卡", "维修", "配置", "屏幕"])

        // 模拟本地模型后台完成下一词重排并触发异步通知
        var changes = 0
        controller.onChange = { changes += 1 }
        engine.predictedNextWords = ["配置", "屏幕", "显卡", "维修"]
        engine.onAsyncUpdate?()
        XCTAssertEqual(controller.idlePredictions, ["配置", "屏幕", "显卡", "维修"])
        XCTAssertEqual(changes, 1)
        XCTAssertNil(controller.takeLatencySummary(), "空闲态下一词异步刷新不应污染组词耗时统计")

        // 若空闲联想条已隐藏（deactivate），异步通知不再刷新或触发重绘
        controller.deactivateIdlePredictions()
        engine.predictedNextWords = ["系统", "性能", "显卡", "维修"]
        engine.onAsyncUpdate?()
        XCTAssertEqual(controller.idlePredictions, ["配置", "屏幕", "显卡", "维修"])
        XCTAssertEqual(changes, 1)
    }

    func testIdleTouchHoldsAsyncUpdateAndCommitsPressedWordWithoutStaleRefresh() {
        controller.beginField(FieldTraits())
        controller.ensureEngine()
        output.hostText = "我想去"
        controller.hostTextDidChange()
        engine.predictedNextWords = ["西安", "看看", "北京", "上海"]
        controller.refreshIdlePredictions(limit: 4)
        XCTAssertEqual(controller.idlePredictions, ["西安", "看看", "北京", "上海"])

        // 按下期间到达异步重排：暂存不改列表
        controller.beginIdlePredictionTouch()
        engine.predictedNextWords = ["看看", "西安", "上海", "北京"]
        engine.onAsyncUpdate?()
        XCTAssertEqual(controller.idlePredictions, ["西安", "看看", "北京", "上海"])

        // 抬手提交按下的词「西安」，并切到新上文的下一词；随后松手结束触摸不应回放过期刷新
        engine.predictedNextWords = ["旅游", "玩", "出差", "吃饭"]
        controller.commitIdlePrediction("西安")
        XCTAssertEqual(output.inserted, ["西安"])
        XCTAssertEqual(controller.idlePredictions, ["旅游", "玩", "出差", "吃饭"])

        var postEndChanges = 0
        controller.onChange = { postEndChanges += 1 }
        controller.endIdlePredictionTouch()
        XCTAssertEqual(controller.idlePredictions, ["旅游", "玩", "出差", "吃饭"])
        XCTAssertEqual(postEndChanges, 0)
    }

    func testIdleTouchCancelFlushesHeldAsyncUpdateOnce() {
        controller.beginField(FieldTraits())
        controller.ensureEngine()
        output.hostText = "我想去"
        controller.hostTextDidChange()
        engine.predictedNextWords = ["西安", "看看"]
        controller.refreshIdlePredictions(limit: 2)

        var changes = 0
        controller.onChange = { changes += 1 }
        controller.beginIdlePredictionTouch()
        engine.predictedNextWords = ["看看", "西安"]
        engine.onAsyncUpdate?()
        XCTAssertEqual(controller.idlePredictions, ["西安", "看看"])
        XCTAssertEqual(changes, 0)

        // 滑动取消 / 未提交而松手：补刷期间暂存的新列表且仅触发一次 onChange
        controller.endIdlePredictionTouch()
        XCTAssertEqual(controller.idlePredictions, ["看看", "西安"])
        XCTAssertEqual(changes, 1)
    }

    func testBeginFieldDuringIdleTouchCancelsStaleCommit() {
        controller.beginField(FieldTraits())
        controller.ensureEngine()
        output.hostText = "我想去"
        controller.hostTextDidChange()
        engine.predictedNextWords = ["西安", "看看"]
        controller.refreshIdlePredictions(limit: 2)

        controller.beginIdlePredictionTouch()
        controller.beginField(FieldTraits())
        controller.commitIdlePrediction("西安")
        XCTAssertEqual(output.inserted, [])
        controller.endIdlePredictionTouch()
    }

    func testSpaceCommitDiagnosticsDistinguishUnrequestedFromAppliedAI() {
        // AI 关闭 / 未发请求时按空格：计入 notRequested，不误算为已用 AI 重排
        controller.beginField(FieldTraits())
        controller.ensureEngine()
        engine.aiPending = false
        engine.firstCandidateAIBoosted = false
        controller.typeLetter("n")
        controller.typeLetter("i")
        controller.space()

        let reportOff = controller.takeLatencyReport().stats
        XCTAssertEqual(reportOff.spaceCommits, 1)
        XCTAssertEqual(reportOff.spaceHitRefreshed, 0)
        XCTAssertEqual(reportOff.spaceAINotRequested, 1)
        XCTAssertEqual(reportOff.spaceAIPending, 0)
        XCTAssertEqual(reportOff.spaceAIHeld, 0)
        XCTAssertEqual(reportOff.spaceAINotApplied, 0)

        // 首选带有 aiBoosted == true 时按空格：计入 applied
        engine.firstCandidateAIBoosted = true
        controller.typeLetter("h")
        controller.typeLetter("a")
        controller.typeLetter("o")
        controller.space()

        let reportApplied = controller.takeLatencyReport().stats
        XCTAssertEqual(reportApplied.spaceCommits, 1)
        XCTAssertEqual(reportApplied.spaceHitRefreshed, 1)
        XCTAssertEqual(reportApplied.spaceAINotRequested, 0)
    }

    func testInvalidateIdlePredictionsRefreshesSameContextAfterColdModelLoad() {
        controller.beginField(FieldTraits())
        controller.ensureEngine()
        output.hostText = "测试"
        controller.hostTextDidChange()
        engine.predictedNextWords = ["旧词", "备用"]
        controller.refreshIdlePredictions(limit: 2)
        XCTAssertEqual(controller.idlePredictions, ["旧词", "备用"])

        // 同一上文、同一条数，模型从不可用变为就绪后：常规 refresh 复用缓存，invalidateIdlePredictions 强制刷新
        engine.predictedNextWords = ["新词", "旧词"]
        controller.refreshIdlePredictions(limit: 2)
        XCTAssertEqual(controller.idlePredictions, ["旧词", "备用"])

        var changes = 0
        controller.onChange = { changes += 1 }
        controller.invalidateIdlePredictions()
        XCTAssertEqual(controller.idlePredictions, ["新词", "旧词"])
        XCTAssertEqual(changes, 1)
    }
}
