import Foundation

/// 键盘的按键规则，不含界面。界面把按键转成这里的方法调用，再按 onChange 重画。
///
/// 规则：
/// - 中文模式下字母交给引擎；.commit 用 insertText 上屏；.passThrough 时按键做它本来的事
///   （空格插空格，回车插换行，退格删一个字）。
/// - 输入中途按标点或数字：先 commitFullSentence 上屏整句，再插入标点或数字。引擎不处理标点。
/// - 一段输入开始时把上文（最多 64 字）交给 engine.setContext；之后本地维护，不每次按键都去问宿主。
/// - 删除键在按下时删一个字；手指不抬、接着滑动或按住时做的事见「删除键」一节。
/// - 引擎始终停在第 0 页：候选「加载更多」用 engine.candidates(from:count:)，不翻引擎的页，
///   所以空格上屏的总是用户看到的第一个候选。
/// - AI 结果到达时，手指正按着候选、已经往后加载了候选、或者展开了候选网格，就先压着，
///   等这些都结束（或下一次视图变化）时再刷新，不把用户正在看的列表抽走。
///
/// 所有方法都在主线程调用。
final class InputController {
    private let makeEngine: (LexiconSource?) -> IMEEngine
    /// 现在该用哪份词库（键盘里是 EngineFactory.lexiconSource）
    private let currentLexicon: () -> LexiconSource?
    /// 现在同目录已装好的三元语言模型（键盘里是 EngineFactory.trigramLMURL）
    private let currentTrigramLM: () -> URL?
    private(set) var engine: IMEEngine?
    /// 建当前引擎时用的词库。键盘重新出现时词库变了（App 刚下完完整词库）就换引擎
    private(set) var engineLexicon: LexiconSource?
    /// 建当前引擎时同目录的三元语言模型。App 刚下完/更新三元语言模型时同样触发换引擎
    private(set) var engineTrigramLM: URL?
    /// 写入宿主的出口。键盘里是 ProxyTextOutput，测试里是记录型假实现
    var output: TextOutput?

    private(set) var view = IMEView.idle
    private(set) var pager = CandidatePager()
    /// 第几批候选。按键、点音节、选词都算换了一批，列表要回到开头；AI 重排和往后加载的还是同一批
    private(set) var candidateBatch = 0
    private(set) var context = ContextTracker()
    /// 空闲时滑动空格移光标用的宿主光标位置
    private var hostCursor = HostCursorTracker()
    /// 删输入框里的文字，并记下删掉的是什么
    private lazy var eraser = makeEraser()
    /// 删除键删掉了什么，好放回去
    private var deletions = DeletionHistory()
    /// 正按着的删除键在删什么；nil 表示没有按着
    private var deleteScope: DeleteScope?
    /// 按着删除键把拼音删完的时刻
    private var pinyinEndedAt: TimeInterval = 0
    /// 按着的删除键是从连删的第几下开始删输入框里的文字的
    private var firstTextTick: Int?
    /// 这次按着时清空过：抬手以后还要接着清完
    private var isClearing = false
    /// 刚用删除键删掉了不少，工具条上给「撤销删除」；再按别的键就收起
    private var offersUndo = false
    /// 折叠屏展开态九宫格或竖屏空闲下一词条展示的上下文联想 / 高频起手词
    private(set) var idlePredictions: [String] = []
    private var lastIdlePredictionKey: String?
    /// 当前空闲下一词展示区处于可见状态时记录其上限；隐藏或切换输入框时清零，避免后台异步回调触发无谓查询
    private var activeIdlePredictionLimit: Int?
    /// 空闲下一词上下文/输入框/展示代次：按住联想词期间若发生切换或新输入则作废该次抬手提交
    private var idlePredictionGeneration = 0
    /// 手指按下空闲联想词时记录的代次；非 nil 表示正在触摸空闲联想词
    private var idlePressGeneration: Int?
    /// 手指触摸期间暂存的空闲下一词异步刷新，松手后自动补刷
    private var pendingIdleRefresh = false
    /// 最近一次中文解码键是否实际发起了异步 AI 请求（区分「未请求」与「请求失败/取消未应用」）
    private var lastKeyRequestedAI = false

    /// 状态变了（视图、模式），界面据此重画
    var onChange: (() -> Void)?
    /// 有话要告诉用户
    var onNotice: ((String) -> Void)?
    /// 引擎建好时通知外面（接 AI 选词）
    var onEngineCreated: ((IMEEngine) -> Void)?
    /// 旧引擎丢掉了（词库换了），外面据此把 AI 从它身上摘下来；新引擎建好时还会有 onEngineCreated
    var onEngineDropped: (() -> Void)?

