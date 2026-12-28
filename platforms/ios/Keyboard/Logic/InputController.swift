import Foundation

/// 键盘的按键规则，不含界面。界面把按键转成这里的方法调用，再按 onChange 重画。
///
/// 规则：
/// - 中文模式下字母交给引擎；.commit 用 insertText 上屏；.passThrough 时按键做它本来的事
///   （空格插空格，回车插换行，退格删一个字）。
/// - 输入中途按标点或数字：先 commitFullSentence 上屏整句，再插入标点或数字。引擎不处理标点。
/// - 一段输入开始时把上文（最多 64 字）交给 engine.setContext；之后本地维护，不每次按键都去问宿主。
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
    private(set) var engine: IMEEngine?
    /// 建当前引擎时用的词库。键盘重新出现时词库变了（App 刚下完完整词库）就换引擎
    private(set) var engineLexicon: LexiconSource?
    /// 写入宿主的出口。键盘里是 ProxyTextOutput，测试里是记录型假实现
    var output: TextOutput?

    private(set) var view = IMEView.idle
    private(set) var pager = CandidatePager()
    private(set) var context = ContextTracker()
    /// 折叠屏展开态九宫格空闲时左侧多行候选面板展示的上下文联想 / 高频起手词
    private(set) var idlePredictions: [String] = []
    private var lastIdlePredictionKey: String?

    /// 状态变了（视图、模式），界面据此重画
    var onChange: (() -> Void)?

    /// 原样输入模式（「添加词条」录入面板的**编码**栏用）：字母 / 数字 / 标点直接写进 `output`，
    /// 不进中文解码，也不产生候选。编码是纯 ASCII（如 `github`、`shurufa`），走拼音解码只会
    /// 变成汉字，没法当编码用。
    var insertsRawText = false
    /// 引擎建好时通知外面（接 AI 选词）
    var onEngineCreated: ((IMEEngine) -> Void)?
    /// 旧引擎丢掉了（词库换了），外面据此把 AI 从它身上摘下来；新引擎建好时还会有 onEngineCreated
    var onEngineDropped: (() -> Void)?

    private var settings = IMESettings()
    private var replacements: [String: [String]] = [:]

    func setSystemReplacements(_ entries: [SystemReplacement]) {
        let next = Dictionary(grouping: entries, by: \.shortcut).mapValues { $0.map(\.text) }
        guard next != replacements else { return }
        replacements = next
        if isComposing { requestAIRefresh() }
    }

    private func updatePager(_ view: IMEView) {
        let matches = settings.systemTextReplacementEnabled && !insertsRawText
            ? replacements[view.rawInput ?? ""] ?? [] : []
        pager.apply(view, replacements: matches)
        scheduleCloud(view)
    }

    var allowsCloud: () -> Bool = { false }
    private var cloudConfigured = false
    private var cloudTask: Task<Void, Never>?
    private struct CloudInput: Equatable {
        let raw: String
        let pinyin: String
    }
    private var cloudInput: CloudInput?
    private var cloudResult: String?

    func cancelCloud() {
        cloudTask?.cancel()
        cloudTask = nil
        cloudInput = nil
        cloudResult = nil
    }

    private func scheduleCloud(_ snapshot: IMEView) {
        guard cloudConfigured, snapshot.visible, snapshot.activeSyllableIndex == nil,
              snapshot.syllableSpans.count >= 4, !pager.hasReplacement,
              !pager.candidates.isEmpty, !insertsRawText, allowsCloud() else {
            cancelCloud()
            return
        }
        let key = CloudInput(raw: snapshot.rawInput ?? snapshot.preeditText,
                             pinyin: snapshot.syllableSpans.map { $0.pinyin ?? $0.codeKey }.joined(separator: " "))
        // 本地异步刷新只改变候选时，保留在途请求或把已返回的云端结果重新置顶。
        if cloudInput == key {
            if let cloudResult { pager.promoteCloud(cloudResult, raw: key.raw) }
            return
        }
        cancelCloud()
        guard !key.raw.isEmpty else { return }
        cloudInput = key
        cloudTask = Task { @MainActor [weak self] in
            do { try await Task.sleep(for: .milliseconds(150)) } catch { return }
            guard !Task.isCancelled, let settings = self?.settings, settings.cloudRerankEnabled,
                  self?.allowsCloud() == true, self?.cloudInput == key,
                  let candidates = self?.pager.candidates.prefix(10).map(\.text) else { return }
            guard let text = await CloudReranker.rerank(pinyin: key.pinyin, candidates: candidates, settings: settings),
                  !Task.isCancelled, let self, self.allowsCloud(), self.settings.cloudRerankEnabled,
                  self.cloudInput == key else { return }
            self.cloudResult = text
            if self.holdsAIRefresh {
                self.pendingAIRefresh = true
            } else if self.pager.candidates.first?.text != text {
                self.pager.promoteCloud(text, raw: key.raw)
                self.notifyChange()
            }
        }
    }
    /// 用户在普通输入框里选定的中 / 英文
    private var prefersChinese = true
    /// 网址、邮箱、数字等输入框强制从英文开始
    private var forcedEnglish = false
    private var pendingAIRefresh = false
    /// 刚刚在中文句内英文词/时间后先输出了 `。`：若紧接着提交纯小写域名/后缀/小数位（如 `com`、`rs`、`500`），后置升级为半角 `.`
    private var pendingRetroactiveDot = false
    /// 单调时钟（秒），默认取 `KeyboardTrace.now`；单测可替换以验证耗时统计
    var now: () -> TimeInterval = { KeyboardTrace.now }
    private var latencyStats = KeyboardTrace.KeystrokeLatencyStats()
    /// 最近一次触发异步 AI 重排的按键完成时刻；AI 结果返回或输入结束时清空
    private var aiRequestedAt: TimeInterval?
    /// 删除撤销日志：删除键右滑逐步还原、下滑整批撤销都靠它
    private var journal = DeletionJournal()
    /// 成对符号：记录键盘自动补出的右半，用于按闭合键时跨过而非重复插入
    private var pairedStack = PairedPunctuation.Stack()
    /// 批量删除 / 还原期间先压着界面重画，结束后统一刷一次
    private var isBatchingChanges = false
    /// 还原写回文字时不让 insert 把撤销日志清掉
    private var isRestoring = false
    /// 一批删除开头是否已跟宿主对账（读一次代理，之后信本地副本）
    private var deleteSessionSynced = false
    /// 上滑清空时最多从光标处往前删多少字（防止长文本下逐字读代理卡主线程）
    private static let clearLimit = 200

    /// 手指正按在某个候选上。这时到达的 AI 结果先压着，松手后再刷新，免得候选在手指下面换掉
    var isTouchingCandidate = false {
        didSet { applyPendingAIRefreshIfPossible() }
    }

    /// 候选网格展开着：用户在浏览候选，AI 结果同样先压着，收起后再刷新
    var isGridExpanded = false {
        didSet { applyPendingAIRefreshIfPossible() }
    }

    init(makeEngine: @escaping (LexiconSource?) -> IMEEngine, currentLexicon: @escaping () -> LexiconSource?) {
        self.makeEngine = makeEngine
        self.currentLexicon = currentLexicon
    }

    /// 测试用：引擎和词库无关
    convenience init(makeEngine: @escaping () -> IMEEngine) {
        self.init(makeEngine: { _ in makeEngine() }, currentLexicon: { nil })
    }

    /// 状态变了，通知界面重画；批量删除期间先压着，结束后统一刷一次
    private func notifyChange() {
        guard !isBatchingChanges else { return }
        onChange?()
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
        let created = makeEngine(lexicon)
        engine = created
        engineLexicon = lexicon
        created.apply(settings)
        created.onAsyncUpdate = { [weak self] in self?.asyncUpdateArrived() }
        if created.isEnglishMode == wantsChinese {
            _ = created.handle(.toggleChineseEnglish)
        }
        onEngineCreated?(created)
        return created
    }

    func apply(_ newSettings: IMESettings) {
        let layoutChanged = settings.keyboardLayout != newSettings.keyboardLayout
        let cloudChanged = settings.cloudRerankEnabled != newSettings.cloudRerankEnabled
            || settings.cloudBaseURL != newSettings.cloudBaseURL
            || settings.cloudAPIKey != newSettings.cloudAPIKey || settings.cloudModel != newSettings.cloudModel
            || settings.cloudTimeoutMs != newSettings.cloudTimeoutMs
        settings = newSettings
        if cloudChanged {
            cancelCloud()
            cloudConfigured = settings.cloudRerankEnabled && CloudChat(settings) != nil
            if view.visible { updatePager(view) }
        }
        if !newSettings.pairedSymbols { pairedStack.clear() }
        if layoutChanged, isComposing {
            resetComposition()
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
        // 完全访问权限变化后，热启动的 Rust 引擎不能继续持有旧沙盒路径。
        if let rust = engine as? RustEngine, AppGroup.hasSharedContainer,
           let shared = UserDictionary.sharedURL,
           (rust.dictionaryURL == shared) != FileManager.default.isWritableFile(atPath: shared.deletingLastPathComponent().path) {
            dropEngine()
            return
        }
        if currentLexicon() != engineLexicon {
            dropEngine()
            return
        }
        engine.reloadUserDictionaryIfChanged()
    }

    private func dropEngine() {
        resetComposition()
        guard let old = engine else { return }
        engine = nil
        engineLexicon = nil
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
        context.invalidate()
        idlePredictions = []
        lastIdlePredictionKey = nil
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
            notifyChange()
            return
        }
        if engine.isEnglishMode == wantsChinese {
            apply(engine.handle(.toggleChineseEnglish))
        } else {
            notifyChange()
        }
    }

    /// 宿主那边的文字或光标变了：本地上文作废，下次开始输入时重读
    func hostTextDidChange() {
        context.invalidate()
        lastIdlePredictionKey = nil
        pendingRetroactiveDot = false
        // 宿主文字变了，旧的删除记录已对不上，撤销链作废
        journal.removeAll()
        deleteSessionSynced = false
    }

    /// 清空个人记忆词库（系统词库不受影响）
    func clearUserMemory() {
        guard let engine else { return }
        aiRequestedAt = nil
        setView(engine.clearUserMemory())
    }

    /// 放弃当前输入（键盘收起、换输入框）
    func resetComposition() {
        pendingAIRefresh = false
        aiRequestedAt = nil
        journal.removeAll()
        deleteSessionSynced = false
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

    /// 九宫格数字键（`'2'...'9'`）或输入中分词键（`'\''`）
    func typeT9Key(_ char: Character) {
        cancelCloud()
        guard isChineseMode else {
            insert(String(char))
            return
        }
        let engine = ensureEngine()
        if !engine.isComposing { prepareContext(for: engine) }
        let start = now()
        let result = engine.handle(.character(char))
        let end = now()
        if case .passThrough = result {
            // 未进入解码
        } else {
            latencyStats.recordDecode(ms: (end - start) * 1000.0)
            aiRequestedAt = engine.aiPending ? end : nil
        }
        apply(result) {
            if char != "'" { insert(String(char)) }
        }
    }

    /// 九宫格音节筛选栏点选音节（锁定 / 再次点选解锁）
    func selectT9Syllable(_ option: IMET9Syllable) {
        guard let engine, engine.isComposing else { return }
        let result = engine.selectT9Syllable(option.syllable, start: option.start, end: option.end)
        aiRequestedAt = engine.aiPending ? now() : nil
        apply(result)
    }

    /// 九宫格「重输」键：一键清空当前未上屏组合。
    /// 返回是否真的清了（没在组字时返回 false，供调用方决定是否给反馈）。
    @discardableResult
    func clearComposition() -> Bool {
        guard isComposing else { return false }
        resetComposition()
        return true
    }

    /// 空闲态点选折叠屏左侧面板的联想词或高频起手词：直接上屏并继续联动下一词联想
    func commitIdlePrediction(_ word: String) {
        guard !word.isEmpty else { return }
        pendingRetroactiveDot = false
        insert(word)
        refreshIdlePredictions()
        notifyChange()
    }

    /// 结合当前光标前上文刷新空闲态下一词联想列表（仅在展开态九宫格空闲展示时按需调用，不增加普通直板机开销）
    func refreshIdlePredictions(limit: Int = 24, force: Bool = false) {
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
        cancelCloud()
        if insertsRawText {
            insert(String(letter))
            notifyChange()
            return
        }
        guard isChineseMode else {
            insert(String(letter))
            return
        }
        let engine = ensureEngine()
        if !engine.isComposing { prepareContext(for: engine) }
        let start = now()
        let result = engine.handle(.character(letter))
        let end = now()
        if case .passThrough = result {
            // 未进入中文解码，不计入解码耗时
        } else {
            latencyStats.recordDecode(ms: (end - start) * 1000.0)
            aiRequestedAt = engine.aiPending ? end : nil
        }
        apply(result) { insert(String(letter)) }
    }

    /// 数字或标点（ASCII）。中文模式按光标前上文智能判定全/半角标点
    func typeSymbol(_ ascii: String) {
        if insertsRawText {
            insert(ascii)
            notifyChange()
            return
        }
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

        pendingRetroactiveDot = armRetroactiveDot
        if chinese, canUsePairedPunctuation, ascii.count == 1, let key = ascii.first {
            commitPairedPunctuation(key: key, resolved: out)
            return
        }
        insert(out)
    }

    /// 原样上屏的字符（中英文模式都不经全角转换，如 x 上划输入半角小数点 `.`）；
    /// 单个字面成对标点（符号面板 / T9 标点）在中文成对模式下同样补出右半、包裹选区或跨过
    func typeLiteral(_ text: String) {
        if insertsRawText {
            insert(text)
            notifyChange()
            return
        }
        if let engine, engine.isComposing {
            apply(engine.commitFullSentence())
        }
        if isChineseMode, canUsePairedPunctuation, text.count == 1, let key = text.first {
            commitPairedPunctuation(key: key, resolved: text)
            return
        }
        insert(text)
    }

    private var canUsePairedPunctuation: Bool {
        settings.pairedSymbols && (output?.supportsCaretMovement ?? false)
    }

    /// 成对符号统一落点：补齐右半并居中光标 / 一次替换选区 / 跨过已补出的右半 / 原样上屏
    private func commitPairedPunctuation(key: Character, resolved: String) {
        let selected = output?.selectedText ?? ""
        let after = selected.isEmpty ? output?.documentContextAfterInput : nil
        let action = PairedPunctuation.resolve(
            key: key,
            resolved: resolved,
            selectedText: selected,
            after: after,
            editor: 1,
            enabled: true,
            stack: pairedStack
        )
        switch action {
        case .plain(let text), .wrapSelection(let text):
            // insertText 一次替换选区，光标自然落在右半之后；本地上文同步为「原上文 + 包裹结果」
            insert(text)
        case .autoPair(let text):
            insert(text)
            output?.adjustTextPosition(byCharacterOffset: -1)
            context.didDeleteBackward()
        case .stepOver:
            output?.adjustTextPosition(byCharacterOffset: 1)
            context.didInsert(resolved)
        }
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
        // 原样输入模式（编码栏）里空格没有意义：编码会去掉分隔符，别让用户以为空格算进去了
        if insertsRawText {
            notifyChange()
            return
        }
        if pager.hasReplacement || pager.hasCloudTop { selectCandidate(at: 0); return }
        let wasComposing = engine?.isComposing ?? false
        let aiReady = wasComposing ? (!(engine?.aiPending ?? false) && !pendingAIRefresh) : false
        send(.space) { insert(" ") }
        if wasComposing, engine?.isComposing != true {
            latencyStats.recordSpaceCommit(aiReady: aiReady)
        }
    }

    func returnKey() {
        send(.enter) { insert("\n") }
    }

    /// 外部来源的文字上屏：剪贴板、常用语。原样插入，不做标点全半角转换。
    func commitExternalText(_ text: String) {
        guard !text.isEmpty else { return }
        if let engine, engine.isComposing {
            apply(engine.commitFullSentence())
        }
        pendingRetroactiveDot = false
        insert(text)
    }

    /// 软换行：先把正在组合的拼音落地，再写 `\n`。不走引擎的 `.enter`，
    /// 避免宿主把回车当「发送」时误发消息。
    func insertNewline() {
        if let engine, engine.isComposing {
            apply(engine.commitFullSentence())
        }
        pendingRetroactiveDot = false
        insert("\n")
    }

    /// 把正在组的拼音原样上屏（全选 / 剪切前落地）。当前预编辑是自绘的、不进宿主正文，
    /// 全选要选宿主里的正文，先落地才不会把这段字漏掉。没在组字时返回 false。
    @discardableResult
    func commitCompositionIfNeeded() -> Bool {
        guard let engine, engine.isComposing else { return false }
        apply(engine.commitFullSentence())
        pendingRetroactiveDot = false
        return true
    }

    /// 输入框里当前选中的文字（只读宿主选区）。没选中时为 nil。
    var selectedText: String? { output?.selectedText }

    func backspace() {
        cancelCloud()
        if insertsRawText {
            deleteBackward()
            notifyChange()
            return
        }
        // 读组合快照 / 上文前先对齐状态。当前引擎同步解码，没有在途字母，无需排空队列。
        let before = view.preeditText
        let wasComposing = engine?.isComposing == true
        // 双拼下 `preeditText` 是全拼显示串（一个按键对应好几个字符），从字符差集反推按键必然多算。
        // 删之前拍一份组合快照，右滑恢复时整串交回引擎。
        let snapshot = wasComposing ? engine?.compositionSnapshot() : nil
        send(.backspace) { deleteBackwardRecording() }
        guard wasComposing else { return }
        // 引擎没吃这次退格（走了 passThrough，删的是输入框里的字，已经记过 `.text`）：
        // 再补一条组合快照就会凭空多出一步可还原的量
        guard view.preeditText != before else { return }
        if let snapshot {
            journal.record(.compositionStep(snapshot))
        } else {
            // 引擎没给快照：退回按字符差集记按键，全拼下这条路是对的
            recordRemovedKeys(from: before, to: view.preeditText)
        }
    }

    // MARK: - 删除键滑动（按住不放左右滑 / 上滑 / 下滑）

    /// 删除键按住横向滑动：`steps` 为负是继续删（左滑），为正是还原（右滑）。
    /// 返回是否真的产生了变化（触感只在有变化时给）
    @discardableResult
    func slideDelete(_ steps: Int) -> Bool {
        guard steps != 0 else { return false }
        // 一次滑动可能删好几个字：逐字重画界面会明显卡顿，攒到最后统一画一次
        isBatchingChanges = true
        defer {
            isBatchingChanges = false
            notifyChange()
        }
        if steps < 0 {
            var changed = false
            for _ in 0..<(-steps) {
                if !backspaceOneStep() { break }
                changed = true
            }
            return changed
        }
        return restore(journal.undoCharacters(steps))
    }

    /// 删除键上滑：清空正在输入的拼音组合；输入框里还有内容时从光标处往前一并清空
    @discardableResult
    func clearAll() -> Bool {
        isBatchingChanges = true
        var changed = false
        defer {
            isBatchingChanges = false
            if changed { notifyChange() }
        }
        if let engine, engine.isComposing {
            if let snapshot = engine.compositionSnapshot() {
                journal.record(.composition(snapshot))
            }
            engine.reset()
            setView(engine.currentView())
            changed = true
        }
        // 代理只能从光标处往前删，没有「全选删除」：逐字删到没有为止。
        // 上文只读一次：每删一个字都去问代理是跨进程调用，长文本下 200 次能把主线程拖住。
        let before = output?.documentContextBeforeInput ?? ""
        for ch in before.suffix(Self.clearLimit).reversed() {
            journal.record(.text(ch))
            deleteBackward()
            changed = true
        }
        pendingRetroactiveDot = false
        return changed
    }

    /// 删除键下滑：撤销上一个删除批次（一整段滑动删除，或一次上滑清空）
    @discardableResult
    func undoLastDeletion() -> Bool {
        restore(journal.undoLastBurst())
    }

    /// 删除手势结束（抬手）：之后的下滑只撤销新手势里删掉的东西
    func sealDeleteBurst() {
        journal.sealBurst()
        // 下一批删除开头重新跟宿主对账
        deleteSessionSynced = false
    }

    /// 退格一次，返回是否真的删掉了什么
    private func backspaceOneStep() -> Bool {
        if engine?.isComposing != true {
            let available = context.isFresh
                ? (context.text ?? "")
                : (output?.documentContextBeforeInput ?? "")
            guard !available.isEmpty else { return false }
        }
        backspace()
        return true
    }

    /// 退格一次，并把删掉的字符记进撤销日志。
    /// 每批删除的第一个字以宿主为准（读一次代理），之后整批信本地副本：一批删除里只有键盘自己在改文字，
    /// 副本一定跟得上；而逐字读代理是跨进程调用，连删几十个字会明显卡。
    private func deleteBackwardRecording() {
        if !deleteSessionSynced {
            context.refresh(from: output?.documentContextBeforeInput)
            deleteSessionSynced = true
        }
        let cached = context.isFresh ? context.text?.last : nil
        if let deleted = cached ?? output?.documentContextBeforeInput?.last {
            journal.record(.text(deleted))
        }
        deleteBackward()
    }

    /// 引擎吃掉了一次退格：拼音串少了几个按键，逐个记下来供还原。
    /// `preeditText` 是显示串（双拼下两键一个音节，分隔符 `'` 不是按键，要滤掉）
    private func recordRemovedKeys(from before: String, to after: String) {
        guard before != after, before.hasPrefix(after) else { return }
        for ch in before.dropFirst(after.count) where ch != "'" {
            journal.record(.key(ch))
        }
    }

    /// 执行一次还原：写回文字 → 重新键入按键 → 恢复拼音组合，顺序与删除时相反
    private func restore(_ plan: DeletionJournal.Restore) -> Bool {
        guard !plan.isEmpty else { return false }
        // 还原过程中写回的文字不能反过来把日志清掉，要在写回前置位
        isRestoring = true
        defer { isRestoring = false }
        if !plan.text.isEmpty {
            insert(plan.text)
        }
        if !plan.keys.isEmpty, let engine {
            var result = IMEResult.update(view)
            for ch in plan.keys {
                result = engine.handle(.character(ch))
            }
            apply(result)
        }
        if let snapshot = plan.composition, let engine {
            switch engine.restoreComposition(snapshot) {
            case .update(let restored):
                setView(restored)
            case .commit(let text, let restored):
                insert(text)
                setView(restored)
            case .passThrough:
                // 快照没恢复（引擎换了 / 过期）：把视图对齐引擎现状
                setView(engine.currentView())
            }
        }
        notifyChange()
        return true
    }

    /// 空格触控板左右移动光标：
    /// - 正在拼音组合时按音节左右移动拼音光标（方便滑动定位要改写的音节），到达首尾边界后立即停止，避免无意义的重复解码与触感抖动；
    /// - 空闲时直接移动宿主输入框光标，并作废本地上文缓存以便下次输入重新读取新光标处的上文。
    /// 返回本次调用是否实际产生了光标移动。
    @discardableResult
    func moveCursor(byCharacterOffset offset: Int) -> Bool {
        guard offset != 0 else { return false }
        if let engine, engine.isComposing {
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
        output?.adjustTextPosition(byCharacterOffset: offset)
        context.invalidate()
        pendingRetroactiveDot = false
        return true
    }

    func toggleLanguage() {
        // 原样输入模式（编码栏）里中英切换没有意义，别让它把引擎的语言偏好改掉
        guard !insertsRawText else { return }
        pendingRetroactiveDot = false
        let engine = ensureEngine()
        let wasEnglish = engine.isEnglishMode
        apply(engine.handle(.toggleChineseEnglish))
        // 强制英文的输入框里临时切换，不改变用户平时的选择。引擎没切过去（还没有中文词库时只能打英文）也不改：
        // 否则词库下完、换了引擎之后会从英文开始
        if !forcedEnglish, engine.isEnglishMode != wasEnglish { prefersChinese = !engine.isEnglishMode }
    }

    /// 点选候选，index 是 pager.candidates 里的下标（不一定等于引擎的全局下标，见 CandidatePager）
    func selectCandidate(at index: Int) {
        guard let engine, engine.isComposing else { return }
        if index == 0, pager.hasCloudTop, let text = pager.candidates.first?.text {
            resetComposition()
            pendingRetroactiveDot = false
            insert(text)
            notifyChange()
            return
        }
        if let text = pager.replacement(at: index) {
            guard settings.systemTextReplacementEnabled else { return }
            resetComposition()
            pendingRetroactiveDot = false
            insert(text)
            notifyChange()
            return
        }
        guard let globalIndex = pager.engineIndex(at: index) else { return }
        apply(engine.selectCandidate(at: globalIndex))
    }

    /// 长按候选先问「能不能删」：系统词库自带的词没有个人记忆，UI 据此不弹删除按钮。
    /// index 是 pager.candidates 的下标，换算成引擎下标后只读查询。
    func canForgetCandidate(at index: Int) -> Bool {
        guard let engine, engine.isComposing, let global = pager.engineIndex(at: index) else { return false }
        return engine.canForgetCandidate(atVisibleIndex: global)
    }

    /// 长按候选「删除这个词」：删掉这条个人记忆（词频、自造词、上文改选、搭配）并刷新候选。
    /// index 是 pager.candidates 的下标；列表会过滤掉显示不出来的候选，先换算成引擎下标。
    /// 返回是否真的删到了——系统词库自带的词删不掉，这时候候选不会变
    @discardableResult
    func forgetCandidate(at index: Int) -> Bool {
        guard let engine, engine.isComposing, let global = pager.engineIndex(at: index) else { return false }
        let (deleted, newView) = engine.forgetCandidate(atVisibleIndex: global)
        guard deleted else { return false }
        aiRequestedAt = nil
        setView(newView)
        return true
    }

    /// 星语整句长按词块 / 备选先问「能不能删」：`start..end` 是词块覆盖的音节下标。
    func canForgetNovaBlock(start: Int, end: Int, text: String) -> Bool {
        guard let engine, engine.isComposing else { return false }
        return engine.canForgetNovaBlock(start: start, end: end, text: text)
    }

    /// 星语整句长按「删除这个词」：删掉该词块 / 备选的个人记忆并刷新候选。
    @discardableResult
    func forgetNovaBlock(start: Int, end: Int, text: String) -> Bool {
        guard let engine, engine.isComposing else { return false }
        let (deleted, newView) = engine.forgetNovaBlock(start: start, end: end, text: text)
        guard deleted else { return false }
        aiRequestedAt = nil
        setView(newView)
        return true
    }

    /// 选整句面板里某个词块的备选：start/end 是词块在整句里的字符区间，from 是备选起始下标
    func pickNovaChoice(visibleIndex: Int, start: Int, end: Int, from: Int, text: String) {
        guard let engine, engine.isComposing, end > start else { return }
        let clampedFrom = max(start, min(from, end - 1))
        apply(engine.pickNovaChoice(visibleIndex: visibleIndex,
                                    start: start, end: end, from: clampedFrom, text: text))
    }

    /// 候选栏常显备选：点一次就直接上屏。
    /// 引擎对「覆盖整段输入」的备选已经返回 commit；只覆盖句中一段时仍留在组字态，
    /// 这里补一次 commitFullSentence，保证触屏点备选的手感是一击上屏。
    func pickNovaChoiceAndCommit(visibleIndex: Int, start: Int, end: Int, from: Int, text: String) {
        guard let engine, engine.isComposing, end > start else { return }
        let clampedFrom = max(start, min(from, end - 1))
        let result = engine.pickNovaChoice(visibleIndex: visibleIndex,
                                           start: start, end: end, from: clampedFrom, text: text)
        apply(result)
        if case .update = result, engine.isComposing {
            apply(engine.commitFullSentence())
        }
    }

    func tapSyllable(at index: Int) {
        guard let engine, engine.isComposing else { return }
        let result = engine.tapSyllable(at: index)
        aiRequestedAt = engine.aiPending ? now() : nil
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
        notifyChange()
        return true
    }

    // MARK: - AI

    /// AI 结果到了：重排候选（引擎返回的总是第 0 页，往后加载过的候选一并丢掉）
    func refreshAfterAI() {
        pendingAIRefresh = false
        guard let engine, engine.isComposing else { return }
        setView(engine.refreshAfterAI())
    }

    /// 宿主那边（如本地模型刚加载好）要求按 AI 重排：用户正在看候选列表时先压着，松手或收起后再刷新，
    /// 不在手指底下换掉候选
    func requestAIRefresh() {
        scheduleAIRefresh()
    }

    /// 用户正在看候选列表：手指按着候选、往后加载过候选，或者展开了网格
    private var holdsAIRefresh: Bool {
        isTouchingCandidate || isGridExpanded || pager.hasLoadedMore
    }

    private func asyncUpdateArrived() {
        if let requestedAt = aiRequestedAt {
            aiRequestedAt = nil
            if engine?.isComposing == true {
                latencyStats.recordAIWait(ms: (now() - requestedAt) * 1000.0)
            }
        }
        scheduleAIRefresh()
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
        guard let engine, isChineseMode || engine.isComposing else {
            passThrough()
            notifyChange()
            return
        }
        let measureDecode = (key == .backspace && engine.isComposing)
        let start = measureDecode ? now() : 0
        cancelCloud()
        let result = engine.handle(key)
        if measureDecode {
            let end = now()
            if case .passThrough = result {
                // 未走引擎解码，不计入解码耗时
            } else {
                latencyStats.recordDecode(ms: (end - start) * 1000.0)
                aiRequestedAt = engine.aiPending ? end : nil
            }
        } else if !engine.isComposing {
            aiRequestedAt = nil
        }
        apply(result, passThrough: passThrough)
    }

    private func prepareContext(for engine: IMEEngine) {
        if !context.isFresh {
            context.refresh(from: output?.documentContextBeforeInput)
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
            notifyChange()
        }
    }

    private func setView(_ newView: IMEView) {
        view = newView
        updatePager(newView)
        if engine?.isComposing != true {
            aiRequestedAt = nil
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
                updatePager(refreshed)
            }
        }
        notifyChange()
    }

    private func insert(_ text: String) {
        guard !text.isEmpty else { return }
        // 有新内容上屏，撤销链就断了：之前删掉的字符再「还原」只会插到新内容后面，位置和上下文都不对。
        // 右滑 / 下滑自己写回文字时走 isRestoring，不清日志。
        if !isRestoring {
            journal.removeAll()
        }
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

    private func deleteBackward() {
        pendingRetroactiveDot = false
        output?.deleteBackward()
        context.didDeleteBackward()
    }
}