    private var settings = IMESettings()
    /// 用户在普通输入框里选定的中 / 英文
    private var prefersChinese = true
    /// 网址、邮箱、数字等输入框强制从英文开始
    private var forcedEnglish = false
    /// 这个输入框的回车键是「发送」一类的：单独写进一个换行可能就发出去了
    private var returnKeySends = false
    private var pendingAIRefresh = false
    /// 刚刚在中文句内英文词/时间后先输出了 `。`：若紧接着提交纯小写域名/后缀/小数位（如 `com`、`rs`、`500`），后置升级为半角 `.`
    private var pendingRetroactiveDot = false
    /// 单调时钟（秒），默认取 `KeyboardTrace.now`；单测可替换以验证耗时统计
    var now: () -> TimeInterval = { KeyboardTrace.now }
    /// 过一会儿再做；单测可替换
    var schedule: HostEraser.Schedule = { DispatchQueue.main.asyncAfter(deadline: .now() + $0, execute: $1) }
    private var latencyStats = KeyboardTrace.KeystrokeLatencyStats()
    /// 最近一次触发异步 AI 重排的按键完成时刻；AI 结果返回或输入结束时清空
    private var aiRequestedAt: TimeInterval?

    /// 手指正按在某个候选上。这时到达的 AI 结果先压着，松手后再刷新，免得候选在手指下面换掉
    var isTouchingCandidate = false {
        didSet {
            applyPendingAIRefreshIfPossible()
            applyPendingIdleRefreshIfPossible()
        }
    }

    /// 手指正按在某个空闲态下一词联想项上
    var isTouchingIdlePrediction: Bool { idlePressGeneration != nil }

    /// 候选网格展开着：用户在浏览候选，AI 结果同样先压着，收起后再刷新
    var isGridExpanded = false {
        didSet { applyPendingAIRefreshIfPossible() }
    }

    init(makeEngine: @escaping (LexiconSource?) -> IMEEngine,
         currentLexicon: @escaping () -> LexiconSource?,
         currentTrigramLM: @escaping () -> URL? = { nil }) {
        self.makeEngine = makeEngine
        self.currentLexicon = currentLexicon
        self.currentTrigramLM = currentTrigramLM
    }

    /// 测试用：引擎和词库无关
    convenience init(makeEngine: @escaping () -> IMEEngine) {
        self.init(makeEngine: { _ in makeEngine() }, currentLexicon: { nil })
    }

    // MARK: - 状态

    var isChineseMode: Bool {
        if let engine { return !engine.isEnglishMode }
        return wantsChinese
    }

    /// 当前按键区是否应当展示九宫格（T9 拼音）：
    /// 仅当用户选择了九宫格布局且处于中文模式时启用；切到英文或进入网址/邮箱/密码框时自动回退 26 键全键盘。
    var isT9ModeActive: Bool {
        settings.keyboardLayout == .nineKey && isChineseMode
    }

    var isComposing: Bool { engine?.isComposing ?? false }

    private var wantsChinese: Bool { !forcedEnglish && prefersChinese }

    /// 拿到引擎，没有就现建。键盘在首帧画完以后调用一次；在那之前就按了字母也会走到这里
    @discardableResult
    func ensureEngine() -> IMEEngine {
        if let engine { return engine }
        let lexicon = currentLexicon()
        let trigramLM = currentTrigramLM()
        let created = makeEngine(lexicon)
        engine = created
        // 下载的词库打不开时已经换成了包里的，再问一次才知道真正用的是哪份
        engineLexicon = currentLexicon()
        engineTrigramLM = trigramLM
        created.apply(settings)
        created.onAsyncUpdate = { [weak self] in self?.asyncUpdateArrived() }
        if created.isEnglishMode == wantsChinese {
            _ = created.handle(.toggleChineseEnglish)
        }
        onEngineCreated?(created)
        return created
    }

    func apply(_ newSettings: IMESettings) {
        // 换了布局或拼音方案，同样的按键就不是一回事了
        let keysChanged = settings.keyboardLayout != newSettings.keyboardLayout
            || settings.activeShuangpinScheme != newSettings.activeShuangpinScheme
        settings = newSettings
        if keysChanged {
            if isComposing { resetComposition() }
            deletions.dropPinyin()
        }
        engine?.apply(newSettings)
    }

    /// 键盘重新出现：
    /// - 词库变了（App 刚下完完整词库，或换了版本）：丢掉旧引擎，下次用到时按新词库重建。
    ///   旧引擎释放时会先把个人词库写完，新引擎读到的是最新的；
    /// - 否则个人词库若被别的键盘进程改过就重新读入，要在用户能上屏之前做，
    ///   不然这个引擎下次写盘会把那边学到的词盖掉。
    /// 引擎还没建时不用管（新建的引擎本来就用最新的词库和个人词库）
    func keyboardWillAppear() {
        guard let engine else { return }
        if currentLexicon() != engineLexicon || currentTrigramLM() != engineTrigramLM {
            dropEngine()
            return
        }
        if engine.reloadUserDictionaryIfChanged() {
            lastIdlePredictionKey = nil
        }
    }

    private func dropEngine() {
        resetComposition()
        guard let old = engine else { return }
        engine = nil
        engineLexicon = nil
        engineTrigramLM = nil
        onEngineDropped?()
        EngineFactory.disposeAsync(old)
    }

    /// 供控制器 `deinit` 取出底层引擎交由后台队列析构，避免主线程等待个人词库落盘或工作线程退出
    func takeEngineForAsyncDispose() -> IMEEngine? {
        guard let old = engine else { return nil }
        onChange = nil
        onEngineCreated = nil
        onEngineDropped = nil
        engine = nil
        engineLexicon = nil
        engineTrigramLM = nil
        return old
    }

    // MARK: - 输入框变化

    /// 当前未完成组合的快照；空闲时返回 nil
    func compositionSnapshot() -> String? {
        guard let engine, engine.isComposing else { return nil }
        return engine.compositionSnapshot()
    }

    /// 换了一个输入框（或键盘重新出现）：清掉输入，按输入框类型决定中英文；
    /// 若同一输入框有暂存的未完成组合快照且不强制英文，则恢复该组合继续选字
    func beginField(_ traits: FieldTraits, restoring snapshot: String? = nil) {
        resetComposition()
        deletions.removeAll()
        offersUndo = false
        eraser.reset()
        returnKeySends = traits.returnKeyType != .default
        context.invalidate()
        hostCursor = HostCursorTracker()
        idlePredictions = []
        lastIdlePredictionKey = nil
        activeIdlePredictionLimit = nil
        pendingIdleRefresh = false
        idlePredictionGeneration &+= 1
        pendingRetroactiveDot = false
        forcedEnglish = traits.startsInEnglish
        if let snapshot, !snapshot.isEmpty, !forcedEnglish {
            prefersChinese = true
            let engine = ensureEngine()
            // 先换成当前输入框的上文再恢复：快照不带上文，恢复后的候选按这个输入框的上文重排
            context.refresh(from: output?.documentContextBeforeInput)
            engine.setContext(context.text ?? "")
            if case .update(let restoredView) = engine.restoreComposition(snapshot) {
                setView(restoredView)
                return
            }
        }
        guard let engine else {
            onChange?()
            return
        }
        if engine.isEnglishMode == wantsChinese {
            apply(engine.handle(.toggleChineseEnglish))
        } else {
            onChange?()
        }
    }

    /// 宿主那边的文字或光标变了：本地上文作废，下次开始输入时重读
    func hostTextDidChange() {
        let correction = hostCursor.hostDidChange(at: now(), read: readHostCursorContext)
        if correction != 0 { output?.adjustTextPosition(byCharacterOffset: correction) }
        eraser.hostDidChange()
        context.invalidate()
        lastIdlePredictionKey = nil
        idlePredictionGeneration &+= 1
        pendingRetroactiveDot = false
    }

    /// 放弃当前输入（键盘收起、换输入框）
    func resetComposition() {
        pendingAIRefresh = false
        aiRequestedAt = nil
        lastKeyRequestedAI = false
        if let engine, engine.isComposing { engine.reset() }
        setView(.idle)
    }

    /// 取出并清空本次键盘显示周期的匿名聚合按键与 AI 耗时报告（供 `viewWillDisappear` 写日志与诊断快照）
    func takeLatencyReport() -> (summary: String?, stats: KeyboardTrace.KeystrokeLatencyStats) {
        aiRequestedAt = nil
        let snapshot = latencyStats
        let summary = snapshot.summary()
        latencyStats.reset()
        return (summary, snapshot)
    }

    /// 取出并清空本次键盘显示周期的匿名聚合按键与 AI 耗时摘要（供 `viewWillDisappear` 写入 `KeyboardTrace`）
    func takeLatencySummary() -> String? {
        takeLatencyReport().summary
    }

    // MARK: - 按键

    /// 九宫格数字键（`'2'...'9'`）或输入中分词键（`'\''`），可选附带手指边缘落点邻键提示
    func typeT9Key(_ char: Character, altDigit: Character? = nil, altPenalty: Float = 0) {
        guard isChineseMode else {
            insert(String(char))
            return
        }
        let engine = ensureEngine()
        deletions.dropPinyin()
        if !engine.isComposing { prepareContext(for: engine) }
        let start = now()
        let result: IMEResult
        if let altDigit, char != "'" {
            result = engine.handleT9KeyWithTouch(char, altDigit: altDigit, altPenalty: altPenalty)
        } else {
            result = engine.handle(.character(char))
        }
        let end = now()
        if case .passThrough = result {
            // 未进入解码
        } else {
            latencyStats.recordDecode(ms: (end - start) * 1000.0)
            aiRequestedAt = engine.aiPending ? end : nil
            lastKeyRequestedAI = engine.aiPending
        }
        apply(result) {
            if char != "'" { insert(String(char)) }
        }
    }

    /// 九宫格音节筛选栏点选音节（锁定 / 再次点选解锁）
    func selectT9Syllable(_ option: IMET9Syllable) {
        guard let engine, engine.isComposing else { return }
        deletions.dropPinyin()
        let result = engine.selectT9Syllable(option.syllable, start: option.start, end: option.end)
        aiRequestedAt = engine.aiPending ? now() : nil
        lastKeyRequestedAI = engine.aiPending
        apply(result)
    }

    /// 九宫格「重输」键：一键清空当前未上屏组合
    func clearComposition() {
        guard isComposing else { return }
        deletions.dropPinyin()
        resetComposition()
    }

    /// 开始触摸空闲态下一词联想项：锁定当前代次并暂存期间到达的异步重排
    func beginIdlePredictionTouch() {
        idlePressGeneration = idlePredictionGeneration
    }

    /// 结束触摸空闲态下一词联想项：解除锁定并补刷期间到达的异步重排
    func endIdlePredictionTouch() {
        idlePressGeneration = nil
        applyPendingIdleRefreshIfPossible()
    }

    /// 作废空闲下一词缓存并立即在可见且未触摸时触发重刷（本地模型冷加载完成、卸载、切路线后调用）
    func invalidateIdlePredictions() {
        lastIdlePredictionKey = nil
        refreshIdlePredictionsAfterAI()
    }

    /// 空闲态点选折叠屏左侧面板或竖屏下一词条的联想词：直接上屏并继续联动下一词联想
    func commitIdlePrediction(_ word: String) {
        guard !word.isEmpty else { return }
        if let pressed = idlePressGeneration, pressed != idlePredictionGeneration {
            return
        }
        pendingRetroactiveDot = false
        pendingIdleRefresh = false
        insert(word)
        idlePredictionGeneration &+= 1
        refreshIdlePredictions(limit: activeIdlePredictionLimit ?? 24)
        onChange?()
    }

    /// 告知控制器当前空闲下一词联想条未展示（避免异步通知到达时做无谓刷新）
    func deactivateIdlePredictions() {
        activeIdlePredictionLimit = nil
        pendingIdleRefresh = false
        idlePredictionGeneration &+= 1
    }

    /// 结合当前光标前上文刷新空闲态下一词联想列表（仅在空闲下一词展示区可见时按需调用，不增加普通直板机开销）
    func refreshIdlePredictions(limit: Int = 24, force: Bool = false) {
        activeIdlePredictionLimit = limit
        // 光标正停在左边一格，马上移回来，那时会再刷新
        guard !eraser.isLooking else { return }
        guard let engine else {
            if idlePredictions.isEmpty {
                idlePredictions = Self.defaultStarterWords(limit: limit)
            }
            return
        }
        if !context.isFresh {
            context.refresh(from: output?.documentContextBeforeInput)
        }
        let ctxText = context.text ?? ""
        let key = "\(ctxText)|\(limit)"
        if !force, key == lastIdlePredictionKey, !idlePredictions.isEmpty {
            return
        }
        lastIdlePredictionKey = key
        engine.setContext(ctxText)
        let predicted = engine.predictNextWords(limit: limit)
        idlePredictions = predicted.isEmpty ? Self.defaultStarterWords(limit: limit) : predicted
    }

    private static func defaultStarterWords(limit: Int) -> [String] {
        let words = [
            "我", "你", "是", "好", "有",
            "可以", "在", "哈哈", "不", "没",
            "现在", "今天", "明天", "我们", "这个",
            "怎么", "什么", "觉得", "好的", "谢谢",
            "已经", "就是", "一下", "还是",
        ]
        return Array(words.prefix(max(0, limit)))
    }

    /// 字母。大小写已由界面按上档键处理好
    func typeLetter(_ letter: Character) {
        guard isChineseMode else {
            insert(String(letter))
            return
        }
        let engine = ensureEngine()
        deletions.dropPinyin()
        if !engine.isComposing { prepareContext(for: engine) }
        let start = now()
        let result = engine.handle(.character(letter))
        let end = now()
        if case .passThrough = result {
            // 未进入中文解码，不计入解码耗时
        } else {
            latencyStats.recordDecode(ms: (end - start) * 1000.0)
            aiRequestedAt = engine.aiPending ? end : nil
            lastKeyRequestedAI = engine.aiPending
        }
        apply(result) { insert(String(letter)) }
    }

    /// 数字或标点（ASCII）。中文模式按光标前上文智能判定全/半角标点
    func typeSymbol(_ ascii: String) {
        let chinese = isChineseMode
        if chinese, PunctuationMap.usesContext(for: ascii), !context.isFresh {
            // 在提交当前组合前先同步宿主上文，避免 insertText 后同帧读 documentContextBeforeInput 出现宿主延迟
            context.refresh(from: output?.documentContextBeforeInput)
        }
        if let engine, engine.isComposing {
            apply(engine.commitFullSentence())
        }
        let contextBefore = context.text
        let out = PunctuationMap.output(for: ascii, chineseMode: chinese, contextBefore: contextBefore)
        let armRetroactiveDot = chinese
            && ascii == "."
            && out == "。"
            && PunctuationMap.canRetroactivelyConvertDot(contextBefore: contextBefore)
        insert(out)
        pendingRetroactiveDot = armRetroactiveDot
    }

    /// 原样上屏的字符（中英文模式都不经全角转换，如 x 上划输入半角小数点 `.`）
    func typeLiteral(_ text: String) {
        if let engine, engine.isComposing {
            apply(engine.commitFullSentence())
        }
        insert(text)
    }

    /// 语音识别结果上屏（不触发上一句句号 `。` 的半角回溯升级）
    func commitVoiceTranscript(_ text: String) {
        if let engine, engine.isComposing {
            apply(engine.commitFullSentence())
        }
        pendingRetroactiveDot = false
        insert(text)
    }

    func space() {
        let wasComposing = engine?.isComposing ?? false
        let outcome: KeyboardTrace.KeystrokeLatencyStats.SpaceAIOutcome
        if view.visibleCandidates.first?.isModelBoosted == true {
            outcome = .applied
        } else if engine?.aiPending == true {
            outcome = .pending
        } else if pendingAIRefresh {
            outcome = .held
        } else if lastKeyRequestedAI {
            outcome = .notApplied
        } else {
            outcome = .notRequested
        }
        send(.space) { insert(" ") }
        if wasComposing, engine?.isComposing != true {
            latencyStats.recordSpaceCommit(outcome)
        }
    }

    func returnKey() {
        send(.enter) { insert("\n") }
    }

    /// 空格触控板左右移动光标：
    /// - 正在拼音组合时按音节左右移动拼音光标（方便滑动定位要改写的音节），到达首尾边界后立即停止，避免无意义的重复解码与触感抖动；
    /// - 空闲时按完整的字移动宿主输入框光标（不停在表情中间），并作废本地上文缓存以便下次输入重新读取新光标处的上文。
    /// 返回本次调用是否实际产生了光标移动。
    @discardableResult
    func moveCursor(byCharacterOffset offset: Int) -> Bool {
        guard offset != 0 else { return false }
        if let engine, engine.isComposing {
            deletions.dropPinyin()
            let key: IMEKey = offset < 0 ? .cursorLeft : .cursorRight
            var moved = false
            for _ in 0..<abs(offset) {
                if offset < 0,
                   view.cursorBytePos == 0,
                   view.editedByteRange == nil,
                   view.activeSyllableIndex == 0 || view.syllableSpans.isEmpty {
                    break
                }
                let rightEnd = view.syllableSpans.last?.end ?? view.preeditText.utf8.count
                if offset > 0,
                   view.activeSyllableIndex == nil,
                   view.editedByteRange == nil,
                   view.cursorBytePos >= rightEnd {
                    break
                }
                let before = (view.activeSyllableIndex, view.cursorBytePos, view.editedByteRange)
                apply(engine.handle(key))
                let after = (view.activeSyllableIndex, view.cursorBytePos, view.editedByteRange)
                if after == before {
                    break
                }
                moved = true
            }
            return moved
        }
        forgetDeletions()
        let hostOffset = hostCursor.move(steps: offset, at: now(), read: readHostCursorContext)
        guard hostOffset != 0 else { return false }
        output?.adjustTextPosition(byCharacterOffset: hostOffset)
        context.invalidate()
        pendingRetroactiveDot = false
        return true
    }

    func toggleLanguage() {
        pendingRetroactiveDot = false
        deletions.dropPinyin()
        let engine = ensureEngine()
        let wasEnglish = engine.isEnglishMode
        apply(engine.handle(.toggleChineseEnglish))
        // 强制英文的输入框里临时切换，不改变用户平时的选择。引擎没切过去（还没有中文词库时只能打英文）也不改：
        // 否则词库下完、换了引擎之后会从英文开始
        if !forcedEnglish, engine.isEnglishMode != wasEnglish { prefersChinese = !engine.isEnglishMode }
    }

    /// 点选候选，index 是 pager.candidates 里的下标（不一定等于引擎的全局下标，见 CandidatePager）
    func selectCandidate(at index: Int) {
        guard let engine, engine.isComposing, let globalIndex = pager.engineIndex(at: index) else { return }
        deletions.dropPinyin()
        apply(engine.selectCandidate(at: globalIndex))
    }

    func tapSyllable(at index: Int) {
        guard let engine, engine.isComposing else { return }
        deletions.dropPinyin()
        let result = engine.tapSyllable(at: index)
        aiRequestedAt = engine.aiPending ? now() : nil
        lastKeyRequestedAI = engine.aiPending
        apply(result)
    }

    /// 往后再取一批候选（一页的量），接在列表后面。不翻引擎的页。取到能显示的新候选返回 true
    @discardableResult
    func loadMoreCandidates() -> Bool {
        guard let engine, engine.isComposing else { return false }
        let shownBefore = pager.candidates.count
        // 一批全是显示不出来的生僻字时接着取下一批，免得列表停在那里滚不动
        var attempts = 0
        while pager.hasMore && pager.candidates.count == shownBefore && attempts < 8 {
            attempts += 1
            let offset = pager.fetchedCount
            let more = engine.candidates(from: offset, count: max(1, pager.pageSize))
            pager.append(more, at: offset)
            guard pager.fetchedCount > offset else { break }
        }
        guard pager.candidates.count > shownBefore else { return false }
        onChange?()
        return true
    }

    // MARK: - 删除键
    //
    // 按下时删一个字。手指不抬：
    // - 按住：过一会儿开始连删，越按越快；
    // - 左滑：每滑一小段多删一个字，往回滑一个一个放回来；
    // - 上滑再松开：清空；下滑再松开：撤销最近一次删除。
    // 按下时在打拼音的，滑动和清空只动拼音；按住的把拼音删完要停一下，才接着删前面的文字。

    private enum DeleteScope {
        case pinyin, text
    }

    /// 上滑一次最多清掉光标前这么多字
    static let maxClear = 1000
    /// 按住或滑动删掉这么多字以上，才在工具条上给「撤销删除」
    static let minUndoOffer = 10
    /// 按着删除键把拼音删完以后，停这么久再往前删文字
    static let pauseAfterPinyin: TimeInterval = 0.45

    /// 可以撤销的删除，工具条上显示用
    enum UndoOffer: Equatable {
        case clearedPinyin
        case clearedText
        case deleted(Int)
    }

    /// 键盘为了看前面还有什么字，暂时移开了光标
    var isLookingBack: Bool { eraser.isLooking }

    /// 按下删除键
    func backspace() {
        deletions.begin()
        firstTextTick = nil
        isClearing = false
        offersUndo = false
        if isComposing {
            deleteScope = .pinyin
            deletePinyin()
        } else {
            deleteScope = .text
            send(.backspace) {
                pendingRetroactiveDot = false
                hostCursor.invalidate()
                context.didDeleteBackward()
                eraser.press()
            }
        }
    }

    /// 按住删除键，每隔一小段时间来一次；tick 是第几次，从 0 数起
    func repeatBackspace(tick: Int) {
        guard let scope = deleteScope else { return }
        if scope == .pinyin {
            if isComposing {
                deletions.become(.hold)
                deletePinyin()
                return
            }
            guard now() - pinyinEndedAt >= Self.pauseAfterPinyin else { return }
            deleteScope = .text
        }
        // 正等着宿主：这一下不攒着，免得它缓过来以后一口气删掉很多
        guard !isHoldStale, !eraser.isLooking else { return }
        deletions.become(.hold)
        let first = firstTextTick ?? tick
        firstTextTick = first
        eraser.erase(tick - first < 12 ? 1 : (tick - first < 24 ? 2 : 3), reach: .pastStart)
        hostWasEdited()
    }

    /// 按下时没在打拼音，按着的时候却打起来了（另一只手、外接键盘）：不能再动前面的文字
    private var isHoldStale: Bool { deleteScope == .text && isComposing }

    /// 按着删除键左右滑：count 为正再删几个字，为负放回这次删掉的几个。没有可删、可放回的返回 false
    func slideDelete(by count: Int) -> Bool {
        guard let scope = deleteScope, count != 0, !isHoldStale else { return false }
        if scope == .pinyin {
            var changed = false
            for _ in 0..<abs(count) {
                if count > 0 {
                    guard isComposing else { break }
                    deletions.become(.slide)
                    deletePinyin()
                } else {
                    guard let snapshot = deletions.takeSnapshot(), restorePinyin(snapshot) else { break }
                }
                changed = true
            }
            return changed
        }
        if count > 0 {
            guard !eraser.isAtStart else { return false }
            deletions.become(.slide)
            eraser.erase(count, reach: .unseen)
        } else {
            guard eraser.hasBacklog || deletions.hasOwnEntry else { return false }
            eraser.putBack(-count)
        }
        hostWasEdited()
        return true
    }

    /// 上滑松开时有没有可清空的
    var canClear: Bool { deleteScope == .pinyin ? isComposing : !isHoldStale && eraser.mayHaveText }

    /// 清空：在打拼音就清掉拼音，不然清掉光标前的文字，光标后的不动
    func clearBackward() {
        guard let scope = deleteScope, canClear else { return }
        deletions.become(.clear)
        if scope == .pinyin {
            if let snapshot = compositionSnapshot() { deletions.add(snapshot: snapshot) }
            resetComposition()
        } else {
            isClearing = true
            eraser.erase(Self.maxClear, reach: .seen)
            hostWasEdited()
        }
    }

    /// 现在撤销的话，放回哪几条
    private var undoable: [DeletionHistory.Entry] {
        guard deleteScope == nil else { return deletions.undoable(onlyPinyin: isComposing || deleteScope == .pinyin) }
        // 没有按着删除键（旁白的「撤销删除」）：就是最近那一次
        let last = deletions.lastOperation
        return isComposing ? Array(last.prefix(while: \.isPinyin)) : last
    }

    /// 下滑松开时有没有可撤销的
    var canUndoDeletion: Bool { canPutBack(undoable) }

    /// 按着删除键下滑，或者旁白的「撤销删除」：撤销最近一次删除
    func undoDeletion() {
        putBack(undoable)
    }

    /// 删除键抬起
    func endBackspace() {
        guard deleteScope != nil else { return }
        deleteScope = nil
        // 清空是松开时才开始的，要接着清完；滑动和按住的到此为止
        if !isClearing { eraser.dropBacklog() }
        deletions.end()
        let operation = deletions.lastOperation
        let isWorthOffering = isClearing || deletions.hasOwnEntry && operation.contains {
            $0.action == .clear || ($0.action != .tap && $0.count >= Self.minUndoOffer)
        }
        guard isWorthOffering != offersUndo else { return }
        offersUndo = isWorthOffering
        onChange?()
    }

    /// 刚删掉了不少，工具条上给「撤销删除」
    var undoOffer: UndoOffer? {
        guard offersUndo, !isComposing else { return nil }
        let operation = deletions.lastOperation
        guard canPutBack(operation) else { return nil }
        guard let text = operation.first(where: { !$0.isPinyin }) else { return .clearedPinyin }
        return text.action == .clear ? .clearedText : .deleted(text.count)
    }

    /// 点了工具条上的「撤销删除」
    func acceptUndoOffer() {
        guard undoOffer != nil else { return }
        putBack(deletions.lastOperation)
    }

    /// 以前删掉的不能再放回来了：键盘写了别的字、移了光标、换了输入框或者收起了
    func forgetDeletions() {
        eraser.forget()
        deletions.removeAll()
        guard offersUndo else { return }
        offersUndo = false
        // 英文字母和标点上屏后不会刷新界面：等这个字写进去再刷新一次，把按钮收掉
        schedule(0) { [weak self] in self?.onChange?() }
    }

    private func makeEraser() -> HostEraser {
        let eraser = HostEraser(output: { [weak self] in self?.output },
                                now: { [weak self] in self?.now() ?? 0 },
                                schedule: { [weak self] in self?.schedule($0, $1) })
        eraser.onErase = { [weak self] in self?.deletions.add(text: $0) }
        eraser.nextPiece = { [weak self] in
            guard let self else { return nil }
            return self.deletions.takeText(joiningNewlines: self.returnKeySends)
        }
        eraser.onMismatch = { [weak self] in
            self?.deletions.dropText()
            self?.context.invalidate()
        }
        eraser.onRestoreFailed = { [weak self] in self?.onNotice?("内容已变化，无法撤销") }
        eraser.onSettle = { [weak self] in
            self?.context.invalidate()
            self?.onChange?()
        }
        return eraser
    }

    private func deletePinyin() {
        if let snapshot = compositionSnapshot() { deletions.add(snapshot: snapshot) }
        send(.backspace) {}
        if !isComposing { pinyinEndedAt = now() }
    }

    private func restorePinyin(_ snapshot: String) -> Bool {
        let engine = ensureEngine()
        if !engine.isComposing { prepareContext(for: engine) }
        guard case .update(let restored) = engine.restoreComposition(snapshot) else { return false }
        aiRequestedAt = engine.aiPending ? now() : nil
        lastKeyRequestedAI = engine.aiPending
        setView(restored)
        return true
    }

    /// entries 近的在前，也就是文字靠左的在前
    private func text(of entries: [DeletionHistory.Entry]) -> String {
        entries.map { entry in
            if case .text(let text) = entry.content { return text }
            return ""
        }.joined()
    }

    private func canPutBack(_ entries: [DeletionHistory.Entry]) -> Bool {
        guard !entries.isEmpty else { return false }
        let text = text(of: entries)
        // 有选中的文字时不放：写进去会把选中的换掉
        return text.isEmpty || output?.selectedText?.isEmpty != false && !(returnKeySends && text.allSatisfy(\.isNewline))
    }

    private func putBack(_ entries: [DeletionHistory.Entry]) {
        guard canPutBack(entries) else { return }
        let text = text(of: entries)
        // 几条都是拼音时，最早那条的第一份最完整
        var snapshot: String?
        for case .pinyin(let snapshots) in entries.map(\.content) { snapshot = snapshots.first }
        deletions.removeLast(entries.count)
        offersUndo = false
        if !text.isEmpty {
            eraser.restore(text)
            hostWasEdited()
        }
        if let snapshot, !restorePinyin(snapshot) { onChange?() }
    }

    /// 删除键改了输入框里的文字
    private func hostWasEdited() {
        pendingRetroactiveDot = false
        hostCursor.invalidate()
        context.invalidate()
        onChange?()
    }

    // MARK: - AI

    /// AI 结果到了：重排候选（引擎返回的总是第 0 页，往后加载过的候选一并丢掉）
    func refreshAfterAI() {
        pendingAIRefresh = false
        guard let engine, engine.isComposing else { return }
        setView(engine.refreshAfterAI(), isNewBatch: false)
    }

    /// 手指按在字母键上（true）时，正在算的 AI 结果等字母打出来就作废了，先停下省电；没打出字母（false）就接着算
    func holdAI(_ held: Bool) {
        engine?.holdAI(held)
    }

    /// 宿主那边（如本地模型刚加载好）要求按 AI 重排：用户正在看候选列表时先压着，松手或收起后再刷新，
    /// 不在手指底下换掉候选；空闲态且下一词条可见时也借机触发一次端侧模型异步下一词重排
    func requestAIRefresh() {
        if engine?.isComposing == true {
            scheduleAIRefresh()
        } else {
            refreshIdlePredictionsAfterAI()
        }
    }

    /// 用户正在看候选列表：手指按着候选、往后加载过候选，或者展开了网格
    private var holdsAIRefresh: Bool {
        isTouchingCandidate || isGridExpanded || pager.hasLoadedMore
    }

    /// 用户正在触摸候选或空闲联想词：暂存空闲下一词刷新，手势结束后补刷
    private var holdsIdleRefresh: Bool {
        isTouchingCandidate || isTouchingIdlePrediction
    }

    private func asyncUpdateArrived() {
        if let requestedAt = aiRequestedAt {
            aiRequestedAt = nil
            if engine?.isComposing == true {
                latencyStats.recordAIWait(ms: (now() - requestedAt) * 1000.0)
            }
        }
        if engine?.isComposing == true {
            scheduleAIRefresh()
        } else {
            refreshIdlePredictionsAfterAI()
        }
    }

    private func refreshIdlePredictionsAfterAI() {
        guard engine?.isComposing != true,
              let limit = activeIdlePredictionLimit else { return }
        if holdsIdleRefresh {
            pendingIdleRefresh = true
            return
        }
        pendingIdleRefresh = false
        let before = idlePredictions
        refreshIdlePredictions(limit: limit, force: true)
        if idlePredictions != before {
            onChange?()
        }
    }

    private func applyPendingIdleRefreshIfPossible() {
        guard pendingIdleRefresh, !holdsIdleRefresh else { return }
        refreshIdlePredictionsAfterAI()
    }

    private func scheduleAIRefresh() {
        guard engine?.isComposing == true else { return }
        if holdsAIRefresh {
            pendingAIRefresh = true
        } else {
            refreshAfterAI()
        }
    }

    private func applyPendingAIRefreshIfPossible() {
        guard pendingAIRefresh, !holdsAIRefresh else { return }
        refreshAfterAI()
    }

    // MARK: - 内部

    private func send(_ key: IMEKey, passThrough: () -> Void) {
        if key != .backspace { deletions.dropPinyin() }
        guard let engine, isChineseMode || engine.isComposing else {
            passThrough()
            onChange?()
            return
        }
        let measureDecode = (key == .backspace && engine.isComposing)
        let start = measureDecode ? now() : 0
        let result = engine.handle(key)
        if measureDecode {
            let end = now()
            if case .passThrough = result {
                // 未走引擎解码，不计入解码耗时
            } else {
                latencyStats.recordDecode(ms: (end - start) * 1000.0)
                aiRequestedAt = engine.aiPending ? end : nil
                lastKeyRequestedAI = engine.aiPending
            }
        } else if !engine.isComposing {
            aiRequestedAt = nil
            lastKeyRequestedAI = false
        }
        apply(result, passThrough: passThrough)
    }

    private func readHostCursorContext() -> HostCursorTracker.Context {
        HostCursorTracker.Context(before: output?.documentContextBeforeInput,
                                  after: output?.documentContextAfterInput)
    }

    private func prepareContext(for engine: IMEEngine) {
        hostCursor.invalidate()
        idlePredictionGeneration &+= 1
        lastKeyRequestedAI = false
        if !context.isFresh {
            // 刚清空就接着打字：删除键的事还没做完，光标可能正停在左边一格
            context.refresh(from: eraser.isLooking ? eraser.expectedText : output?.documentContextBeforeInput)
        }
        // 刚问过宿主：给 nil（空输入框通常如此）就是没有上文。传 nil 会让引擎沿用之前输入框里的上屏历史
        engine.setContext(context.text ?? "")
    }

    private func apply(_ result: IMEResult, passThrough: () -> Void = {}) {
        switch result {
        case .update(let newView):
            setView(newView)
        case .commit(let text, let newView):
            insert(text)
            setView(newView)
        case .passThrough:
            passThrough()
            onChange?()
        }
    }

    private func setView(_ newView: IMEView, isNewBatch: Bool = true) {
        if isNewBatch { candidateBatch &+= 1 }
        view = newView
        pager.apply(newView)
        if engine?.isComposing != true {
            aiRequestedAt = nil
            lastKeyRequestedAI = false
        }
        if pendingAIRefresh {
            if engine?.isComposing != true {
                // 输入已经结束，压着的结果没用了
                pendingAIRefresh = false
            } else if !holdsAIRefresh, let engine {
                // 新视图回到了第一页、用户也不在看列表了：把压着的 AI 结果补上
                pendingAIRefresh = false
                let refreshed = engine.refreshAfterAI()
                view = refreshed
                pager.apply(refreshed)
            }
        }
        onChange?()
    }

    private func insert(_ text: String) {
        guard !text.isEmpty else { return }
        forgetDeletions()
        hostCursor.invalidate()
        if pendingRetroactiveDot {
            pendingRetroactiveDot = false
            if context.text?.last == "。", PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: text) {
                output?.deleteBackward()
                context.didDeleteBackward()
                output?.insertText(".")
                context.didInsert(".")
            }
        }
        output?.insertText(text)
        context.didInsert(text)
    }
}
